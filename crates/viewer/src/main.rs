//! TailDesk Viewer（Windows 原生控制端）
//!
//! 快捷鍵：Ctrl+Alt+Enter 切換全螢幕（不會傳到遠端）

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod extra;
mod keymap;
mod net;
mod theme;
mod update;

use eframe::egui::{self, pos2, Color32, ColorImage, Event, Key, MouseWheelUnit, PointerButton, Rect, TextureHandle, TextureOptions, Vec2};
use serde::{Deserialize, Serialize};
use theme::icon;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use taildesk_proto::{ClientMsg};
use windows_sys::Win32::Foundation::HWND;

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
    /// 釘選工具列；沒釘選時自動隱藏，滑鼠移到畫面最上緣才顯示
    pin_bar: bool,
    /// 主機支援時用 H.264 收畫面（比 JPEG 省很多流量）
    h264: bool,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self { hosts: Vec::new(), quality: 60, fps: 30, auto_update: true, pin_bar: true, h264: true }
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

/// 視窗最小尺寸：工具列會收成選單，所以可以縮得很小
const MIN_WINDOW: [f32; 2] = [200.0, 120.0];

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
    bar: AutoBar,
    /// 主機支援剪貼簿
    clip: bool,
    /// 已經處理過的本機剪貼簿編號
    clip_seq: u32,
    /// 之前的連線（自動重連前）收到的位元組
    prior_bytes: u64,
    /// 已經告訴主機的「看不到畫面」狀態；None = 這條連線還沒說過
    told_hidden: Option<bool>,
    /// 完整工具列需要的寬度；視窗比它窄就收成「☰」選單
    bar_width: f32,
    monitors: usize,
    monitor: i32,
    chose_monitor: bool,
    /// 放大倍率：1 = 剛好放進視窗
    zoom: f32,
    /// 放大後畫面左上角相對於顯示區的位移（≤ 0）
    pan: Vec2,
    /// 上一個影格的顯示區，工具列的放大按鈕以它的中心為準
    view: Rect,
    /// 已要求主機切換、還沒收到確認的螢幕
    wanted: Option<i32>,
    /// 這個視窗；同主機的其他視窗靠它的標記找到它
    hwnd: Option<HWND>,
    /// 剛開啟、還沒出現的視窗（螢幕，開啟時間）
    opening: Vec<(i32, Instant)>,
    /// 在工具列點了哪個螢幕的視窗開關，等 App 處理
    toggle_window: Option<i32>,
    /// 拖曳在另一個視窗上放開：等那邊的游標位置先送到，再送出放開（時間、按鍵）
    release_at: Option<(Instant, u8)>,
    /// 目前的遠端畫面。最小化時不能更新材質（不會重繪，更新會一直堆積），就只更新這份
    screen: ColorImage,
    /// 最小化期間畫面有更新，還原時要把 `screen` 放進材質
    stale: bool,
    /// 按了重新整理：什麼時候按的、整張畫面到了沒
    refreshing: Option<(Instant, bool)>,
    /// 這條連線要不要用 H.264
    h264: bool,
}

impl Session {
    fn new(host: HostEntry, h264: bool, ctx: &egui::Context) -> Self {
        let conn = net::spawn(host.addr.clone(), host.password.clone(), h264, ctx.clone());
        Self {
            h264,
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
            bar: AutoBar::default(),
            clip: false,
            clip_seq: 0,
            prior_bytes: 0,
            told_hidden: None,
            bar_width: 0.0,
            monitors: 1,
            monitor: 0,
            chose_monitor: false,
            zoom: 1.0,
            pan: Vec2::ZERO,
            view: Rect::NOTHING,
            wanted: None,
            hwnd: None,
            opening: Vec::new(),
            toggle_window: None,
            release_at: None,
            screen: ColorImage::filled([0, 0], Color32::BLACK),
            stale: false,
            refreshing: None,
        }
    }

    fn reconnect(&mut self, ctx: &egui::Context) {
        self.connected = false;
        self.retry_at = None;
        self.refreshing = None;
        self.release_at = None;
        self.pressed.clear();
        self.status = "重新連線中…".into();
        self.prior_bytes += self.conn.stats.lock().unwrap().bytes();
        self.told_hidden = None;
        self.conn = net::spawn(self.host.addr.clone(), self.host.password.clone(), self.h264, ctx.clone());
    }

    /// 重新整理：連線正常就請主機重送整張畫面；已經卡住的話送了也到不了，直接重新連線
    fn refresh(&mut self, ctx: &egui::Context) {
        let stuck = self.conn.stats.lock().unwrap().silent_for(Duration::from_secs(3));
        if self.retry_at.is_some() || (self.connected && stuck) {
            self.reconnect(ctx);
        } else if self.connected {
            self.send(ClientMsg::Refresh);
            self.refreshing = Some((Instant::now(), false));
        }
    }

    /// 還在等重新整理的畫面（至少顯示 0.4 秒讓人看得出有反應，最多等 15 秒）
    fn is_refreshing(&self) -> bool {
        self.refreshing.is_some_and(|(t, done)| t.elapsed() < Duration::from_millis(if done { 400 } else { 15_000 }))
    }

    fn send(&self, m: ClientMsg) {
        if self.connected {
            self.conn.send(m);
        }
    }

    fn select_monitor(&mut self, index: i32) {
        self.chose_monitor = true;
        self.monitor = index;
        self.wanted = Some(index);
        self.send(ClientMsg::SelectMonitor { index });
    }

    fn title(&self) -> String {
        let screen = match self.monitor {
            _ if self.monitors < 2 => String::new(),
            i if i < 0 => "（全部螢幕）".into(),
            i => format!("（螢幕 {}）", i + 1),
        };
        format!("TailDesk – {}{screen}", self.host.display())
    }

    /// 同一台主機的其他視窗
    fn siblings(&self) -> Vec<extra::Window> {
        self.hwnd.map(|h| extra::siblings(h, &self.host)).unwrap_or_default()
    }

    /// 開啟或關閉某個螢幕的視窗。回傳 true 代表要關的是目前這個視窗
    fn toggle_window(&mut self, monitor: i32, exe: Option<&std::path::Path>) -> bool {
        let (Some(hwnd), Some(exe)) = (self.hwnd, exe) else { return false };
        let siblings = self.siblings();
        let open: Vec<_> = siblings.iter().filter(|w| w.monitor == monitor).collect();
        if monitor == self.monitor {
            return !siblings.is_empty(); // 只剩這個視窗時不關
        }
        if !open.is_empty() {
            open.into_iter().for_each(extra::close);
        } else {
            match extra::open(exe, hwnd, &self.host, monitor, self.fullscreen) {
                Ok(()) => self.opening.push((monitor, Instant::now())),
                Err(e) => eprintln!("無法開啟視窗：{e}"),
            }
        }
        false
    }

    /// 依目前的倍率與位移排出畫面位置；回傳（畫面範圍, 每個遠端像素佔幾點）
    fn layout(&mut self, view: Rect) -> (Rect, f32) {
        let size = Vec2::new(self.size[0].max(1) as f32, self.size[1].max(1) as f32);
        let scale = (view.width() / size.x).min(view.height() / size.y) * self.zoom;
        let img = size * scale;
        let mut min = view.min;
        for (i, (v, m)) in [(view.width(), &mut min.x), (view.height(), &mut min.y)].into_iter().enumerate() {
            if img[i] <= v {
                self.pan[i] = 0.0;
                *m += (v - img[i]) / 2.0;
            } else {
                self.pan[i] = self.pan[i].clamp(v - img[i], 0.0);
                *m += self.pan[i];
            }
        }
        (Rect::from_min_size(min, img), scale)
    }

    /// 以 `at` 為中心縮放（`at` 底下的遠端位置不動）；`factor` = 0 代表回到剛好放進視窗
    fn zoom_at(&mut self, view: Rect, at: egui::Pos2, factor: f32) {
        if !view.is_positive() || self.size[0] == 0 {
            return;
        }
        let (img, scale) = self.layout(view);
        let remote = (at - img.min) / scale;
        let fit = scale / self.zoom;
        // 最大放到每個遠端像素 8 點
        self.zoom = if factor == 0.0 { 1.0 } else { (self.zoom * factor).clamp(1.0, (8.0 / fit).max(1.0)) };
        self.pan = at - view.min - remote * fit * self.zoom;
        self.layout(view);
    }

    fn release_all(&mut self) {
        self.pressed.clear();
        self.release_at = None;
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
            self.screen = ColorImage::filled(size, Color32::BLACK);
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
    hwnd: Option<HWND>,
    exe: Option<PathBuf>,
    /// 有值 = 正在檢查 / 下載更新
    update_rx: Option<std::sync::mpsc::Receiver<update::Status>>,
    update: Option<update::Status>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, extra: Option<extra::Request>) -> Self {
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let cfg = ViewerConfig::load();
        // 開發用的 debug 版不自動更新，免得被換成正式版
        let exe = std::env::current_exe().ok(); // 更新時會改名，所以先記住原本的路徑
        let update_rx = exe
            .clone()
            .filter(|_| cfg.auto_update && extra.is_none() && !cfg!(debug_assertions))
            .map(|e| update::spawn(cc.egui_ctx.clone(), e));
        let hwnd = extra::hwnd(cc);
        if let Some(h) = hwnd {
            extra::accept_forwarded(h, &cc.egui_ctx);
        }
        let session = extra.map(|r| {
            if let (Some(h), Some(screen)) = (hwnd, r.place) {
                extra::place(h, screen);
            }
            let mut s = Session::new(r.host, cfg.h264, &cc.egui_ctx);
            s.hwnd = hwnd;
            if let Some(h) = hwnd {
                extra::mark(h, &s.host, r.monitor);
            }
            s.monitor = r.monitor;
            s.chose_monitor = true;
            if r.fullscreen {
                s.fullscreen = true;
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            }
            s
        });
        Self {
            cfg,
            form: HostEntry::default(),
            editing: None,
            error: String::new(),
            session,
            hwnd,
            exe,
            update_rx,
            update: None,
        }
    }

    /// 連線頁最下方：更新狀態與開關
    fn update_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(s) => (self.update, self.update_rx) = (Some(s), None),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        ui.add_space(12.0);
        match &self.update {
            Some(update::Status::Ready(v)) => {
                ui.horizontal(|ui| {
                    ui.colored_label(theme::OK, format!("已更新到 v{v}，下次開啟時生效"));
                    if ui.add(theme::primary("立即重新啟動".into())).clicked() {
                        if let Some(Ok(_)) = self.exe.as_ref().map(|e| std::process::Command::new(e).spawn()) {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                });
            }
            Some(update::Status::Manual(v)) => {
                ui.colored_label(theme::WARN, format!("有新版 v{v}，但無法自動更換，請手動下載："));
                let mut url = update::PAGE; // 唯讀、可選取複製
                ui.add(egui::TextEdit::singleline(&mut url).desired_width(460.0));
            }
            _ => {}
        }
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(concat!("TailDesk v", env!("CARGO_PKG_VERSION"))).weak());
            if ui.checkbox(&mut self.cfg.auto_update, "自動更新").changed() {
                self.cfg.save();
            }
            if matches!(self.update, Some(update::Status::Ready(_))) {
                return; // 已換成新版，等重新啟動
            }
            let checking = self.update_rx.is_some();
            if ui.add_enabled(!checking && self.exe.is_some(), egui::Button::new(format!("{} 立即檢查更新", icon::ARROWS_CLOCKWISE))).clicked() {
                self.update = None;
                self.update_rx = self.exe.clone().map(|e| update::spawn(ui.ctx().clone(), e));
            }
            if checking {
                ui.spinner();
                ui.label("檢查中，有新版會直接下載…");
            } else {
                match &self.update {
                    Some(update::Status::Latest) => {
                        ui.colored_label(theme::OK, "已經是最新版");
                    }
                    Some(update::Status::Failed(why)) => {
                        ui.colored_label(theme::ERROR, "檢查失敗，請確認網路後再試").on_hover_text(why);
                    }
                    _ => {}
                }
            }
        });
    }

    fn connect(&mut self, ctx: &egui::Context, host: HostEntry) {
        self.error.clear();
        let mut s = Session::new(host, self.cfg.h264, ctx);
        s.hwnd = self.hwnd;
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(s.title()));
        self.session = Some(s);
    }

    fn finish(&mut self, ctx: &egui::Context, s: Session, outcome: Outcome) {
        match outcome {
            Outcome::Stay => self.session = Some(s),
            Outcome::Back(err) => {
                if let Some(h) = s.hwnd {
                    extra::unmark(h, &s.host);
                }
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
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                // 內容置中，太窄時改用捲動
                let avail = ui.available_width();
                let width = (avail - 24.0).clamp(300.0, 520.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(((avail - width) / 2.0).max(4.0));
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        self.connect_form(ui);
                    });
                });
            });
        });
    }

    fn connect_form(&mut self, ui: &mut egui::Ui) {
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((logo(ui.ctx()).id(), Vec2::splat(44.0))));
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.heading("TailDesk");
                ui.label(egui::RichText::new("透過 Tailscale 直連你的電腦").weak());
            });
        });
        ui.add_space(18.0);

        let mut connect_to = None;
        let mut edit = None;
        if self.cfg.hosts.is_empty() {
            ui.label(egui::RichText::new("還沒有電腦，在下方輸入位址就能連線。").weak());
        }
        for (i, h) in self.cfg.hosts.iter().enumerate() {
            match host_card(ui, h, self.editing == Some(i)) {
                Some(CardAction::Connect) => connect_to = Some(h.clone()),
                Some(CardAction::Edit) => edit = Some(i),
                None => {}
            }
        }
        if let Some(i) = edit {
            self.editing = Some(i);
            self.form = self.cfg.hosts[i].clone();
        }

        ui.add_space(12.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title = if self.editing.is_some() { "編輯電腦" } else { "新增電腦" };
            ui.label(egui::RichText::new(title).size(16.0).strong());
            ui.add_space(4.0);
            let field = |ui: &mut egui::Ui, label: &str, edit: egui::TextEdit<'_>| {
                ui.label(egui::RichText::new(label).small().weak());
                let r = ui.add(edit.desired_width(f32::INFINITY).margin(egui::Margin::symmetric(10, 7)));
                ui.add_space(4.0);
                r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
            };
            field(ui, "名稱（可不填）", egui::TextEdit::singleline(&mut self.form.name).hint_text("例：家裡電腦"));
            let mut enter = field(ui, "位址", egui::TextEdit::singleline(&mut self.form.addr).hint_text("100.x.y.z 或 MagicDNS 名稱"));
            enter |= field(ui, "密碼", egui::TextEdit::singleline(&mut self.form.password).password(true));
            ui.add_space(4.0);
            let valid = !self.form.addr.trim().is_empty();
            if enter && valid {
                connect_to = Some(self.form.clone());
            }
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(valid, theme::primary(format!("{} 連線", icon::PLUGS_CONNECTED))).clicked() {
                    connect_to = Some(self.form.clone());
                }
                if ui.add_enabled(valid, egui::Button::new(format!("{} 儲存", icon::FLOPPY_DISK))).clicked() {
                    match self.editing {
                        Some(i) => self.cfg.hosts[i] = self.form.clone(),
                        None => self.cfg.hosts.push(self.form.clone()),
                    }
                    self.cfg.save();
                    self.form = HostEntry::default();
                    self.editing = None;
                }
                if let Some(i) = self.editing {
                    if ui.button("取消").clicked() {
                        self.form = HostEntry::default();
                        self.editing = None;
                    }
                    let delete = egui::RichText::new(format!("{} 刪除", icon::TRASH)).color(theme::ERROR);
                    if ui.button(delete).clicked() {
                        self.cfg.hosts.remove(i);
                        self.cfg.save();
                        self.form = HostEntry::default();
                        self.editing = None;
                    }
                }
            });
        });
        if !self.error.is_empty() {
            ui.add_space(10.0);
            ui.colored_label(theme::ERROR, &self.error);
        }
        self.update_ui(ui);
        if let Some(h) = connect_to {
            let ctx = ui.ctx().clone();
            self.connect(&ctx, h);
        }
    }
}

/// 程式圖示；只載入一次
fn logo(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::unique("logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return t;
    }
    let i = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")).expect("圖示格式錯誤");
    let img = ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
    let t = ctx.load_texture("logo", img, TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)));
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

enum CardAction {
    Connect,
    Edit,
}

/// 一台電腦：點整張卡片連線，右邊的鉛筆編輯
fn host_card(ui: &mut egui::Ui, h: &HostEntry, editing: bool) -> Option<CardAction> {
    let (rect, card) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 60.0), egui::Sense::click());
    let edit_rect = Rect::from_center_size(pos2(rect.right() - 28.0, rect.center().y), Vec2::splat(32.0));
    let edit = ui.interact(edit_rect, card.id.with("edit"), egui::Sense::click()).on_hover_text("編輯");
    let hot = card.hovered() || card.has_focus();
    let border = if editing || card.has_focus() { theme::ACCENT } else { theme::BORDER };
    let bg = ui.painter();
    bg.rect(
        rect,
        12.0,
        if hot { theme::CARD_HOVER } else { theme::PANEL },
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    let tile = Rect::from_center_size(pos2(rect.left() + 32.0, rect.center().y), Vec2::splat(36.0));
    bg.rect_filled(tile, 9.0, theme::ACCENT.gamma_multiply(0.25));
    bg.text(tile.center(), egui::Align2::CENTER_CENTER, icon::DESKTOP, egui::FontId::proportional(20.0), theme::ACCENT_TEXT);
    // 文字太長時切在編輯鈕前面
    let text = bg.with_clip_rect(Rect::from_min_max(rect.min, pos2(edit_rect.left() - 8.0, rect.bottom())).intersect(ui.clip_rect()));
    let x = tile.right() + 14.0;
    text.text(pos2(x, rect.center().y - 1.0), egui::Align2::LEFT_BOTTOM, h.display(), egui::FontId::proportional(15.0), theme::TEXT);
    let addr = taildesk_proto::normalize_addr(&h.addr);
    text.text(pos2(x, rect.center().y + 3.0), egui::Align2::LEFT_TOP, addr, egui::FontId::proportional(12.0), theme::MUTED);
    let pencil = if edit.hovered() { Color32::WHITE } else { theme::MUTED };
    bg.text(edit_rect.center(), egui::Align2::CENTER_CENTER, icon::PENCIL_SIMPLE, egui::FontId::proportional(16.0), pencil);
    if edit.clicked() {
        return Some(CardAction::Edit);
    }
    card.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then_some(CardAction::Connect)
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
        sync_clipboard(ui.ctx(), &mut s); // 要在處理按鍵之前，Ctrl+V 才會貼到新內容
        let outcome = session_ui(ui, &mut s, &mut self.cfg);
        if let Some(m) = s.toggle_window.take() {
            if s.toggle_window(m, self.exe.as_deref()) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        self.finish(ui.ctx(), s, outcome);
    }

    /// 視窗最小化時 eframe 只會呼叫這裡、不會呼叫 `ui`，所以網路事件一律在這裡處理
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let Some(mut s) = self.session.take() else { return };
        let hidden = ctx.input(|i| i.viewport().minimized == Some(true) || i.viewport().visible() == Some(false));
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

/// 把一塊畫面貼到整張畫面上
fn blit(dst: &mut ColorImage, pos: [usize; 2], src: &ColorImage) {
    let ([dw, _], [w, _]) = (dst.resolution(), src.resolution());
    for (i, row) in src.pixels().chunks_exact(w.max(1)).enumerate() {
        let at = (pos[1] + i) * dw + pos[0];
        dst.pixels_mut()[at..at + w].copy_from_slice(row);
    }
}

/// 處理網路事件與自動重連。`hidden`（最小化）時照常接收，還原時立刻就是最新畫面。
fn poll_net(ctx: &egui::Context, s: &mut Session, cfg: &mut ViewerConfig, hidden: bool) -> Outcome {
    // 看不到畫面時請主機暫停傳送（舊版主機不認得會忽略，照常傳送，下面照樣收）
    if s.connected && s.told_hidden != Some(hidden) {
        s.told_hidden = Some(hidden);
        s.send(ClientMsg::Visibility { hidden });
    }
    if s.stale && !hidden {
        s.stale = false;
        if let Some(tex) = &mut s.tex {
            tex.set(s.screen.clone(), TextureOptions::LINEAR);
        }
    }
    while let Ok(ev) = s.conn.rx.try_recv() {
        match ev {
            net::NetEvent::Connected { name, w, h, clip } => {
                s.clip = clip;
                s.told_hidden = None; // 新連線，主機預設看得到
                s.connected = true;
                s.ever_connected = true;
                s.retries = 0;
                s.status.clear();
                s.remote_name = name;
                s.ensure_texture(ctx, w, h);
                s.send(ClientMsg::Config { quality: Some(cfg.quality), fps: Some(cfg.fps) });
                if s.chose_monitor {
                    s.select_monitor(s.monitor); // 重連後維持原本選的螢幕
                }
                remember_host(cfg, &s.host);
            }
            net::NetEvent::Monitors { count, current } => {
                s.monitors = count;
                match s.wanted {
                    // 還沒切過去（例如剛連上時主機先報主螢幕）；那個螢幕已經不在就照主機說的
                    Some(w) if w != current && w < count as i32 => {}
                    _ => {
                        s.wanted = None;
                        s.monitor = current;
                    }
                }
                if let Some(h) = s.hwnd {
                    extra::mark(h, &s.host, s.monitor);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(s.title()));
            }
            net::NetEvent::Size { w, h } => s.ensure_texture(ctx, w, h),
            net::NetEvent::Frame { cursor, rects } => {
                s.cursor = cursor;
                // 畫面真的收下才回 ack，UI 來不及處理時主機會自動放慢
                s.send(ClientMsg::Ack);
                let area: usize = rects.iter().map(|(_, i)| i.resolution()[0] * i.resolution()[1]).sum();
                if let Some((_, done)) = &mut s.refreshing {
                    *done |= area >= s.size[0] * s.size[1];
                }
                if let Some(tex) = &mut s.tex {
                    for (pos, img) in rects {
                        if pos[0] + img.resolution()[0] <= s.size[0] && pos[1] + img.resolution()[1] <= s.size[1] {
                            blit(&mut s.screen, pos, &img);
                            if hidden {
                                s.stale = true;
                            } else {
                                tex.set_partial(pos, img, TextureOptions::LINEAR);
                            }
                        }
                    }
                }
            }
            net::NetEvent::AuthFail(msg) => return Outcome::Back(format!("驗證失敗：{msg}")),
            net::NetEvent::Disconnected(msg) => {
                s.connected = false;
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
            s.reconnect(ctx);
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
    Outcome::Stay
}

/// 工具列按鈕：完整工具列只放圖示（說明在提示裡），選單裡圖示加文字
fn tool(ui: &mut egui::Ui, glyph: &str, text: &str, tip: &str, labels: bool) -> egui::Response {
    if labels {
        ui.add(egui::Button::new(format!("{glyph}  {text}")).min_size(Vec2::new(190.0, 0.0))).on_hover_text(tip)
    } else {
        ui.add(icon_button(glyph)).on_hover_text(format!("{text}\n{tip}"))
    }
}

fn icon_button(glyph: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(glyph).size(14.0)).min_size(Vec2::new(26.0, BAR_ROW))
}

/// 工具列的設定與按鍵；完整工具列與「選單」共用（`labels`：選單裡要顯示文字）
fn bar_tools(ui: &mut egui::Ui, s: &mut Session, cfg: &mut ViewerConfig, labels: bool) {
    // 拉動滑桿時選單要留著，點到外面才關
    let keep_open = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let quality = if labels {
        egui::Button::new(format!("{}  畫質", icon::SLIDERS_HORIZONTAL)).min_size(Vec2::new(190.0, 0.0))
    } else {
        icon_button(icon::SLIDERS_HORIZONTAL)
    };
    let (r, _) = egui::containers::menu::MenuButton::from_button(quality).config(keep_open).ui(ui, |ui| {
        ui.add(egui::Slider::new(&mut cfg.quality, 10..=95).text("畫質"));
        ui.add(egui::Slider::new(&mut cfg.fps, 5..=60).text("每秒張數"));
        ui.checkbox(&mut cfg.h264, "H.264（省流量）")
            .on_hover_text("主機也是 v0.1.21 以上才會用；關掉改用 JPEG。按「套用」後重新連線");
        if ui.add(theme::primary("套用".into())).clicked() {
            cfg.save();
            if s.h264 != cfg.h264 {
                s.h264 = cfg.h264;
                s.reconnect(ui.ctx());
            } else {
                s.send(ClientMsg::Config { quality: Some(cfg.quality), fps: Some(cfg.fps) });
            }
        }
    });
    r.on_hover_text("畫質與每秒張數");
    zoom_buttons(ui, s);
    ui.separator();
    if tool(ui, icon::WINDOWS_LOGO, "Windows 鍵", "按一下遠端的 Windows 鍵", labels).clicked() {
        tap_combo(s, &["MetaLeft"]);
    }
    if tool(ui, icon::LOCK_KEY, "Ctrl+Alt+Del", "需要 Host 以服務模式安裝", labels).clicked() {
        s.send(ClientMsg::CtrlAltDel);
    }
    if tool(ui, icon::PULSE, "工作管理員", "在遠端打開工作管理員", labels).clicked() {
        tap_combo(s, &["ControlLeft", "ShiftLeft", "Escape"]);
    }
    let tip = if s.clip || !s.connected {
        "把本機剪貼簿的文字直接打到遠端（給不能貼上的地方用）\n平常複製文字或圖片後，在遠端按 Ctrl+V 就能貼上"
    } else {
        "把本機剪貼簿的文字直接打到遠端\n遠端的 Host 版本太舊，更新後才能直接用 Ctrl+V 貼上"
    };
    if tool(ui, icon::CLIPBOARD_TEXT, "輸入剪貼簿文字", tip, labels).clicked() {
        if let Some(text) = read_clipboard_text() {
            s.send(ClientMsg::Text { s: text });
        }
    }
    if s.monitors > 1 {
        ui.separator();
        let label = if s.monitor < 0 { "全部".to_string() } else { format!("{}/{}", s.monitor + 1, s.monitors) };
        if ui.button(format!("{} {label}", icon::MONITOR)).on_hover_text("切換螢幕：1 → 2 → … → 全部").clicked() {
            let next = if s.monitor < 0 { 0 } else if s.monitor + 1 >= s.monitors as i32 { -1 } else { s.monitor + 1 };
            s.select_monitor(next);
        }
        screen_windows(ui, s);
    }
    ui.separator();
    if s.is_refreshing() {
        ui.add_sized([26.0, BAR_ROW], egui::Spinner::new().size(14.0)).on_hover_text("正在接收整張畫面…");
    } else if tool(ui, icon::ARROWS_CLOCKWISE, "重新整理", "重新整理畫面；連線卡住時會重新連線", labels).clicked() {
        s.refresh(ui.ctx());
    }
}

const NET_WIDTH: f32 = 200.0;

/// 「845 KB」「12.3 MB」「1.25 GB」
fn bytes_text(b: u64) -> String {
    let b = b as f64;
    match b {
        _ if b < 1e6 => format!("{:.0} KB", b / 1e3),
        _ if b < 1e8 => format!("{:.1} MB", b / 1e6),
        _ if b < 1e9 => format!("{:.0} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

fn speed_text(bps: f64) -> String {
    if bps >= 999_500.0 { format!("{:.1} Mbps", bps / 1e6) } else { format!("{:.0} Kbps", bps / 1e3) }
}

/// Ping 與目前的接收速度；寬度固定，數字變動時其他按鈕才不會跟著移動
fn net_label(ui: &mut egui::Ui, s: &Session) {
    let (ping, bps, total, codec) = {
        let st = s.conn.stats.lock().unwrap();
        (st.ping().filter(|_| s.connected), st.bps, s.prior_bytes + st.bytes(), st.codec)
    };
    let v = ui.visuals();
    let (text, color) = match ping.map(|p| p.as_millis()) {
        None => ("– ms".to_string(), v.weak_text_color()),
        Some(ms) => {
            let color = if ms >= 300 { v.error_fg_color } else if ms >= 120 { v.warn_fg_color } else { v.text_color() };
            (format!("{} ms · {} · {}", ms.max(1), speed_text(bps), bytes_text(total)), color)
        }
    };
    let mut tip = "Ping：送到遠端再回來的時間，越小越順（正在傳畫面時會比較高）\n速度：目前實際收到的資料量，不是網路上限；畫面沒有變動時會接近 0\n最後一個數字：這次連線累計收到的資料量（重新連線也繼續累計）".to_string();
    if !codec.is_empty() {
        tip += &format!("\n畫面格式：{codec}");
    }
    ui.add_sized([NET_WIDTH, ui.spacing().interact_size.y], egui::Label::new(egui::RichText::new(text).color(color)).truncate())
        .on_hover_text(tip);
}

/// 放大縮小：－ 倍率 ＋（按倍率回到剛好放進視窗）
fn zoom_buttons(ui: &mut egui::Ui, s: &mut Session) {
    let view = s.view;
    let (_, scale) = s.layout(view);
    let percent = (scale * ui.ctx().pixels_per_point() * 100.0).round();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if ui.add_enabled(s.zoom > 1.0, icon_button(icon::MAGNIFYING_GLASS_MINUS)).on_hover_text("縮小（Ctrl+Alt+-）").clicked() {
            s.zoom_at(view, view.center(), 1.0 / 1.25);
        }
        let label = if s.size[0] == 0 { "100%".to_string() } else { format!("{percent}%") };
        let tip = "目前倍率（遠端 1 像素 = 本機幾 %）；按一下回到剛好放進視窗（Ctrl+Alt+0）\n放大：Ctrl+Alt+滾輪、Ctrl+Alt+=\n移動：拖曳捲軸，或把滑鼠移到畫面邊緣";
        if ui.add(egui::Button::new(label).selected(s.zoom > 1.0)).on_hover_text(tip).clicked() {
            s.zoom_at(view, view.center(), 0.0);
        }
        if ui.add(icon_button(icon::MAGNIFYING_GLASS_PLUS)).on_hover_text("放大（Ctrl+Alt+=）").clicked() {
            s.zoom_at(view, view.center(), 1.25);
        }
    });
}

/// 每個螢幕一顆開關：亮著 = 有視窗正在顯示，點一下開啟 / 關閉那個視窗
fn screen_windows(ui: &mut egui::Ui, s: &mut Session) {
    let open: Vec<i32> = s.siblings().iter().map(|w| w.monitor).collect();
    s.opening.retain(|(m, t)| !open.contains(m) && t.elapsed() < Duration::from_secs(5));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.label(egui::RichText::new(icon::BROWSERS).size(14.0).color(theme::MUTED)).on_hover_text("每個螢幕各開一個視窗");
        for m in 0..s.monitors as i32 {
            let here = m == s.monitor;
            let opening = s.opening.iter().any(|(o, _)| *o == m);
            let on = here || opening || open.contains(&m);
            let tip = match (here, on) {
                (true, _) if open.is_empty() => format!("螢幕 {} 就是這個視窗", m + 1),
                (true, _) => format!("關閉這個視窗（螢幕 {}），其他視窗保留", m + 1),
                (_, true) => format!("關閉螢幕 {} 的視窗", m + 1),
                _ => format!("另開一個視窗顯示螢幕 {}", m + 1),
            };
            if ui.add(egui::Button::new(format!("{}", m + 1)).selected(on)).on_hover_text(tip).clicked() && !opening {
                s.toggle_window = Some(m);
            }
        }
    });
    // 其他視窗開關時這裡不會收到事件，定時更新按鈕狀態
    ui.ctx().request_repaint_after(Duration::from_millis(500));
}

/// 釘選、全螢幕與中斷：視窗再窄也直接看得到
fn bar_window_buttons(ui: &mut egui::Ui, s: &mut Session, cfg: &mut ViewerConfig) -> Outcome {
    let tip = if cfg.pin_bar { "取消釘選：工具列自動隱藏，滑鼠移到畫面最上緣才顯示" } else { "釘選：工具列一直顯示" };
    if ui.add(icon_button(icon::PUSH_PIN).selected(cfg.pin_bar)).on_hover_text(tip).clicked() {
        cfg.pin_bar = !cfg.pin_bar;
        cfg.save();
    }
    let full = if s.fullscreen { icon::CORNERS_IN } else { icon::CORNERS_OUT };
    if ui.add(icon_button(full)).on_hover_text("全螢幕 / 視窗（Ctrl+Alt+Enter）").clicked() {
        s.fullscreen = !s.fullscreen;
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(s.fullscreen));
    }
    if ui.add(icon_button(icon::SIGN_OUT).fill(theme::ERROR.gamma_multiply(0.22))).on_hover_text("中斷和這台電腦的連線（所有螢幕的視窗）").clicked() {
        s.release_all();
        s.siblings().iter().for_each(extra::close);
        return Outcome::Back(String::new());
    }
    Outcome::Stay
}

/// 沒釘選的工具列：滑鼠停在最上緣就顯示，離開工具列就隱藏
struct AutoBar {
    open: bool,
    /// 從什麼時候開始符合切換條件（稍等一下才切換，滑鼠只是經過時不會閃）
    since: Option<f64>,
    height: f32,
    /// 剛連上時多顯示一下，讓人知道工具列在哪裡
    first: bool,
}

impl Default for AutoBar {
    fn default() -> Self {
        Self { open: true, since: None, height: 25.0, first: true }
    }
}

impl AutoBar {
    fn update(&mut self, ctx: &egui::Context) -> bool {
        let top = ctx.content_rect().min.y;
        let (now, down) = ctx.input(|i| (i.time, i.pointer.any_down()));
        let y = ctx.pointer_hover_pos().map(|p| p.y - top);
        let want = if self.open {
            // 選單開著時不能收
            egui::Popup::is_any_open(ctx) || y.is_some_and(|y| y <= self.height + 6.0)
        } else {
            !down && y.is_some_and(|y| y <= 3.0)
        };
        if want == self.open {
            self.since = None;
            return self.open;
        }
        let wait = match (self.open, self.first) {
            (true, true) => 2.0,
            (true, false) => 0.4,
            (false, _) => 0.15,
        };
        let left = wait - (now - *self.since.get_or_insert(now));
        if left <= 0.0 {
            self.open = want;
            self.since = None;
            self.first = false;
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        self.open
    }
}

/// 工具列一列的高度；加上邊界與分隔線共 25 點
const BAR_ROW: f32 = 20.0;

fn bar_frame() -> egui::Frame {
    egui::Frame::NONE.fill(theme::PANEL).inner_margin(egui::Margin::symmetric(8, 2))
}

fn bar_row(ui: &mut egui::Ui, s: &mut Session, cfg: &mut ViewerConfig) -> Outcome {
    let mut outcome = Outcome::Stay;
    // 工具列要矮，才不會佔掉遠端畫面
    ui.spacing_mut().interact_size.y = BAR_ROW;
    ui.spacing_mut().button_padding = Vec2::new(6.0, 0.0);
    ui.style_mut().text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
    ui.style_mut().text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
    let avail = ui.available_width();
    let title = format!("{} {}", icon::DESKTOP, if s.remote_name.is_empty() { s.host.display() } else { s.remote_name.clone() });
    ui.horizontal(|ui| {
        if avail >= s.bar_width {
            ui.label(title);
            net_label(ui, s);
            ui.separator();
            bar_tools(ui, s, cfg, false);
            ui.separator();
            outcome = bar_window_buttons(ui, s, cfg);
            s.bar_width = ui.min_rect().width();
        } else {
            let keep_open = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            egui::containers::menu::MenuButton::new(format!("{} 選單", icon::LIST)).config(keep_open).ui(ui, |ui| bar_tools(ui, s, cfg, true));
            outcome = bar_window_buttons(ui, s, cfg);
            if ui.available_width() > NET_WIDTH {
                net_label(ui, s);
            }
            ui.add(egui::Label::new(title).truncate());
        }
    });
    outcome
}

fn session_ui(ui: &mut egui::Ui, s: &mut Session, cfg: &mut ViewerConfig) -> Outcome {
    // ── 工具列 ──
    let mut outcome = Outcome::Stay;
    let ctx = ui.ctx().clone();
    if cfg.pin_bar {
        s.bar.open = true; // 取消釘選時先留著，滑鼠移開才收
        s.bar.since = None;
        egui::Panel::top("bar").frame(bar_frame()).show(ui, |ui| outcome = bar_row(ui, s, cfg));
    } else if s.bar.update(&ctx) {
        // 浮在畫面上，顯示與隱藏時遠端畫面不會跟著跳動
        let screen = ctx.content_rect();
        let area = egui::Area::new(egui::Id::unique("auto-bar")).order(egui::Order::Middle).fixed_pos(screen.min);
        let shown = area.show(&ctx, |ui| {
            let frame = bar_frame();
            let margin = frame.total_margin().sum().x;
            frame.show(ui, |ui| {
                ui.set_width(screen.width() - margin);
                outcome = bar_row(ui, s, cfg);
            });
        });
        s.bar.height = shown.response.rect.height();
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
            if s.tex.is_none() {
                ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, &s.status, egui::FontId::proportional(18.0), Color32::LIGHT_GRAY);
                return;
            }
            s.view = avail;
            let (img_rect, _) = s.layout(avail);
            let bars = scroll_bars(ui, s, avail, img_rect);
            edge_pan(ui, s, avail, bars);
            let (img_rect, scale) = s.layout(avail);
            let Some(tex) = &s.tex else { return };
            ui.painter().image(tex.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            // 實際看得到、可以操作的部分（扣掉捲軸）
            let input_rect = img_rect.intersect(bars);
            paint_scroll_bars(ui, avail, img_rect);

            let hovering = response.hovered() && ui.ctx().pointer_hover_pos().is_some_and(|p| bars.contains(p));
            if hovering && s.connected {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
            } else if s.connected {
                // 本機游標不在畫面上時，畫出遠端游標位置（游標在別的螢幕或捲出畫面就不畫）
                let p = img_rect.min + Vec2::new(s.cursor.0 as f32, s.cursor.1 as f32) * scale;
                if input_rect.contains(p) {
                    ui.painter().circle(p, 4.0, Color32::WHITE, egui::Stroke::new(1.5, Color32::BLACK));
                }
            }
            if !s.status.is_empty() {
                ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, &s.status, egui::FontId::proportional(18.0), theme::WARN);
            }

            handle_input(ui, s, img_rect, input_rect, scale, hovering);
        });
    outcome
}

const BAR: f32 = 10.0;

/// 放大後可拖曳的捲軸；回傳扣掉捲軸後的顯示區
fn scroll_bars(ui: &mut egui::Ui, s: &mut Session, view: Rect, img: Rect) -> Rect {
    let mut inner = view;
    let (hbar, vbar) = (img.width() > view.width() + 0.5, img.height() > view.height() + 0.5);
    if hbar {
        inner.max.y -= BAR;
        let r = Rect::from_min_max(pos2(view.min.x, view.max.y - BAR), view.max);
        let d = ui.interact(r, ui.scope_id().with("hbar"), egui::Sense::drag()).drag_delta().x;
        s.pan.x -= d * img.width() / view.width();
    }
    if vbar {
        inner.max.x -= BAR;
        let r = Rect::from_min_max(pos2(view.max.x - BAR, view.min.y), view.max);
        let d = ui.interact(r, ui.scope_id().with("vbar"), egui::Sense::drag()).drag_delta().y;
        s.pan.y -= d * img.height() / view.height();
    }
    inner
}

fn paint_scroll_bars(ui: &egui::Ui, view: Rect, img: Rect) {
    let p = ui.painter();
    let thumb = Color32::from_rgba_unmultiplied(200, 200, 200, 150);
    if img.width() > view.width() + 0.5 {
        let track = Rect::from_min_max(pos2(view.min.x, view.max.y - BAR), view.max);
        p.rect_filled(track, 0.0, Color32::from_black_alpha(160));
        let (a, b) = ((view.min.x - img.min.x) / img.width(), (view.max.x - img.min.x) / img.width());
        let x = |f: f32| track.min.x + f * track.width();
        p.rect_filled(Rect::from_min_max(pos2(x(a), track.min.y + 2.0), pos2(x(b), track.max.y - 2.0)), 3.0, thumb);
    }
    if img.height() > view.height() + 0.5 {
        let track = Rect::from_min_max(pos2(view.max.x - BAR, view.min.y), view.max);
        p.rect_filled(track, 0.0, Color32::from_black_alpha(160));
        let (a, b) = ((view.min.y - img.min.y) / img.height(), (view.max.y - img.min.y) / img.height());
        let y = |f: f32| track.min.y + f * track.height();
        p.rect_filled(Rect::from_min_max(pos2(track.min.x + 2.0, y(a)), pos2(track.max.x - 2.0, y(b))), 3.0, thumb);
    }
}

/// 放大時滑鼠移到畫面邊緣就往那個方向捲動
fn edge_pan(ui: &egui::Ui, s: &mut Session, view: Rect, inner: Rect) {
    const EDGE: f32 = 24.0;
    const SPEED: f32 = 900.0; // 每秒幾點
    if s.zoom <= 1.0 || ui.ctx().input(|i| i.pointer.any_down()) {
        return; // 按著滑鼠時不捲，免得拖曳選取時畫面亂跑
    }
    let on_screen = |p: &egui::Pos2| inner.contains(*p) && ui.ctx().layer_id_at(*p).is_none_or(|l| l == ui.layer_id());
    let Some(p) = ui.ctx().pointer_hover_pos().filter(on_screen) else { return };
    let dt = ui.ctx().input(|i| i.stable_dt).min(0.1);
    let mut dir = Vec2::ZERO;
    if p.x < inner.min.x + EDGE { dir.x = 1.0 }
    if p.x > inner.max.x - EDGE { dir.x = -1.0 }
    if p.y < inner.min.y + EDGE { dir.y = 1.0 }
    if p.y > inner.max.y - EDGE { dir.y = -1.0 }
    if dir != Vec2::ZERO {
        let before = s.pan;
        s.pan += dir * SPEED * dt;
        s.layout(view);
        if s.pan != before {
            ui.ctx().request_repaint();
        }
    }
}

fn tap_combo(s: &mut Session, codes: &[&str]) {
    for c in codes {
        s.send(ClientMsg::Key { code: c.to_string(), down: true });
    }
    for c in codes.iter().rev() {
        s.send(ClientMsg::Key { code: c.to_string(), down: false });
    }
}

fn handle_input(ui: &mut egui::Ui, s: &mut Session, img_rect: Rect, input_rect: Rect, scale: f32, hovering: bool) {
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
    // 選單、自動隱藏的工具列等浮在畫面上的東西，點它們不能同時點到遠端
    let layer = ui.layer_id();
    let covered = |p: egui::Pos2| ctx.layer_id_at(p).is_some_and(|l| l != layer);
    let ppp = ctx.pixels_per_point();
    // 按住滑鼠拖到同主機的另一個視窗上時，把位置轉交給它（見 extra.rs）
    let drag_to_sibling = |s: &Session, p: egui::Pos2| {
        let Some(h) = s.hwnd.filter(|_| s.pressed.iter().any(|k| k.starts_with("mouse"))) else { return false };
        let (ox, oy) = extra::client_origin(h);
        extra::forward_move(h, &s.host, (ox + (p.x * ppp).round() as i32, oy + (p.y * ppp).round() as i32))
    };

    // 其他視窗拖曳過來的游標位置
    if let (Some((x, y)), Some(h)) = (extra::take_forwarded(), s.hwnd) {
        let (ox, oy) = extra::client_origin(h);
        let r = to_remote(pos2((x - ox) as f32 / ppp, (y - oy) as f32 / ppp));
        s.last_move = r;
        s.send(ClientMsg::Move { x: r.0, y: r.1 });
    }
    if let Some((at, b)) = s.release_at {
        let now = Instant::now();
        if now >= at || events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })) {
            s.release_at = None;
            s.send(ClientMsg::Button { b, down: false });
        } else {
            ctx.request_repaint_after(at - now);
        }
    }

    for ev in events {
        match ev {
            Event::PointerMoved(p) => {
                if s.pressed.is_empty() && covered(p) {
                    continue;
                }
                if input_rect.contains(p) {
                    let r = to_remote(p);
                    if r != s.last_move {
                        s.last_move = r;
                        s.send(ClientMsg::Move { x: r.0, y: r.1 });
                    }
                } else {
                    drag_to_sibling(s, p);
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
                    if !input_rect.contains(pos) || covered(pos) {
                        continue;
                    }
                    let r = to_remote(pos);
                    s.send(ClientMsg::Move { x: r.0, y: r.1 });
                    s.pressed.insert(key);
                    s.send(ClientMsg::Button { b, down: true });
                } else if s.pressed.contains(&key) {
                    let forwarded = !input_rect.contains(pos) && drag_to_sibling(s, pos);
                    s.pressed.remove(&key);
                    if forwarded {
                        let wait = Duration::from_millis(80);
                        if let Some((_, prev)) = s.release_at.replace((Instant::now() + wait, b)) {
                            s.send(ClientMsg::Button { b: prev, down: false });
                        }
                        ctx.request_repaint_after(wait);
                    } else {
                        s.send(ClientMsg::Button { b, down: false });
                    }
                }
            }
            // 本機快捷鍵：Ctrl+Alt+滾輪 放大縮小
            Event::MouseWheel { unit, delta, modifiers, .. } if hovering && modifiers.ctrl && modifiers.alt => {
                let steps = match unit {
                    MouseWheelUnit::Point => delta.y / 50.0,
                    _ => delta.y,
                };
                if let Some(p) = ctx.pointer_hover_pos() {
                    s.zoom_at(s.view, p, 1.25f32.powf(steps));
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
                // 本機快捷鍵：Ctrl+Alt+= 放大、Ctrl+Alt+- 縮小、Ctrl+Alt+0 回到剛好放進視窗
                let factor = match key {
                    Key::Equals | Key::Plus => Some(1.25),
                    Key::Minus => Some(1.0 / 1.25),
                    Key::Num0 => Some(0.0),
                    _ => None,
                };
                if let Some(f) = factor.filter(|_| modifiers.ctrl && modifiers.alt) {
                    if pressed {
                        s.zoom_at(s.view, s.view.center(), f);
                    }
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
            Event::WindowFocused(false) if !s.pressed.is_empty() => s.release_all(),
            _ => {}
        }
    }
}

fn read_clipboard_text() -> Option<String> {
    match taildesk_clip::read() {
        Ok(Some(taildesk_clip::Clip::Text(t))) => Some(t.replace("\r\n", "\n")),
        _ => None,
    }
}

/// 操作這個視窗時，把本機新複製的文字或圖片放進遠端的剪貼簿
fn sync_clipboard(ctx: &egui::Context, s: &mut Session) {
    let Some(hwnd) = s.hwnd.filter(|_| s.connected && s.clip) else { return };
    let seq = taildesk_clip::sequence();
    if seq == s.clip_seq || !ctx.input(|i| i.focused) {
        return;
    }
    if !extra::clip_sent(hwnd, &s.host, seq) {
        match taildesk_clip::read() {
            Ok(c) => c.into_iter().for_each(|c| s.conn.send_clip(c)),
            Err(_) => return ctx.request_repaint_after(Duration::from_millis(100)), // 正被其他程式使用
        }
        extra::mark_clip(hwnd, &s.host, seq);
    }
    s.clip_seq = seq;
}

/// 載入圖示字型與系統的中文字型（微軟正黑體，否則中文會變方塊），並套用外觀
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let candidates = ["msjh.ttc", "msjh.ttf", "msyh.ttc", "mingliu.ttc"];
    if let Some(bytes) = candidates.iter().find_map(|f| std::fs::read(PathBuf::from(&windir).join("Fonts").join(f)).ok()) {
        fonts.font_data.insert("cjk".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(fam).or_default().push("cjk".into());
        }
    }
    ctx.set_fonts(fonts);
    theme::apply(ctx);
}

fn main() -> eframe::Result {
    let first = std::env::args().nth(1);
    if first.as_deref() == Some(update::REMOVE_OLD_ARG) {
        update::remove_old_when_closed();
        return Ok(());
    }
    update::remove_old_now();
    let is_extra = first.as_deref() == Some(extra::ARG);
    let request = if is_extra { extra::read_request() } else { None };
    if is_extra && request.is_none() {
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TailDesk")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")).expect("圖示格式錯誤"))
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size(MIN_WINDOW),
        // Ctrl+C / Ctrl+V 等要原封不動傳到遠端
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native("TailDesk", options, Box::new(|cc| Ok(Box::new(App::new(cc, request)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 跑幾個影格，回傳遠端畫面區域（黑底）與「✖ 中斷」按鈕的範圍
    fn screen_area(ctx: &egui::Context, s: &mut Session, w: f32, h: f32) -> (Rect, Rect) {
        let mut cfg = ViewerConfig::default();
        let mut area = Rect::NOTHING;
        let mut close = Rect::NOTHING;
        for _ in 0..4 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(w, h))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                session_ui(ui, s, &mut cfg);
            });
            out.textures_delta.clear();
            for c in &out.shapes {
                if let egui::Shape::Text(t) = &c.shape {
                    if t.galley.text().starts_with(icon::SIGN_OUT) {
                        close = t.visual_bounding_rect();
                    }
                }
                if let egui::Shape::Rect(r) = &c.shape {
                    if r.fill == Color32::BLACK {
                        area = r.rect;
                    }
                }
            }
        }
        (area, close)
    }

    #[test]
    fn window_can_shrink() {
        let ctx = egui::Context::default();
        setup_fonts(&ctx);
        let mut s = Session::new(HostEntry { addr: "127.0.0.1:1".into(), ..Default::default() }, true, &ctx);
        s.remote_name = "DESKTOP-ABCDEFG".into();
        s.monitors = 2;
        let mut bad = Vec::new();
        for w in [1600.0, 1000.0, 800.0, 480.0, 320.0, MIN_WINDOW[0], 800.0, 1600.0] {
            let (a, close) = screen_area(&ctx, &mut s, w, 300.0);
            println!("視窗 {w} → 畫面區 {a:?}，中斷鈕 {close:?}，完整工具列 {}", s.bar_width);
            if (a.width() - w).abs() > 1.0 || a.top() > 25.0 || close.right() > w || !close.is_positive() {
                bad.push((w, a, close));
            }
        }
        assert!(bad.is_empty(), "畫面區沒有跟著縮放，或中斷鈕被切掉：{bad:?}");
    }

    /// 沒釘選時：移到最上緣才顯示、移開就收；畫面不跳動；點工具列不會點到遠端
    #[test]
    fn unpinned_bar_auto_hides() {
        let ctx = egui::Context::default();
        setup_fonts(&ctx);
        let mut s = Session::new(HostEntry { addr: "127.0.0.1:1".into(), ..Default::default() }, true, &ctx);
        s.ensure_texture(&ctx, 1920, 1080);
        s.connected = true;
        let mut cfg = ViewerConfig { pin_bar: false, ..Default::default() };
        let mut t = 0.0;
        // 送出事件後再跑 `secs` 秒
        let mut step = |s: &mut Session, secs: f64, mut events: Vec<Event>| {
            let end = t + secs;
            while t <= end {
                t += 0.016;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1280.0, 720.0))),
                    time: Some(t),
                    events: std::mem::take(&mut events),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    session_ui(ui, s, &mut cfg);
                })
                .textures_delta
                .clear();
                assert_eq!(s.view.height(), 720.0, "遠端畫面要用滿整個視窗、不能跳動");
            }
        };
        let moved = |x, y| vec![Event::PointerMoved(pos2(x, y))];
        let btn = |p, pressed| vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() }];
        step(&mut s, 1.0, vec![]);
        assert!(s.bar.open, "剛連上要先顯示一下");
        step(&mut s, 1.5, moved(600.0, 300.0));
        assert!(!s.bar.open, "之後自動收起");
        // 只是經過上緣不顯示，停一下才顯示
        step(&mut s, 0.05, moved(600.0, 1.0));
        step(&mut s, 0.3, moved(600.0, 100.0));
        assert!(!s.bar.open);
        step(&mut s, 0.3, moved(600.0, 1.0));
        assert!(s.bar.open);
        // 停在工具列上不收；點它不會點到遠端
        let on_bar = pos2(1270.0, 12.0);
        step(&mut s, 1.0, moved(on_bar.x, on_bar.y));
        assert!(s.bar.open);
        step(&mut s, 0.0, btn(on_bar, true));
        assert!(s.pressed.is_empty(), "點工具列不能點到遠端");
        step(&mut s, 0.0, btn(on_bar, false));
        // 移開就收；收起後同一個位置點得到遠端
        step(&mut s, 0.8, moved(600.0, 300.0));
        assert!(!s.bar.open);
        let p = pos2(600.0, 12.0);
        step(&mut s, 0.0, moved(p.x, p.y));
        step(&mut s, 0.0, btn(p, true));
        assert!(s.pressed.contains("mouse0"));
        // 按著拖到最上緣（例如把遠端視窗最大化）不會跳出來
        step(&mut s, 0.5, moved(600.0, 1.0));
        assert!(!s.bar.open);
    }

    #[test]
    fn blit_places_block() {
        let mut dst = ColorImage::filled([4, 3], Color32::BLACK);
        blit(&mut dst, [2, 1], &ColorImage::filled([2, 2], Color32::WHITE));
        let lit: Vec<usize> = (0..12).filter(|&i| dst.pixels()[i] == Color32::WHITE).collect();
        assert_eq!(lit, [6, 7, 10, 11]);
    }

    /// 連線正常時請主機重送；卡住時直接重新連線
    #[test]
    fn refresh_reconnects_when_stuck() {
        let ctx = egui::Context::default();
        let mut s = Session::new(HostEntry { addr: "127.0.0.1:1".into(), ..Default::default() }, true, &ctx);
        s.connected = true;
        s.refresh(&ctx);
        assert!(s.connected && s.is_refreshing());
        s.conn.stats = net::silent_stats(Duration::from_secs(5));
        s.refresh(&ctx);
        assert!(!s.connected && !s.is_refreshing());
        assert!(!s.conn.stats.lock().unwrap().silent_for(Duration::from_secs(3)), "要換成新的連線");
    }

    #[test]
    fn byte_units() {
        assert_eq!(bytes_text(845_000), "845 KB");
        assert_eq!(bytes_text(12_340_000), "12.3 MB");
        assert_eq!(bytes_text(345_600_000), "346 MB");
        assert_eq!(bytes_text(1_250_000_000), "1.25 GB");
    }

    #[test]
    fn speed_units() {
        assert_eq!(speed_text(0.0), "0 Kbps");
        assert_eq!(speed_text(850_000.0), "850 Kbps");
        assert_eq!(speed_text(999_900.0), "1.0 Mbps");
        assert_eq!(speed_text(12_340_000.0), "12.3 Mbps");
    }

    fn frame(ctx: &egui::Context, app: &mut App, time: f64, events: Vec<Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1280.0, 800.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.connect_ui(ui));
        out.textures_delta.clear();
        out
    }

    /// 連線頁每個主機按鈕都要能用滑鼠點
    #[test]
    fn mouse_clicks_host() {
        for hold in [1, 5, 20] {
            let ctx = egui::Context::default();
            setup_fonts(&ctx);
            let host = HostEntry { name: "pc".into(), addr: "127.0.0.1:1".into(), password: String::new() };
            let mut app = App {
                cfg: ViewerConfig { hosts: vec![host], ..Default::default() },
                form: HostEntry::default(),
                editing: None,
                error: String::new(),
                session: None,
                hwnd: None,
                exe: None,
                update_rx: None,
                update: None,
            };
            let mut t = 0.0;
            let mut step = |app: &mut App, ev: Vec<Event>| {
                t += 0.016;
                frame(&ctx, app, t, ev);
            };
            let p = pos2(640.0, 118.0);
            let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            step(&mut app, vec![]);
            for i in 0..10 {
                step(&mut app, vec![Event::PointerMoved(p + Vec2::splat(i as f32 - 9.0))]);
            }
            step(&mut app, vec![button(true)]);
            for _ in 0..hold {
                step(&mut app, vec![]);
            }
            step(&mut app, vec![button(false)]);
            step(&mut app, vec![]);
            assert!(app.session.is_some(), "按住 {hold} 個影格後放開，沒有連線");
        }
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let ctx = egui::Context::default();
        let mut s = Session::new(HostEntry { addr: "127.0.0.1:1".into(), ..Default::default() }, true, &ctx);
        s.size = [1920, 1080];
        let view = Rect::from_min_size(pos2(0.0, 30.0), Vec2::new(960.0, 540.0));
        let (img, scale) = s.layout(view);
        assert_eq!((img, scale), (view, 0.5));
        let at = pos2(700.0, 400.0);
        let before = (at - img.min) / scale;
        s.zoom_at(view, at, 3.0);
        let (img, scale) = s.layout(view);
        assert!((scale - 1.5).abs() < 1e-4);
        assert!((((at - img.min) / scale) - before).length() < 0.01, "放大後滑鼠底下的位置要不變");
        assert!(img.min.x <= view.min.x && img.max.x >= view.max.x && img.max.y >= view.max.y);
        // 捲到最邊緣會停住
        s.pan = Vec2::new(10_000.0, -10_000.0);
        let (img, _) = s.layout(view);
        assert_eq!(img.min.x, view.min.x);
        assert_eq!(img.max.y, view.max.y);
        // 有上限、也不會縮到比視窗小
        s.zoom_at(view, at, 1000.0);
        assert!((s.layout(view).1 - 8.0).abs() < 1e-3);
        s.zoom_at(view, at, 0.001);
        assert_eq!(s.layout(view), (view, 0.5));
        s.zoom_at(view, at, 4.0);
        s.zoom_at(view, at, 0.0);
        assert_eq!(s.zoom, 1.0);
    }

    /// 用真實滑鼠的節奏拖曳下方捲軸、把滑鼠停在右邊緣，畫面都要跟著移動
    #[test]
    fn pan_with_scroll_bar_and_edge() {
        let ctx = egui::Context::default();
        setup_fonts(&ctx);
        let mut s = Session::new(HostEntry { addr: "127.0.0.1:1".into(), ..Default::default() }, true, &ctx);
        s.ensure_texture(&ctx, 1920, 1080); // 測試環境的材質上限是 2048
        let mut cfg = ViewerConfig::default();
        let mut t = 0.0;
        let mut step = |s: &mut Session, events: Vec<Event>| {
            t += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1280.0, 800.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                session_ui(ui, s, &mut cfg);
            })
            .textures_delta
            .clear();
        };
        step(&mut s, vec![]);
        let view = s.view;
        s.zoom_at(view, view.center(), 2.0);
        step(&mut s, vec![]);
        let start = s.pan;
        let btn = |p, pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let y = view.max.y - 4.0;
        step(&mut s, vec![Event::PointerMoved(pos2(600.0, y))]);
        step(&mut s, vec![btn(pos2(600.0, y), true)]);
        for x in (610..=800).step_by(10) {
            step(&mut s, vec![Event::PointerMoved(pos2(x as f32, y))]);
        }
        step(&mut s, vec![btn(pos2(800.0, y), false)]);
        assert!(s.pan.x < start.x - 100.0, "拖曳捲軸沒有移動畫面：{start:?} → {:?}", s.pan);
        assert_eq!(s.pan.y, start.y);
        // 滑鼠停在右邊緣
        let before = s.pan;
        for _ in 0..30 {
            step(&mut s, vec![Event::PointerMoved(pos2(view.max.x - BAR - 5.0, view.center().y))]);
        }
        assert!(s.pan.x < before.x - 50.0, "停在右邊緣沒有往右捲：{before:?} → {:?}", s.pan);
    }

    #[test]
    fn icons_have_glyphs() {
        let ctx = egui::Context::default();
        setup_fonts(&ctx);
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let font = egui::FontId::proportional(14.0);
        let used = [
            icon::ARROWS_CLOCKWISE, icon::PLUGS_CONNECTED, icon::FLOPPY_DISK, icon::TRASH, icon::PENCIL_SIMPLE, icon::DESKTOP,
            icon::SLIDERS_HORIZONTAL, icon::WINDOWS_LOGO, icon::LOCK_KEY, icon::PULSE, icon::CLIPBOARD_TEXT, icon::MONITOR,
            icon::MAGNIFYING_GLASS_MINUS, icon::MAGNIFYING_GLASS_PLUS, icon::BROWSERS, icon::PUSH_PIN, icon::CORNERS_IN,
            icon::CORNERS_OUT, icon::SIGN_OUT, icon::LIST,
        ];
        let missing: Vec<char> = used.concat()
            .chars()
            .filter(|c| !ctx.fonts_mut(|f| f.has_glyph(&font, *c)))
            .collect();
        assert!(missing.is_empty(), "字型缺少圖示：{missing:?}");
    }
}
