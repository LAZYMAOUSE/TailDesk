//! Viewer 更新：啟動時（或按「立即檢查更新」）在背景檢查、下載並換掉 exe；下次開啟（或按「立即重新啟動」）就是新版。

use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use taildesk_update as upd;

const NAME: &str = "taildesk-viewer.exe";
pub const PAGE: &str = "https://github.com/LAZYMAOUSE/TailDesk/releases/latest";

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
        let _ = std::fs::remove_file(upd::sibling(&exe, "old")); // 上次更新留下的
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
    let new = upd::sibling(exe, "new");
    upd::download(rel, &new)?;
    upd::replace_running(exe, &new).inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}
