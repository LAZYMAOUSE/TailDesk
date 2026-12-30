//! H.264 畫面：管理這條連線的編碼器（大小、畫質、每秒張數改變時重建）。
//!
//! - 顯示卡的編碼器出錯就改用 Windows 內建的軟體編碼器，這條連線之後都用軟體。
//! - 超過編碼器上限的畫面（例如多個螢幕合在一起的「全部螢幕」）先縮小再編；
//!   訊息裡的寬高是縮小後的大小，客戶端照 `size` 的大小拉伸顯示，滑鼠座標不受影響。

use crate::tlog;
use taildesk_proto::encode_h264;

/// 編碼器建立時用的參數（擷取到的畫面寬高、每秒張數、畫質）；任何一個改變就重建
#[cfg(windows)]
type Params = (u32, u32, u8, u8);

pub struct Video {
    #[cfg(windows)]
    enc: Option<(taildesk_h264::Encoder, Params)>,
    /// 顯示卡的編碼器出過錯：這條連線之後都用軟體編碼
    software_only: bool,
    logged: String,
}

impl Video {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            enc: None,
            software_only: false,
            logged: String::new(),
        }
    }

    /// 編一張畫面，回傳要送出的二進位訊息
    #[cfg(windows)]
    pub fn encode(&mut self, bgra: &[u8], (w, h): (u32, u32), fps: u8, quality: u8, key: bool, cursor: (i32, i32)) -> anyhow::Result<Vec<u8>> {
        let k = taildesk_h264::scale_factor(w, h);
        let scaled;
        let (img, ew, eh) = if k == 1 {
            (bgra, w, h)
        } else {
            scaled = taildesk_h264::downscale(bgra, w as usize * 4, w as usize, h as usize, k as usize);
            (&scaled.0[..], scaled.1 as u32, scaled.2 as u32)
        };
        let params = (w, h, fps, quality);
        match self.try_encode(img, (ew, eh), params, key, cursor) {
            Ok(f) => Ok(f),
            Err(e) if !self.software_only && self.enc.as_ref().is_none_or(|(enc, _)| enc.is_hardware()) => {
                tlog!("H.264 編碼失敗，改用軟體編碼：{e:#}");
                self.software_only = true;
                self.enc = None;
                self.try_encode(img, (ew, eh), params, key, cursor).inspect_err(|_| self.enc = None)
            }
            Err(e) => {
                self.enc = None;
                Err(e)
            }
        }
    }

    #[cfg(windows)]
    fn try_encode(&mut self, img: &[u8], (ew, eh): (u32, u32), params: Params, key: bool, cursor: (i32, i32)) -> anyhow::Result<Vec<u8>> {
        let mut key = key;
        if self.enc.as_ref().map(|(_, p)| *p) != Some(params) {
            self.enc = None;
            let (_, _, fps, quality) = params;
            let rate = taildesk_h264::bitrate(ew, eh, fps as u32, quality);
            let e = taildesk_h264::Encoder::new(ew, eh, fps as u32, rate, !self.software_only)?;
            if self.logged != e.name() {
                self.logged = e.name().to_string();
                let scaled = if (ew, eh) != (params.0, params.1) { format!("（畫面太大，縮成 {ew}×{eh}）") } else { String::new() };
                tlog!("H.264 編碼器：{}{scaled}", e.name());
            }
            self.enc = Some((e, params));
            key = true;
        }
        let (enc, _) = self.enc.as_mut().expect("剛建立");
        let data = enc.encode(img, ew as usize * 4, key)?;
        Ok(encode_h264(cursor, ew, eh, taildesk_h264::is_key(&data), &data))
    }

    /// 硬體編碼器晚到的輸出；畫面大小已經換了就不要
    #[cfg(windows)]
    pub fn poll(&mut self, (w, h): (u32, u32), cursor: (i32, i32)) -> Option<Vec<u8>> {
        let (enc, (pw, ph, ..)) = self.enc.as_mut()?;
        if (*pw, *ph) != (w, h) {
            return None;
        }
        let k = taildesk_h264::scale_factor(w, h);
        match enc.poll() {
            Ok(data) if !data.is_empty() => Some(encode_h264(cursor, (w / k).max(1), (h / k).max(1), taildesk_h264::is_key(&data), &data)),
            _ => None,
        }
    }

    #[cfg(not(windows))]
    pub fn encode(&mut self, _: &[u8], _: (u32, u32), _: u8, _: u8, _: bool, _: (i32, i32)) -> anyhow::Result<Vec<u8>> {
        let _ = (&self.software_only, &self.logged);
        anyhow::bail!("只有 Windows 支援 H.264 編碼")
    }

    #[cfg(not(windows))]
    pub fn poll(&mut self, _: (u32, u32), _: (i32, i32)) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use taildesk_proto::parse_h264;

    /// 編碼器第一張一定是關鍵幀；硬體編碼器可能晚一點才吐出來
    fn first_output(v: &mut Video, img: &[u8], size: (u32, u32)) -> Option<Vec<u8>> {
        let f = v.encode(img, size, 30, 60, false, (5, 6)).ok()?;
        if !parse_h264(&f).unwrap().data.is_empty() {
            return Some(f);
        }
        (0..20).find_map(|_| v.poll(size, (5, 6)))
    }

    #[test]
    fn encodes_and_rebuilds_on_change() {
        let mut v = Video::new();
        let (w, h) = (320u32, 240u32);
        let img = vec![90u8; (w * h * 4) as usize];
        let Some(first) = first_output(&mut v, &img, (w, h)) else {
            eprintln!("測試機沒有 H.264 編碼器，略過");
            return;
        };
        let f = parse_h264(&first).unwrap();
        assert!(f.key, "新的編碼器第一張一定是關鍵幀");
        assert_eq!((f.w, f.h, f.cursor_x, f.cursor_y), (w, h, 5, 6));
        let same = v.encode(&img, (w, h), 30, 60, false, (5, 6)).unwrap();
        let same = if parse_h264(&same).unwrap().data.is_empty() { v.poll((w, h), (5, 6)).unwrap_or(same) } else { same };
        assert!(!parse_h264(&same).unwrap().key);
        // 改畫質：重建編碼器，又是關鍵幀
        let changed = v.encode(&img, (w, h), 30, 40, false, (5, 6)).unwrap();
        let changed = if parse_h264(&changed).unwrap().data.is_empty() { v.poll((w, h), (5, 6)).unwrap() } else { changed };
        assert!(parse_h264(&changed).unwrap().key);
    }

    #[test]
    fn scales_down_huge_screens() {
        let mut v = Video::new();
        let (w, h) = (5120u32, 1440u32);
        let img = vec![120u8; (w * h * 4) as usize];
        let Some(first) = first_output(&mut v, &img, (w, h)) else {
            eprintln!("測試機沒有 H.264 編碼器，略過");
            return;
        };
        let f = parse_h264(&first).unwrap();
        assert_eq!((f.w, f.h), (2560, 720), "兩個 2K 螢幕並排要縮成一半");
        assert!(f.key);
    }
}
