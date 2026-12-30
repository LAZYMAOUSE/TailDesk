//! 一個已連線客戶端的工作階段：驗證 → 擷取執行緒 + 輸入處理。

use crate::{capture, desktop::{self, DesktopSync}, encode, input::Injector, server::Shared, tlog};
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self as std_mpsc, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use taildesk_proto::{encode_frame, ClientMsg, HostMsg, MonitorInfo, Rect, CODEC_H264, MAX_IN_FLIGHT, PROTOCOL_VERSION};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

enum CapCmd {
    Ack,
    Refresh,
    Config { quality: Option<u8>, fps: Option<u8> },
    Visibility { hidden: bool },
}

/// 看不到畫面時多久送一次心跳（空的畫面），讓控制端知道連線還在
const HEARTBEAT: Duration = Duration::from_secs(3);

/// 自動降畫質：連續整張重傳這麼久就降，局部變動或靜止這麼久就恢復
const AUTO_QUALITY_AFTER: Duration = Duration::from_secs(1);
/// 自動降畫質時的上限
const AUTO_QUALITY_MAX: u8 = 50;

/// 一個影格屬於哪種變動
#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    /// 變動太大，整張重傳（看影片、捲動整頁）
    Full,
    /// 局部變動
    Partial,
    /// 沒有變動
    Idle,
    /// 主動要求的整張重送（剛連上、重新整理、切換螢幕）；不算變動
    Forced,
}

/// 整張重傳持續一段時間就暫時降畫質（不降 FPS），恢復後換回設定值並重送整張
#[derive(Debug, Default)]
struct AutoQuality {
    full_since: Option<Instant>,
    calm_since: Option<Instant>,
    lowered: bool,
}

impl AutoQuality {
    /// 回傳 true 代表剛恢復成設定的畫質，要重送整張（不然模糊的畫面會留著）
    fn update(&mut self, now: Instant, change: Change) -> bool {
        match change {
            Change::Forced => {}
            Change::Full => {
                self.calm_since = None;
                let since = *self.full_since.get_or_insert(now);
                if now.duration_since(since) >= AUTO_QUALITY_AFTER {
                    self.lowered = true;
                }
            }
            Change::Partial | Change::Idle => {
                self.full_since = None;
                if self.lowered {
                    let since = *self.calm_since.get_or_insert(now);
                    if now.duration_since(since) >= AUTO_QUALITY_AFTER {
                        *self = Self::default();
                        return true;
                    }
                }
            }
        }
        false
    }

    fn quality(&self, setting: u8) -> u8 {
        if self.lowered { setting.min(AUTO_QUALITY_MAX) } else { setting }
    }
}

/// 解析客戶端的文字訊息；不認得（例如更新版客戶端的新訊息）就回傳 None，由呼叫端略過
fn parse_client(text: &str) -> Option<ClientMsg> {
    serde_json::from_str(text).ok()
}

/// 輸入執行緒依序處理的工作；剪貼簿也放在這裡，後面的 Ctrl+V 才會貼到新內容
enum Input {
    Msg(ClientMsg),
    Clip(taildesk_clip::Clip),
}

fn monitors_msg(current: i32) -> Message {
    json(&HostMsg::Monitors { list: capture::monitors(), current })
}

fn json(m: &HostMsg) -> Message {
    Message::text(serde_json::to_string(m).unwrap())
}

pub async fn run(ws: WebSocketStream<TcpStream>, peer: SocketAddr, shared: Arc<Shared>) -> anyhow::Result<()> {
    let (mut sink, mut stream) = ws.split();
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
    sink.send(json(&HostMsg::Hello { name, version: PROTOCOL_VERSION })).await?;

    // ── 驗證 ──
    let first = tokio::time::timeout(Duration::from_secs(20), stream.next()).await;
    let (password, codecs) = match first {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<ClientMsg>(t.as_str()) {
            Ok(ClientMsg::Auth { password, codecs }) => (password, codecs),
            _ => anyhow::bail!("第一個訊息必須是 auth"),
        },
        _ => anyhow::bail!("等待驗證逾時"),
    };
    if shared.locked_out() {
        sink.send(json(&HostMsg::AuthFail { msg: "嘗試次數過多，請 1 分鐘後再試".into() })).await.ok();
        anyhow::bail!("鎖定中，拒絕驗證");
    }
    if !shared.check_password(&password) {
        let n = shared.record_auth(false);
        tokio::time::sleep(Duration::from_secs(n.min(5) as u64)).await;
        sink.send(json(&HostMsg::AuthFail { msg: "密碼錯誤".into() })).await.ok();
        anyhow::bail!("密碼錯誤（第 {n} 次）");
    }
    shared.record_auth(true);
    // 預設顯示主螢幕；sel = 螢幕索引（-1 = 全部），area = 目前對應的虛擬桌面範圍
    let sel = Arc::new(AtomicI32::new(capture::primary_index()));
    let first_area = capture::select_rect(sel.load(Ordering::SeqCst));
    let area = Arc::new(Mutex::new(first_area));
    sink.send(json(&HostMsg::AuthOk { w: first_area.w, h: first_area.h })).await?;
    sink.send(monitors_msg(sel.load(Ordering::SeqCst))).await?;
    let started = Instant::now();
    let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = shared.sessions.fetch_add(1, Ordering::SeqCst) + 1;
    tlog!("[{peer}] 已連線（目前 {count} 個連線）");

    // ── 啟動擷取執行緒與傳送工作 ──
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(4);
    let (cmd_tx, cmd_rx) = std_mpsc::channel::<CapCmd>();
    let (q, f) = (shared.cfg.quality, shared.cfg.fps);
    let h264 = shared.cfg.h264 && codecs.iter().any(|c| c == CODEC_H264);
    let cap_out = out_tx.clone();
    let (cap_sel, cap_area) = (sel.clone(), area.clone());
    let cap_thread = std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || capture_loop(cap_out, cmd_rx, q, f, h264, cap_sel, cap_area))?;
    let ctl_out = out_tx;

    let counter = sent.clone();
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            counter.fetch_add(m.len() as u64, Ordering::Relaxed);
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    // ── 輸入注入執行緒（每次注入前跟著切到目前的輸入桌面：UAC / 鎖定畫面也能操作） ──
    let (in_tx, in_rx) = std_mpsc::channel::<Input>();
    let in_area = area.clone();
    let input_thread = std::thread::Builder::new().name("input".into()).spawn(move || {
        let mut desk = DesktopSync::new();
        let mut injector = Injector::new();
        while let Ok(m) = in_rx.recv() {
            desk.sync();
            let m = match m {
                Input::Msg(m) => m,
                Input::Clip(c) => {
                    if let Err(e) = taildesk_clip::write(&c) {
                        tlog!("剪貼簿：{e:#}");
                    }
                    continue;
                }
            };
            if m == ClientMsg::CtrlAltDel {
                desktop::request_ctrl_alt_del();
            } else {
                let a = *in_area.lock().unwrap();
                injector.handle(&m, a);
            }
        }
        desk.sync();
        injector.release_all();
    })?;

    // ── 接收訊息 ──
    let mut clip = taildesk_clip::Assembler::default();
    let result: anyhow::Result<()> = async {
        while let Some(msg) = stream.next().await {
            let msg = msg?;
            let text = match &msg {
                Message::Text(t) => t.as_str(),
                Message::Binary(b) => {
                    match clip.push(b) {
                        Ok(Some(c)) => drop(in_tx.send(Input::Clip(c))),
                        Ok(None) => {}
                        Err(e) => tlog!("[{peer}] {e:#}"),
                    }
                    continue;
                }
                Message::Close(_) => break,
                _ => continue,
            };
            let Some(cm) = parse_client(text) else { continue };
            match cm {
                ClientMsg::Ack => {
                    let _ = cmd_tx.send(CapCmd::Ack);
                }
                ClientMsg::Refresh => {
                    let _ = cmd_tx.send(CapCmd::Refresh);
                }
                ClientMsg::Visibility { hidden } => {
                    let _ = cmd_tx.send(CapCmd::Visibility { hidden });
                }
                ClientMsg::Config { quality, fps } => {
                    let _ = cmd_tx.send(CapCmd::Config { quality, fps });
                }
                ClientMsg::SelectMonitor { index } => {
                    let n = capture::monitors().len() as i32;
                    // 只有一個螢幕時固定 0；否則 -1 = 全部，其餘夾在範圍內
                    let index = if n <= 1 { 0 } else if index < 0 { -1 } else { index.min(n - 1) };
                    sel.store(index, Ordering::SeqCst);
                    let _ = ctl_out.send(monitors_msg(index)).await;
                }
                ClientMsg::Auth { .. } => {}
                other => {
                    let _ = in_tx.send(Input::Msg(other));
                }
            }
            if writer.is_finished() {
                break;
            }
        }
        Ok(())
    }
    .await;

    drop(in_tx); // 輸入執行緒會放開所有按鍵後結束
    drop(cmd_tx); // 擷取執行緒會因 channel 關閉而結束
    drop(ctl_out);
    writer.abort();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = input_thread.join();
        let _ = cap_thread.join();
    })
    .await;
    let count = shared.sessions.fetch_sub(1, Ordering::SeqCst) - 1;
    tlog!("[{peer}] 已中斷（目前 {count} 個連線）：{}", usage_text(started.elapsed(), sent.load(Ordering::Relaxed)));
    result
}

/// 擷取迴圈（獨立執行緒）：擷取 → 比對 → 編碼 → 送出；以 ack credit 做流量控制
fn capture_loop(
    out: mpsc::Sender<Message>,
    cmds: std_mpsc::Receiver<CapCmd>,
    mut quality: u8,
    mut fps: u8,
    h264: bool,
    sel: Arc<AtomicI32>,
    area: Arc<Mutex<MonitorInfo>>,
) {
    let mut cap = capture::Capturer::new();
    let mut desk = DesktopSync::new();
    let mut prev: Vec<u8> = Vec::new();
    let mut prev_area: Option<MonitorInfo> = None;
    let mut credits = MAX_IN_FLIGHT;
    let mut last_cursor = (i32::MIN, i32::MIN);
    let mut last_change = Instant::now();
    let mut waiting_since: Option<Instant> = None;
    let mut scratch = Vec::new();
    let mut fail_logged = false;
    let mut cur_id: i64 = -1;
    let mut sent_shapes = std::collections::HashSet::<i64>::new();
    let mut hidden = false;
    let mut last_beat = Instant::now();
    let mut auto = AutoQuality::default();
    let mut video = crate::video::Video::new(h264);

    'outer: loop {
        let tick = Instant::now();

        // 處理指令；沒有 credit 時阻塞等待 ack
        loop {
            let r = if credits > 0 {
                match cmds.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break 'outer,
                }
            } else {
                match cmds.recv_timeout(Duration::from_millis(200)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => {
                        // 客戶端很久沒回 ack：重置，避免永久卡住
                        let since = *waiting_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > Duration::from_secs(3) {
                            credits = 1;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break 'outer,
                }
            };
            match r {
                Some(CapCmd::Ack) => credits = (credits + 1).min(MAX_IN_FLIGHT),
                Some(CapCmd::Refresh) => prev.clear(),
                Some(CapCmd::Visibility { hidden: h }) => {
                    if hidden && !h {
                        prev.clear(); // 看得到了：重送整張
                    }
                    hidden = h;
                }
                Some(CapCmd::Config { quality: q, fps: f }) => {
                    if let Some(q) = q {
                        quality = q.clamp(10, 95);
                        prev.clear();
                    }
                    if let Some(f) = f {
                        fps = f.clamp(1, 60);
                    }
                }
                None => break,
            }
        }
        waiting_since = None;

        // 控制端看不到畫面：不擷取也不送畫面，只定時送空的畫面當心跳
        if hidden {
            if last_beat.elapsed() >= HEARTBEAT {
                if out.blocking_send(Message::binary(encode_frame(last_cursor, &[]))).is_err() {
                    break;
                }
                credits -= 1;
                last_beat = Instant::now();
            }
            match cmds.recv_timeout(Duration::from_millis(250)) {
                Ok(CapCmd::Visibility { hidden: false }) => {
                    hidden = false;
                    prev.clear();
                }
                Ok(CapCmd::Ack) => credits = (credits + 1).min(MAX_IN_FLIGHT),
                Ok(CapCmd::Config { quality: q, fps: f }) => {
                    quality = q.map_or(quality, |q| q.clamp(10, 95));
                    fps = f.map_or(fps, |f| f.clamp(1, 60));
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }

        // 使用者看到的桌面換了（例如跳出 UAC、鎖定畫面）：跟過去並重送整張
        if desk.sync() {
            cap = capture::Capturer::new();
            prev.clear();
        }

        let rect = capture::select_rect(sel.load(Ordering::SeqCst));
        *area.lock().unwrap() = rect;
        if let Err(e) = cap.capture(rect) {
            if !fail_logged {
                tlog!("擷取失敗：{e:#}");
                fail_logged = true;
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        fail_logged = false;

        let (w, h) = (cap.w, cap.h);
        // 切換螢幕或解析度改變：通知客戶端並重送整張
        if prev_area != Some(rect) {
            if out.blocking_send(json(&HostMsg::Size { w, h })).is_err() {
                break;
            }
            prev.clear();
            prev_area = Some(rect);
        }

        // 游標形狀改變：送出新圖案（同一個形狀只傳一次，客戶端會快取）
        let id = crate::cursor::current();
        if id != cur_id {
            cur_id = id;
            let msg = if id == 0 {
                HostMsg::Cursor { id: 0, w: 0, h: 0, hx: 0, hy: 0, data: None }
            } else if let Some(s) = crate::cursor::shape(id) {
                let data = sent_shapes.insert(id).then(|| crate::cursor::base64(&s.rgba));
                HostMsg::Cursor { id, w: s.w, h: s.h, hx: s.hx, hy: s.hy, data }
            } else {
                HostMsg::Cursor { id: -1, w: 0, h: 0, hx: 0, hy: 0, data: None }
            };
            if out.blocking_send(json(&msg)).is_err() {
                break;
            }
        }

        let forced = prev.is_empty();
        let mut rects = encode::dirty_rects(&prev, &cap.buf, w as usize, h as usize);
        let use_video = video.active(w, h);
        let (gx, gy) = capture::cursor_pos();
        let cursor = (gx - rect.x, gy - rect.y);

        let change = match rects.as_slice() {
            _ if forced => Change::Forced,
            [] => Change::Idle,
            [r] if r.w == w && r.h == h => Change::Full,
            _ => Change::Partial,
        };
        // 自動降畫質只用在 JPEG；H.264 由編碼器自己控制位元率
        if !use_video && auto.update(Instant::now(), change) {
            prev.clear(); // 換回設定的畫質，下一張整張重送
        }

        if rects.is_empty() && cursor == last_cursor {
            // 硬體編碼器晚到的輸出
            if let Some(frame) = use_video.then(|| video.poll((w, h), cursor)).flatten() {
                if out.blocking_send(Message::binary(frame)).is_err() {
                    break;
                }
                credits -= 1;
                last_beat = Instant::now();
            }
            // 畫面靜止超過 1 秒就降到約 10fps 檢查，省 CPU
            let idle = last_change.elapsed() > Duration::from_secs(1);
            let interval = if idle { Duration::from_millis(100) } else { frame_interval(fps) };
            sleep_until(tick + interval);
            continue;
        }
        if !rects.is_empty() {
            last_change = Instant::now();
        }

        let mut frame = None;
        if use_video && !rects.is_empty() {
            frame = video.encode(&cap.buf, (w, h), fps, quality, forced, cursor);
            if frame.is_none() {
                // H.264 失敗：改送整張 JPEG，客戶端上一張 H.264 畫面可能不完整
                rects = vec![Rect { x: 0, y: 0, w, h }];
            }
        }
        let frame = frame.unwrap_or_else(|| {
            let mut encoded = Vec::with_capacity(rects.len());
            for r in rects {
                match encode::encode_rect(&cap.buf, w as usize, r, auto.quality(quality), &mut scratch) {
                    Ok(d) => encoded.push((r, d)),
                    Err(e) => tlog!("JPEG 編碼失敗：{e}"),
                }
            }
            encode_frame(cursor, &encoded)
        });
        if out.blocking_send(Message::binary(frame)).is_err() {
            break;
        }
        credits -= 1;
        last_beat = Instant::now();
        last_cursor = cursor;
        // 交換緩衝區：下一次擷取直接寫進舊的 prev，省一次複製
        std::mem::swap(&mut prev, &mut cap.buf);

        sleep_until(tick + frame_interval(fps));
    }
}

/// 「連線 12 分鐘，傳送 345.6 MB」
fn usage_text(time: Duration, bytes: u64) -> String {
    let mins = time.as_secs() / 60;
    let time = if mins == 0 { format!("{} 秒", time.as_secs()) } else { format!("{mins} 分鐘") };
    format!("連線 {time}，傳送 {:.1} MB", bytes as f64 / 1e6)
}

fn frame_interval(fps: u8) -> Duration {
    Duration::from_micros(1_000_000 / fps.max(1) as u64)
}

fn sleep_until(t: Instant) {
    let now = Instant::now();
    if t > now {
        std::thread::sleep(t - now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn auto_quality_lowers_after_one_second_of_full_frames() {
        let t0 = Instant::now();
        let mut a = AutoQuality::default();
        // 30fps 連續整張重傳：滿 1 秒才降
        for ms in (0..1000).step_by(33) {
            assert!(!a.update(at(t0, ms), Change::Full));
            assert_eq!(a.quality(60), 60, "{ms} ms 還不該降");
        }
        a.update(at(t0, 1000), Change::Full);
        assert_eq!(a.quality(60), 50);
        assert_eq!(a.quality(40), 40, "設定本來就比較低時不變");
        assert_eq!(a.quality(95), 50);
    }

    #[test]
    fn auto_quality_needs_continuous_full_frames() {
        let t0 = Instant::now();
        let mut a = AutoQuality::default();
        a.update(at(t0, 0), Change::Full);
        a.update(at(t0, 600), Change::Partial); // 中斷就重新計時
        a.update(at(t0, 700), Change::Full);
        a.update(at(t0, 1500), Change::Full);
        assert_eq!(a.quality(60), 60);
        a.update(at(t0, 1700), Change::Full);
        assert_eq!(a.quality(60), 50);
    }

    #[test]
    fn auto_quality_restores_after_one_calm_second() {
        let t0 = Instant::now();
        let mut a = AutoQuality::default();
        a.update(at(t0, 0), Change::Full);
        a.update(at(t0, 1000), Change::Full);
        assert_eq!(a.quality(60), 50);
        // 局部變動或靜止不到 1 秒：維持
        assert!(!a.update(at(t0, 1100), Change::Partial));
        assert!(!a.update(at(t0, 1500), Change::Idle));
        assert_eq!(a.quality(60), 50);
        // 又整張重傳：重新計算
        assert!(!a.update(at(t0, 1600), Change::Full));
        assert!(!a.update(at(t0, 1700), Change::Idle));
        assert!(!a.update(at(t0, 2600), Change::Partial));
        // 滿 1 秒：恢復並要求重送整張
        assert!(a.update(at(t0, 2700), Change::Idle));
        assert_eq!(a.quality(60), 60);
        // 恢復時的整張重送不算變動，不會又被降下去
        for ms in (2700..5000).step_by(33) {
            assert!(!a.update(at(t0, ms), Change::Forced));
        }
        assert_eq!(a.quality(60), 60);
    }

    #[test]
    fn ignores_unknown_client_messages() {
        assert_eq!(parse_client(r#"{"t":"visibility","hidden":true}"#), Some(ClientMsg::Visibility { hidden: true }));
        assert_eq!(parse_client(r#"{"t":"from_the_future"}"#), None);
        assert_eq!(parse_client("{"), None);
    }

    #[test]
    fn usage_log_text() {
        assert_eq!(usage_text(Duration::from_secs(42), 1_234_567), "連線 42 秒，傳送 1.2 MB");
        assert_eq!(usage_text(Duration::from_secs(3725), 2_500_000_000), "連線 62 分鐘，傳送 2500.0 MB");
    }
}
