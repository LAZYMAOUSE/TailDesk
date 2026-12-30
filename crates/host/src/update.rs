//! 服務模式的自動更新
//!
//! 代理程式定時檢查 → 下載核對 → 等到沒有人連線 → 把自己複製成 `taildesk-host.old.exe` 並以
//! `--finish-update` 執行。由這個「已知正常」的舊版負責停服務、換檔、啟動，並確認新版真的能連線；
//! 新版起不來就換回舊版，避免遠端電腦失聯。

use crate::{config, server::Shared, service, tlog};
use anyhow::Context;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use taildesk_update as upd;

const fn secs(normal: u64, testing: u64) -> Duration {
    Duration::from_secs(if upd::TESTING { testing } else { normal })
}
const FIRST_CHECK: Duration = secs(60, 3);
const CHECK_EVERY: Duration = secs(6 * 3600, 5);
const RETRY_AFTER: Duration = secs(15 * 60, 5);
/// 連續這麼久沒有人連線才換版
const IDLE_FOR: Duration = secs(60, 3);

/// 記住換上後起不來的版本，不再重試
pub const SKIP_FILE: &str = "update.skip";

fn skip_path() -> PathBuf {
    config::system_dir().join(SKIP_FILE)
}

/// 代理程式：背景自動更新
pub fn spawn_updater(shared: Arc<Shared>) {
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        loop {
            match try_update(&shared) {
                Ok(true) => return, // 接下來由 --finish-update 接手
                Ok(false) => std::thread::sleep(CHECK_EVERY),
                Err(e) => {
                    tlog!("[update] {e:#}");
                    std::thread::sleep(RETRY_AFTER);
                }
            }
        }
    });
}

/// 主控台模式：只提醒，不自動更換
pub fn spawn_notice() {
    std::thread::spawn(|| {
        if let Ok(Some(r)) = upd::check(service::EXE_NAME) {
            println!(" ⬆ 有新版 v{}：https://github.com/LAZYMAOUSE/TailDesk/releases/latest", r.version);
        }
    });
}

fn try_update(shared: &Shared) -> anyhow::Result<bool> {
    let exe = std::env::current_exe()?;
    let (new, old) = (upd::sibling(&exe, "new"), upd::sibling(&exe, "old"));
    let _ = std::fs::remove_file(&old); // 上次更新留下的
    let Some(rel) = upd::check(service::EXE_NAME)? else { return Ok(false) };
    if std::fs::read_to_string(skip_path()).is_ok_and(|s| s.trim() == rel.version) {
        return Ok(false);
    }
    upd::download(&rel, &new)?;
    tlog!("[update] 已下載 v{}，等沒有人連線時更換", rel.version);

    let mut idle = Instant::now();
    while idle.elapsed() < IDLE_FOR {
        if shared.sessions.load(Ordering::SeqCst) > 0 {
            idle = Instant::now();
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    std::fs::copy(&exe, &old).context("無法備份目前的程式")?;
    let mut cmd = Command::new(&old);
    cmd.args(["--finish-update", &rel.version]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    upd::no_window(&mut cmd);
    cmd.spawn().context("無法啟動更新程序")?;
    Ok(true)
}

/// `taildesk-host.old.exe --finish-update <版本>`
pub fn finish(version: &str) -> anyhow::Result<()> {
    let old = std::env::current_exe()?;
    let exe = service::install_dir().join(service::EXE_NAME);
    let new = upd::sibling(&exe, "new");
    anyhow::ensure!(new.exists(), "找不到下載好的新版");
    let port = config::load_or_create()?.0.port;
    tlog!("[update] 更新 v{} → v{version}", upd::CURRENT);
    if apply(&exe, &new, &old, service::stop_service_and_wait, service::start_service, || healthy(port))? {
        tlog!("[update] 已更新到 v{version}");
    } else {
        let _ = std::fs::write(skip_path(), version);
        tlog!("[update] v{version} 無法正常啟動，已換回 v{}", upd::CURRENT);
    }
    Ok(())
}

/// 停止 → 換檔 → 啟動 → 檢查；回傳新版是否正常。不論哪一步失敗，最後都會讓服務重新啟動。
fn apply(
    exe: &Path,
    new: &Path,
    old: &Path,
    stop: impl Fn(),
    start: impl Fn() -> anyhow::Result<()>,
    healthy: impl Fn() -> bool,
) -> anyhow::Result<bool> {
    stop();
    if let Err(e) = retry(|| std::fs::rename(new, exe)) {
        start()?; // 還是舊版
        return Err(e).context("無法放入新版程式");
    }
    if start().is_ok() && healthy() {
        return Ok(true);
    }
    stop();
    let restored = retry(|| std::fs::copy(old, exe).map(|_| ()));
    start()?;
    restored.context("無法換回舊版程式")?;
    Ok(false)
}

/// 程式剛結束時檔案可能還被鎖住，多試幾次
fn retry(f: impl Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    for _ in 0..20 {
        if f().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    f()
}

/// 新版要能回應 HTTP，而且隔幾秒後仍然正常
fn healthy(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline {
        if responds(port) {
            std::thread::sleep(Duration::from_secs(5));
            if responds(port) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn responds(port: u16) -> bool {
    let get = || -> std::io::Result<bool> {
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        let mut buf = [0u8; 15];
        s.read_exact(&mut buf)?;
        Ok(&buf == b"HTTP/1.1 200 OK")
    };
    get().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 跑一次換版流程，回傳 (結果, 最後的 exe 內容, 啟動次數)
    fn run(name: &str, has_new: bool, ok: bool) -> (anyhow::Result<bool>, String, u32) {
        let d = std::env::temp_dir().join(format!("taildesk-upd-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let exe = d.join("h.exe");
        let (new, old) = (upd::sibling(&exe, "new"), upd::sibling(&exe, "old"));
        std::fs::write(&exe, "v1").unwrap();
        std::fs::write(&old, "v1").unwrap();
        if has_new {
            std::fs::write(&new, "v2").unwrap();
        }
        let starts = Cell::new(0);
        let start = || {
            starts.set(starts.get() + 1);
            Ok(())
        };
        let r = apply(&exe, &new, &old, || {}, start, || ok);
        let text = std::fs::read_to_string(&exe).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        (r, text, starts.get())
    }

    #[test]
    fn applies_or_rolls_back() {
        let (r, text, starts) = run("ok", true, true);
        assert!(r.unwrap() && text == "v2" && starts == 1);
        let (r, text, starts) = run("bad", true, false);
        assert!(!r.unwrap() && text == "v1" && starts == 2, "新版起不來要換回舊版並重新啟動");
        let (r, text, starts) = run("missing", false, true);
        assert!(r.is_err() && text == "v1" && starts == 1, "換檔失敗也要把服務開回來");
    }
}
