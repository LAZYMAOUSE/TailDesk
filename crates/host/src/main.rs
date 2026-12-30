//! TailDesk Host（被控端）
//!
//! 執行方式：
//! * `taildesk-host`              主控台模式（目前使用者權限，關掉視窗就結束）
//! * `taildesk-host --install`    安裝成系統服務（SYSTEM 權限、開機自動啟動、可操作 UAC / 鎖定 / 登入畫面）
//! * `taildesk-host --uninstall`  完整移除（服務、程式、設定、紀錄檔、防火牆規則）
//!
//! 內部使用：`--service`（由服務管理員呼叫）、`--agent`（由服務在使用者工作階段啟動）
//!
//! 只接受來自 Tailscale 網段（100.64.0.0/10、fd7a:115c:a1e0::/48）與本機的連線，並且需要密碼驗證。

#[cfg(not(windows))]
compile_error!("taildesk-host 目前只支援 Windows（螢幕擷取與輸入注入使用 Win32 API）");

mod log;

mod capture;
mod config;
mod cursor;
mod desktop;
mod encode;
mod input;
mod keymap;
mod server;
mod service;
mod session;
mod update;
mod video;

use clap::Parser;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(name = "taildesk-host", version, about = "TailDesk 被控端：透過 Tailscale 遠端控制這台電腦")]
struct Args {
    /// 安裝成 Windows 服務（SYSTEM 權限，開機自動啟動，可操作 UAC / 鎖定 / 登入畫面）。重複執行可更新設定
    #[arg(long)]
    install: bool,
    /// 完整移除：服務、程式、密碼設定、紀錄檔、防火牆規則與系統設定
    #[arg(long)]
    uninstall: bool,
    /// 顯示目前設定（密碼、連線網址）
    #[arg(long)]
    info: bool,
    /// 監聽埠號（預設 47300）
    #[arg(long)]
    port: Option<u16>,
    /// 設定新的連線密碼並儲存
    #[arg(long, value_name = "PASSWORD")]
    set_password: Option<String>,
    /// 重新產生隨機密碼
    #[arg(long)]
    new_password: bool,
    /// 也允許區域網路（非 Tailscale）連線
    #[arg(long)]
    allow_lan: bool,
    /// JPEG 畫質 10-95（預設 70）
    #[arg(long)]
    quality: Option<u8>,
    /// 最高每秒張數 1-60（預設 30）
    #[arg(long)]
    fps: Option<u8>,

    /// 服務模式是否自動更新（true / false，預設 true）
    #[arg(long, value_name = "true|false")]
    auto_update: Option<bool>,

    /// 客戶端支援時用 H.264 傳畫面（true / false，預設 true）
    #[arg(long, value_name = "true|false")]
    h264: Option<bool>,

    #[arg(long, hide = true)]
    service: bool,
    #[arg(long, hide = true)]
    agent: bool,
    /// 內部使用：由舊版程式完成換版
    #[arg(long, hide = true, value_name = "VERSION")]
    finish_update: Option<String>,
}

fn main() {
    let args = Args::parse();
    let interactive = args.install || args.uninstall;
    if let Err(e) = real_main(args) {
        eprintln!("錯誤：{e:#}");
        if interactive {
            pause();
        }
        std::process::exit(1);
    }
}

fn real_main(args: Args) -> anyhow::Result<()> {
    // ── 服務模式（由 Windows 服務管理員啟動） ──
    if args.service {
        config::set_system_mode(true);
        log::init_file(&config::system_dir().join("host.log"));
        return service::run_dispatcher();
    }

    if let Some(version) = &args.finish_update {
        config::set_system_mode(true);
        log::init_file(&config::system_dir().join("host.log"));
        return update::finish(version).inspect_err(|e| tlog!("[update] 更新失敗：{e:#}"));
    }

    // ── 安裝 / 移除（需要系統管理員，會自動跳 UAC） ──
    if args.install || args.uninstall {
        if !service::is_admin() {
            service::relaunch_elevated()?;
            // 提權後可能是另一個帳號，所以目前使用者的設定檔在這裡刪
            if args.uninstall {
                config::remove_user_config();
            }
            return Ok(());
        }
        config::set_system_mode(true);
        if args.uninstall {
            service::uninstall()?;
        } else {
            let (cfg, _) = apply_args(&args)?;
            service::install(&cfg)?;
            print_banner(&cfg);
        }
        pause();
        return Ok(());
    }

    if args.info {
        config::set_system_mode(service::is_installed());
        let (cfg, _) = config::load_or_create()?;
        print_banner(&cfg);
        return Ok(());
    }

    capture::init_dpi_awareness();

    // ── 代理程式（服務在使用者工作階段以 SYSTEM 身分啟動） ──
    if args.agent {
        config::set_system_mode(true);
        log::init_file(&config::system_dir().join("host.log"));
        let (cfg, _) = config::load_or_create()?;
        tlog!("[agent] 啟動 v{}，埠號 {}", env!("CARGO_PKG_VERSION"), cfg.port);
        return serve(cfg, true);
    }

    // ── 主控台模式 ──
    if service::is_installed() {
        println!("⚠ 已安裝 TailDesk 服務，它已經在背景提供連線了。");
        println!("  若要修改設定請用：taildesk-host --install --set-password ...（會自動重啟服務）");
        println!("  若要改用主控台模式，請先執行 taildesk-host --uninstall\n");
    }
    let (cfg, dirty) = apply_args(&args)?;
    if dirty {
        config::save(&cfg)?;
    }
    print_banner(&cfg);
    serve(cfg, false)
}

fn serve(cfg: config::Config, agent: bool) -> anyhow::Result<()> {
    let shared = Arc::new(server::Shared::new(cfg));
    if !agent {
        update::spawn_notice();
    } else if shared.cfg.auto_update {
        update::spawn_updater(shared.clone());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(server::run(shared))
}

/// 讀設定並套用命令列參數，回傳 (設定, 是否有變更)
fn apply_args(args: &Args) -> anyhow::Result<(config::Config, bool)> {
    let (mut cfg, mut dirty) = config::load_or_create()?;
    if let Some(p) = &args.set_password {
        anyhow::ensure!(p.len() >= 6, "密碼至少需要 6 個字元");
        cfg.password = p.clone();
        dirty = true;
    }
    if args.new_password {
        cfg.password = config::gen_password();
        dirty = true;
    }
    if let Some(p) = args.port {
        cfg.port = p;
        dirty = true;
    }
    if let Some(q) = args.quality {
        cfg.quality = q.clamp(10, 95);
        dirty = true;
    }
    if let Some(f) = args.fps {
        cfg.fps = f.clamp(1, 60);
        dirty = true;
    }
    if let Some(on) = args.auto_update {
        cfg.auto_update = on;
        dirty = true;
    }
    if let Some(on) = args.h264 {
        cfg.h264 = on;
        dirty = true;
    }
    if args.allow_lan {
        cfg.allow_lan = true;
        dirty = true;
    }
    Ok((cfg, dirty))
}

fn pause() {
    println!("\n按 Enter 關閉…");
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
}

fn print_banner(cfg: &config::Config) {
    let (w, h) = capture::screen_size();
    println!("──────────────────────────────────────────────");
    println!(" TailDesk Host v{}", env!("CARGO_PKG_VERSION"));
    println!(" 模式：{}", if service::is_installed() { "系統服務（SYSTEM 權限）" } else { "主控台" });
    println!(" 螢幕：{w} x {h}");
    println!(" 設定檔：{}", config::path().display());
    println!(" 密碼：{}", cfg.password);
    println!("──────────────────────────────────────────────");
    let ips = tailscale_ips();
    if ips.is_empty() {
        println!(" ⚠ 找不到 Tailscale IP，請確認 Tailscale 已登入並連線。");
    }
    for ip in &ips {
        println!(" 位址：          {ip}:{}", cfg.port);
    }
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        println!(" MagicDNS：      {}:{}", name.to_lowercase(), cfg.port);
    }
    println!(" 用 iPhone 的 TailDesk App 或 Windows 的 taildesk-viewer，主機填上面的位址或名稱");
    if service::is_installed() {
        println!(" 自動更新：{}", if cfg.auto_update { "開啟" } else { "關閉" });
    }
    if cfg.allow_lan {
        println!(" ⚠ 已允許區域網路連線（--allow-lan）");
    }
    println!("──────────────────────────────────────────────");
}

/// 呼叫 `tailscale ip -4` 取得本機 Tailscale IPv4
fn tailscale_ips() -> Vec<String> {
    let candidates = [
        "tailscale".to_string(),
        r"C:\Program Files\Tailscale\tailscale.exe".to_string(),
    ];
    for exe in candidates {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["ip", "-4"]);
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
        }
    }
    Vec::new()
}
