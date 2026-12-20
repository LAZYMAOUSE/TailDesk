//! TCP 接入：同一個埠同時提供 HTTP（網頁客戶端）與 WebSocket（遠端桌面）。

use crate::{config::Config, session, tlog, web};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub struct Shared {
    pub cfg: Config,
    pub sessions: AtomicU32,
    /// (連續失敗次數, 最後失敗時間)
    auth_fails: Mutex<(u32, Instant)>,
}

impl Shared {
    pub fn new(cfg: Config) -> Self {
        Self { cfg, sessions: AtomicU32::new(0), auth_fails: Mutex::new((0, Instant::now())) }
    }

    /// 密碼錯誤太多次時暫時鎖定（全域，防止平行暴力嘗試）
    pub fn locked_out(&self) -> bool {
        let g = self.auth_fails.lock().unwrap();
        g.0 >= 5 && g.1.elapsed() < Duration::from_secs(60)
    }

    pub fn record_auth(&self, ok: bool) -> u32 {
        let mut g = self.auth_fails.lock().unwrap();
        if ok {
            g.0 = 0;
        } else {
            if g.1.elapsed() > Duration::from_secs(60) {
                g.0 = 0;
            }
            g.0 += 1;
            g.1 = Instant::now();
        }
        g.0
    }

    pub fn check_password(&self, pw: &str) -> bool {
        constant_time_eq(pw.as_bytes(), self.cfg.password.as_bytes())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub async fn run(shared: Arc<Shared>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", shared.cfg.port)).await?;
    tlog!(" 等待連線中…（Ctrl+C 結束）");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                tlog!("accept 失敗：{e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !is_allowed(peer.ip(), shared.cfg.allow_lan) {
            tlog!("拒絕非 Tailscale 連線：{peer}");
            continue;
        }
        let _ = stream.set_nodelay(true);
        let sh = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, peer, sh).await {
                tlog!("[{peer}] {e:#}");
            }
        });
    }
}

/// 只允許 Tailscale 網段（CGNAT 100.64.0.0/10、fd7a:115c:a1e0::/48）與本機
pub fn is_allowed(ip: IpAddr, allow_lan: bool) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
                || (allow_lan && (v4.is_private() || v4.is_link_local()))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback() || (s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0)
        }
    }
}

async fn handle(mut stream: TcpStream, peer: SocketAddr, shared: Arc<Shared>) -> anyhow::Result<()> {
    let head = peek_head(&stream).await?;
    let lower = head.to_ascii_lowercase();
    if lower.contains("upgrade: websocket") {
        let ws = tokio_tungstenite::accept_async(stream).await?;
        session::run(ws, peer, shared).await
    } else {
        // 讀掉 request header 後回應靜態檔案
        let mut sink = vec![0u8; head.len() + 4];
        stream.read_exact(&mut sink).await?;
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/");
        let resp = match web::get(path) {
            Some(a) => {
                let mut r = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                    a.content_type,
                    a.body.len()
                )
                .into_bytes();
                r.extend_from_slice(a.body);
                r
            }
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_vec(),
        };
        stream.write_all(&resp).await?;
        stream.shutdown().await.ok();
        Ok(())
    }
}

/// 不消耗資料，先偷看完整的 HTTP header
async fn peek_head(stream: &TcpStream) -> anyhow::Result<String> {
    let mut buf = vec![0u8; 8192];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.peek(&mut buf)).await??;
        anyhow::ensure!(n > 0, "連線已關閉");
        if let Some(pos) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok(String::from_utf8_lossy(&buf[..pos]).into_owned());
        }
        anyhow::ensure!(n < buf.len(), "HTTP header 太大");
        anyhow::ensure!(Instant::now() < deadline, "HTTP header 逾時");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_ranges() {
        assert!(is_allowed("100.101.102.103".parse().unwrap(), false));
        assert!(is_allowed("100.64.0.1".parse().unwrap(), false));
        assert!(!is_allowed("100.128.0.1".parse().unwrap(), false));
        assert!(!is_allowed("192.168.1.5".parse().unwrap(), false));
        assert!(is_allowed("192.168.1.5".parse().unwrap(), true));
        assert!(is_allowed("127.0.0.1".parse().unwrap(), false));
        assert!(is_allowed("fd7a:115c:a1e0::1".parse().unwrap(), false));
        assert!(!is_allowed("8.8.8.8".parse().unwrap(), true));
    }
}
