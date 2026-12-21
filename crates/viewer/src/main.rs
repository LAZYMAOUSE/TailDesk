//! TailDesk Viewer（Windows 原生控制端）
//!
//! 快捷鍵：Ctrl+Alt+Enter 切換全螢幕（不會傳到遠端）

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod keymap;
mod net;
mod update;

use eframe::egui::{self, pos2, Color32, ColorImage, Event, Key, MouseWheelUnit, PointerButton, Rect, TextureHandle, TextureOptions, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use taildesk_proto::{ClientMsg, MAX_IN_FLIGHT};

// ───────────────────────── 設定檔 ─────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct HostEntry {
    name: String,
    addr: String,
    password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct ViewerConfig {
    hosts: Vec<HostEntry>,
    quality: u8,
    fps: u8,
    auto_update: bool,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self { hosts: Vec::new(), quality: 75, fps: 30, auto_update: true }
    }
}

fn config_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("TailDesk")
        .join("viewer.json")
}

impl ViewerConfig {
    fn load() -> Self {
        std::fs::read_to_string(config_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }
    fn save(&self) {
        let p = config_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, serde_json::to_string_pretty(self).unwrap());
    }
}

// ───────────────────────── 工作階段 ─────────────────────────

struct Session {
    host: HostEntry,
    conn: net::Conn,
    remote_name: String,
    tex: Option<TextureHandle>,
    size: [usize; 2],
    cursor: (i32, i32),
    connected: bool,
    ever_connected: bool,
    status: String,
    retry_at: Option<Instant>,
    retries: u32,
    last_move: (i32, i32),
    pressed: HashSet<String>,
    wheel: Vec2,
    fullscreen: bool,
    show_bar: bool,
    monitors: usize,
    monitor: i32,
    chose_monitor: bool,
    /// 最小化期間丟掉了畫面，還原時要請主機重送整張
    stale: bool,
}

impl Session {
    fn new(host: HostEntry, ctx: &egui::Context) -> Self {
        let conn = net::spawn(host.addr.clone(), host.password.clone(), ctx.clone());
        Self {
            host,
            conn,
            remote_name: String::new(),
            tex: None,
            size: [0, 0],
            cursor: (0, 0),
            connected: false,
            ever_connected: false,
            status: "連線中…".into(),
            retry_at: None,
            retries: 0,
            last_move: (i32::MIN, i32::MIN),
            pressed: HashSet::new(),
            wheel: Vec2::ZERO,
            fullscreen: false,
            show_bar: true,
            monitors: 1,
            monitor: 0,
            chose_monitor: false,
            stale: false,
        }
    }

    fn send(&self, m: ClientMsg) {
        if self.connected {
            self.conn.send(m);
        }
    }

    fn release_all(&mut self) {
        self.pressed.clear();
        self.send(ClientMsg::ReleaseAll);
    }

    fn ensure_texture(&mut self, ctx: &egui::Context, w: u32, h: u32) {
        let size = [w as usize, h as usize];
        if self.tex.is_none() || self.size != size {
            self.tex = Some(ctx.load_texture(
                "remote-screen",
                ColorImage::filled(size, Color32::BLACK),
                TextureOptions::LINEAR,
            ));
            self.size = size;
        }
    }
}

enum Outcome {
    Stay,
    Back(String),
}

// ───────────────────────── App ─────────────────────────

struct App {
    cfg: ViewerConfig,
    form: HostEntry,
    editing: Option<usize>,
    error: String,
    session: Option<Session>,
    exe: Option<PathBuf>,
    update_rx: Option<std::sync::mpsc::Receiver<update::Status>>,
    update: Option<update::Status>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let cfg = ViewerConfig::load();
        // 開發用的 debug 版不自動更新，免得被換成正式版
        let update_rx = (cfg.auto_update && !cfg!(debug_assertions)).then(|| update::spawn(cc.egui_ctx.clone()));
        Self {
            cfg,
            form: HostEntry::default(),
            editing: None,
            error: String::new(),
            session: None,
            exe: std::env::current_exe().ok(), // 更新時會改名，所以先記住原本的路徑
            update_rx,
            update: None,
        }
    }

    /// 連線頁最下方：更新狀態與開關
    fn update_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(s) = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.update = Some(s);
        }
        ui.add_space(16.0);
        ui.separator();
        match &self.update {
            Some(update::Status::Ready(v)) => {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::from_rgb(74, 222, 128), format!("已更新到 v{v}，下次開啟時生效"));
                    if ui.button("立即重新啟動").clicked() {
                        if let Some(Ok(_)) = self.exe.as_ref().map(|e| std::process::Command::new(e).spawn()) {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                });
            }
            Some(update::Status::Manual(v)) => {
                ui.colored_label(Color32::from_rgb(250, 204, 21), format!("有新版 v{v}，但無法自動更換，請手動下載："));
                let mut url = update::PAGE; // 唯讀、可選取複製
                ui.add(egui::TextEdit::singleline(&mut url).desired_width(460.0));
            }
            None => {}
        }
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(concat!("TailDesk v", env!("CARGO_PKG_VERSION"))).weak());
            if ui.checkbox(&mut self.cfg.auto_update, "自動更新").changed() {
                self.cfg.save();
            }
        });
    }

    fn connect(&mut self, ctx: &egui::Context, host: HostEntry) {
        self.error.clear();
        let s = Session::new(host, ctx);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("TailDesk – {}", s.host.display())));
        self.session = Some(s);
    }

    fn finish(&mut self, ctx: &egui::Context, s: Session, outcome: Outcome) {
        match outcome {
            Outcome::Stay => self.session = Some(s),
            Outcome::Back(err) => {
                if s.fullscreen {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Title("TailDesk".into()));
                self.error = err;
                // drop(s) 會關閉 channel，網路執行緒隨之結束
            }
        }
    }

    fn connect_ui(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(12.0);
            ui.heading("TailDesk 遠端桌面");
            ui.label(egui::RichText::new("透過 Tailscale 直連你的電腦").weak());
            ui.add_space(12.0);

            let mut connect_to = None;
            let mut edit = None;
            if self.cfg.hosts.is_empty() {
                ui.label("尚未新增主機，請在下方新增。");
            }
            for (i, h) in self.cfg.hosts.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.add_sized([260.0, 34.0], egui::Button::new(format!("🖥  {}", h.display()))).clicked() {
                        connect_to = Some(h.clone());
                    }
                    ui.label(egui::RichText::new(taildesk_proto::normalize_addr(&h.addr)).weak());
                    if ui.small_button("✏ 編輯").clicked() {
                        edit = Some(i);
                    }
                });
            }
            if let Some(i) = edit {
                self.editing = Some(i);
                self.form = self.cfg.hosts[i].clone();
            }

            ui.add_space(16.0);
            ui.separator();
            ui.label(if self.editing.is_some() { "編輯主機" } else { "新增主機 / 快速連線" });
            egui::Grid::new("form").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("名稱");
                ui.add(egui::TextEdit::singleline(&mut self.form.name).hint_text("例：家裡電腦").desired_width(260.0));
                ui.end_row();
                ui.label("位址");
                ui.add(egui::TextEdit::singleline(&mut self.form.addr).hint_text("100.x.y.z 或 MagicDNS 名稱").desired_width(260.0));
                ui.end_row();
                ui.label("密碼");
                let r = ui.add(egui::TextEdit::singleline(&mut self.form.password).password(true).desired_width(260.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.form.addr.trim().is_empty() {
                    connect_to = Some(self.form.clone());
                }
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let valid = !self.form.addr.trim().is_empty();
                if ui.add_enabled(valid, egui::Button::new("💾 儲存")).clicked() {
                    match self.editing {
                        Some(i) => self.cfg.hosts[i] = self.form.clone(),
                        None => self.cfg.hosts.push(self.form.clone()),
                    }
                    self.cfg.save();
                    self.form = HostEntry::default();
                    self.editing = None;
                }
                if ui.add_enabled(valid, egui::Button::new("▶ 連線")).clicked() {
                    connect_to = Some(self.form.clone());
                }
                if let Some(i) = self.editing {
                    if ui.button("🗑 刪除").clicked() {
                        self.cfg.hosts.remove(i);
                        self.cfg.save();
                        self.form = HostEntry::default();
                        self.editing = None;
                    }
                    if ui.button("取消").clicked() {
                        self.form = HostEntry::default();
                        self.editing = None;
                    }
                }
            });
            if !self.error.is_empty() {
                ui.add_space(10.0);
                ui.colored_label(Color32::from_rgb(248, 113, 113), &self.error);
            }
            self.update_ui(ui);
            if let Some(h) = connect_to {
                let ctx = ui.ctx().clone();
                self.connect(&ctx, h);
            }
        });
    }
}

impl HostEntry {
    fn display(&self) -> String {
        if self.name.trim().is_empty() { self.addr.clone() } else { self.name.clone() }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let Some(mut s) = self.session.take() else {
            self.connect_ui(ui);
            return;
        };
        let outcome = session_ui(ui, &mut s, &mut self.cfg);
        self.finish(ui.ctx(), s, outcome);
    }

    /// 視窗最小化時 eframe 只會呼叫這裡、不會呼叫 `ui`，所以網路事件一律在這裡處理
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let Some(mut s) = self.session.take() else { return };
        let hidden = ctx.input(|i| i.viewport().visible()) == Some(false);
        let outcome = poll_net(ctx, &mut s, &mut self.cfg, hidden);
        self.finish(ctx, s, outcome);
    }
}

/// 連線成功後自動記住主機與密碼（新主機加入清單；既有主機更新密碼）
fn remember_host(cfg: &mut ViewerConfig, host: &HostEntry) {
    let key = taildesk_proto::normalize_addr(&host.addr);
    match cfg.hosts.iter_mut().find(|h| taildesk_proto::normalize_addr(&h.addr) == key) {
        Some(h) if h.password == host.password => return,
        Some(h) => h.password = host.password.clone(),
        None => cfg.hosts.push(host.clone()),
    }
    cfg.save();
}

/// 處理網路事件與自動重連。`hidden`（最小化）時丟掉畫面且不回 ack，主機就幾乎不再送畫面。
fn poll_net(ctx: &egui::Context, s: &mut Session, cfg: &mut ViewerConfig, hidden: bool) -> Outcome {
    if s.stale && !hidden {
        s.stale = false;
        s.send(ClientMsg::Refresh);
        for _ in 0..MAX_IN_FLIGHT {
            s.send(ClientMsg::Ack); // 補回最小化期間沒回的 ack（主機端有上限，多送無妨）
        }
    }
    while let Ok(ev) = s.conn.rx.try_recv() {
        match ev {
            net::NetEvent::Connected { name, w, h } => {
                s.connected = true;
                s.ever_connected = true;
                s.retries = 0;
                s.status.clear();
                s.remote_name = name;
                s.ensure_texture(ctx, w, h);
                s.send(ClientMsg::Config { quality: Some(cfg.quality), fps: Some(cfg.fps) });
                if s.chose_monitor {
                    s.send(ClientMsg::SelectMonitor { index: s.monitor }); // 重連後維持原本選的螢幕
                }
                remember_host(cfg, &s.host);
            }
            net::NetEvent::Monitors { count, current } => {
                s.monitors = count;
                s.monitor = current;
            }
            net::NetEvent::Size { w, h } => s.ensure_texture(ctx, w, h),
            net::NetEvent::Frame { .. } if hidden => s.stale = true,
            net::NetEvent::Frame { cursor, rects } => {
                s.cursor = cursor;
                // 畫面真的收下才回 ack，UI 來不及處理時主機會自動放慢
                s.send(ClientMsg::Ack);
                if let Some(tex) = &mut s.tex {
                    for (pos, img) in rects {
                        if pos[0] + img.resolution()[0] <= s.size[0] && pos[1] + img.resolution()[1] <= s.size[1] {
                            tex.set_partial(pos, img, TextureOptions::LINEAR);
                        }
                    }
                }
            }
            net::NetEvent::AuthFail(msg) => return Outcome::Back(format!("驗證失敗：{msg}")),
            net::NetEvent::Disconnected(msg) => {
                s.connected = false;
                s.stale = false;
                if !s.ever_connected {
                    let msg = if msg.is_empty() { "無法連線".into() } else { msg };
                    return Outcome::Back(format!("無法連線到 {}：{msg}\n請確認 Tailscale 已連線、Host 已啟動。", s.host.addr));
                }
                let delay = Duration::from_secs((1u64 << s.retries.min(3)).min(10));
                s.retries += 1;
                s.retry_at = Some(Instant::now() + delay);
                s.status = format!("連線中斷，{} 秒後重新連線…", delay.as_secs());
            }
        }
    }
    if let Some(t) = s.retry_at {
        if Instant::now() >= t {
            s.retry_at = None;
            s.status = "重新連線中…".into();
            s.conn = net::spawn(s.host.addr.clone(), s.host.password.clone(), ctx.clone());
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
    Outcome::Stay
}

fn session_ui(ui: &mut egui::Ui, s: &mut Session, cfg: &mut ViewerConfig) -> Outcome {
    let ctx = ui.ctx().clone();

    // ── 工具列 ──
    let mut outcome = Outcome::Stay;
    if s.show_bar {
        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("🖥 {}", if s.remote_name.is_empty() { s.host.display() } else { s.remote_name.clone() }));
                ui.separator();
                let mut q = cfg.quality;
                if ui.add(egui::Slider::new(&mut q, 10..=95).text("畫質")).changed() {
                    cfg.quality = q;
                }
                let mut f = cfg.fps;
                ui.add(egui::Slider::new(&mut f, 5..=60).text("FPS"));
                cfg.fps = f;
                if ui.button("套用").clicked() {
                    s.send(ClientMsg::Config { quality: Some(cfg.quality), fps: Some(cfg.fps) });
                    cfg.save();
                }
                ui.separator();
                if ui.button("Win").on_hover_text("按一下 Windows 鍵").clicked() {
                    tap_combo(s, &["MetaLeft"]);
                }
                if ui.button("Ctrl+Alt+Del").on_hover_text("需要 Host 以服務模式安裝").clicked() {
                    s.send(ClientMsg::CtrlAltDel);
                }
                if ui.button("工作管理員").clicked() {
                    tap_combo(s, &["ControlLeft", "ShiftLeft", "Escape"]);
                }
                if ui.button("📋 傳送剪貼簿文字").on_hover_text("把本機剪貼簿的文字輸入到遠端").clicked() {
                    if let Some(text) = read_clipboard_text() {
                        s.send(ClientMsg::Text { s: text });
                    }
                }
                if s.monitors > 1 {
                    let label = if s.monitor < 0 { "🖵 全部螢幕".to_string() } else { format!("🖵 螢幕 {}/{}", s.monitor + 1, s.monitors) };
                    if ui.button(label).on_hover_text("切換螢幕：1 → 2 → … → 全部").clicked() {
                        let next = if s.monitor < 0 { 0 } else if s.monitor + 1 >= s.monitors as i32 { -1 } else { s.monitor + 1 };
                        s.chose_monitor = true;
                        s.send(ClientMsg::SelectMonitor { index: next });
                    }
                }
                if ui.button("🔄").on_hover_text("重新整理畫面").clicked() {
                    s.send(ClientMsg::Refresh);
                }
                if ui.button(if s.fullscreen { "🗗 視窗" } else { "⛶ 全螢幕" }).on_hover_text("Ctrl+Alt+Enter").clicked() {
                    s.fullscreen = !s.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(s.fullscreen));
                }
                if ui.button("✕ 中斷").clicked() {
                    s.release_all();
                    outcome = Outcome::Back(String::new());
                }
            });
        });
    }
    if matches!(outcome, Outcome::Back(_)) {
        return outcome;
    }

    // ── 遠端畫面 ──
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(Color32::BLACK))
        .show(ui, |ui| {
            let avail = ui.max_rect();
            let response = ui.allocate_rect(avail, egui::Sense::click_and_drag());
            let Some(tex) = &s.tex else {
                ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, &s.status, egui::FontId::proportional(18.0), Color32::LIGHT_GRAY);
                return;
            };
            let (w, h) = (s.size[0] as f32, s.size[1] as f32);
            let scale = (avail.width() / w).min(avail.height() / h);
            let img_rect = Rect::from_center_size(avail.center(), Vec2::new(w * scale, h * scale));
            ui.painter().image(tex.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);

            let hovering = response.hovered();
            if hovering && s.connected {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
            } else if s.connected {
                // 本機游標不在畫面上時，畫出遠端游標位置
                let p = img_rect.min + Vec2::new(s.cursor.0 as f32, s.cursor.1 as f32) * scale;
                ui.painter().circle(p, 4.0, Color32::WHITE, egui::Stroke::new(1.5, Color32::BLACK));
            }
            if !s.status.is_empty() {
                ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, &s.status, egui::FontId::proportional(18.0), Color32::from_rgb(250, 204, 21));
            }

            handle_input(ui, s, img_rect, scale, hovering);
        });
    outcome
}

fn tap_combo(s: &mut Session, codes: &[&str]) {
    for c in codes {
        s.send(ClientMsg::Key { code: c.to_string(), down: true });
    }
    for c in codes.iter().rev() {
        s.send(ClientMsg::Key { code: c.to_string(), down: false });
    }
}

fn handle_input(ui: &mut egui::Ui, s: &mut Session, img_rect: Rect, scale: f32, hovering: bool) {
    if !s.connected {
        return;
    }
    let ctx = ui.ctx().clone();
    let events = ctx.input(|i| i.events.clone());
    let size = s.size;
    let to_remote = move |p: egui::Pos2| -> (i32, i32) {
        let v = (p - img_rect.min) / scale;
        (
            (v.x.round() as i32).clamp(0, size[0] as i32 - 1),
            (v.y.round() as i32).clamp(0, size[1] as i32 - 1),
        )
    };

    for ev in events {
        match ev {
            Event::PointerMoved(p) => {
                if img_rect.contains(p) {
                    let r = to_remote(p);
                    if r != s.last_move {
                        s.last_move = r;
                        s.send(ClientMsg::Move { x: r.0, y: r.1 });
                    }
                }
            }
            Event::PointerButton { pos, button, pressed, .. } => {
                let b = match button {
                    PointerButton::Primary => 0,
                    PointerButton::Secondary => 1,
                    PointerButton::Middle => 2,
                    _ => continue,
                };
                let key = format!("mouse{b}");
                if pressed {
                    if !img_rect.contains(pos) {
                        continue;
                    }
                    let r = to_remote(pos);
                    s.send(ClientMsg::Move { x: r.0, y: r.1 });
                    s.pressed.insert(key);
                    s.send(ClientMsg::Button { b, down: true });
                } else if s.pressed.remove(&key) {
                    s.send(ClientMsg::Button { b, down: false });
                }
            }
            Event::MouseWheel { unit, delta, .. } if hovering => {
                let k = match unit {
                    MouseWheelUnit::Point => 2.4,
                    MouseWheelUnit::Line => 120.0,
                    MouseWheelUnit::Page => 360.0,
                };
                s.wheel += Vec2::new(-delta.x, delta.y) * k;
                let (dx, dy) = (s.wheel.x.trunc() as i32, s.wheel.y.trunc() as i32);
                if dx != 0 || dy != 0 {
                    s.wheel -= Vec2::new(dx as f32, dy as f32);
                    s.send(ClientMsg::Wheel { dx, dy });
                }
            }
            Event::Key { key, physical_key, pressed, modifiers, .. } => {
                // 本機快捷鍵：Ctrl+Alt+Enter 全螢幕
                if pressed && key == Key::Enter && modifiers.ctrl && modifiers.alt {
                    s.fullscreen = !s.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(s.fullscreen));
                    continue;
                }
                let Some(code) = keymap::key_to_code(physical_key.unwrap_or(key)) else { continue };
                if pressed {
                    s.pressed.insert(code.clone());
                } else if !s.pressed.remove(&code) {
                    continue;
                }
                s.send(ClientMsg::Key { code, down: pressed });
            }
            Event::WindowFocused(false) => {
                if !s.pressed.is_empty() {
                    s.release_all();
                }
            }
            _ => {}
        }
    }
}

fn read_clipboard_text() -> Option<String> {
    // 用 PowerShell 讀剪貼簿，避免額外依賴
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text).to_string();
    (!text.is_empty()).then_some(text)
}

/// 載入系統的中文字型（微軟正黑體），否則中文會變方塊
fn setup_fonts(ctx: &egui::Context) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let candidates = ["msjh.ttc", "msjh.ttf", "msyh.ttc", "mingliu.ttc"];
    let Some(bytes) = candidates
        .iter()
        .find_map(|f| std::fs::read(PathBuf::from(&windir).join("Fonts").join(f)).ok())
    else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("cjk".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().push("cjk".into());
    }
    ctx.set_fonts(fonts);
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TailDesk")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")).expect("圖示格式錯誤"))
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([480.0, 320.0]),
        // Ctrl+C / Ctrl+V 等要原封不動傳到遠端
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native("TailDesk", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
