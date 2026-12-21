//! Windows 服務模式（類似 RustDesk 的架構）
//!
//! ```text
//! TailDesk 服務 (LocalSystem, session 0)
//!   ├─ 監看目前主控台工作階段，用 SYSTEM token 在該工作階段啟動 `taildesk-host --agent`
//!   │     （使用者登出 / 切換 / 代理程式當掉時自動重啟）
//!   └─ 等待代理程式的 Ctrl+Alt+Del 請求 → SendSAS
//!
//! taildesk-host --agent (SYSTEM, 使用者工作階段)
//!   └─ 真正的遠端桌面伺服器；能切到 Winlogon 桌面 → UAC / 鎖定 / 登入畫面都能操作
//! ```

use crate::{config, desktop, tlog};
use anyhow::Context;
use std::ffi::OsString;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows_sys::Win32::System::Threading::*;

pub const SERVICE_NAME: &str = "TailDesk";
const DISPLAY_NAME: &str = "TailDesk Remote Desktop";
const FIREWALL_RULE: &str = "TailDesk";
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

// ───────────────────────── 服務本體 ─────────────────────────

define_windows_service!(ffi_service_main, service_main);

pub fn run_dispatcher() -> anyhow::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run_service() {
        tlog!("[svc] 服務錯誤：{e:#}");
    }
}

fn run_service() -> anyhow::Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handler = move |ctrl| match ctrl {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE_NAME, handler)?;
    let set = |state: ServiceState, accept: ServiceControlAccept| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })
    };
    set(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN)?;
    tlog!("[svc] 服務已啟動");
    supervise(&stop_rx);
    tlog!("[svc] 服務已停止");
    set(ServiceState::Stopped, ServiceControlAccept::empty())?;
    Ok(())
}

struct Agent {
    process: HANDLE,
    thread: HANDLE,
    session: u32,
    started: Instant,
}

impl Agent {
    fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 }
    }
    fn kill(self) {
        unsafe {
            if !self.exited() {
                TerminateProcess(self.process, 0);
                WaitForSingleObject(self.process, 3000);
            }
            CloseHandle(self.thread);
            CloseHandle(self.process);
        }
    }
}

fn supervise(stop: &mpsc::Receiver<()>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taildesk-host.exe"));
    let sas_event = desktop::create_sas_event();
    let mut agent: Option<Agent> = None;
    let mut backoff_until = Instant::now();

    loop {
        match stop.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        // 等 Ctrl+Alt+Del 請求（同時當作 500ms 的輪詢間隔）
        if sas_event.is_null() {
            std::thread::sleep(Duration::from_millis(500));
        } else if unsafe { WaitForSingleObject(sas_event, 500) } == WAIT_OBJECT_0 {
            desktop::send_sas();
        }

        let session = unsafe { WTSGetActiveConsoleSessionId() };
        if session == u32::MAX {
            continue; // 主控台正在切換工作階段
        }
        let need_spawn = match &agent {
            None => true,
            Some(a) => a.session != session || a.exited(),
        };
        if !need_spawn || Instant::now() < backoff_until {
            continue;
        }
        if let Some(a) = agent.take() {
            if a.exited() && a.started.elapsed() < Duration::from_secs(10) {
                // 啟動沒多久就結束：避免瘋狂重啟
                backoff_until = Instant::now() + Duration::from_secs(5);
                tlog!("[svc] 代理程式很快就結束了，5 秒後重試");
                a.kill();
                continue;
            }
            a.kill();
        }
        match spawn_agent(&exe, session) {
            Ok(a) => {
                tlog!("[svc] 已在工作階段 {session} 啟動代理程式");
                agent = Some(a);
            }
            Err(e) => {
                tlog!("[svc] 啟動代理程式失敗：{e:#}");
                backoff_until = Instant::now() + Duration::from_secs(3);
            }
        }
    }
    if let Some(a) = agent {
        a.kill();
    }
    if !sas_event.is_null() {
        unsafe { CloseHandle(sas_event) };
    }
}

/// 複製服務本身的 SYSTEM token，改成目標工作階段，在 winsta0\default 啟動代理程式
fn spawn_agent(exe: &Path, session: u32) -> anyhow::Result<Agent> {
    unsafe {
        let mut token: HANDLE = null_mut();
        anyhow::ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token) != 0,
            "OpenProcessToken 失敗：{}",
            GetLastError()
        );
        let mut primary: HANDLE = null_mut();
        let ok = DuplicateTokenEx(token, MAXIMUM_ALLOWED, null(), SecurityImpersonation, TokenPrimary, &mut primary);
        CloseHandle(token);
        anyhow::ensure!(ok != 0, "DuplicateTokenEx 失敗：{}", GetLastError());

        let mut sid = session;
        if SetTokenInformation(primary, TokenSessionId, (&mut sid as *mut u32).cast(), size_of::<u32>() as u32) == 0 {
            let err = GetLastError();
            CloseHandle(primary);
            anyhow::bail!("SetTokenInformation 失敗：{err}");
        }

        let mut cmdline = desktop::wide(&format!("\"{}\" --agent", exe.display()));
        let mut desk = desktop::wide(r"winsta0\default");
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desk.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessAsUserW(
            primary,
            null(),
            cmdline.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &si,
            &mut pi,
        );
        let err = GetLastError();
        CloseHandle(primary);
        anyhow::ensure!(ok != 0, "CreateProcessAsUserW 失敗：{err}");
        Ok(Agent { process: pi.hProcess, thread: pi.hThread, session, started: Instant::now() })
    }
}

// ───────────────────────── 安裝 / 移除 ─────────────────────────

pub const EXE_NAME: &str = "taildesk-host.exe";
const SAS_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
const SAS_VALUE: &str = "SoftwareSASGeneration";

pub fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

/// 以系統管理員身分重新執行自己（會跳出 UAC），帶上同樣的參數
pub fn relaunch_elevated() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a })
        .collect();
    let params = args.join(" ");
    let r = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            null_mut(),
            desktop::wide("runas").as_ptr(),
            desktop::wide(&exe.to_string_lossy()).as_ptr(),
            desktop::wide(&params).as_ptr(),
            null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    anyhow::ensure!(r as isize > 32, "無法取得系統管理員權限");
    println!("已在新的系統管理員視窗中繼續…");
    Ok(())
}

pub fn install_dir() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join("TailDesk")
}

/// 啟動服務（更新換檔後使用）
pub fn start_service() -> anyhow::Result<()> {
    let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    mgr.open_service(SERVICE_NAME, ServiceAccess::START)?.start(&[] as &[&str])?;
    Ok(())
}

pub fn stop_service_and_wait() {
    let Ok(mgr) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else { return };
    let Ok(svc) = mgr.open_service(SERVICE_NAME, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS) else { return };
    let _ = svc.stop();
    for _ in 0..40 {
        match svc.query_status() {
            Ok(s) if s.current_state == ServiceState::Stopped => break,
            Err(_) => break,
            _ => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    // 確保代理程式也結束，才能覆蓋 exe
    let _ = Command::new("taskkill").args(["/F", "/IM", "taildesk-host.exe", "/FI", &format!("PID ne {}", std::process::id())]).output();
    std::thread::sleep(Duration::from_millis(500));
}

/// 安裝成開機自動啟動的系統服務。`cfg` 已套用好命令列的修改。
pub fn install(cfg: &config::Config) -> anyhow::Result<()> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(EXE_NAME);
    let current = std::env::current_exe()?;

    println!("① 停止舊的服務（若有）…");
    stop_service_and_wait();

    if !same_file(&current, &target) {
        println!("② 複製程式到 {}", target.display());
        std::fs::copy(&current, &target)?;
    }

    println!("③ 儲存設定到 {}", config::path().display());
    config::save(cfg)?;

    println!("④ 設定防火牆規則（允許 TailDesk 接受連線；程式本身只接受 Tailscale 網段）");
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")])
        .output();
    run(Command::new("netsh").args([
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &format!("name={FIREWALL_RULE}"),
        "dir=in",
        "action=allow",
        &format!("program={}", target.display()),
        "enable=yes",
        "profile=any",
    ]))?;

    println!("⑤ 允許服務產生 Ctrl+Alt+Del（SoftwareSASGeneration = 3）");
    run(Command::new("reg").args([
        "add",
        SAS_KEY,
        "/v",
        SAS_VALUE,
        "/t",
        "REG_DWORD",
        "/d",
        "3",
        "/f",
    ]))?;

    println!("⑥ 建立 / 更新 Windows 服務「{SERVICE_NAME}」（LocalSystem、開機自動啟動）");
    let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: target.clone(),
        launch_arguments: vec!["--service".into()],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let svc = match mgr.open_service(SERVICE_NAME, access) {
        Ok(svc) => {
            svc.change_config(&info)?;
            svc
        }
        Err(_) => mgr.create_service(&info, access)?,
    };
    let _ = svc.set_description("TailDesk：透過 Tailscale 遠端控制這台電腦（可操作 UAC、鎖定與登入畫面）");
    // 當掉時自動重啟
    let _ = Command::new("sc")
        .args(["failure", SERVICE_NAME, "reset=", "86400", "actions=", "restart/3000/restart/3000/restart/10000"])
        .output();

    println!("⑦ 啟動服務");
    svc.start(&[] as &[&str])?;
    for _ in 0..20 {
        if matches!(svc.query_status().map(|s| s.current_state), Ok(ServiceState::Running)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("\n✅ 安裝完成！服務會在開機時自動啟動，不需要登入也能連線。");
    println!("   紀錄檔：{}", config::system_dir().join("host.log").display());
    Ok(())
}

pub fn uninstall() -> anyhow::Result<()> {
    println!("停止服務…");
    stop_service_and_wait();
    if let Ok(mgr) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) {
        if let Ok(svc) = mgr.open_service(SERVICE_NAME, ServiceAccess::DELETE) {
            svc.delete()?;
            println!("已移除服務「{SERVICE_NAME}」");
        } else {
            println!("服務不存在");
        }
    }
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")])
        .output();
    println!("已移除防火牆規則");

    // 只有仍是安裝時寫入的值（3）才刪，不動別人改過的設定
    let sas = Command::new("reg").args(["query", SAS_KEY, "/v", SAS_VALUE]).output();
    if sas.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().any(|w| w == "0x3")) {
        run(Command::new("reg").args(["delete", SAS_KEY, "/v", SAS_VALUE, "/f"]))?;
        println!("已還原 Ctrl+Alt+Del 系統設定");
    }

    let mut left = remove_files(&config::system_dir(), &["host.json", "host.log", crate::update::SKIP_FILE]);
    left.extend(config::remove_user_config());
    println!("已刪除密碼設定與紀錄檔");

    // 程式：從安裝資料夾執行時無法刪除自己，交給背景程序等這個視窗關閉後再刪
    let dir = install_dir();
    let exe = dir.join(EXE_NAME);
    for tag in ["new", "old"] {
        let _ = std::fs::remove_file(taildesk_update::sibling(&exe, tag)); // 自動更新的暫存檔
    }
    let running_self = std::env::current_exe().is_ok_and(|me| same_file(&me, &exe));
    if running_self {
        delete_after_exit(std::process::id(), &exe)?;
        println!("程式會在這個視窗關閉後自動刪除（{}）", dir.display());
    } else {
        left.extend(remove_files(&dir, &[EXE_NAME]));
    }

    if left.is_empty() {
        println!("\n✅ TailDesk Host 已完整移除。");
    } else {
        println!("\n⚠ 以下項目沒有刪除，請自行確認：");
        for p in &left {
            println!("   {}", p.display());
        }
    }
    Ok(())
}

/// 刪除 `dir` 裡 TailDesk 自己的檔案，資料夾空了就一併刪除；回傳還留著的路徑。
/// 不做遞迴刪除，資料夾裡若有別的檔案會保留。
pub fn remove_files(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    let mut left: Vec<PathBuf> = names
        .iter()
        .map(|n| dir.join(n))
        .filter(|p| std::fs::remove_file(p).is_err() && p.exists())
        .collect();
    if left.is_empty() && std::fs::remove_dir(dir).is_err() && dir.exists() {
        left.push(dir.to_path_buf());
    }
    left
}

/// 在背景等 `pid` 結束後刪除 `exe`，資料夾空了也一併刪除
fn delete_after_exit(pid: u32, exe: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "''"));
    let dir = exe.parent().context("找不到程式所在的資料夾")?;
    let script = format!(
        "$e={}; $d={}; Wait-Process -Id {pid} -ErrorAction SilentlyContinue; \
         for ($i=0; $i -lt 40 -and (Test-Path -LiteralPath $e); $i++) {{ \
         Remove-Item -LiteralPath $e -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 250 }}; \
         try {{ [IO.Directory]::Delete($d) }} catch {{}}",
        quote(exe),
        quote(dir)
    );
    let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32");
    Command::new(sys32.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .current_dir(&sys32) // 不要佔住要刪的資料夾
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("無法啟動刪除程序")?;
    Ok(())
}

pub fn is_installed() -> bool {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .and_then(|m| m.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS))
        .is_ok()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let out = cmd.output()?;
    anyhow::ensure!(
        out.status.success(),
        "{:?} 失敗：{}",
        cmd.get_program(),
        String::from_utf8_lossy(&out.stdout).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("taildesk-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn remove_files_keeps_foreign_files() {
        let d = temp("files");
        std::fs::write(d.join("host.json"), "x").unwrap();
        std::fs::write(d.join("other.txt"), "x").unwrap();
        assert_eq!(remove_files(&d, &["host.json", "host.log"]), vec![d.clone()]);
        assert!(!d.join("host.json").exists() && d.join("other.txt").exists());
        std::fs::remove_file(d.join("other.txt")).unwrap();
        assert!(remove_files(&d, &["host.json"]).is_empty());
        assert!(!d.exists());
        assert!(remove_files(&d, &["host.json"]).is_empty(), "資料夾本來就不存在也算乾淨");
    }

    /// 用執行中（被鎖住）的 exe 模擬「刪除自己」；資料夾名稱含空白與單引號
    #[test]
    fn deletes_running_exe_after_exit() {
        let d = temp("self del's");
        let exe = d.join(EXE_NAME);
        std::fs::copy(r"C:\Windows\System32\ping.exe", &exe).unwrap();
        let mut child = Command::new(&exe).args(["-n", "4", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
        assert!(std::fs::remove_file(&exe).is_err(), "執行中應該刪不掉");
        delete_after_exit(child.id(), &exe).unwrap();
        child.wait().unwrap();
        // CI 機器第一次啟動 PowerShell 可能很慢，所以等久一點
        for _ in 0..240 {
            if !d.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!("沒有刪除 {}（exe 還在：{}）", d.display(), exe.exists());
    }
}