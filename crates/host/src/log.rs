//! 簡易日誌：主控台模式印到畫面；服務 / 代理程式模式另外寫入 %ProgramData%\TailDesk\host.log

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();

pub fn init_file(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 超過 2MB 就重新開始
    let too_big = std::fs::metadata(path).map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(false);
    let f = OpenOptions::new().create(true).append(!too_big).write(true).truncate(too_big).open(path);
    if let Ok(f) = f {
        let _ = FILE.set(Mutex::new(f));
    }
}

pub fn write(msg: String) {
    println!("{msg}");
    if let Some(f) = FILE.get() {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "[{secs}] [pid {}] {msg}", std::process::id());
        }
    }
}

#[macro_export]
macro_rules! tlog {
    ($($t:tt)*) => { $crate::log::write(format!($($t)*)) };
}
