//! DXGI Desktop Duplication 螢幕擷取（Windows 8 以上）。
//!
//! 和 GDI BitBlt 比：畫面由顯示卡直接複製，畫面沒變時 Windows 直接告訴我們「沒有新畫面」，
//! 不用每次整張抓下來比對，CPU 用量少很多。
//! 打不開時（鎖定畫面 / UAC 安全桌面、遠端桌面工作階段、沒有顯示卡驅動）由 [`crate::capture`] 改用 GDI。

use taildesk_proto::MonitorInfo;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

/// 一個螢幕（DXGI output）的複製工作
struct Output {
    /// 螢幕在虛擬桌面上的位置（已旋轉後的寬高）
    rect: MonitorInfo,
    output: IDXGIOutput1,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    rotation: DXGI_MODE_ROTATION,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

pub struct Dxgi {
    area: MonitorInfo,
    outputs: Vec<Output>,
}

fn intersects(a: &MonitorInfo, b: &MonitorInfo) -> bool {
    a.x < b.x + b.w as i32 && b.x < a.x + a.w as i32 && a.y < b.y + b.h as i32 && b.y < a.y + a.h as i32
}

impl Dxgi {
    /// 為 `area` 範圍內的每個螢幕建立 Desktop Duplication
    pub fn new(area: MonitorInfo) -> anyhow::Result<Self> {
        let mut outputs = Vec::new();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut device: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
                let mut oi = 0;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let desc = output.GetDesc()?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = desc.DesktopCoordinates;
                    let rect = MonitorInfo {
                        x: r.left,
                        y: r.top,
                        w: (r.right - r.left).max(1) as u32,
                        h: (r.bottom - r.top).max(1) as u32,
                        primary: false,
                    };
                    if !intersects(&rect, &area) {
                        continue;
                    }
                    if device.is_none() {
                        let mut d = None;
                        let mut c = None;
                        D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            HMODULE::default(),
                            D3D11_CREATE_DEVICE_FLAG(0),
                            None,
                            D3D11_SDK_VERSION,
                            Some(&mut d),
                            None,
                            Some(&mut c),
                        )?;
                        device = Some((d.ok_or_else(|| anyhow::anyhow!("沒有 D3D11 裝置"))?, c.ok_or_else(|| anyhow::anyhow!("沒有 D3D11 context"))?));
                    }
                    let (device, ctx) = device.clone().unwrap();
                    let output: IDXGIOutput1 = output.cast()?;
                    let dup = output.DuplicateOutput(&device)?;
                    let rotation = dup.GetDesc().Rotation;
                    outputs.push(Output { rect, output, device, ctx, dup, rotation, staging: None });
                }
            }
        }
        // 範圍內有螢幕沒被 DXGI 列出（例如 DisplayLink 這類虛擬顯示卡）：交給 GDI
        let expected = crate::capture::monitors().iter().filter(|m| intersects(m, &area)).count();
        anyhow::ensure!(outputs.len() >= expected.max(1), "DXGI 只找到 {} 個螢幕，應該有 {expected} 個", outputs.len());
        Ok(Self { area, outputs })
    }

    pub fn area(&self) -> MonitorInfo {
        self.area
    }

    /// 把有新畫面的螢幕複製進 `buf`（BGRA，寬 = area.w）。回傳 true 代表 `buf` 有更新。
    ///
    /// 剛建立時的第一張是空白的，要等桌面真的重畫才有內容；所以呼叫端建立後先用 GDI 抓一張當底。
    pub fn capture(&mut self, buf: &mut [u8]) -> anyhow::Result<bool> {
        let area = self.area;
        anyhow::ensure!(buf.len() == (area.w * area.h * 4) as usize, "緩衝區大小不對");
        let mut updated = false;
        for o in &mut self.outputs {
            if o.grab()? {
                unsafe { o.copy_into(buf, &area)? };
                updated = true;
            }
        }
        Ok(updated)
    }
}

impl Output {
    /// 取下一張畫面到 staging 貼圖。沒有新畫面（或只有滑鼠移動）回傳 false。
    fn grab(&mut self) -> anyhow::Result<bool> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            if let Err(e) = self.dup.AcquireNextFrame(0, &mut info, &mut res) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(false);
                }
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    // 解析度改變、全螢幕遊戲切換模式等：重建複製，下一輪會拿到整張
                    self.dup = self.output.DuplicateOutput(&self.device)?;
                    self.rotation = self.dup.GetDesc().Rotation;
                    self.staging = None;
                    return Ok(false);
                }
                return Err(e.into());
            }
            let copied = (|| -> anyhow::Result<bool> {
                // LastPresentTime == 0：只有滑鼠動，或剛建立時的空白畫面
                if info.LastPresentTime == 0 {
                    return Ok(false);
                }
                let Some(res) = res else { return Ok(false) };
                let tex: ID3D11Texture2D = res.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                anyhow::ensure!(
                    desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM || desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
                    "不支援的畫面格式 {}",
                    desc.Format.0
                );
                if self.staging.as_ref().is_none_or(|s| (s.1, s.2) != (desc.Width, desc.Height)) {
                    let sd = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut t = None;
                    self.device.CreateTexture2D(&sd, None, Some(&mut t))?;
                    self.staging = Some((t.ok_or_else(|| anyhow::anyhow!("建立 staging 貼圖失敗"))?, desc.Width, desc.Height));
                }
                self.ctx.CopyResource(&self.staging.as_ref().unwrap().0, &tex);
                Ok(true)
            })();
            let _ = self.dup.ReleaseFrame();
            copied
        }
    }

    /// staging 貼圖 → `buf` 中這個螢幕所在的位置（處理螢幕旋轉）
    unsafe fn copy_into(&self, buf: &mut [u8], area: &MonitorInfo) -> anyhow::Result<()> {
        let (staging, tw, th) = self.staging.as_ref().unwrap();
        // 貼圖大小要和螢幕位置對得上（旋轉 90 / 270 度時寬高對調），不然複製會超出範圍
        let sideways = self.rotation == DXGI_MODE_ROTATION_ROTATE90 || self.rotation == DXGI_MODE_ROTATION_ROTATE270;
        let (need_w, need_h) = if sideways { (self.rect.h, self.rect.w) } else { (self.rect.w, self.rect.h) };
        anyhow::ensure!(*tw >= need_w && *th >= need_h, "畫面大小 {tw}×{th} 和螢幕 {}×{} 對不上", self.rect.w, self.rect.h);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let pitch = map.RowPitch as usize;
        let src = std::slice::from_raw_parts(map.pData as *const u8, pitch * *th as usize);
        let tex = Tex { data: src, pitch, w: *tw as usize, h: *th as usize };
        blit(&tex, self.rotation, &self.rect, buf, area);
        self.ctx.Unmap(staging, 0);
        Ok(())
    }
}

/// 未旋轉的原始畫面（顯示卡的掃描方向）
pub struct Tex<'a> {
    pub data: &'a [u8],
    pub pitch: usize,
    pub w: usize,
    pub h: usize,
}

/// 把螢幕畫面 `tex`（位於桌面 `rect`、旋轉 `rot`）複製到 `buf`（桌面範圍 `area`）的重疊部分
pub fn blit(tex: &Tex, rot: DXGI_MODE_ROTATION, rect: &MonitorInfo, buf: &mut [u8], area: &MonitorInfo) {
    let x0 = rect.x.max(area.x);
    let x1 = (rect.x + rect.w as i32).min(area.x + area.w as i32);
    let y0 = rect.y.max(area.y);
    let y1 = (rect.y + rect.h as i32).min(area.y + area.h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let stride = area.w as usize * 4;
    let cols = (x1 - x0) as usize;
    // 螢幕內座標
    let (lx0, ly0) = ((x0 - rect.x) as usize, (y0 - rect.y) as usize);
    let rows = &mut buf[(y0 - area.y) as usize * stride..(y1 - area.y) as usize * stride];
    let out_x = (x0 - area.x) as usize * 4;

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let chunk_rows = rows.len().div_ceil(stride).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (ci, chunk) in rows.chunks_mut(chunk_rows * stride).enumerate() {
            s.spawn(move || {
                for (ri, row) in chunk.chunks_mut(stride).enumerate() {
                    let dy = ly0 + ci * chunk_rows + ri;
                    let out = &mut row[out_x..out_x + cols * 4];
                    if rot == DXGI_MODE_ROTATION_ROTATE90 || rot == DXGI_MODE_ROTATION_ROTATE180 || rot == DXGI_MODE_ROTATION_ROTATE270 {
                        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let dx = lx0 + i;
                            let (tx, ty) = match rot {
                                DXGI_MODE_ROTATION_ROTATE90 => (dy, tex.h - 1 - dx),
                                DXGI_MODE_ROTATION_ROTATE180 => (tex.w - 1 - dx, tex.h - 1 - dy),
                                _ => (tex.w - 1 - dy, dx),
                            };
                            let o = ty * tex.pitch + tx * 4;
                            px.copy_from_slice(&tex.data[o..o + 4]);
                        }
                    } else {
                        let o = dy * tex.pitch + lx0 * 4;
                        out.copy_from_slice(&tex.data[o..o + cols * 4]);
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(x: i32, y: i32, w: u32, h: u32) -> MonitorInfo {
        MonitorInfo { x, y, w, h, primary: false }
    }

    /// 2×3 的原始畫面，每個像素的 B 值 = 編號
    fn tex_2x3() -> Vec<u8> {
        (0..6u8).flat_map(|i| [i, 0, 0, 255]).collect()
    }

    fn firsts(buf: &[u8]) -> Vec<u8> {
        buf.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn blit_places_monitor_inside_area() {
        let data = tex_2x3();
        let tex = Tex { data: &data, pitch: 8, w: 2, h: 3 };
        // 螢幕在 (10,20)，擷取範圍 (9,20) 4×3：左邊一欄、右邊一欄留黑
        let area = mon(9, 20, 4, 3);
        let mut buf = vec![99u8; 4 * 3 * 4];
        blit(&tex, DXGI_MODE_ROTATION_IDENTITY, &mon(10, 20, 2, 3), &mut buf, &area);
        assert_eq!(firsts(&buf), [99, 0, 1, 99, 99, 2, 3, 99, 99, 4, 5, 99]);
    }

    #[test]
    fn blit_rotations() {
        // 原始畫面（掃描方向）：
        //   0 1
        //   2 3
        //   4 5
        let data = tex_2x3();
        let tex = Tex { data: &data, pitch: 8, w: 2, h: 3 };
        let run = |rot, w, h| {
            let area = mon(0, 0, w, h);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            blit(&tex, rot, &area, &mut buf, &area);
            firsts(&buf)
        };
        // 順時針轉 90 度看到的桌面（3×2）
        assert_eq!(run(DXGI_MODE_ROTATION_ROTATE90, 3, 2), [4, 2, 0, 5, 3, 1]);
        assert_eq!(run(DXGI_MODE_ROTATION_ROTATE180, 2, 3), [5, 4, 3, 2, 1, 0]);
        assert_eq!(run(DXGI_MODE_ROTATION_ROTATE270, 3, 2), [1, 3, 5, 0, 2, 4]);
    }

    /// 每 16×16 區塊的平均顏色（畫面在動時，逐像素比對沒有意義）
    fn blocks(buf: &[u8], w: usize, h: usize) -> Vec<f64> {
        let (bw, bh) = (w / 16, h / 16);
        let mut out = vec![0f64; bw * bh * 3];
        for y in 0..bh * 16 {
            for x in 0..bw * 16 {
                let p = &buf[(y * w + x) * 4..];
                let b = ((y / 16) * bw + x / 16) * 3;
                for c in 0..3 {
                    out[b + c] += p[c] as f64 / 256.0;
                }
            }
        }
        out
    }

    /// 和 GDI 抓的畫面比對（每個螢幕、加上整個桌面）：
    /// 區塊平均顏色要很接近（轉錯方向、放錯位置會差很多；動畫只會差一點）。
    #[test]
    fn matches_gdi() {
        crate::capture::init_dpi_awareness();
        let mut areas = crate::capture::monitors();
        areas.push(crate::capture::virtual_rect());
        for area in areas {
            let mut d = match Dxgi::new(area) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("沒有 DXGI，略過：{e:#}");
                    return;
                }
            };
            let mut buf = vec![0u8; (area.w * area.h * 4) as usize];
            let t = std::time::Instant::now();
            let mut got = false;
            while t.elapsed() < std::time::Duration::from_millis(500) {
                got |= d.capture(&mut buf).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !got {
                eprintln!("{area:?}：畫面完全沒動，DXGI 沒有新畫面，略過");
                continue;
            }
            // 再抓一次，讓兩張盡量同時
            d.capture(&mut buf).unwrap();
            let mut g = Vec::new();
            if let Err(e) = crate::capture::Gdi::new().capture(area, &mut g) {
                eprintln!("GDI 擷取失敗，略過：{e:#}");
                return;
            }
            let (w, h) = (area.w as usize, area.h as usize);
            let (a, b) = (blocks(&buf, w, h), blocks(&g, w, h));
            let mean = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).sum::<f64>() / a.len() as f64;
            let rot: Vec<_> = d.outputs.iter().map(|o| o.rotation.0).collect();
            eprintln!("{area:?}：區塊平均差 {mean:.2}（0~256），旋轉 {rot:?}");
            assert!(mean < 25.0, "{area:?}：DXGI 和 GDI 差太多（{mean:.2}）");
        }
    }
}


