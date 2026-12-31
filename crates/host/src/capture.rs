//! 螢幕擷取（可選任一螢幕或整個虛擬桌面）。
//!
//! 優先用 DXGI Desktop Duplication（[`crate::dxgi`]）：顯示卡直接複製、畫面沒變時不用做事。
//! DXGI 打不開時（鎖定畫面 / UAC 安全桌面、遠端桌面工作階段、舊驅動）改用 GDI BitBlt，
//! 之後每 10 秒再試一次 DXGI。

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};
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

/// 擷取器：優先用 DXGI Desktop Duplication，打不開或出錯時改用 GDI，過一陣子再試 DXGI。
pub struct Capturer {
    gdi: Gdi,
    dxgi: Option<crate::dxgi::Dxgi>,
    /// DXGI 失敗後，什麼時候再試
    dxgi_retry: Option<Instant>,
    area: Option<MonitorInfo>,
    pub w: u32,
    pub h: u32,
    /// BGRA，top-down，stride = w * 4。兩次擷取之間內容保持不變（DXGI 只更新有變的螢幕）。
    pub buf: Vec<u8>,
}

/// 目前在用哪一種擷取（0 = 還沒用過、1 = DXGI、2 = GDI），只在換方式時寫 log
static METHOD: AtomicU8 = AtomicU8::new(0);

fn note_method(m: u8, why: &str) {
    if METHOD.swap(m, Ordering::Relaxed) != m {
        match m {
            1 => crate::tlog!("螢幕擷取：DXGI"),
            _ => crate::tlog!("螢幕擷取：GDI{why}"),
        }
    }
}

const DXGI_RETRY: Duration = Duration::from_secs(10);

impl Capturer {
    pub fn new() -> Self {
        Self { gdi: Gdi::new(), dxgi: None, dxgi_retry: None, area: None, w: 0, h: 0, buf: Vec::new() }
    }

    /// 擷取一張畫面到 `self.buf`。回傳 false 代表畫面確定沒變（`buf` 沒動）。
    pub fn capture(&mut self, area: MonitorInfo) -> anyhow::Result<bool> {
        if self.area != Some(area) {
            self.area = Some(area);
            self.w = area.w;
            self.h = area.h;
            self.buf.clear();
            self.buf.resize((area.w * area.h * 4) as usize, 0);
            self.dxgi = None;
        }
        if self.dxgi_retry.is_none_or(|t| Instant::now() >= t) {
            match self.capture_dxgi(area) {
                Ok(fresh) => {
                    self.dxgi_retry = None;
                    note_method(1, "");
                    return Ok(fresh);
                }
                Err(e) => {
                    self.dxgi = None;
                    self.dxgi_retry = Some(Instant::now() + DXGI_RETRY);
                    note_method(2, &format!("（DXGI 不能用：{e:#}）"));
                }
            }
        }
        self.gdi.capture(area, &mut self.buf)?;
        Ok(true)
    }

    fn capture_dxgi(&mut self, area: MonitorInfo) -> anyhow::Result<bool> {
        match &mut self.dxgi {
            Some(d) if d.area() == area => d.capture(&mut self.buf),
            slot => {
                // DXGI 剛建立時沒有畫面（要等桌面重畫），先用 GDI 抓一張當底
                *slot = Some(crate::dxgi::Dxgi::new(area)?);
                if let Err(e) = self.gdi.capture(area, &mut self.buf) {
                    crate::tlog!("GDI 底圖失敗：{e:#}");
                }
                Ok(true)
            }
        }
    }
}

/// GDI BitBlt 擷取：程式碼小、哪裡都能用（RDP 工作階段、鎖定畫面），但每張都要整張複製。
pub struct Gdi {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    w: u32,
    h: u32,
}

impl Gdi {
    pub fn new() -> Self {
        Self { mem_dc: null_mut(), bitmap: null_mut(), old: null_mut(), w: 0, h: 0 }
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

    /// 擷取 `area` 到 `buf`（會調整成 w*h*4）。解析度改變時會自動重建資源。
    pub fn capture(&mut self, area: MonitorInfo, buf: &mut Vec<u8>) -> anyhow::Result<()> {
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
                buf.resize((w * h * 4) as usize, 0);
                let lines = GetDIBits(self.mem_dc, self.bitmap, 0, h, buf.as_mut_ptr().cast(), &mut bmi, DIB_RGB_COLORS);
                anyhow::ensure!(lines == h as i32, "GetDIBits 失敗");
                Ok(())
            })();
            ReleaseDC(null_mut(), screen_dc);
            result
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        self.release();
    }
}
