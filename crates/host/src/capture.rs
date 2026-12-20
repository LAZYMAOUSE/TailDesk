//! GDI 螢幕擷取（可選任一螢幕或整個虛擬桌面）。
//!
//! 選 GDI BitBlt 而非 DXGI Desktop Duplication 的原因：程式碼小、相容性最好
//! （RDP 工作階段、遠端顯示卡、舊驅動都能用）。1080p 單張約 5~15ms，足夠 30fps。
//! 之後若要更高效能，可在這裡換成 DXGI，其他模組不用改。

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use taildesk_proto::MonitorInfo;
use windows_sys::Win32::Foundation::{LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, MONITORINFOF_PRIMARY, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// 讓擷取與滑鼠座標使用實體像素（不受 Windows 顯示縮放影響）
pub fn init_dpi_awareness() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn screen_size() -> (u32, u32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1) as u32,
            GetSystemMetrics(SM_CYSCREEN).max(1) as u32,
        )
    }
}

/// 所有螢幕，由左到右、由上到下排序
pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _hdc: HDC, _rc: *mut RECT, data: LPARAM) -> i32 {
        let list = &mut *(data as *mut Vec<MonitorInfo>);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) != 0 {
            let r = mi.rcMonitor;
            list.push(MonitorInfo {
                x: r.left,
                y: r.top,
                w: (r.right - r.left).max(1) as u32,
                h: (r.bottom - r.top).max(1) as u32,
                primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        1
    }
    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe {
        EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut list as *mut _ as LPARAM);
    }
    list.sort_by_key(|m| (m.x, m.y));
    list
}

/// 整個虛擬桌面（所有螢幕合起來）
pub fn virtual_rect() -> MonitorInfo {
    unsafe {
        MonitorInfo {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
            primary: false,
        }
    }
}

/// 主螢幕在清單中的位置
pub fn primary_index() -> i32 {
    monitors().iter().position(|m| m.primary).unwrap_or(0) as i32
}

/// 依選擇（螢幕索引，-1 = 全部）取得要擷取的範圍
pub fn select_rect(sel: i32) -> MonitorInfo {
    let list = monitors();
    if sel < 0 || list.is_empty() {
        return virtual_rect();
    }
    list.get(sel as usize)
        .or_else(|| list.iter().find(|m| m.primary))
        .copied()
        .unwrap_or_else(virtual_rect)
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub struct Capturer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub w: u32,
    pub h: u32,
    /// BGRA，top-down，stride = w * 4
    pub buf: Vec<u8>,
}

impl Capturer {
    pub fn new() -> Self {
        Self { mem_dc: null_mut(), bitmap: null_mut(), old: null_mut(), w: 0, h: 0, buf: Vec::new() }
    }

    fn release(&mut self) {
        unsafe {
            if !self.mem_dc.is_null() {
                SelectObject(self.mem_dc, self.old);
                DeleteDC(self.mem_dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
        self.mem_dc = null_mut();
        self.bitmap = null_mut();
        self.old = null_mut();
    }

    /// 擷取一張畫面到 `self.buf`。解析度改變時會自動重建資源。
    pub fn capture(&mut self, area: MonitorInfo) -> anyhow::Result<()> {
        let (w, h) = (area.w, area.h);
        unsafe {
            let screen_dc = GetDC(null_mut());
            anyhow::ensure!(!screen_dc.is_null(), "GetDC 失敗");
            let result = (|| {
                if self.mem_dc.is_null() || w != self.w || h != self.h {
                    self.release();
                    self.mem_dc = CreateCompatibleDC(screen_dc);
                    anyhow::ensure!(!self.mem_dc.is_null(), "CreateCompatibleDC 失敗");
                    self.bitmap = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
                    anyhow::ensure!(!self.bitmap.is_null(), "CreateCompatibleBitmap 失敗");
                    self.old = SelectObject(self.mem_dc, self.bitmap);
                    self.w = w;
                    self.h = h;
                }
                let ok = BitBlt(self.mem_dc, 0, 0, w as i32, h as i32, screen_dc, area.x, area.y, SRCCOPY);
                // 鎖定畫面 / UAC 安全桌面時會失敗
                anyhow::ensure!(ok != 0, "BitBlt 失敗（可能是鎖定畫面或 UAC 視窗）");

                let mut bmi: BITMAPINFO = zeroed();
                bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = w as i32;
                bmi.bmiHeader.biHeight = -(h as i32); // top-down
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;
                self.buf.resize((w * h * 4) as usize, 0);
                let lines = GetDIBits(
                    self.mem_dc,
                    self.bitmap,
                    0,
                    h,
                    self.buf.as_mut_ptr().cast(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                anyhow::ensure!(lines == h as i32, "GetDIBits 失敗");
                Ok(())
            })();
            ReleaseDC(null_mut(), screen_dc);
            result
        }
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        self.release();
    }
}
