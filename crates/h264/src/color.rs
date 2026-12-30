//! BGRA ↔ NV12 色彩轉換（BT.709、16–235）。大畫面分給幾個執行緒一起算。

/// 大於這個像素數就分執行緒
const PARALLEL_PIXELS: usize = 640 * 480;

fn threads_for(pixels: usize) -> usize {
    if pixels < PARALLEL_PIXELS {
        1
    } else {
        std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8)
    }
}

/// 把 BGRA（每列 `stride` 位元組，寬高 `sw`×`sh`）轉成 NV12（寬高 `ew`×`eh`，都要是偶數）。
/// `ew`、`eh` 比原圖大時，多出來的部分重複最後一行 / 一列。
pub fn bgra_to_nv12(src: &[u8], stride: usize, sw: usize, sh: usize, dst: &mut [u8], ew: usize, eh: usize) {
    assert!(ew.is_multiple_of(2) && eh.is_multiple_of(2) && sw > 0 && sh > 0);
    assert!(dst.len() >= ew * eh * 3 / 2 && src.len() >= stride * (sh - 1) + sw * 4);
    let (y_plane, uv_plane) = dst[..ew * eh * 3 / 2].split_at_mut(ew * eh);
    let pairs = eh / 2; // 每兩列 Y 對應一列 UV
    let n = threads_for(ew * eh).min(pairs.max(1));
    let per = pairs.div_ceil(n);
    std::thread::scope(|scope| {
        let mut y_rest = y_plane;
        let mut uv_rest = uv_plane;
        for t in 0..n {
            let first = t * per;
            let count = per.min(pairs.saturating_sub(first));
            if count == 0 {
                break;
            }
            let (y_part, y_next) = y_rest.split_at_mut(count * 2 * ew);
            let (uv_part, uv_next) = uv_rest.split_at_mut(count * ew);
            y_rest = y_next;
            uv_rest = uv_next;
            let mut job = move || {
                for p in 0..count {
                    let row = (first + p) * 2;
                    let r0 = &src[row.min(sh - 1) * stride..];
                    let r1 = &src[(row + 1).min(sh - 1) * stride..];
                    let (ya, yb) = y_part[p * 2 * ew..(p + 1) * 2 * ew].split_at_mut(ew);
                    let uv = &mut uv_part[p * ew..(p + 1) * ew];
                    for bx in 0..ew / 2 {
                        let x0 = (bx * 2).min(sw - 1) * 4;
                        let x1 = (bx * 2 + 1).min(sw - 1) * 4;
                        let px = [&r0[x0..x0 + 3], &r0[x1..x1 + 3], &r1[x0..x0 + 3], &r1[x1..x1 + 3]];
                        let (mut rs, mut gs, mut bs) = (0i32, 0i32, 0i32);
                        for (i, c) in px.iter().enumerate() {
                            let (b, g, r) = (c[0] as i32, c[1] as i32, c[2] as i32);
                            let y = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
                            match i {
                                0 => ya[bx * 2] = y,
                                1 => ya[bx * 2 + 1] = y,
                                2 => yb[bx * 2] = y,
                                _ => yb[bx * 2 + 1] = y,
                            }
                            rs += r;
                            gs += g;
                            bs += b;
                        }
                        let (r, g, b) = ((rs + 2) >> 2, (gs + 2) >> 2, (bs + 2) >> 2);
                        uv[bx * 2] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                        uv[bx * 2 + 1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                    }
                }
            };
            if n == 1 {
                job();
            } else {
                scope.spawn(job);
            }
        }
    });
}

/// 把 BGRA（每列 `stride` 位元組，寬高 `w`×`h`）縮成 1/`k`：每 `k`×`k` 個像素取平均，
/// 回傳緊密排列的 BGRA 與新的寬高（無條件捨去，最少 1）
pub fn downscale(src: &[u8], stride: usize, w: usize, h: usize, k: usize) -> (Vec<u8>, usize, usize) {
    assert!(k >= 1 && w > 0 && h > 0 && src.len() >= stride * (h - 1) + w * 4);
    let (ow, oh) = ((w / k).max(1), (h / k).max(1));
    let mut out = vec![0u8; ow * oh * 4];
    let n = threads_for(w * h).min(oh);
    let rows_per = oh.div_ceil(n);
    std::thread::scope(|scope| {
        for (t, part) in out.chunks_mut(rows_per * ow * 4).enumerate() {
            let mut job = move || {
                let mut sum = vec![0u32; ow * 4];
                for (i, line) in part.chunks_mut(ow * 4).enumerate() {
                    let y0 = (t * rows_per + i) * k;
                    let rows = k.min(h - y0);
                    sum.fill(0);
                    for y in y0..y0 + rows {
                        let r = &src[y * stride..];
                        for (ox, s) in sum.chunks_mut(4).enumerate() {
                            for x in ox * k..(ox * k + k).min(w) {
                                for c in 0..4 {
                                    s[c] += r[x * 4 + c] as u32;
                                }
                            }
                        }
                    }
                    for (ox, (o, s)) in line.chunks_mut(4).zip(sum.chunks(4)).enumerate() {
                        let count = (rows * (k.min(w - ox * k))) as u32;
                        for c in 0..4 {
                            o[c] = ((s[c] + count / 2) / count) as u8;
                        }
                    }
                }
            };
            if n == 1 {
                job();
            } else {
                scope.spawn(job);
            }
        }
    });
    (out, ow, oh)
}

/// 把 NV12（Y 每列 `pitch` 位元組，UV 從 `uv_offset` 開始）轉成 RGBA，只取左上 `w`×`h`
pub fn nv12_to_rgba(src: &[u8], pitch: usize, uv_offset: usize, w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    if w == 0 || h == 0 {
        return out;
    }
    let n = threads_for(w * h).min(h.div_ceil(2));
    let rows_per = h.div_ceil(n).next_multiple_of(2);
    std::thread::scope(|scope| {
        for (t, part) in out.chunks_mut(rows_per * w * 4).enumerate() {
            let mut job = move || {
                let first = t * rows_per;
                for (i, line) in part.chunks_mut(w * 4).enumerate() {
                    let y = first + i;
                    let yr = &src[y * pitch..];
                    let uvr = &src[uv_offset + (y / 2) * pitch..];
                    for x in 0..w {
                        let c = 298 * (yr[x] as i32 - 16);
                        let d = uvr[x & !1] as i32 - 128;
                        let e = uvr[(x & !1) + 1] as i32 - 128;
                        let o = &mut line[x * 4..x * 4 + 4];
                        o[0] = ((c + 459 * e + 128) >> 8).clamp(0, 255) as u8;
                        o[1] = ((c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u8;
                        o[2] = ((c + 541 * d + 128) >> 8).clamp(0, 255) as u8;
                        o[3] = 255;
                    }
                }
            };
            if n == 1 {
                job();
            } else {
                scope.spawn(job);
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_colors() {
        // 3×3（奇數）彩色圖，轉成 4×4 的 NV12 再轉回來
        let colors: [[u8; 3]; 9] =
            [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128], [255, 255, 0], [0, 255, 255], [200, 100, 50]];
        let (sw, sh) = (3, 3);
        let stride = 16; // 每列比實際寬度長，測 stride
        let mut src = vec![0u8; stride * sh];
        for (i, [r, g, b]) in colors.iter().enumerate() {
            let o = (i / 3) * stride + (i % 3) * 4;
            src[o..o + 4].copy_from_slice(&[*b, *g, *r, 255]);
        }
        // 每 2×2 共用顏色，所以只用大塊同色比對：整張填同一色
        for [r, g, b] in colors {
            let mut one = src.clone();
            for y in 0..sh {
                for x in 0..sw {
                    one[y * stride + x * 4..y * stride + x * 4 + 3].copy_from_slice(&[b, g, r]);
                }
            }
            let mut nv12 = vec![0u8; 4 * 4 * 3 / 2];
            bgra_to_nv12(&one, stride, sw, sh, &mut nv12, 4, 4);
            let rgba = nv12_to_rgba(&nv12, 4, 16, 3, 3);
            for p in rgba.chunks(4) {
                for (got, want) in p[..3].iter().zip([r, g, b]) {
                    assert!((*got as i32 - want as i32).abs() <= 3, "{:?} → {:?}", [r, g, b], &p[..3]);
                }
                assert_eq!(p[3], 255);
            }
        }
    }

    #[test]
    fn downscale_averages_blocks() {
        // 5×3，stride 比寬度長；縮成 1/2 → 2×1，每格是左上 2×2 的平均
        let stride = 24;
        let mut src = vec![0u8; stride * 3];
        for y in 0..3 {
            for x in 0..5 {
                let v = (y * 5 + x) as u8 * 10;
                src[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&[v, 255 - v, 7, 255]);
            }
        }
        let (out, w, h) = downscale(&src, stride, 5, 3, 2);
        assert_eq!((w, h), (2, 1));
        // (0,10,50,60) 平均 30；(20,30,70,80) 平均 50
        assert_eq!(out, vec![30, 225, 7, 255, 50, 205, 7, 255]);
        let (same, w, h) = downscale(&src, stride, 5, 3, 1);
        assert_eq!((w, h), (5, 3));
        assert_eq!(&same[..20], &src[..20]);
        // 大圖分執行緒算，結果要和單執行緒一樣
        let (bw, bh) = (1280usize, 720usize);
        let big: Vec<u8> = (0..bw * bh * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (all, ..) = downscale(&big, bw * 4, bw, bh, 3);
        let (top, ..) = downscale(&big[..bw * 4 * 30], bw * 4, bw, 30, 3);
        assert_eq!(&all[..top.len()], &top[..]);
    }

    #[test]
    fn parallel_matches_single_thread() {
        let (w, h) = (1280usize, 720usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let mut big = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(&src, w * 4, w, h, &mut big, w, h);
        // 同一張圖切成小塊（單執行緒）算，結果要一樣
        let rows = 16;
        let mut small = vec![0u8; w * rows * 3 / 2];
        bgra_to_nv12(&src[..w * 4 * rows], w * 4, w, rows, &mut small, w, rows);
        assert_eq!(&big[..w * rows], &small[..w * rows]);
        assert_eq!(&big[w * h..w * h + w * rows / 2], &small[w * rows..]);
        let back = nv12_to_rgba(&big, w, w * h, w, h);
        let back_small = nv12_to_rgba(&small, w, w * rows, w, rows);
        assert_eq!(&back[..w * rows * 4], &back_small[..]);
    }
}
