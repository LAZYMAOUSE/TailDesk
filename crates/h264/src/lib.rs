//! H.264 編碼與解碼，使用 Windows 內建的 Media Foundation。
//!
//! - 編碼（Host）：先找顯示卡的硬體編碼器（NVIDIA NVENC、Intel Quick Sync、AMD AMF），
//!   找不到或無法使用時改用 Windows 內建的軟體編碼器。
//! - 解碼（Viewer）：Windows 內建的 H.264 解碼器。
//! - 輸出 Annex B 格式（每個 NAL 前面有 00 00 00 01），關鍵幀前面帶 SPS / PPS，
//!   iOS 的 WebCodecs 和 Windows 解碼器都可以直接吃。
//! - 色彩：BT.709、16–235（電視範圍），編碼和解碼兩邊一致。
//!
//! 任何一步失敗都回傳錯誤；主機會改用軟體編碼器重試。

mod color;
pub use color::{bgra_to_nv12, downscale, nv12_to_rgba};

#[cfg(windows)]
mod mf;
#[cfg(windows)]
pub use mf::{Decoder, Encoder};

/// 編碼器能處理的最大寬高；超過就先縮小（例如多個螢幕合在一起的「全部螢幕」）
pub const MAX_SIDE: u32 = 4096;
/// 最多幾個像素（H.264 level 5.1 的上限，4096×2304）
pub const MAX_PIXELS: u64 = 4096 * 2304;

/// 畫面要縮成幾分之一才編得了（1 = 不用縮）
pub fn scale_factor(w: u32, h: u32) -> u32 {
    (1..).find(|k| w / k <= MAX_SIDE && h / k <= MAX_SIDE && (w / k) as u64 * (h / k) as u64 <= MAX_PIXELS).unwrap()
}

/// 依畫質設定（10–95）算出平均位元率：畫質 60、2560×1440、30fps 約 8 Mbps
pub fn bitrate(w: u32, h: u32, fps: u32, quality: u8) -> u32 {
    let bits_per_pixel = quality as f64 * 0.0012;
    let bps = w as f64 * h as f64 * fps.max(1) as f64 * bits_per_pixel;
    bps.clamp(500_000.0, 50_000_000.0) as u32
}

/// 找出 Annex B 資料裡每個 NAL 的類型（5 = IDR、7 = SPS、8 = PPS…）
pub fn nal_types(data: &[u8]) -> Vec<u8> {
    nal_units(data).map(|n| n[0] & 0x1f).collect()
}

/// 依序取出 Annex B 資料裡的 NAL（不含開頭的 00 00 01）
pub fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|&s| {
            // 去掉下一個起始碼（00 00 01 或 00 00 00 01）
            let e = s - 3;
            if e > 0 && data[e - 1] == 0 { e - 1 } else { e }
        })
        .chain(std::iter::once(data.len()))
        .collect();
    starts.into_iter().zip(ends).filter(|(s, e)| e > s).map(move |(s, e)| &data[s..e])
}

/// 是否為關鍵幀（含 IDR）
pub fn is_key(data: &[u8]) -> bool {
    nal_types(data).contains(&5)
}

/// WebCodecs 要的編碼字串（例如 avc1.640033），從 SPS 讀出 profile 與 level
pub fn codec_string(data: &[u8]) -> Option<String> {
    let sps = nal_units(data).find(|n| n[0] & 0x1f == 7 && n.len() >= 4)?;
    Some(format!("avc1.{:02x}{:02x}{:02x}", sps[1], sps[2], sps[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nal_units() {
        let data = [0, 0, 0, 1, 0x67, 0x64, 0, 0x33, 0, 0, 1, 0x68, 9, 0, 0, 0, 1, 0x65, 1, 2];
        assert_eq!(nal_types(&data), vec![7, 8, 5]);
        assert!(is_key(&data));
        assert_eq!(codec_string(&data).as_deref(), Some("avc1.640033"));
        let units: Vec<&[u8]> = nal_units(&data).collect();
        assert_eq!(units[1], &[0x68, 9]);
        assert!(nal_types(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn bitrate_scales_with_quality() {
        let b = bitrate(2560, 1440, 30, 60);
        assert!((7_000_000..9_000_000).contains(&b), "{b}");
        assert!(bitrate(2560, 1440, 30, 30) < b);
        assert_eq!(bitrate(16, 16, 1, 10), 500_000);
    }

    #[test]
    fn big_screens_are_scaled_down() {
        assert_eq!(scale_factor(2560, 1440), 1);
        assert_eq!(scale_factor(3840, 2160), 1);
        assert_eq!(scale_factor(4096, 2304), 1);
        assert_eq!(scale_factor(5120, 1440), 2, "兩個 2K 螢幕並排");
        assert_eq!(scale_factor(7680, 2160), 2, "兩個 4K 螢幕並排");
        assert_eq!(scale_factor(4000, 2400), 2, "寬高都沒超過，但像素太多");
        assert_eq!(scale_factor(11520, 2160), 3);
    }
}
