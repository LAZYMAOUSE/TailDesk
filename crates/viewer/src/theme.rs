//! 外觀：顏色、間距與圖示字型。畫面上的顏色都從這裡拿。

use eframe::egui::{self, vec2, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle};
pub use egui_phosphor::regular as icon;

pub const BG: Color32 = Color32::from_rgb(0x0f, 0x17, 0x2a);
pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x1d, 0x31);
pub const CARD: Color32 = Color32::from_rgb(0x1b, 0x25, 0x3b);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x24, 0x31, 0x4d);
pub const FIELD: Color32 = Color32::from_rgb(0x0b, 0x12, 0x21);
pub const BORDER: Color32 = Color32::from_rgb(0x33, 0x41, 0x5c);
pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xed, 0xf5);
pub const MUTED: Color32 = Color32::from_rgb(0x9a, 0xa8, 0xbd);
pub const ACCENT: Color32 = Color32::from_rgb(0x25, 0x63, 0xeb);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0x7d, 0xb0, 0xff);
pub const OK: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
pub const WARN: Color32 = Color32::from_rgb(0xfa, 0xcc, 0x15);
pub const ERROR: Color32 = Color32::from_rgb(0xf8, 0x71, 0x71);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, 22.0),
            (TextStyle::Body, 14.0),
            (TextStyle::Button, 14.0),
            (TextStyle::Small, 12.0),
        ]
        .into_iter()
        .map(|(t, size)| (t, FontId::new(size, FontFamily::Proportional)))
        .chain([(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace))])
        .collect();
        s.spacing.item_spacing = vec2(6.0, 6.0);
        s.spacing.button_padding = vec2(8.0, 4.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.menu_margin = Margin::same(10);

        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = FIELD;
        v.text_edit_bg_color = Some(FIELD);
        v.weak_text_color = Some(MUTED);
        v.warn_fg_color = WARN;
        v.error_fg_color = ERROR;
        v.hyperlink_color = ACCENT_TEXT;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        let w = &mut v.widgets;
        for (state, fill, border, text) in [
            (&mut w.noninteractive, PANEL, BORDER, TEXT),
            (&mut w.inactive, CARD, Color32::TRANSPARENT, TEXT),
            (&mut w.hovered, CARD_HOVER, BORDER, Color32::WHITE),
            (&mut w.active, ACCENT, ACCENT, Color32::WHITE),
            (&mut w.open, CARD_HOVER, BORDER, Color32::WHITE),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, border);
            state.fg_stroke = Stroke::new(1.0, text);
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
        }
        w.inactive.bg_fill = BORDER; // 勾選框與滑桿的底，要和背景分得開
    });
}

pub fn card() -> egui::Frame {
    egui::Frame::NONE.fill(PANEL).stroke(Stroke::new(1.0, BORDER)).corner_radius(12).inner_margin(16)
}

/// 主要動作的按鈕
pub fn primary(text: String) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(ACCENT)
}
