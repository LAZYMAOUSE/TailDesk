//! 網路執行緒：WebSocket 收發 + JPEG 解碼，結果透過 channel 交給 UI。
//!
//! 每秒用 WebSocket 的 Ping 量一次來回時間（任何版本的 Host 都會自動回應），並統計收到的資料量。
//! 連線卡死（例如換網路、睡眠後）時 TCP 可能很久才發現，所以太久沒有回應就主動斷線，讓 UI 重連。

use eframe::egui::{self, ColorImage};
use futures_util::{SinkExt, StreamExt};
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use taildesk_proto::{normalize_addr, parse_frame, parse_h264, ClientMsg, HostMsg, CODEC_H264};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub enum NetEvent {
    /// `clip`：主機支援剪貼簿
    Connected { name: String, w: u32, h: u32, clip: bool },
    Size { w: u32, h: u32 },
    Monitors { count: usize, current: i32 },
    Frame { cursor: (i32, i32), rects: Vec<([usize; 2], ColorImage)> },
    AuthFail(String),
    Disconnected(String),
}

/// 這麼久完全沒有收到資料、也沒回應 Ping，就當作連線已經斷了
const DEAD_AFTER: Duration = Duration::from_secs(10);

/// 連線狀況；網路執行緒更新，UI 讀取
#[derive(Default)]
pub struct Stats {
    /// 收到的位元組總數
    bytes: u64,
    last_rx: Option<Instant>,
    /// 還沒收到回應的 Ping 是什麼時候送的
    ping_sent: Option<Instant>,
    last_ping: Option<Duration>,
    /// 最近一秒的接收速度（bit/s）
    pub bps: f64,
    /// 最近收到的畫面格式
    pub codec: &'static str,
}

impl Stats {
    /// 來回時間；這次的回應還沒到而且已經比上次久，就顯示等了多久
    pub fn ping(&self) -> Option<Duration> {
        let waiting = self.ping_sent.map(|t| t.elapsed());
        self.last_ping.map(|p| p.max(waiting.unwrap_or_default()))
    }

    /// 這條連線收到的位元組總數
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// 送出 Ping 後，超過 `t` 完全沒有收到任何資料
    pub fn silent_for(&self, t: Duration) -> bool {
        self.ping_sent.is_some_and(|p| p.elapsed() > t) && self.last_rx.is_none_or(|r| r.elapsed() > t)
    }
}

type SharedStats = Arc<Mutex<Stats>>;

/// 統計收到多少資料；大張畫面收到一半時也看得出連線還活著
struct Counted(TcpStream, SharedStats);

impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.0).poll_read(cx, buf);
        let n = buf.filled().len() - before;
        if n > 0 {
            let mut s = self.1.lock().unwrap();
            s.bytes += n as u64;
            s.last_rx = Some(Instant::now());
        }
        r
    }
}

impl AsyncWrite for Counted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub enum Out {
    Msg(ClientMsg),
    Clip(taildesk_clip::Clip),
}

pub struct Conn {
    pub tx: mpsc::UnboundedSender<Out>,
    pub rx: std_mpsc::Receiver<NetEvent>,
    pub stats: SharedStats,
}

impl Conn {
    pub fn send(&self, m: ClientMsg) {
        let _ = self.tx.send(Out::Msg(m));
    }

    pub fn send_clip(&self, c: taildesk_clip::Clip) {
        let _ = self.tx.send(Out::Clip(c));
    }
}

pub fn spawn(addr: String, password: String, h264: bool, ctx: egui::Context) -> Conn {
    let (tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, rx) = std_mpsc::channel();
    let stats = SharedStats::default();
    let st = stats.clone();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let r = rt.block_on(async {
                tokio::select! {
                    r = run(addr, password, h264, ev_tx.clone(), cmd_rx, ctx.clone(), st.clone()) => r,
                    _ = watchdog(st.clone()) => Err(anyhow::anyhow!("主機沒有回應")),
                }
            });
            let msg = match r {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
            let _ = ev_tx.send(NetEvent::Disconnected(msg));
            ctx.request_repaint();
        })
        .expect("無法建立網路執行緒");
    Conn { tx, rx, stats }
}

/// 連線沒有回應時結束
async fn watchdog(stats: SharedStats) {
    while !stats.lock().unwrap().silent_for(DEAD_AFTER) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// 剪貼簿還沒送完時，鍵盤（例如 Ctrl+V）要等它；一旦有操作在等，後面的也要照順序等
fn must_wait(m: &ClientMsg, clip_pending: bool, holding: bool) -> bool {
    match m {
        ClientMsg::Ack => false,
        ClientMsg::Key { .. } | ClientMsg::Text { .. } => clip_pending,
        _ => clip_pending && holding,
    }
}

async fn run(
    addr: String,
    password: String,
    h264: bool,
    ev: std_mpsc::Sender<NetEvent>,
    mut cmds: mpsc::UnboundedReceiver<Out>,
    ctx: egui::Context,
    stats: SharedStats,
) -> anyhow::Result<()> {
    let host = normalize_addr(&addr);
    let url = format!("ws://{host}/ws");
    let connect = async {
        let tcp = TcpStream::connect(host.as_str()).await?;
        let _ = tcp.set_nodelay(true);
        anyhow::Ok(tokio_tungstenite::client_async(url.as_str(), Counted(tcp, stats.clone())).await?)
    };
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), connect).await.map_err(|_| anyhow::anyhow!("連線逾時"))??;
    let (mut sink, mut stream) = ws.split();
    let to_msg = |m: &ClientMsg| Message::text(serde_json::to_string(m).unwrap());
    // 能解 H.264 才跟主機說；主機不支援（舊版）或這次用不了時照樣送 JPEG
    let mut decoder = if h264 { new_decoder() } else { None };
    let codecs = if decoder.is_some() { vec![CODEC_H264.to_string()] } else { Vec::new() };
    sink.send(to_msg(&ClientMsg::Auth { password, codecs })).await?;
    let mut name = String::new();
    let mut version = 0;
    // 還沒送完的剪貼簿，以及要等它送完才能送的操作
    let mut chunks = std::collections::VecDeque::<Vec<u8>>::new();
    let mut held = Vec::<ClientMsg>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sample = (Instant::now(), 0);

    loop {
        tokio::select! {
            _ = tick.tick() => {
                let ping = {
                    let mut s = stats.lock().unwrap();
                    let secs = sample.0.elapsed().as_secs_f64();
                    if secs > 0.5 {
                        s.bps = (s.bytes - sample.1) as f64 * 8.0 / secs;
                        sample = (Instant::now(), s.bytes);
                    }
                    let send = s.ping_sent.is_none();
                    if send {
                        s.ping_sent = Some(Instant::now());
                    }
                    send
                };
                if ping {
                    sink.send(Message::Ping(Default::default())).await?;
                }
                ctx.request_repaint();
            },
            cmd = cmds.recv() => match cmd {
                Some(Out::Msg(m)) => {
                    if must_wait(&m, !chunks.is_empty(), !held.is_empty()) {
                        held.push(m);
                    } else {
                        sink.send(to_msg(&m)).await?;
                    }
                }
                Some(Out::Clip(c)) => match taildesk_clip::pack(&c) {
                    Ok(c) => chunks.extend(c),
                    Err(e) => eprintln!("{e:#}"),
                },
                None => {
                    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                    return Ok(());
                }
            },
            // 一次只送一小段，中間照常收畫面、送滑鼠
            _ = std::future::ready(()), if !chunks.is_empty() => {
                if let Some(c) = chunks.pop_front() {
                    sink.send(Message::binary(c)).await?;
                }
                if chunks.is_empty() {
                    for m in held.drain(..) {
                        sink.send(to_msg(&m)).await?;
                    }
                }
            },
            msg = stream.next() => {
                let Some(msg) = msg else { anyhow::bail!("連線已關閉") };
                match msg? {
                    Message::Text(t) => match serde_json::from_str::<HostMsg>(t.as_str()) {
                        Ok(HostMsg::Hello { name: n, version: v }) => (name, version) = (n, v),
                        Ok(HostMsg::AuthOk { w, h }) => { let _ = ev.send(NetEvent::Connected { name: name.clone(), w, h, clip: version >= taildesk_clip::MIN_VERSION }); }
                        Ok(HostMsg::AuthFail { msg }) => {
                            let _ = ev.send(NetEvent::AuthFail(msg));
                            ctx.request_repaint();
                            return Ok(());
                        }
                        Ok(HostMsg::Size { w, h }) => { let _ = ev.send(NetEvent::Size { w, h }); }
                        Ok(HostMsg::Monitors { list, current }) => { let _ = ev.send(NetEvent::Monitors { count: list.len(), current }); }
                        Ok(HostMsg::Cursor { .. }) => {}
                        Ok(HostMsg::Error { msg }) => eprintln!("host: {msg}"),
                        Err(_) => {}
                    },
                    Message::Binary(b) => {
                        if let Some(f) = parse_frame(&b) {
                            let mut rects = Vec::with_capacity(f.rects.len());
                            for (r, data) in f.rects {
                                match decode_jpeg(data) {
                                    Ok(img) => rects.push(([r.x as usize, r.y as usize], img)),
                                    Err(e) => eprintln!("JPEG 解碼失敗：{e}"),
                                }
                            }
                            if !rects.is_empty() {
                                stats.lock().unwrap().codec = "JPEG";
                            }
                            // ack 由 UI 收下畫面後才送（見 poll_net）
                            let _ = ev.send(NetEvent::Frame { cursor: (f.cursor_x, f.cursor_y), rects });
                        } else if let Some(f) = parse_h264(&b) {
                            let mut rects = Vec::new();
                            match decoder.as_mut().map(|d| d.decode(f.data, f.w as usize, f.h as usize)) {
                                Some(Ok(Some(p))) => {
                                    rects.push(([0, 0], ColorImage::from_rgba_unmultiplied([p.w, p.h], &p.rgba)));
                                    stats.lock().unwrap().codec = "H.264";
                                }
                                Some(Ok(None)) | None => {}
                                Some(Err(e)) => {
                                    // 解壞了：重建解碼器，請主機重送關鍵幀
                                    eprintln!("H.264 解碼失敗：{e:#}");
                                    decoder = new_decoder();
                                    sink.send(to_msg(&ClientMsg::Refresh)).await?;
                                }
                            }
                            let _ = ev.send(NetEvent::Frame { cursor: (f.cursor_x, f.cursor_y), rects });
                        } else {
                            sink.send(to_msg(&ClientMsg::Ack)).await?;
                        }
                    }
                    Message::Pong(_) => {
                        let mut s = stats.lock().unwrap();
                        s.last_ping = s.ping_sent.take().map(|t| t.elapsed()).or(s.last_ping);
                    }
                    Message::Close(_) => anyhow::bail!("主機已關閉連線"),
                    _ => {}
                }
                ctx.request_repaint();
            }
        }
    }
}

fn new_decoder() -> Option<taildesk_h264::Decoder> {
    taildesk_h264::Decoder::new().inspect_err(|e| eprintln!("H.264 無法使用，改用 JPEG：{e:#}")).ok()
}

fn decode_jpeg(data: &[u8]) -> anyhow::Result<ColorImage> {
    let mut dec = jpeg_decoder::Decoder::new(data);
    let pixels = dec.decode()?;
    let info = dec.info().ok_or_else(|| anyhow::anyhow!("缺少影像資訊"))?;
    let size = [info.width as usize, info.height as usize];
    Ok(match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => ColorImage::from_rgb(size, &pixels),
        jpeg_decoder::PixelFormat::L8 => {
            let rgb: Vec<u8> = pixels.iter().flat_map(|&v| [v, v, v]).collect();
            ColorImage::from_rgb(size, &rgb)
        }
        other => anyhow::bail!("不支援的像素格式 {other:?}"),
    })
}

/// 測試用：已經安靜了 `t` 的連線
#[cfg(test)]
pub fn silent_stats(t: Duration) -> SharedStats {
    let past = Instant::now().checked_sub(t);
    Arc::new(Mutex::new(Stats { ping_sent: past, last_rx: past, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_wait_for_clipboard() {
        let key = ClientMsg::Key { code: "KeyV".into(), down: true };
        let mv = ClientMsg::Move { x: 1, y: 1 };
        assert!(!must_wait(&key, false, false));
        assert!(must_wait(&key, true, false));
        assert!(!must_wait(&mv, true, false), "滑鼠不用等圖片傳完");
        assert!(must_wait(&mv, true, true), "前面有按鍵在等，順序不能亂");
        assert!(!must_wait(&ClientMsg::Ack, true, true));
    }
}
