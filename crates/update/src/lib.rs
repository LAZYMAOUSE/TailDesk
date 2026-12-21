//! 自動更新的共用部分：檢查 GitHub Release、下載、核對 SHA-256。
//!
//! 下載用 Windows 內建的 curl.exe（走系統的 TLS 與憑證），不必在程式裡多包一套 HTTPS。

use anyhow::Context;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 更新來源在編譯時就固定；CI 測試會用環境變數換成本機伺服器
const TEST_BASE: Option<&str> = option_env!("TAILDESK_UPDATE_BASE");
const BASE: &str = match TEST_BASE {
    Some(b) => b,
    None => "https://github.com/LAZYMAOUSE/TailDesk/releases",
};
/// 測試版本：縮短等待時間
pub const TESTING: bool = TEST_BASE.is_some();

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MAX_SIZE: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
struct FileInfo {
    size: u64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    files: HashMap<String, FileInfo>,
}

/// 一個比目前更新的版本
#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    name: String,
    info: FileInfo,
}

fn parse_version(s: &str) -> Option<[u32; 3]> {
    let mut it = s.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok());
    let v = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(v)
}

/// 在 manifest 裡找 `name` 的新版；版本相同或較舊時回傳 None
fn find_newer(manifest: &str, name: &str, current: &str) -> anyhow::Result<Option<Release>> {
    let m: Manifest = serde_json::from_str(manifest).context("update.json 格式錯誤")?;
    let new = parse_version(&m.version).context("update.json 的版本號格式錯誤")?;
    let cur = parse_version(current).context("目前的版本號格式錯誤")?;
    if new <= cur {
        return Ok(None);
    }
    let info = m.files.get(name).with_context(|| format!("update.json 沒有 {name}"))?.clone();
    anyhow::ensure!(info.size > 0 && info.size <= MAX_SIZE, "檔案大小不合理：{}", info.size);
    let [a, b, c] = new;
    Ok(Some(Release { version: format!("{a}.{b}.{c}"), name: name.into(), info }))
}

/// 檢查有沒有比目前更新的 `name`（例如 taildesk-host.exe）
pub fn check(name: &str) -> anyhow::Result<Option<Release>> {
    let out = curl(&format!("{BASE}/latest/download/update.json"), 30, &[])?;
    find_newer(&String::from_utf8_lossy(&out), name, CURRENT)
}

/// 下載到 `dest` 並核對大小與 SHA-256；不符就刪除並回傳錯誤
pub fn download(r: &Release, dest: &Path) -> anyhow::Result<()> {
    let url = format!("{BASE}/download/v{}/{}", r.version, r.name);
    let dest_s = dest.to_str().context("路徑含有無法處理的字元")?;
    let res = curl(&url, 600, &["-o", dest_s]).and_then(|_| verify(dest, &r.info));
    if res.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    res
}

/// `path` 已經是這一版（例如另一個視窗剛更新過）
pub fn is_installed(r: &Release, path: &Path) -> bool {
    verify(path, &r.info).is_ok()
}

fn verify(path: &Path, info: &FileInfo) -> anyhow::Result<()> {
    let data = std::fs::read(path).context("讀不到下載的檔案")?;
    anyhow::ensure!(data.len() as u64 == info.size, "檔案大小不符：{} / {}", data.len(), info.size);
    let hash: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    anyhow::ensure!(hash.eq_ignore_ascii_case(&info.sha256), "SHA-256 不符，已丟棄下載的檔案");
    Ok(())
}

fn curl(url: &str, max_secs: u32, extra: &[&str]) -> anyhow::Result<Vec<u8>> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut cmd = Command::new(PathBuf::from(root).join(r"System32\curl.exe"));
    let proto = if TESTING { "=http,https" } else { "=https" };
    // -q 必須放第一個：不讀使用者的 .curlrc
    cmd.args(["-q", "-fsSL", "--proto", proto, "--proto-redir", proto, "--connect-timeout", "15"])
        .args(["--max-time", &max_secs.to_string(), "--max-filesize", &MAX_SIZE.to_string()])
        .args(extra)
        .arg(url);
    no_window(&mut cmd);
    let out = cmd.output().context("無法執行 curl.exe")?;
    anyhow::ensure!(out.status.success(), "下載失敗：{}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(out.stdout)
}

pub fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// 同資料夾的暫存檔名：`x.exe` → `x.new.exe` / `x.old.exe`
pub fn sibling(exe: &Path, tag: &str) -> PathBuf {
    exe.with_extension(format!("{tag}.exe"))
}

/// 換掉執行中的 exe（Windows 允許改名、不允許覆寫）：舊檔改名成 `.old.exe`，下次啟動再刪
pub fn replace_running(exe: &Path, new: &Path) -> anyhow::Result<()> {
    let old = sibling(exe, "old");
    if old.exists() {
        std::fs::remove_file(&old).context("上一次更新的舊程式還在執行")?;
    }
    std::fs::rename(exe, &old).context("無法替換程式")?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("無法放入新版程式");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = r#"{"version":"0.2.0","files":{"a.exe":{"size":3,"sha256":"BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"}}}"#;

    #[test]
    fn only_newer_versions() {
        assert_eq!(find_newer(M, "a.exe", "0.1.10").unwrap().unwrap().version, "0.2.0");
        assert!(find_newer(M, "a.exe", "0.2.0").unwrap().is_none());
        assert!(find_newer(M, "a.exe", "0.10.0").unwrap().is_none(), "要用數字比較，不可降版");
        assert!(find_newer(M, "b.exe", "0.1.0").is_err());
        assert!(find_newer(&M.replace("0.2.0", "9.9.9/../x"), "a.exe", "0.1.0").is_err());
    }

    #[test]
    fn verifies_and_replaces() {
        let d = std::env::temp_dir().join(format!("taildesk-update-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (exe, new) = (d.join("a.exe"), d.join("a.new.exe"));
        assert_eq!(sibling(&exe, "new"), new);
        let rel = find_newer(M, "a.exe", "0.1.0").unwrap().unwrap();
        let info = rel.info.clone();
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&new, "abd").unwrap();
        assert!(verify(&new, &info).is_err(), "內容不同要擋下");
        std::fs::write(&new, "abc").unwrap();
        verify(&new, &info).unwrap();
        assert!(!is_installed(&rel, &exe));
        replace_running(&exe, &new).unwrap();
        assert!(is_installed(&rel, &exe));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "abc");
        assert_eq!(std::fs::read_to_string(sibling(&exe, "old")).unwrap(), "old");
        // 新檔不見時要還原
        assert!(replace_running(&exe, &new).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "abc");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
