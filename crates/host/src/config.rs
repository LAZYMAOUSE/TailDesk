use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static SYSTEM_MODE: AtomicBool = AtomicBool::new(false);

/// 服務 / 代理程式 / 安裝時使用全機設定檔（%ProgramData%\TailDesk）
pub fn set_system_mode(on: bool) {
    SYSTEM_MODE.store(on, Ordering::SeqCst);
}

pub fn system_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("TailDesk")
}

fn user_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("TailDesk")
        .join("host.json")
}

/// 刪除主控台模式的設定檔。同資料夾的 viewer.json 屬於控制端，會保留；回傳刪不掉的檔案。
pub fn remove_user_config() -> Option<PathBuf> {
    let p = user_path();
    let _ = std::fs::remove_file(&p);
    if let Some(dir) = p.parent() {
        let _ = std::fs::remove_dir(dir); // 只有空的才刪得掉
    }
    p.exists().then_some(p)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub password: String,
    pub port: u16,
    pub quality: u8,
    pub fps: u8,
    pub allow_lan: bool,
    /// 服務模式：有新版時自動更新
    pub auto_update: bool,
    /// 客戶端支援時用 H.264 傳畫面（比 JPEG 省很多流量）；有顯示卡就用硬體編碼
    pub h264: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            password: String::new(),
            port: taildesk_proto::DEFAULT_PORT,
            quality: 60,
            fps: 30,
            allow_lan: false,
            auto_update: true,
            h264: true,
        }
    }
}

pub fn path() -> PathBuf {
    if SYSTEM_MODE.load(Ordering::SeqCst) {
        system_dir().join("host.json")
    } else {
        user_path()
    }
}

pub fn load_or_create() -> anyhow::Result<(Config, bool)> {
    let p = path();
    // 第一次安裝成服務時，沿用使用者原本的設定（密碼不變）
    let text = std::fs::read_to_string(&p).or_else(|e| {
        if SYSTEM_MODE.load(Ordering::SeqCst) { std::fs::read_to_string(user_path()) } else { Err(e) }
    });
    if let Ok(text) = text {
        let mut cfg: Config =
            serde_json::from_str(&text).with_context(|| format!("設定檔格式錯誤：{}", p.display()))?;
        let mut created = false;
        if cfg.password.is_empty() {
            cfg.password = gen_password();
            created = true;
        }
        return Ok((cfg, created));
    }
    let cfg = Config { password: gen_password(), ..Default::default() };
    Ok((cfg, true))
}

pub fn save(cfg: &Config) -> anyhow::Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&p, serde_json::to_string_pretty(cfg)?)?;
    Ok(())
}

/// 產生 10 碼隨機密碼（排除容易混淆的字元）
pub fn gen_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 10];
    getrandom::fill(&mut bytes).expect("系統亂數產生器無法使用");
    bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}
