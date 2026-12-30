//! Media Foundation 的 H.264 編碼器（MFT）與解碼器。

use crate::color::{bgra_to_nv12, nv12_to_rgba};
use anyhow::{bail, ensure, Context, Result};
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{REGDB_E_CLASSNOTREG, VARIANT_TRUE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

/// 硬體編碼器（非同步 MFT）等輸出的最長時間
const ASYNC_WAIT: Duration = Duration::from_millis(250);

fn init() -> Result<()> {
    // 這個執行緒若已經是 STA，會回傳 RPC_E_CHANGED_MODE；Media Foundation 一樣能用
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| format!("{e}")))
        .clone()
        .map_err(|e| anyhow::anyhow!("Media Foundation 無法啟動：{e}"))
}

fn pack(hi: u32, lo: u32) -> u64 {
    (hi as u64) << 32 | lo as u64
}

fn var_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

fn var_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if v { VARIANT_TRUE } else { Default::default() };
    }
    var
}

/// 設定編碼參數；不支援的參數就略過（各家編碼器支援的不一樣）
fn set_codec(api: Option<&ICodecAPI>, key: &GUID, value: VARIANT) {
    if let Some(api) = api {
        unsafe {
            let _ = api.SetValue(key, &value);
        }
    }
}

/// 色彩資訊（BT.709、16–235），編碼器會寫進串流，解碼端照著還原
fn set_color(t: &IMFMediaType) {
    unsafe {
        let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    }
}

fn video_type(subtype: &GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        set_color(&t);
        Ok(t)
    }
}

fn new_sample(data_len: usize, fill: impl FnOnce(&mut [u8])) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateMemoryBuffer(data_len as u32)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        fill(std::slice::from_raw_parts_mut(p, data_len));
        buf.Unlock()?;
        buf.SetCurrentLength(data_len as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        Ok(s)
    }
}

fn copy_out(sample: &IMFSample, out: &mut Vec<u8>) -> Result<()> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        out.extend_from_slice(std::slice::from_raw_parts(p, len as usize));
        buf.Unlock()?;
        Ok(())
    }
}

enum Pulled {
    Data,
    NeedInput,
    StreamChange,
}

/// 從 MFT 取一次輸出；`size` 為 0 代表 MFT 自己配置輸出空間
fn pull(mft: &IMFTransform, size: u32, sink: impl FnOnce(&IMFSample) -> Result<()>) -> Result<Pulled> {
    unsafe {
        let mine = if size == 0 { None } else { Some(new_sample(size as usize, |_| {})?) };
        if let Some(s) = &mine {
            // 空的輸出緩衝：長度從 0 開始
            s.GetBufferByIndex(0)?.SetCurrentLength(0)?;
        }
        let mut db = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(mine),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = mft.ProcessOutput(0, &mut db, &mut status);
        let sample = ManuallyDrop::take(&mut db[0].pSample);
        drop(ManuallyDrop::take(&mut db[0].pEvents));
        match r {
            Ok(()) => {
                sink(&sample.context("編碼器沒有給輸出")?)?;
                Ok(Pulled::Data)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Pulled::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Pulled::StreamChange),
            Err(e) => Err(e.into()),
        }
    }
}

fn output_size(mft: &IMFTransform, fallback: u32) -> Result<u32> {
    let info = unsafe { mft.GetOutputStreamInfo(0)? };
    let provides = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32;
    Ok(if info.dwFlags & provides != 0 { 0 } else { info.cbSize.max(fallback) })
}

// ───────────────────────── 編碼 ─────────────────────────

pub struct Encoder {
    mft: IMFTransform,
    api: Option<ICodecAPI>,
    /// 硬體編碼器是非同步的：要等它通知「可以輸入」「有輸出」
    events: Option<IMFMediaEventGenerator>,
    need_input: u32,
    pending_output: u32,
    out_size: u32,
    name: String,
    hardware: bool,
    src: (usize, usize),
    size: (usize, usize),
    start: Instant,
    last_time: i64,
    frame_time: i64,
}

// MFT 是 free-threaded（MTA）物件，可以交給擷取執行緒使用
unsafe impl Send for Encoder {}

impl Encoder {
    /// 建立編碼器：`hardware` 為 true 時先試顯示卡，不行再用軟體編碼
    pub fn new(w: u32, h: u32, fps: u32, bitrate: u32, hardware: bool) -> Result<Self> {
        init()?;
        ensure!(w > 0 && h > 0 && w <= crate::MAX_SIDE && h <= crate::MAX_SIDE, "畫面大小 {w}×{h} 超過 H.264 編碼器的上限");
        let mut errors = Vec::new();
        if hardware {
            for (mft, name) in hardware_encoders().unwrap_or_default() {
                match Self::setup(mft, name.clone(), true, w, h, fps, bitrate) {
                    Ok(e) => return Ok(e),
                    Err(e) => errors.push(format!("{name}：{e:#}")),
                }
            }
        }
        let soft = unsafe { CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) };
        match soft {
            Ok(mft) => match Self::setup(mft, "Windows 軟體編碼".into(), false, w, h, fps, bitrate) {
                Ok(e) => return Ok(e),
                Err(e) => errors.push(format!("軟體編碼：{e:#}")),
            },
            Err(e) if e.code() == REGDB_E_CLASSNOTREG => errors.push("這台電腦沒有 H.264 編碼器（例如 Windows N 版）".into()),
            Err(e) => errors.push(format!("軟體編碼：{e}")),
        }
        bail!("{}", errors.join("；"))
    }

    fn setup(mft: IMFTransform, name: String, hardware: bool, w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self> {
        let (ew, eh) = ((w + 1) & !1, (h + 1) & !1);
        let fps = fps.clamp(1, 120);
        unsafe {
            let attrs = mft.GetAttributes().ok();
            let is_async = attrs.as_ref().and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).ok()).unwrap_or(0) != 0;
            if let Some(a) = &attrs {
                if is_async {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let api: Option<ICodecAPI> = mft.cast().ok();
            let api_ref = api.as_ref();
            set_codec(api_ref, &CODECAPI_AVLowLatencyMode, var_bool(true));
            set_codec(api_ref, &CODECAPI_AVEncCommonRateControlMode, var_u32(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32));
            set_codec(api_ref, &CODECAPI_AVEncCommonMeanBitRate, var_u32(bitrate));
            set_codec(api_ref, &CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0));
            // 平常不插關鍵幀（省流量）；需要時（剛連上、重新整理）主動要求
            set_codec(api_ref, &CODECAPI_AVEncMPVGOPSize, var_u32(fps * 600));

            let out = video_type(&MFVideoFormat_H264, ew, eh, fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            mft.SetOutputType(0, &out, 0).context("設定輸出格式")?;
            let inp = video_type(&MFVideoFormat_NV12, ew, eh, fps)?;
            mft.SetInputType(0, &inp, 0).context("設定輸入格式")?;

            let events = if is_async { Some(mft.cast::<IMFMediaEventGenerator>()?) } else { None };
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let out_size = output_size(&mft, ew * eh * 3 / 2)?;
            Ok(Self {
                mft,
                api,
                events,
                need_input: 0,
                pending_output: 0,
                out_size,
                name,
                hardware,
                src: (w as usize, h as usize),
                size: (ew as usize, eh as usize),
                start: Instant::now(),
                last_time: -1,
                frame_time: 10_000_000 / fps as i64,
            })
        }
    }

    /// 編碼器名稱（記在 log 裡）
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// 編一張 BGRA 畫面（每列 `stride` 位元組）。回傳 Annex B 資料；
    /// 硬體編碼器偶爾會晚一點才吐出來，這時回傳空的，之後用 `poll` 取。
    pub fn encode(&mut self, bgra: &[u8], stride: usize, key: bool) -> Result<Vec<u8>> {
        let (ew, eh) = self.size;
        let (sw, sh) = self.src;
        ensure!(bgra.len() >= stride * (sh - 1) + sw * 4, "畫面資料太短");
        let sample = new_sample(ew * eh * 3 / 2, |dst| bgra_to_nv12(bgra, stride, sw, sh, dst, ew, eh))?;
        // 時間戳要遞增；畫面沒變時不送，所以用實際經過的時間
        let t = (self.start.elapsed().as_nanos() / 100) as i64;
        let t = t.max(self.last_time + 1);
        self.last_time = t;
        let mut out = Vec::new();
        unsafe {
            sample.SetSampleTime(t)?;
            sample.SetSampleDuration(self.frame_time)?;
            if key {
                set_codec(self.api.as_ref(), &CODECAPI_AVEncVideoForceKeyFrame, var_u32(1));
            }
            if self.events.is_some() {
                // 先收掉之前還沒取的輸出，再等編碼器要輸入
                self.drain_events(&mut out, false)?;
                let deadline = Instant::now() + ASYNC_WAIT;
                while self.need_input == 0 {
                    ensure!(Instant::now() < deadline, "硬體編碼器沒有回應");
                    self.drain_events(&mut out, true)?;
                }
                self.mft.ProcessInput(0, &sample, 0)?;
                self.need_input -= 1;
                // 低延遲模式下一張進一張出；等到這張的輸出
                let deadline = Instant::now() + ASYNC_WAIT;
                let before = out.len();
                while out.len() == before && Instant::now() < deadline {
                    self.drain_events(&mut out, true)?;
                }
            } else {
                self.mft.ProcessInput(0, &sample, 0)?;
                self.drain_sync(&mut out)?;
            }
        }
        Ok(out)
    }

    /// 取出硬體編碼器晚到的輸出（沒有就回傳空的）
    pub fn poll(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.events.is_some() {
            self.drain_events(&mut out, false)?;
        }
        Ok(out)
    }

    fn drain_sync(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            match pull(&self.mft, self.out_size, |s| copy_out(s, out))? {
                Pulled::Data => {}
                Pulled::NeedInput => return Ok(()),
                Pulled::StreamChange => self.renegotiate()?,
            }
        }
    }

    /// 處理非同步編碼器的事件；`wait` 為 true 時最多等一下下
    fn drain_events(&mut self, out: &mut Vec<u8>, wait: bool) -> Result<()> {
        let Some(events) = self.events.clone() else { return Ok(()) };
        let mut waited = false;
        loop {
            let ev = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if wait && !waited {
                        std::thread::sleep(Duration::from_millis(1));
                        waited = true;
                        continue;
                    }
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            let kind = MF_EVENT_TYPE(unsafe { ev.GetType()? } as i32);
            if kind == METransformNeedInput {
                self.need_input += 1;
            } else if kind == METransformHaveOutput {
                self.pending_output += 1;
                while self.pending_output > 0 {
                    self.pending_output -= 1;
                    match pull(&self.mft, self.out_size, |s| copy_out(s, out))? {
                        Pulled::StreamChange => self.renegotiate()?,
                        Pulled::Data | Pulled::NeedInput => {}
                    }
                }
            }
        }
    }

    fn renegotiate(&mut self) -> Result<()> {
        unsafe {
            let t = self.mft.GetOutputAvailableType(0, 0)?;
            self.mft.SetOutputType(0, &t, 0)?;
        }
        self.out_size = output_size(&self.mft, (self.size.0 * self.size.1 * 3 / 2) as u32)?;
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(g) = &self.events {
                if let Ok(s) = g.cast::<IMFShutdown>() {
                    let _ = s.Shutdown();
                }
            }
        }
    }
}

/// 列出顯示卡的 H.264 硬體編碼器（排好優先順序）
fn hardware_encoders() -> Result<Vec<(IMFTransform, String)>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let mut found = Vec::new();
        for i in 0..count as usize {
            let Some(act) = std::ptr::read(list.add(i)) else { continue };
            let name = friendly_name(&act).unwrap_or_else(|| "硬體編碼器".into());
            if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                found.push((mft, name));
            }
        }
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        Ok(found)
    }
}

fn friendly_name(act: &IMFActivate) -> Option<String> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut len = 0u32;
        act.GetAllocatedString(&MF_TRANSFORM_FRIENDLY_NAME, &mut p, &mut len).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

const MF_TRANSFORM_FRIENDLY_NAME: GUID = MFT_FRIENDLY_NAME_Attribute;

// ───────────────────────── 解碼 ─────────────────────────

/// 解碼後的一張畫面（RGBA）
pub struct Picture {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub struct Decoder {
    mft: IMFTransform,
    out_size: u32,
    /// 解碼器輸出的 NV12 版面：寬、高（含對齊多出來的部分）、每列位元組
    layout: Option<(usize, usize, usize)>,
    time: i64,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self> {
        init()?;
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| if e.code() == REGDB_E_CLASSNOTREG { anyhow::anyhow!("這台電腦沒有 H.264 解碼器（例如 Windows N 版）") } else { e.into() })?;
            if let Ok(a) = mft.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            // 低延遲：收到一張就輸出一張，不囤畫面
            let api: Option<ICodecAPI> = mft.cast().ok();
            set_codec(api.as_ref(), &CODECAPI_AVLowLatencyMode, var_bool(true));
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            mft.SetInputType(0, &t, 0).context("設定解碼器輸入格式")?;
            let mut d = Self { mft, out_size: 0, layout: None, time: 0 };
            d.choose_output()?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    /// 選 NV12 輸出，並記下畫面版面
    fn choose_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            loop {
                let t = match self.mft.GetOutputAvailableType(0, i) {
                    Ok(t) => t,
                    Err(_) => bail!("解碼器不支援 NV12 輸出"),
                };
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.layout = t.GetUINT64(&MF_MT_FRAME_SIZE).ok().map(|s| {
                        let (w, h) = ((s >> 32) as usize, (s & 0xffff_ffff) as usize);
                        let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w, |s| (s as i32).unsigned_abs() as usize);
                        (w, h, stride.max(w))
                    });
                    self.out_size = output_size(&self.mft, 0)?;
                    return Ok(());
                }
                i += 1;
            }
        }
    }

    /// 解一段 Annex B 資料；回傳最新的一張畫面，只取左上 `w`×`h`（不含對齊多出來的部分）
    pub fn decode(&mut self, data: &[u8], w: usize, h: usize) -> Result<Option<Picture>> {
        if data.is_empty() {
            return Ok(None);
        }
        let sample = new_sample(data.len(), |dst| dst.copy_from_slice(data))?;
        self.time += 1;
        unsafe {
            sample.SetSampleTime(self.time * 333_333)?;
            if let Err(e) = self.mft.ProcessInput(0, &sample, 0) {
                ensure!(e.code() == MF_E_NOTACCEPTING, e);
                // 還有輸出沒取：先取完再送
                let mut last = None;
                self.drain(&mut last, w, h)?;
                self.mft.ProcessInput(0, &sample, 0)?;
                let mut more = None;
                self.drain(&mut more, w, h)?;
                return Ok(more.or(last));
            }
        }
        let mut pic = None;
        self.drain(&mut pic, w, h)?;
        Ok(pic)
    }

    fn drain(&mut self, pic: &mut Option<Picture>, w: usize, h: usize) -> Result<()> {
        loop {
            let layout = self.layout;
            let mut got = None;
            let r = pull(&self.mft, self.out_size, |s| {
                got = Some(read_nv12(s, layout, w, h)?);
                Ok(())
            })?;
            match r {
                Pulled::Data => *pic = got,
                Pulled::NeedInput => return Ok(()),
                Pulled::StreamChange => self.choose_output()?,
            }
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

fn read_nv12(sample: &IMFSample, layout: Option<(usize, usize, usize)>, w: usize, h: usize) -> Result<Picture> {
    let (lw, lh, stride) = layout.context("解碼器還不知道畫面大小")?;
    let (w, h) = (w.min(lw), h.min(lh));
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        // 有 2D 介面就用它給的真正每列長度
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let mut p = std::ptr::null_mut();
            let mut pitch = 0i32;
            b2.Lock2D(&mut p, &mut pitch)?;
            let pitch = pitch.unsigned_abs() as usize;
            let total = pitch * lh * 3 / 2;
            let rgba = nv12_to_rgba(std::slice::from_raw_parts(p, total), pitch, pitch * lh, w, h);
            b2.Unlock2D()?;
            return Ok(Picture { w, h, rgba });
        }
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        let data = std::slice::from_raw_parts(p, len as usize);
        let ok = data.len() >= stride * lh * 3 / 2;
        let rgba = ok.then(|| nv12_to_rgba(data, stride, stride * lh, w, h));
        buf.Unlock()?;
        Ok(Picture { w, h, rgba: rgba.context("解碼器輸出的大小不對")? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 測試畫面：漸層背景 + 會移動的方塊 + 細線（像文字）
    fn frame(w: usize, h: usize, t: usize) -> Vec<u8> {
        let mut f = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let in_box = (x + w - (t * 13) % w) % w < w / 5 && y > h / 3 && y < h / 2;
                let line = y % 16 == 0 && x % 64 < 48;
                let (r, g, b) = if in_box {
                    (230, 60, 40)
                } else if line {
                    (20, 20, 20)
                } else {
                    ((x * 255 / w) as u8, (y * 255 / h) as u8, 160)
                };
                f[o..o + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        f
    }

    /// 和「只做色彩轉換、不壓縮」的結果比，量的是編碼器本身的損失
    /// （4:2:0 色彩取樣讓彩色細線變糊，這部分 JPEG 也一樣，不算在內）
    fn psnr(bgra: &[u8], rgba: &[u8], w: usize, h: usize) -> f64 {
        let (ew, eh) = ((w + 1) & !1, (h + 1) & !1);
        let mut nv = vec![0u8; ew * eh * 3 / 2];
        bgra_to_nv12(bgra, w * 4, w, h, &mut nv, ew, eh);
        let reference = nv12_to_rgba(&nv, ew, ew * eh, w, h);
        let err: f64 = reference
            .chunks(4)
            .zip(rgba.chunks(4))
            .map(|(a, b)| (0..3).map(|c| (a[c] as f64 - b[c] as f64).powi(2)).sum::<f64>())
            .sum();
        let mse = err / (w * h * 3) as f64;
        10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
    }

    fn round_trip(hardware: bool, w: usize, h: usize) -> Option<String> {
        let mut enc = match Encoder::new(w as u32, h as u32, 30, crate::bitrate(w as u32, h as u32, 30, 60), hardware) {
            Ok(e) => e,
            Err(e) => {
                let msg = format!("{e:#}");
                // 測試機（Windows Server）可能沒裝 Media Foundation：略過，但要寫出來
                assert!(msg.contains("沒有 H.264 編碼器") || msg.contains("Media Foundation"), "{msg}");
                eprintln!("略過：{msg}");
                return None;
            }
        };
        let mut dec = Decoder::new().unwrap();
        let mut sizes = Vec::new();
        let mut decoded = 0;
        let mut worst = f64::MAX;
        for t in 0..12 {
            let f = frame(w, h, t);
            let mut data = enc.encode(&f, w * 4, t == 0).unwrap();
            if data.is_empty() {
                std::thread::sleep(Duration::from_millis(50));
                data = enc.poll().unwrap();
            }
            assert!(!data.is_empty(), "{}：第 {t} 張沒有輸出", enc.name());
            if t == 0 {
                let types = crate::nal_types(&data);
                assert!(types.contains(&7) && types.contains(&8) && types.contains(&5), "第一張要有 SPS/PPS/IDR：{types:?}");
                assert!(crate::codec_string(&data).unwrap().starts_with("avc1.64"));
            }
            sizes.push(data.len());
            if let Some(p) = dec.decode(&data, w, h).unwrap() {
                assert_eq!((p.w, p.h), (w, h));
                let q = psnr(&f, &p.rgba, w, h);
                assert!(q > 35.0, "{}：第 {t} 張 PSNR {q:.1}", enc.name());
                worst = worst.min(q);
                decoded += 1;
            }
        }
        assert!(decoded >= 10, "低延遲解碼應該幾乎每張都有輸出，只有 {decoded}");
        // 只有方塊移動：之後的畫面只送差異，要明顯比第一張（關鍵幀）小
        //（實際比例看編碼器：NVENC 約 1/10，CI 的軟體編碼 1280×720 約 1/4）
        let later = sizes[4..].iter().sum::<usize>() / sizes[4..].len();
        assert!(later * 2 < sizes[0], "{}：關鍵幀 {} B，之後平均 {later} B", enc.name(), sizes[0]);
        // 再要一張關鍵幀
        let data = enc.encode(&frame(w, h, 20), w * 4, true).unwrap();
        let data = if data.is_empty() { std::thread::sleep(Duration::from_millis(50)); enc.poll().unwrap() } else { data };
        assert!(crate::is_key(&data), "{}：要求的關鍵幀沒有出來", enc.name());
        Some(format!("{}（{}）{w}×{h}：關鍵幀 {} KB、之後每張約 {} B、PSNR 最低 {worst:.1} dB", enc.name(), if enc.is_hardware() { "硬體" } else { "軟體" }, sizes[0] / 1000, later))
    }

    #[test]
    fn software_round_trip() {
        if let Some(r) = round_trip(false, 640, 360) {
            eprintln!("{r}");
        }
    }

    #[test]
    fn odd_size_is_cropped() {
        // 奇數寬高：編碼時補成偶數，解碼後裁回原本大小
        if let Some(r) = round_trip(false, 333, 201) {
            eprintln!("{r}");
        }
    }

    #[test]
    fn hardware_round_trip() {
        // 有顯示卡時用硬體編碼，沒有就自動改用軟體；兩種都要能正常解碼
        if let Some(r) = round_trip(true, 1280, 720) {
            eprintln!("{r}");
        }
    }

    #[test]
    fn rejects_too_large() {
        let e = Encoder::new(5120, 1440, 30, 8_000_000, false).err().unwrap();
        assert!(format!("{e}").contains("上限"));
    }
}
