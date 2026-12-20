//! 擷取電腦目前的游標圖案（含 I 形、手指、自訂游標），轉成 RGBA 傳給客戶端顯示。

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR, ICONINFO,
};

pub struct Shape {
    pub w: u32,
    pub h: u32,
    pub hx: i32,
    pub hy: i32,
    pub rgba: Vec<u8>,
}

/// 目前游標的代碼；游標被隱藏時回傳 0
pub fn current() -> i64 {
    unsafe {
        let mut ci: CURSORINFO = zeroed();
        ci.cbSize = size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut ci) == 0 || ci.flags & CURSOR_SHOWING == 0 || ci.hCursor.is_null() {
            return 0;
        }
        ci.hCursor as i64
    }
}

/// 把游標畫在黑底與白底上，比對兩張推算出透明度與反色像素
pub fn shape(id: i64) -> Option<Shape> {
    let hc = id as isize as HCURSOR;
    unsafe {
        let mut ii: ICONINFO = zeroed();
        if GetIconInfo(hc, &mut ii) == 0 {
            return None;
        }
        let mono = ii.hbmColor.is_null();
        let src = if mono { ii.hbmMask } else { ii.hbmColor };
        let mut bm: BITMAP = zeroed();
        GetObjectW(src, size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut c_void);
        let (w, h) = (bm.bmWidth, if mono { bm.bmHeight / 2 } else { bm.bmHeight });
        let (hx, hy) = (ii.xHotspot as i32, ii.yHotspot as i32);
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask);
        }
        if w <= 0 || h <= 0 || w > 256 || h > 256 {
            return None;
        }
        let black = render(hc, w, h, 0x00)?;
        let white = render(hc, w, h, 0xFF)?;
        let n = (w * h) as usize;
        let mut rgba = vec![0u8; n * 4];
        let mut invert = vec![false; n];
        for i in 0..n {
            let (b, wh) = (&black[i * 4..i * 4 + 3], &white[i * 4..i * 4 + 3]);
            // 反色像素：黑底變白、白底變黑
            if b.iter().zip(wh).all(|(x, y)| *x > 200 && *y < 55) {
                invert[i] = true;
                rgba[i * 4 + 3] = 255; // 先畫成黑色
                continue;
            }
            let diff: i32 = b.iter().zip(wh).map(|(x, y)| *y as i32 - *x as i32).sum::<i32>() / 3;
            let a = (255 - diff).clamp(0, 255);
            if a == 0 {
                continue;
            }
            // BGRA → RGBA，並去掉預乘
            for (k, ch) in [2usize, 1, 0].iter().enumerate() {
                rgba[i * 4 + k] = ((b[*ch] as i32 * 255 / a).min(255)) as u8;
            }
            rgba[i * 4 + 3] = a as u8;
        }
        // 反色游標（例如文字輸入的 I 形）加上白色外框，深色、淺色背景都看得到
        let (wi, hi) = (w as i32, h as i32);
        for y in 0..hi {
            for x in 0..wi {
                let i = (y * wi + x) as usize;
                if rgba[i * 4 + 3] != 0 {
                    continue;
                }
                let near = (-1..=1).any(|dy| {
                    (-1..=1).any(|dx| {
                        let (nx, ny) = (x + dx, y + dy);
                        nx >= 0 && ny >= 0 && nx < wi && ny < hi && invert[(ny * wi + nx) as usize]
                    })
                });
                if near {
                    rgba[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        Some(Shape { w: w as u32, h: h as u32, hx, hy, rgba })
    }
}

unsafe fn render(hc: HCURSOR, w: i32, h: i32, bg: u8) -> Option<Vec<u8>> {
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;
    let dc = CreateCompatibleDC(null_mut());
    if dc.is_null() {
        return None;
    }
    let mut bits: *mut c_void = null_mut();
    let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bmp.is_null() || bits.is_null() {
        DeleteDC(dc);
        return None;
    }
    let old = SelectObject(dc, bmp);
    let len = (w * h * 4) as usize;
    std::ptr::write_bytes(bits as *mut u8, bg, len);
    DrawIconEx(dc, 0, 0, hc, w, h, 0, null_mut(), DI_NORMAL);
    GdiFlush();
    let out = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    Some(out)
}

/// 簡單的 base64 編碼（避免為了這個多加依賴）
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    /// 把系統游標（箭頭、I 形、手指）轉出來檢查；設 TD_CURSOR_DUMP 時輸出成 JSON 方便目視
    #[test]
    fn system_cursors() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{LoadCursorW, IDC_ARROW, IDC_HAND, IDC_IBEAM};
        let mut dump = Vec::new();
        for (name, idc) in [("arrow", IDC_ARROW), ("ibeam", IDC_IBEAM), ("hand", IDC_HAND)] {
            let h = unsafe { LoadCursorW(std::ptr::null_mut(), idc) };
            let s = super::shape(h as i64).expect(name);
            let opaque = s.rgba.chunks(4).filter(|p| p[3] > 0).count();
            assert!(opaque > 10, "{name} 幾乎全透明");
            dump.push(format!(
                r#"{{"name":"{name}","w":{},"h":{},"hx":{},"hy":{},"data":"{}"}}"#,
                s.w, s.h, s.hx, s.hy, super::base64(&s.rgba)
            ));
        }
        if let Ok(p) = std::env::var("TD_CURSOR_DUMP") {
            std::fs::write(p, format!("[{}]", dump.join(","))).unwrap();
        }
    }

    #[test]
    fn b64() {
        assert_eq!(super::base64(b"Man"), "TWFu");
        assert_eq!(super::base64(b"Ma"), "TWE=");
        assert_eq!(super::base64(b"M"), "TQ==");
    }
}
