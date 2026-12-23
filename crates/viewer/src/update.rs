//! Viewer 更新：啟動時（或按「立即檢查更新」）在背景檢查、下載並換掉 exe；下次開啟（或按「立即重新啟動」）就是新版。
//!
//! 執行中的 exe 不能刪，只能改名成 `.old.exe`；它會先被隱藏，再由新版的小程序在舊版關閉後刪掉，
//! 資料夾裡不會一直多一個程式。

use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use taildesk_update as upd;

const NAME: &str = "taildesk-viewer.exe";
pub const PAGE: &str = "https://github.com/LAZYMAOUSE/TailDesk/releases/latest";
/// `taildesk-viewer.exe --remove-old`：等舊版關閉後把 `.old.exe` 刪掉
pub const REMOVE_OLD_ARG: &str = "--remove-old";

pub enum Status {
    /// 已經是最新版
    Latest,
    /// 檢查失敗（原因）
    Failed(String),
    /// 已換成新版，重新啟動後生效
    Ready(String),
    /// 有新版但換不了（例如資料夾不能寫入）
    Manual(String),
}

/// 在背景檢查並更換 `exe`，結束時送出一個結果
pub fn spawn(ctx: egui::Context, exe: PathBuf) -> mpsc::Receiver<Status> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let status = match upd::check(NAME) {
            Ok(None) => Status::Latest,
            Err(e) => Status::Failed(format!("{e:#}")),
            // 另一個視窗可能已經換好了
            Ok(Some(rel)) if upd::is_installed(&rel, &exe) => Status::Ready(rel.version),
            Ok(Some(rel)) => match install(&rel, &exe) {
                Ok(()) => Status::Ready(rel.version),
                Err(e) => {
                    eprintln!("更新失敗：{e:#}");
                    Status::Manual(rel.version)
                }
            },
        };
        let _ = tx.send(status);
        ctx.request_repaint();
    });
    rx
}

fn install(rel: &upd::Release, exe: &Path) -> anyhow::Result<()> {
    // 先下載到暫存資料夾，核對無誤才放進程式所在的資料夾
    let tmp = std::env::temp_dir().join(format!("taildesk-viewer-update-{}.exe", std::process::id()));
    upd::download(rel, &tmp)?;
    let new = upd::sibling(exe, "new");
    let res = std::fs::copy(&tmp, &new).map_err(anyhow::Error::from).and_then(|_| upd::replace_running(exe, &new));
    let _ = std::fs::remove_file(&tmp);
    if res.is_err() {
        let _ = std::fs::remove_file(&new);
        return res;
    }
    let old = upd::sibling(exe, "old");
    hide(&old);
    // 新版負責等這個（舊版）程式關閉後刪掉 .old.exe
    start_remover(exe);
    Ok(())
}

fn start_remover(exe: &Path) {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(REMOVE_OLD_ARG);
    upd::no_window(&mut cmd);
    if cmd.spawn().is_err() {
        eprintln!("無法啟動清理程序，舊版會在下次開啟時刪除");
    }
}

/// 開啟時刪掉上次更新留下的舊版；舊版還開著就交給 `--remove-old` 等它關閉
pub fn remove_old_now() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = upd::sibling(&exe, "old");
    if old.exists() && std::fs::remove_file(&old).is_err() {
        hide(&old);
        start_remover(&exe);
    }
}

/// `--remove-old`：每兩秒試一次，舊版所有視窗都關掉後就刪得掉
pub fn remove_old_when_closed() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = upd::sibling(&exe, "old");
    let start = Instant::now();
    while old.exists() && std::fs::remove_file(&old).is_err() && start.elapsed() < Duration::from_secs(7 * 24 * 3600) {
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// 在檔案總管裡隱藏
fn hide(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        unsafe { SetFileAttributesW(w.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_old_file_can_be_removed() {
        let d = std::env::temp_dir().join(format!("taildesk-viewer-hide-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.old.exe");
        std::fs::write(&f, "x").unwrap();
        hide(&f);
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(std::fs::metadata(&f).unwrap().file_attributes() & 2, 0, "要隱藏");
        }
        std::fs::remove_file(&f).expect("隱藏的檔案也要刪得掉");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
