//! Font Awesome Free 6.7.2 icons (Solid + Brands), embedded as their own
//! font family: a glyph only draws when set in [`family()`] (see [`styled`]);
//! in plain text it shows as a missing-glyph box.
//! Codepoints come from FA's metadata/icons.yml.

// Solid
pub const CHECK_CIRCLE: &str = "\u{f058}";
pub const CIRCLE_UP: &str = "\u{f0aa}"; // circle-arrow-up
pub const DOWNLOAD: &str = "\u{f019}";
/// arrow-up-right-from-square: opens outside Goggles (browser, file manager).
pub const EXTERNAL_LINK: &str = "\u{f08e}";
pub const FOLDER_OPEN: &str = "\u{f07c}";
pub const GAMEPAD: &str = "\u{f11b}";
pub const GEAR: &str = "\u{f013}";
pub const HEART: &str = "\u{f004}";
pub const PLAY: &str = "\u{f04b}";
pub const POWER: &str = "\u{f011}"; // power-off
pub const REFRESH: &str = "\u{f021}";
pub const SEARCH: &str = "\u{f002}";
pub const SIGN_IN: &str = "\u{f2f6}";
pub const SIGN_OUT: &str = "\u{f2f5}";
pub const STOP: &str = "\u{f04d}";
pub const TRASH: &str = "\u{f2ed}";
pub const USER: &str = "\u{f2bd}";
pub const WARNING: &str = "\u{f071}";
pub const XMARK: &str = "\u{f00d}";
pub const CHEVRON_DOWN: &str = "\u{f078}";
pub const ARROW_RIGHT: &str = "\u{f061}";

// Brands
pub const LINUX: &str = "\u{f17c}";
pub const WINDOWS: &str = "\u{f17a}";
pub const APPLE: &str = "\u{f179}";

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Color32, FontFamily, FontId, RichText};

/// Text size used for body text and buttons (set in `theme::apply`).
pub const BODY: f32 = 14.0;

/// Icons get their own font family instead of being a fallback: egui's
/// bundled text fonts also use parts of the Private Use Area (the Ubuntu
/// font has its "fi"/"fl" ligatures at U+F001/U+F002), and they would win.
pub fn family() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// An icon on its own.
pub fn icon(glyph: &str) -> RichText {
    RichText::new(glyph).family(family())
}

/// Icon followed by text, at body size.
pub fn label(glyph: &str, text: &str) -> LayoutJob {
    styled(glyph, text, BODY, crate::theme::TEXT)
}

/// Icon followed by text, with explicit size and color.
pub fn styled(glyph: &str, text: &str, size: f32, color: Color32) -> LayoutJob {
    let fmt = |family| TextFormat {
        font_id: FontId::new(size, family),
        color,
        valign: Align::Center,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    job.append(glyph, 0.0, fmt(family()));
    if !text.is_empty() {
        job.append(text, size * 0.5, fmt(FontFamily::Proportional));
    }
    job
}

/// Text followed by a smaller icon: for links that leave Goggles, where the
/// external-link mark conventionally trails the text.
pub fn trailing(text: &str, glyph: &str, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: FontId::proportional(BODY),
            color,
            valign: Align::Center,
            ..Default::default()
        },
    );
    job.append(
        glyph,
        BODY * 0.45,
        TextFormat {
            font_id: FontId::new(BODY * 0.8, family()),
            color: color.gamma_multiply(0.85),
            valign: Align::Center,
            ..Default::default()
        },
    );
    job
}

/// Register the icon fonts as the `icons` family.
pub fn install(ctx: &egui::Context) {
    use egui::epaint::text::{FontData, FontDefinitions, FontTweak};
    use std::sync::Arc;

    let tweak = FontTweak {
        scale: 0.92,
        y_offset_factor: 0.04,
        ..Default::default()
    };
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "fa-solid".into(),
        Arc::new(
            FontData::from_static(include_bytes!("../assets/fonts/fa-solid-900.ttf"))
                .tweak(tweak.clone()),
        ),
    );
    fonts.font_data.insert(
        "fa-brands".into(),
        Arc::new(
            FontData::from_static(include_bytes!("../assets/fonts/fa-brands-400.ttf")).tweak(tweak),
        ),
    );
    fonts
        .families
        .insert(family(), vec!["fa-solid".into(), "fa-brands".into()]);
    ctx.set_fonts(fonts);
}
