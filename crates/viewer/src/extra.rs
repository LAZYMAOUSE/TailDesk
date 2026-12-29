//! 每個遠端螢幕可以各開一個獨立視窗：每個視窗是一個 viewer 程序、各自連線，沒有主從之分，
//! 關掉任何一個都不影響其他視窗。
//!
//! 每個視窗用視窗屬性（SetProp）標記「哪台主機的第幾個螢幕」，視窗之間靠它找到彼此。
//! 連線資料（含密碼）從 stdin 傳給新視窗，不放在命令列。
//!
//! 跨視窗拖曳：按住滑鼠時 Windows 會把滑鼠交給按下的那個視窗，所以由它把游標的螢幕座標
//! 轉交給游標底下的同主機視窗，那個視窗再用自己的連線把游標移到它顯示的遠端螢幕。
//! 按鍵放開仍由原視窗送出，遠端看到的就是一次連續的拖曳。

use crate::HostEntry;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, EnumWindows, GetAncestor, GetPropW, GetWindowRect, PostMessageW, RemovePropW, SetPropW,
    SetWindowLongPtrW, SetWindowPos, WindowFromPoint, GA_ROOT, GWLP_WNDPROC, SWP_NOACTIVATE, SWP_NOZORDER, WM_APP,
    WM_CLOSE, WNDPROC,
};

/// 新視窗的啟動參數；有它就代表這個程序是額外視窗
pub const ARG: &str = "--extra-window";

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub host: HostEntry,
    /// 要顯示遠端的第幾個螢幕
    pub monitor: i32,
    /// 要放在本機哪個螢幕（工作區 x, y, w, h）；None = 由 Windows 決定位置
    pub place: Option<[i32; 4]>,
    pub fullscreen: bool,
}

/// 同一台主機的一個視窗
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    hwnd: HWND,
    /// 正在顯示的螢幕（-1 = 全部）
    pub monitor: i32,
}

fn prop_name(host: &HostEntry) -> Vec<u16> {
    let key = taildesk_proto::normalize_addr(&host.addr).to_lowercase();
    // 屬性名稱上限 255 字元
    format!("TailDesk.{key}").encode_utf16().take(250).chain([0]).collect()
}

/// 標記這個視窗正在顯示哪台主機的哪個螢幕
pub fn mark(hwnd: HWND, host: &HostEntry, monitor: i32) {
    // 值不能是 0（0 代表沒有這個屬性），所以 -1、0、1… 存成 1、2、3…
    unsafe { SetPropW(hwnd, prop_name(host).as_ptr(), (monitor + 2) as usize as _) };
}

pub fn unmark(hwnd: HWND, host: &HostEntry) {
    unsafe { RemovePropW(hwnd, prop_name(host).as_ptr()) };
}

fn clip_prop(host: &HostEntry) -> Vec<u16> {
    let key = taildesk_proto::normalize_addr(&host.addr).to_lowercase();
    format!("TailDesk.clip.{key}").encode_utf16().take(250).chain([0]).collect()
}

/// 這一版（編號 `seq`）的本機剪貼簿是否已由這台主機的某個視窗送過。
/// 不能每個視窗各送一次：使用者可能已經在遠端複製了別的東西，會被舊內容蓋掉。
pub fn clip_sent(own: HWND, host: &HostEntry, seq: u32) -> bool {
    let name = clip_prop(host);
    let has = |h: HWND| unsafe { GetPropW(h, name.as_ptr()) as usize == seq as usize };
    has(own) || siblings(own, host).iter().any(|w| has(w.hwnd))
}

pub fn mark_clip(own: HWND, host: &HostEntry, seq: u32) {
    let name = clip_prop(host);
    for h in std::iter::once(own).chain(siblings(own, host).iter().map(|w| w.hwnd)) {
        unsafe { SetPropW(h, name.as_ptr(), seq as usize as _) };
    }
}

/// 這台主機的其他視窗（不含 `own`）
pub fn siblings(own: HWND, host: &HostEntry) -> Vec<Window> {
    struct Found {
        own: HWND,
        name: Vec<u16>,
        list: Vec<Window>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> i32 {
        let found = &mut *(data as *mut Found);
        let v = GetPropW(hwnd, found.name.as_ptr()) as usize;
        if v != 0 && hwnd != found.own {
            found.list.push(Window { hwnd, monitor: v as i32 - 2 });
        }
        1
    }
    let mut found = Found { own, name: prop_name(host), list: Vec::new() };
    unsafe { EnumWindows(Some(cb), &mut found as *mut _ as LPARAM) };
    found.list
}

pub fn close(w: &Window) {
    unsafe { PostMessageW(w.hwnd, WM_CLOSE, 0, 0) };
}

/// 開一個新視窗顯示遠端的第 `monitor` 個螢幕；本機有還沒用到的螢幕就放過去
pub fn open(exe: &Path, own: HWND, host: &HostEntry, monitor: i32, fullscreen: bool) -> std::io::Result<()> {
    let mut used = vec![own];
    used.extend(siblings(own, host).iter().map(|w| w.hwnd));
    let place = free_screens(&used).into_iter().next();
    // 只有放到另一個本機螢幕時才跟著全螢幕，不然會蓋住原本的視窗
    let req = Request { host: host.clone(), monitor, place, fullscreen: fullscreen && place.is_some() };
    let mut child = Command::new(exe).arg(ARG).stdin(Stdio::piped()).spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        writeln!(pipe, "{}", serde_json::to_string(&req).unwrap())?;
    }
    Ok(())
}

/// 新視窗啟動時讀取要連線的對象
pub fn read_request() -> Option<Request> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// 把視窗移到指定螢幕中央，放不下就縮小
pub fn place(hwnd: HWND, [x, y, w, h]: [i32; 4]) {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return;
        }
        let (ww, wh) = ((r.right - r.left).min(w * 9 / 10), (r.bottom - r.top).min(h * 9 / 10));
        SetWindowPos(hwnd, std::ptr::null_mut(), x + (w - ww) / 2, y + (h - wh) / 2, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn hwnd(w: &impl HasWindowHandle) -> Option<HWND> {
    match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
        _ => None,
    }
}

/// 本機沒有被這些視窗用到的螢幕（工作區）
fn free_screens(windows: &[HWND]) -> Vec<[i32; 4]> {
    struct Found {
        used: Vec<HMONITOR>,
        list: Vec<[i32; 4]>,
    }
    unsafe extern "system" fn cb(m: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> i32 {
        let found = &mut *(data as *mut Found);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !found.used.contains(&m) && GetMonitorInfoW(m, &mut mi) != 0 {
            let r = mi.rcWork;
            found.list.push([r.left, r.top, r.right - r.left, r.bottom - r.top]);
        }
        1
    }
    unsafe {
        let used = windows.iter().map(|&w| MonitorFromWindow(w, MONITOR_DEFAULTTOPRIMARY)).collect();
        let mut found = Found { used, list: Vec::new() };
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(cb), &mut found as *mut _ as LPARAM);
        found.list.sort();
        found.list
    }
}

/// 另一個視窗轉交過來的游標位置（螢幕座標，實體像素）
const WM_FORWARD_MOVE: u32 = WM_APP + 0x54;

static FORWARDED: Mutex<Option<(i32, i32)>> = Mutex::new(None);
static REPAINT: OnceLock<egui::Context> = OnceLock::new();
static ORIGINAL_PROC: OnceLock<isize> = OnceLock::new();

unsafe extern "system" fn forward_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_FORWARD_MOVE {
        *FORWARDED.lock().unwrap() = Some((w as u32 as i32, l as u32 as i32));
        if let Some(ctx) = REPAINT.get() {
            ctx.request_repaint();
        }
        return 0;
    }
    let orig: WNDPROC = std::mem::transmute(*ORIGINAL_PROC.get().unwrap_or(&0));
    CallWindowProcW(orig, hwnd, msg, w, l)
}

/// 讓這個視窗可以接收其他視窗轉交的游標位置（每個程序只有一個視窗，只裝一次）
pub fn accept_forwarded(hwnd: HWND, ctx: &egui::Context) {
    if ORIGINAL_PROC.get().is_some() {
        return;
    }
    let _ = REPAINT.set(ctx.clone());
    unsafe {
        let orig = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, forward_proc as *const () as isize);
        let _ = ORIGINAL_PROC.set(orig);
    }
}

/// 取出最新一次轉交過來的游標位置
pub fn take_forwarded() -> Option<(i32, i32)> {
    FORWARDED.lock().unwrap().take()
}

/// 視窗內容區左上角的螢幕座標（實體像素）
pub fn client_origin(hwnd: HWND) -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { ClientToScreen(hwnd, &mut p) };
    (p.x, p.y)
}

/// 螢幕座標 `(x, y)` 底下如果是同主機的另一個視窗，就把位置轉交給它；回傳是否有轉交
pub fn forward_move(own: HWND, host: &HostEntry, (x, y): (i32, i32)) -> bool {
    unsafe {
        let top = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        if top.is_null() || top == own || GetPropW(top, prop_name(host).as_ptr()).is_null() {
            return false;
        }
        PostMessageW(top, WM_FORWARD_MOVE, x as u32 as WPARAM, y as u32 as LPARAM) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_one_line() {
        let host = HostEntry { name: "家\n裡".into(), addr: "a:1".into(), password: "p\"w".into() };
        let req = Request { host, monitor: 1, place: Some([-1920, 0, 1920, 1040]), fullscreen: true };
        let line = serde_json::to_string(&req).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), req);
    }
}
