//! Viewer 自動更新：啟動時在背景檢查、下載並換掉 exe；下次開啟（或按「立即重新啟動」）就是新版。

use eframe::egui;
use std::path::Path;
use std::sync::mpsc;
use taildesk_update as upd;

const NAME: &str = "taildesk-viewer.exe";
pub const PAGE: &str = "https://github.com/LAZYMAOUSE/TailDesk/releases/latest";

pub enum Status {
    /// 已換成新版，重新啟動後生效
    Ready(String),
    /// 有新版但換不了（例如資料夾不能寫入）
    Manual(String),
}

/// 在背景執行；沒有新版或沒有網路時不會送出任何東西
pub fn spawn(ctx: egui::Context) -> mpsc::Receiver<Status> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok(exe) = std::env::current_exe() else { return };
        let _ = std::fs::remove_file(upd::sibling(&exe, "old")); // 上次更新留下的
        let rel = match upd::check(NAME) {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(e) => return eprintln!("檢查更新失敗：{e:#}"),
        };
        let status = match install(&rel, &exe) {
            Ok(()) => Status::Ready(rel.version),
            Err(e) => {
                eprintln!("更新失敗：{e:#}");
                Status::Manual(rel.version)
            }
        };
        let _ = tx.send(status);
        ctx.request_repaint();
    });
    rx
}

fn install(rel: &upd::Release, exe: &Path) -> anyhow::Result<()> {
    let new = upd::sibling(exe, "new");
    upd::download(rel, &new)?;
    upd::replace_running(exe, &new).inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}
