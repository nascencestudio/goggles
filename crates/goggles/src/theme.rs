//! Dark theme and shared colors.

use egui::{Color32, CornerRadius, Stroke, Theme};

pub const BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
pub const PANEL: Color32 = Color32::from_rgb(0x18, 0x1b, 0x20);
pub const CARD: Color32 = Color32::from_rgb(0x1f, 0x23, 0x29);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x27, 0x2c, 0x34);
pub const SUNKEN: Color32 = Color32::from_rgb(0x0e, 0x10, 0x13);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xeb);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x9a, 0xa0, 0xa8);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x6b, 0x71, 0x7a);
pub const ACCENT: Color32 = Color32::from_rgb(0x8b, 0x7b, 0xf7);
pub const INSTALLED: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
pub const RUNNING: Color32 = Color32::from_rgb(0x22, 0xd3, 0xee);
pub const BUSY: Color32 = Color32::from_rgb(0xf5, 0xa5, 0x24);
pub const DANGER: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);
pub const PLAY: Color32 = Color32::from_rgb(0x22, 0x9a, 0x55);
/// Wishlist hearts.
pub const WISH: Color32 = Color32::from_rgb(0xf4, 0x72, 0xb6);
/// Sale badges.
pub const SALE: Color32 = Color32::from_rgb(0x3f, 0x9f, 0x4a);

pub fn apply(ctx: &egui::Context) {
    crate::icons::install(ctx);
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |style| {
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = SUNKEN;
        v.faint_bg_color = CARD;
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x2c, 0x31, 0x38));

        use egui::{FontFamily, FontId, TextStyle};
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Body,
                FontId::new(crate::icons::BODY, FontFamily::Proportional),
            ),
            (
                TextStyle::Button,
                FontId::new(crate::icons::BODY, FontFamily::Proportional),
            ),
            (
                TextStyle::Heading,
                FontId::new(20.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 8.0);
        s.button_padding = egui::vec2(12.0, 6.0);
        s.interact_size.y = 30.0;
    });
}

/// Window icon, embedded at build time.
pub fn app_icon() -> egui::IconData {
    let bytes = include_bytes!("../assets/icon.png");
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            egui::IconData {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            }
        }
        Err(_) => egui::IconData::default(),
    }
}
