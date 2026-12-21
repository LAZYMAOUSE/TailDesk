//! 每個遠端螢幕可以各開一個獨立視窗：每個視窗是一個 viewer 程序、各自連線，沒有主從之分，
//! 關掉任何一個都不影響其他視窗。
//!
//! 每個視窗用視窗屬性（SetProp）標記「哪台主機的第幾個螢幕」，視窗之間靠它找到彼此。
//! 連線資料（含密碼）從 stdin 傳給新視窗，不放在命令列。

use crate::HostEntry;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetPropW, GetWindowRect, PostMessageW, RemovePropW, SetPropW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, WM_CLOSE};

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
