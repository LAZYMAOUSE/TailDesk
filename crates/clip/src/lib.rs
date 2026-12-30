//! 剪貼簿：控制端讀取 → 壓縮分段傳送 → 被控端放進剪貼簿。
//!
//! 分段訊息（Client → Host，二進位）：`u8 類型=2, u8 內容(1=文字 2=圖片), u8 是否最後一段, 資料…`。
//! 各段資料接起來是 raw deflate；文字是 UTF-8，圖片是 Windows 的 CF_DIB 原樣。
//! 分成小段是為了傳大張圖片時滑鼠與畫面不會卡住。

use anyhow::{ensure, Context};
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};
use std::io::{Read, Write};

/// 二進位訊息類型：剪貼簿
pub const BIN_CLIP: u8 = 2;
/// Host 的協定版本要到這個才支援
pub const MIN_VERSION: u32 = 2;
const CHUNK: usize = 32 * 1024;
const MAX_PACKED: usize = 64 * 1024 * 1024;
const MAX_RAW: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Clip {
    Text(String),
    /// CF_DIB：BITMAPINFOHEADER + 像素
    Image(Vec<u8>),
}

/// 壓縮並切成要傳送的訊息
pub fn pack(clip: &Clip) -> anyhow::Result<Vec<Vec<u8>>> {
    let (kind, raw) = match clip {
        Clip::Text(t) => (1, t.as_bytes()),
        Clip::Image(d) => (2, d.as_slice()),
    };
    ensure!(raw.len() as u64 <= MAX_RAW, "剪貼簿內容太大");
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(raw)?;
    let data = enc.finish()?;
    ensure!(data.len() <= MAX_PACKED, "剪貼簿內容太大");
    let n = data.len().div_ceil(CHUNK);
    Ok(data.chunks(CHUNK).enumerate().map(|(i, c)| [&[BIN_CLIP, kind, (i + 1 == n) as u8], c].concat()).collect())
}

/// 把收到的分段接回來
#[derive(Default)]
pub struct Assembler(Vec<u8>);

impl Assembler {
    /// 收到最後一段時回傳完整內容；出錯時丟掉目前收到的
    pub fn push(&mut self, msg: &[u8]) -> anyhow::Result<Option<Clip>> {
        let [BIN_CLIP, kind, last, data @ ..] = msg else { return Ok(None) };
        if self.0.len() + data.len() > MAX_PACKED {
            self.0 = Vec::new();
            anyhow::bail!("剪貼簿內容太大");
        }
        self.0.extend_from_slice(data);
        if *last == 0 {
            return Ok(None);
        }
        let packed = std::mem::take(&mut self.0);
        let mut raw = Vec::new();
        DeflateDecoder::new(packed.as_slice()).take(MAX_RAW + 1).read_to_end(&mut raw).context("剪貼簿資料損壞")?;
        ensure!(raw.len() as u64 <= MAX_RAW, "剪貼簿內容太大");
        match kind {
            1 => Ok(Some(Clip::Text(String::from_utf8(raw)?))),
            2 => {
                ensure!(raw.len() >= 40, "圖片格式錯誤");
                Ok(Some(Clip::Image(raw)))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(windows)]
pub use win::{read, sequence, write};

#[cfg(windows)]
mod win {
    use super::Clip;
    use anyhow::{bail, ensure};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::*;

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;

    /// 剪貼簿每次改變都會變的編號
    pub fn sequence() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    struct Open;
    impl Open {
        /// 剪貼簿可能正被其他程式使用，多試幾次
        fn new() -> anyhow::Result<Self> {
            for _ in 0..10 {
                if unsafe { OpenClipboard(null_mut()) } != 0 {
                    return Ok(Self);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            bail!("剪貼簿正被其他程式使用");
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    unsafe fn get(format: u32) -> Option<Vec<u8>> {
        let h = GetClipboardData(format);
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, GlobalSize(h)).to_vec();
        GlobalUnlock(h);
        Some(v)
    }

    /// 讀取文字；沒有文字才讀圖片（從試算表複製時兩種都有，文字才是要的）。都沒有時回傳 None
    pub fn read() -> anyhow::Result<Option<Clip>> {
        let _open = Open::new()?;
        unsafe {
            if let Some(b) = get(CF_UNICODETEXT) {
                let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
                if !u.is_empty() {
                    return Ok(Some(Clip::Text(String::from_utf16_lossy(&u))));
                }
            }
            Ok(get(CF_DIB).filter(|d| d.len() >= 40).map(Clip::Image))
        }
    }

    /// 取代剪貼簿內容
    pub fn write(clip: &Clip) -> anyhow::Result<()> {
        let (format, bytes) = match clip {
            Clip::Text(t) => (CF_UNICODETEXT, t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()),
            Clip::Image(d) => (CF_DIB, d.clone()),
        };
        let bytes: Vec<u8> = bytes;
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            ensure!(!h.is_null(), "記憶體不足");
            let p = GlobalLock(h) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
                GlobalUnlock(h);
            }
            let ok = !p.is_null() && {
                match Open::new() {
                    // 成功後記憶體就歸系統管
                    Ok(_open) => EmptyClipboard() != 0 && !SetClipboardData(format, h as HANDLE).is_null(),
                    Err(_) => false,
                }
            };
            if !ok {
                GlobalFree(h);
                bail!("無法寫入剪貼簿：{}", std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize) -> Vec<u8> {
        let mut d = Vec::new();
        for v in [40u32, w as u32, h as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            d.extend(v.to_le_bytes());
        }
        // 不好壓縮的內容，才會切成很多段
        let mut x = 1u32;
        d.extend((0..w * h).flat_map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x.to_le_bytes()
        }));
        d
    }

    #[test]
    fn pack_and_assemble() {
        for clip in [Clip::Text("中文\r\nabc 😀".into()), Clip::Image(image(300, 200))] {
            let msgs = pack(&clip).unwrap();
            assert!(msgs.iter().all(|m| m.len() <= CHUNK + 3));
            let mut a = Assembler::default();
            let (last, rest) = msgs.split_last().unwrap();
            for m in rest {
                assert_eq!(a.push(m).unwrap(), None);
            }
            assert_eq!(a.push(last).unwrap(), Some(clip));
        }
        let mut a = Assembler::default();
        assert!(a.push(&[BIN_CLIP, 1, 1, 0xff, 0xff]).is_err());
        assert_eq!(a.push(&[9, 1, 1]).unwrap(), None);
    }

    /// 剪貼簿屬於視窗工作站；換到自己的工作站測試，不會動到使用者的剪貼簿
    #[cfg(windows)]
    #[test]
    fn clipboard_round_trip() {
        use windows_sys::Win32::System::StationsAndDesktops::{CreateWindowStationW, SetProcessWindowStation};
        unsafe {
            let ws = CreateWindowStationW(std::ptr::null(), 0, 0x1000_0000 /* GENERIC_ALL */, std::ptr::null());
            assert!(!ws.is_null() && SetProcessWindowStation(ws) != 0, "{}", std::io::Error::last_os_error());
        }
        for clip in [Clip::Text("中文\r\nabc 😀".into()), Clip::Image(image(64, 48))] {
            let before = sequence();
            write(&clip).unwrap();
            assert_ne!(sequence(), before);
            match (read().unwrap().unwrap(), clip) {
                (Clip::Image(got), Clip::Image(want)) => assert_eq!(got[..want.len()], want[..]),
                (got, want) => assert_eq!(got, want),
            }
        }
    }
}
