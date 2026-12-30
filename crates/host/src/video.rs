//! H.264 畫面：管理這條連線的編碼器（大小、畫質、每秒張數改變時重建），
//! 失敗時記下來改用 JPEG。

use crate::tlog;
use taildesk_proto::encode_h264;

/// 編碼器建立時用的參數；任何一個改變就重建
type Params = (u32, u32, u8, u8);

pub struct Video {
    /// 客戶端支援、主機設定也允許
    enabled: bool,
    #[cfg(windows)]
    enc: Option<(taildesk_h264::Encoder, Params)>,
    /// 這個大小用不了 H.264（例如超過編碼器上限），改用 JPEG
    failed: Option<(u32, u32)>,
    logged: String,
}

impl Video {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            #[cfg(windows)]
            enc: None,
            failed: None,
            logged: String::new(),
        }
    }

    /// 這個畫面大小要不要用 H.264
    pub fn active(&self, w: u32, h: u32) -> bool {
        self.enabled && self.failed != Some((w, h)) && w <= taildesk_h264::MAX_SIDE && h <= taildesk_h264::MAX_SIDE
    }

    /// 編一張畫面，回傳要送出的二進位訊息；None 代表這次要改送 JPEG（而且要整張）
    #[cfg(windows)]
    pub fn encode(&mut self, bgra: &[u8], (w, h): (u32, u32), fps: u8, quality: u8, key: bool, cursor: (i32, i32)) -> Option<Vec<u8>> {
        let params = (w, h, fps, quality);
        let mut key = key;
        if self.enc.as_ref().map(|(_, p)| *p) != Some(params) {
            self.enc = None;
            let rate = taildesk_h264::bitrate(w, h, fps as u32, quality);
            match taildesk_h264::Encoder::new(w, h, fps as u32, rate, true) {
                Ok(e) => {
                    if self.logged != e.name() {
                        self.logged = e.name().to_string();
                        tlog!("H.264 編碼器：{}", e.name());
                    }
                    self.enc = Some((e, params));
                    key = true;
                }
                Err(e) => return self.fail(w, h, e),
            }
        }
        let (enc, _) = self.enc.as_mut()?;
        match enc.encode(bgra, w as usize * 4, key) {
            Ok(data) => Some(encode_h264(cursor, w, h, taildesk_h264::is_key(&data), &data)),
            Err(e) => self.fail(w, h, e),
        }
    }

    /// 硬體編碼器晚到的輸出
    #[cfg(windows)]
    pub fn poll(&mut self, (w, h): (u32, u32), cursor: (i32, i32)) -> Option<Vec<u8>> {
        let (enc, (ew, eh, ..)) = self.enc.as_mut()?;
        if (*ew, *eh) != (w, h) {
            return None;
        }
        match enc.poll() {
            Ok(data) if !data.is_empty() => Some(encode_h264(cursor, w, h, taildesk_h264::is_key(&data), &data)),
            _ => None,
        }
    }

    #[cfg(not(windows))]
    pub fn encode(&mut self, _: &[u8], (w, h): (u32, u32), _: u8, _: u8, _: bool, _: (i32, i32)) -> Option<Vec<u8>> {
        self.fail(w, h, anyhow::anyhow!("只有 Windows 支援"))
    }

    #[cfg(not(windows))]
    pub fn poll(&mut self, _: (u32, u32), _: (i32, i32)) -> Option<Vec<u8>> {
        None
    }

    fn fail(&mut self, w: u32, h: u32, e: anyhow::Error) -> Option<Vec<u8>> {
        tlog!("無法使用 H.264（{w}×{h}），改用 JPEG：{e:#}");
        #[cfg(windows)]
        {
            self.enc = None;
        }
        self.failed = Some((w, h));
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use taildesk_proto::parse_h264;

    #[test]
    fn falls_back_for_huge_screens() {
        let v = Video::new(true);
        assert!(v.active(2560, 1440));
        assert!(!v.active(5120, 1440), "超過 4096 寬要用 JPEG");
        assert!(!Video::new(false).active(1920, 1080), "客戶端不支援就不用");
    }

    #[test]
    fn encodes_and_rebuilds_on_change() {
        let mut v = Video::new(true);
        let (w, h) = (320u32, 240u32);
        let img = vec![90u8; (w * h * 4) as usize];
        let Some(first) = v.encode(&img, (w, h), 30, 60, false, (5, 6)) else {
            // 測試機沒有 H.264 編碼器：改用 JPEG，之後這個大小也不再嘗試
            assert!(!v.active(w, h));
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
        assert!(parse_h264(&changed).unwrap().key);
    }
}
