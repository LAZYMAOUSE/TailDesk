//! TailDesk 共用通訊協定。
//!
//! 傳輸層：WebSocket（跑在 Tailscale / WireGuard 加密通道之上）。
//!
//! * Client → Host：JSON 文字訊息（[`ClientMsg`]），網頁與原生客戶端共用。
//! * Host → Client：
//!   * JSON 文字訊息（[`HostMsg`]）：握手、解析度變更、錯誤。
//!   * 二進位訊息：畫面更新（髒區塊 JPEG），格式見 [`encode_frame`]。
//!
//! 流量控制：Client 每處理完一個二進位畫面就回傳 `{"t":"ack"}`，
//! Host 最多只會有 [`MAX_IN_FLIGHT`] 個未確認的畫面，避免網路慢時延遲越積越多。

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 47300;
/// 2：支援剪貼簿（見 crates/clip）
/// 3：支援 `visibility`（看不到畫面時暫停傳送）
/// 4：支援 H.264 畫面（客戶端在 `auth` 的 `codecs` 裡說它能解才會用）
pub const PROTOCOL_VERSION: u32 = 4;
pub const MAX_IN_FLIGHT: u32 = 2;

/// 二進位訊息類型：畫面更新（JPEG 區塊）
pub const BIN_FRAME: u8 = 1;
/// 二進位訊息類型：畫面更新（H.264）
pub const BIN_H264: u8 = 3;
/// `auth` 的 `codecs` 裡代表 H.264 的名稱
pub const CODEC_H264: &str = "h264";

/// Client → Host
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// 驗證密碼（Tailscale 已提供端對端加密）
    Auth {
        password: String,
        /// 客戶端能解的畫面格式（例如 ["h264"]）；JPEG 一定支援，不用列。舊版主機會忽略這個欄位
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        codecs: Vec<String>,
    },
    /// 已處理完一個畫面
    Ack,
    /// 要求完整重送畫面
    Refresh,
    /// 調整畫質（1-100）與每秒張數
    Config {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<u8>,
    },
    /// 滑鼠移動到遠端畫面絕對座標（像素）
    Move { x: i32, y: i32 },
    /// 滑鼠按鍵：0=左 1=右 2=中
    Button { b: u8, down: bool },
    /// 滾輪：120 = 一格。dy > 0 往上，dx > 0 往右
    Wheel { dx: i32, dy: i32 },
    /// 實體按鍵，code 使用 W3C KeyboardEvent.code 名稱（如 "KeyA"、"Enter"、"ControlLeft"）
    Key { code: String, down: bool },
    /// 直接輸入 Unicode 文字（支援中文輸入法）
    Text { s: String },
    /// 放開所有按住的鍵與滑鼠鍵
    ReleaseAll,
    /// 送出 Ctrl+Alt+Del（需 Host 以服務模式執行）
    CtrlAltDel,
    /// 切換螢幕：index 對應 Monitors.list；-1 = 全部螢幕
    SelectMonitor { index: i32 },
    /// 控制端看不到畫面（最小化、切到背景）時送 hidden=true，主機暫停傳送畫面；
    /// 看得到時送 hidden=false，主機重送整張並恢復。舊版主機不認得，會直接忽略。
    Visibility { hidden: bool },
}

/// Host → Client
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum HostMsg {
    Hello { name: String, version: u32 },
    AuthOk { w: u32, h: u32 },
    AuthFail { msg: String },
    Size { w: u32, h: u32 },
    /// 螢幕清單（由左到右排序）與目前選擇（-1 = 全部）
    Monitors { list: Vec<MonitorInfo>, current: i32 },
    /// 電腦游標的形狀改變。id = 游標代碼；data = RGBA 像素（base64），同一個 id 只在第一次附上
    Cursor { id: i64, w: u32, h: u32, hx: i32, hy: i32, data: Option<String> },
    Error { msg: String },
}

/// 一個螢幕在 Windows 虛擬桌面中的位置（實體像素）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorInfo {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// 把使用者輸入的主機位址整理成 `host:port`（沒寫埠號就補預設埠）
pub fn normalize_addr(addr: &str) -> String {
    let mut a = addr.trim();
    for p in ["http://", "https://", "ws://", "wss://"] {
        if let Some(rest) = a.strip_prefix(p) {
            a = rest;
        }
    }
    let a = a.split('/').next().unwrap_or("");
    if a.is_empty() {
        return String::new();
    }
    if a.starts_with('[') {
        return if a.contains("]:") { a.to_string() } else { format!("{a}:{DEFAULT_PORT}") };
    }
    match a.matches(':').count() {
        0 => format!("{a}:{DEFAULT_PORT}"),
        1 => a.to_string(),
        _ => format!("[{a}]:{DEFAULT_PORT}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// 一個畫面更新：游標位置 + 若干 JPEG 區塊
#[derive(Debug, Clone, Default)]
pub struct Frame<'a> {
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub rects: Vec<(Rect, &'a [u8])>,
}

/// 二進位畫面格式（little-endian）：
///
/// ```text
/// u8  type = BIN_FRAME
/// i32 cursor_x
/// i32 cursor_y
/// u16 rect_count
/// 重複 rect_count 次：
///   u16 x, u16 y, u16 w, u16 h, u32 jpeg_len, [jpeg_len] jpeg bytes
/// ```
pub fn encode_frame(cursor: (i32, i32), rects: &[(Rect, Vec<u8>)]) -> Vec<u8> {
    let total: usize = rects.iter().map(|(_, d)| d.len() + 12).sum::<usize>() + 11;
    let mut out = Vec::with_capacity(total);
    out.push(BIN_FRAME);
    out.extend_from_slice(&cursor.0.to_le_bytes());
    out.extend_from_slice(&cursor.1.to_le_bytes());
    out.extend_from_slice(&(rects.len() as u16).to_le_bytes());
    for (r, data) in rects {
        for v in [r.x, r.y, r.w, r.h] {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        }
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

/// H.264 畫面：
///
/// ```text
/// u8  type = BIN_H264
/// i32 cursor_x
/// i32 cursor_y
/// u16 w, u16 h     畫面實際大小（編碼時可能補成偶數，解碼後裁掉）
/// u8  flags        bit0 = 關鍵幀
/// [..] Annex B 資料（SPS / PPS / 畫面）
/// ```
pub fn encode_h264(cursor: (i32, i32), w: u32, h: u32, key: bool, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 14);
    out.push(BIN_H264);
    out.extend_from_slice(&cursor.0.to_le_bytes());
    out.extend_from_slice(&cursor.1.to_le_bytes());
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(key as u8);
    out.extend_from_slice(data);
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct H264Frame<'a> {
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub w: u32,
    pub h: u32,
    pub key: bool,
    pub data: &'a [u8],
}

pub fn parse_h264(buf: &[u8]) -> Option<H264Frame<'_>> {
    let mut p = Reader { buf, pos: 0 };
    if p.u8()? != BIN_H264 {
        return None;
    }
    let cursor_x = p.i32()?;
    let cursor_y = p.i32()?;
    let w = p.u16()? as u32;
    let h = p.u16()? as u32;
    let key = p.u8()? & 1 != 0;
    Some(H264Frame { cursor_x, cursor_y, w, h, key, data: &buf[p.pos..] })
}

pub fn parse_frame(buf: &[u8]) -> Option<Frame<'_>> {
    let mut p = Reader { buf, pos: 0 };
    if p.u8()? != BIN_FRAME {
        return None;
    }
    let cursor_x = p.i32()?;
    let cursor_y = p.i32()?;
    let n = p.u16()? as usize;
    let mut rects = Vec::with_capacity(n);
    for _ in 0..n {
        let x = p.u16()? as u32;
        let y = p.u16()? as u32;
        let w = p.u16()? as u32;
        let h = p.u16()? as u32;
        let len = p.u32()? as usize;
        let data = p.bytes(len)?;
        rects.push((Rect { x, y, w, h }, data));
    }
    Some(Frame { cursor_x, cursor_y, rects })
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.buf.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.bytes(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let rects = vec![
            (Rect { x: 0, y: 64, w: 128, h: 64 }, vec![1, 2, 3]),
            (Rect { x: 1920, y: 1016, w: 64, h: 64 }, vec![9; 1000]),
        ];
        let buf = encode_frame((-5, 700), &rects);
        let f = parse_frame(&buf).unwrap();
        assert_eq!((f.cursor_x, f.cursor_y), (-5, 700));
        assert_eq!(f.rects.len(), 2);
        assert_eq!(f.rects[1].0, rects[1].0);
        assert_eq!(f.rects[1].1, &rects[1].1[..]);
        assert!(parse_frame(&buf[..buf.len() - 1]).is_none());
    }

    #[test]
    fn addr() {
        assert_eq!(normalize_addr("100.64.1.2"), "100.64.1.2:47300");
        assert_eq!(normalize_addr(" http://my-pc:9000/ "), "my-pc:9000");
        assert_eq!(normalize_addr("fd7a:115c:a1e0::1"), "[fd7a:115c:a1e0::1]:47300");
        assert_eq!(normalize_addr("[::1]:5"), "[::1]:5");
    }

    #[test]
    fn json_shape() {
        let m = ClientMsg::Key { code: "KeyA".into(), down: true };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"key","code":"KeyA","down":true}"#);
        let m: ClientMsg = serde_json::from_str(r#"{"t":"config","quality":50}"#).unwrap();
        assert_eq!(m, ClientMsg::Config { quality: Some(50), fps: None });
        let m: ClientMsg = serde_json::from_str(r#"{"t":"release_all"}"#).unwrap();
        assert_eq!(m, ClientMsg::ReleaseAll);
    }

    #[test]
    fn h264_frame_roundtrip() {
        let buf = encode_h264((-3, 900), 2561, 1440, true, &[0, 0, 0, 1, 0x67]);
        let f = parse_h264(&buf).unwrap();
        assert_eq!(f, H264Frame { cursor_x: -3, cursor_y: 900, w: 2561, h: 1440, key: true, data: &[0, 0, 0, 1, 0x67] });
        assert!(parse_frame(&buf).is_none(), "JPEG 的解析不能把 H.264 當成 JPEG");
        assert!(parse_h264(&buf[..10]).is_none());
        assert!(parse_h264(&encode_frame((0, 0), &[])).is_none());
    }

    /// codecs 是後加的欄位：舊版客戶端不送、舊版主機看不懂都要能用
    #[test]
    fn auth_codecs_compat() {
        let old: ClientMsg = serde_json::from_str(r#"{"t":"auth","password":"pw"}"#).unwrap();
        assert_eq!(old, ClientMsg::Auth { password: "pw".into(), codecs: vec![] });
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"t":"auth","password":"pw"}"#);
        let new = ClientMsg::Auth { password: "pw".into(), codecs: vec![CODEC_H264.into()] };
        let json = serde_json::to_string(&new).unwrap();
        assert_eq!(json, r#"{"t":"auth","password":"pw","codecs":["h264"]}"#);
        #[derive(Debug, Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum OldClientMsg {
            Auth { password: String },
        }
        let OldClientMsg::Auth { password } = serde_json::from_str(&json).unwrap();
        assert_eq!(password, "pw");
    }

    /// 網頁版直接送 JSON，格式要固定
    #[test]
    fn visibility_shape() {
        let m = ClientMsg::Visibility { hidden: true };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"visibility","hidden":true}"#);
        let m: ClientMsg = serde_json::from_str(r#"{"t":"visibility","hidden":false}"#).unwrap();
        assert_eq!(m, ClientMsg::Visibility { hidden: false });
    }

    /// 舊版主機的 ClientMsg 沒有 visibility：解析失敗，主機會跳過這則訊息（見 host 的 session.rs）
    #[test]
    fn old_host_rejects_visibility() {
        #[derive(Debug, Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        #[allow(dead_code)]
        enum OldClientMsg {
            Ack,
            Refresh,
            SelectMonitor { index: i32 },
        }
        let new = serde_json::to_string(&ClientMsg::Visibility { hidden: true }).unwrap();
        assert!(serde_json::from_str::<OldClientMsg>(&new).is_err());
        assert!(serde_json::from_str::<OldClientMsg>(r#"{"t":"refresh"}"#).is_ok());
    }

    /// 新版主機遇到之後才加的訊息也一樣：解析失敗，不能讓連線中斷
    #[test]
    fn unknown_messages_fail_to_parse() {
        for s in [r#"{"t":"from_the_future","x":1}"#, r#"{"t":"visibility"}"#, "not json"] {
            assert!(serde_json::from_str::<ClientMsg>(s).is_err(), "{s}");
        }
    }
}
