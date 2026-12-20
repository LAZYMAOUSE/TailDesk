//! 髒區塊偵測 + JPEG 編碼。
//!
//! 畫面切成 64x64 小格，和上一張已送出的畫面比對，只把有變化的格子
//! （合併成較大的矩形）編成 JPEG 送出。靜態桌面幾乎不耗頻寬。

use jpeg_encoder::{ColorType, Encoder};
use taildesk_proto::Rect;

pub const TILE: usize = 64;

/// 回傳有變化的矩形。`prev` 為空代表需要整張重送。
pub fn dirty_rects(prev: &[u8], cur: &[u8], w: usize, h: usize) -> Vec<Rect> {
    let full = vec![Rect { x: 0, y: 0, w: w as u32, h: h as u32 }];
    if prev.len() != cur.len() || prev.is_empty() {
        return full;
    }
    let stride = w * 4;
    let tiles_x = w.div_ceil(TILE);
    let tiles_y = h.div_ceil(TILE);
    let mut rects: Vec<Rect> = Vec::new();
    let mut dirty_area = 0usize;

    for ty in 0..tiles_y {
        let y0 = ty * TILE;
        let y1 = (y0 + TILE).min(h);
        let mut run_start: Option<usize> = None;
        for tx in 0..=tiles_x {
            let dirty = tx < tiles_x && {
                let x0 = tx * TILE * 4;
                let x1 = ((tx + 1) * TILE).min(w) * 4;
                (y0..y1).any(|y| {
                    let row = y * stride;
                    prev[row + x0..row + x1] != cur[row + x0..row + x1]
                })
            };
            match (dirty, run_start) {
                (true, None) => run_start = Some(tx),
                (false, Some(s)) => {
                    let x = s * TILE;
                    let rw = (tx * TILE).min(w) - x;
                    rects.push(Rect { x: x as u32, y: y0 as u32, w: rw as u32, h: (y1 - y0) as u32 });
                    dirty_area += rw * (y1 - y0);
                    run_start = None;
                }
                _ => {}
            }
        }
    }

    if rects.is_empty() {
        return rects;
    }
    // 變化超過 55% 就直接送整張（一張大 JPEG 比很多小張更省）
    if dirty_area * 100 > w * h * 55 {
        return full;
    }
    merge_vertical(rects)
}

/// 把上下相鄰且 x、寬度相同的矩形合併
fn merge_vertical(rects: Vec<Rect>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::with_capacity(rects.len());
    for r in rects {
        if let Some(m) = out
            .iter_mut()
            .rev()
            .find(|m| m.x == r.x && m.w == r.w && m.y + m.h == r.y)
        {
            m.h += r.h;
        } else {
            out.push(r);
        }
    }
    out
}

/// 把 `buf`（BGRA，寬 `w`）中的矩形編成 JPEG
pub fn encode_rect(buf: &[u8], w: usize, r: Rect, quality: u8, scratch: &mut Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let (rx, ry, rw, rh) = (r.x as usize, r.y as usize, r.w as usize, r.h as usize);
    let stride = w * 4;
    let data: &[u8] = if rx == 0 && rw == w {
        &buf[ry * stride..(ry + rh) * stride]
    } else {
        scratch.clear();
        scratch.reserve(rw * rh * 4);
        for y in ry..ry + rh {
            let s = y * stride + rx * 4;
            scratch.extend_from_slice(&buf[s..s + rw * 4]);
        }
        scratch
    };
    let mut out = Vec::with_capacity(rw * rh / 4);
    let encoder = Encoder::new(&mut out, quality);
    encoder.encode(data, rw as u16, rh as u16, ColorType::Bgra)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_single_tile_change() {
        let (w, h) = (300, 200);
        let prev = vec![0u8; w * h * 4];
        let mut cur = prev.clone();
        // 改一個像素 (130, 70) → 第 (2,1) 格
        let i = (70 * w + 130) * 4;
        cur[i] = 255;
        let r = dirty_rects(&prev, &cur, w, h);
        assert_eq!(r, vec![Rect { x: 128, y: 64, w: 64, h: 64 }]);
        assert!(dirty_rects(&prev, &prev, w, h).is_empty());
    }

    #[test]
    fn merges_and_encodes() {
        let (w, h) = (256, 256);
        let prev = vec![0u8; w * h * 4];
        let mut cur = prev.clone();
        for y in 0..128 {
            let i = (y * w + 5) * 4;
            cur[i] = 200;
        }
        let r = dirty_rects(&prev, &cur, w, h);
        assert_eq!(r, vec![Rect { x: 0, y: 0, w: 64, h: 128 }]);
        let mut scratch = Vec::new();
        let jpg = encode_rect(&cur, w, r[0], 70, &mut scratch).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
    }
}
