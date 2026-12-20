//! 輸入桌面追蹤與 Ctrl+Alt+Del。
//!
//! Windows 的 UAC 提示、鎖定畫面、登入畫面都在另一個桌面（Winlogon / secure desktop）。
//! 以 SYSTEM 身分執行的代理程式可以 `OpenInputDesktop` + `SetThreadDesktop` 切過去，
//! 擷取與輸入注入的執行緒在每次動作前都呼叫 [`DesktopSync::sync`]，就能跟著使用者看到的桌面走。
//! 一般權限執行時 Winlogon 桌面打不開，會自動維持在原本的桌面。

use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::StationsAndDesktops::*;
use windows_sys::Win32::System::Threading::*;

pub const SAS_EVENT: &str = r"Global\TailDeskSAS";

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct DesktopSync {
    current: HDESK,
    name: String,
}

impl DesktopSync {
    pub fn new() -> Self {
        Self { current: null_mut(), name: String::new() }
    }

    /// 讓目前執行緒切到使用者正在看的桌面。回傳 true 代表剛剛切換了桌面。
    pub fn sync(&mut self) -> bool {
        unsafe {
            let h = OpenInputDesktop(0, 0, GENERIC_ALL);
            if h.is_null() {
                return false;
            }
            let name = desktop_name(h);
            if name == self.name {
                CloseDesktop(h);
                return false;
            }
            if SetThreadDesktop(h) == 0 {
                CloseDesktop(h);
                return false;
            }
            if !self.current.is_null() {
                CloseDesktop(self.current);
            }
            let first = self.name.is_empty();
            self.current = h;
            self.name = name;
            if !first {
                crate::tlog!("切換到桌面：{}", self.name);
            }
            !first
        }
    }
}

unsafe fn desktop_name(h: HDESK) -> String {
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    let ok = GetUserObjectInformationW(
        h as HANDLE,
        UOI_NAME,
        buf.as_mut_ptr().cast(),
        (buf.len() * 2) as u32,
        &mut needed,
    );
    if ok == 0 {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// 代理程式端：請服務送出 Ctrl+Alt+Del（SendSAS 只有服務能成功呼叫）
pub fn request_ctrl_alt_del() {
    unsafe {
        let name = wide(SAS_EVENT);
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if h.is_null() {
            crate::tlog!("Ctrl+Alt+Del 需要以服務模式執行（taildesk-host --install）");
            send_sas();
            return;
        }
        SetEvent(h);
        CloseHandle(h);
    }
}

/// 呼叫 sas.dll 的 SendSAS（需要 LocalSystem 服務，且 SoftwareSASGeneration 政策允許）
pub fn send_sas() {
    unsafe {
        let lib = LoadLibraryW(wide("sas.dll").as_ptr());
        if lib.is_null() {
            crate::tlog!("找不到 sas.dll");
            return;
        }
        match GetProcAddress(lib, c"SendSAS".as_ptr().cast()) {
            Some(f) => {
                let send: unsafe extern "system" fn(i32) = std::mem::transmute(f);
                send(0);
                crate::tlog!("已送出 Ctrl+Alt+Del");
            }
            None => crate::tlog!("sas.dll 中找不到 SendSAS"),
        }
    }
}

/// 服務端：建立給代理程式通知用的事件
pub fn create_sas_event() -> HANDLE {
    unsafe { CreateEventW(null(), 0, 0, wide(SAS_EVENT).as_ptr()) }
}
