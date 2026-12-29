//! Goggles draws its own title bar: the name, the version, the Update button
//! and the window buttons. The desktop's bar has no room for the first three.
//!
//! It sits above everything, so the window can be moved and closed while a
//! dialog is open, as with the desktop's own.

use egui::viewport::{ResizeDirection, ViewportCommand};
use egui::{
    Align, Color32, Context, CursorIcon, Id, Layout, Order, PointerButton, Pos2, Rect, Response,
    RichText, Sense, Stroke, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use crate::theme::*;

pub const HEIGHT: f32 = 36.0;
const BUTTON_W: f32 = 44.0;
/// How close to the window's edge a drag resizes it, and to its corners.
const EDGE: f32 = 5.0;
const CORNER: f32 = 14.0;
const LINE: Color32 = Color32::from_rgb(0x2c, 0x31, 0x38);

/// Keep the bar's space free. Call before the other panels.
pub fn reserve(ui: &mut Ui) {
    egui::Panel::top("title-space")
        .exact_size(HEIGHT)
        .frame(egui::Frame::new().fill(SUNKEN))
        .show_separator_line(false)
        .show(ui, |_| {});
}

/// The bar itself. `extra` adds to the left of the version. Call last.
pub fn show(ctx: &Context, extra: impl FnOnce(&mut Ui)) {
    let window = ctx.content_rect();
    let bar = Rect::from_min_size(window.min, vec2(window.width(), HEIGHT));
    let (maximized, fullscreen, focused) = ctx.input(|i| {
        let v = i.viewport();
        (
            v.maximized == Some(true),
            v.fullscreen == Some(true),
            v.focused != Some(false),
        )
    });
    let area = |name: &str, at: Pos2| {
        egui::Area::new(Id::unique(name))
            .order(Order::Tooltip)
            .fixed_pos(at)
            .constrain(false)
            .movable(false)
    };
    area("title-bar", bar.min).show(ctx, |ui| {
        ui.expand_to_include_rect(bar);
        ui.painter().rect_filled(bar, 0, SUNKEN);
        ui.painter()
            .hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, LINE));

        // Below the buttons, which come after it.
        let drag = ui.interact(bar, Id::unique("title-drag"), Sense::click_and_drag());
        if drag.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if drag.drag_started_by(PointerButton::Primary) {
            hand_over(ctx, ViewportCommand::StartDrag);
        }

        let inner = bar.with_min_x(bar.left() + 14.0);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                crate::app::brand_mark(ui);
                let color = if focused { TEXT } else { TEXT_DIM };
                let name = RichText::new("Goggles").strong().size(14.5).color(color);
                // Not selectable: that would get in the way of dragging.
                ui.add(egui::Label::new(name).selectable(false));
            },
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(bar)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if window_button(ui, Glyph::Close).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                let max = if maximized {
                    Glyph::Restore
                } else {
                    Glyph::Maximize
                };
                if window_button(ui, max).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }
                if window_button(ui, Glyph::Minimize).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                ui.add_space(8.0);
                let version = concat!("v", env!("CARGO_PKG_VERSION"));
                let version = RichText::new(version).size(12.5).color(TEXT_DIM);
                ui.add(egui::Label::new(version).selectable(false));
                ui.add_space(12.0);
                extra(ui);
            },
        );
    });
    // The desktop resizes and outlines only windows it decorates.
    if !(maximized || fullscreen) {
        area("window-edges", window.min).show(ctx, |ui| {
            ui.set_clip_rect(window);
            ui.painter()
                .rect_stroke(window, 0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
            edges(ui, window);
        });
    }
}

/// The desktop takes the pointer to move or resize the window. On Wayland it
/// doesn't say when the button is let go, so egui would think it's still
/// down, and ignore the next drag. [`release_pointer`] tells it instead.
fn hand_over(ctx: &Context, command: ViewportCommand) {
    ctx.send_viewport_cmd(command);
    ctx.data_mut(|d| d.insert_temp(Id::unique(TAKEN), ()));
    ctx.request_repaint();
}

const TAKEN: &str = "pointer-taken";

/// Call with each frame's input, before egui sees it.
pub fn release_pointer(ctx: &Context, input: &mut egui::RawInput) {
    if ctx
        .data_mut(|d| d.remove_temp::<()>(Id::unique(TAKEN)))
        .is_none()
    {
        return;
    }
    if let Some(pos) = ctx.pointer_latest_pos() {
        // Before what else came in: that may be the next press.
        input.events.insert(
            0,
            egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        );
    }
}

/// Dragging the window's edges and corners resizes it.
fn edges(ui: &Ui, window: Rect) {
    let (l, r, t, b) = (window.left(), window.right(), window.top(), window.bottom());
    let rect = |x0, y0, x1, y1| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
    use ResizeDirection as D;
    // Corners last: they win where they overlap the sides.
    for (direction, area, cursor) in [
        (D::North, rect(l, t, r, t + EDGE), CursorIcon::ResizeNorth),
        (D::South, rect(l, b - EDGE, r, b), CursorIcon::ResizeSouth),
        (D::West, rect(l, t, l + EDGE, b), CursorIcon::ResizeWest),
        (D::East, rect(r - EDGE, t, r, b), CursorIcon::ResizeEast),
        (
            D::NorthWest,
            rect(l, t, l + CORNER, t + EDGE),
            CursorIcon::ResizeNorthWest,
        ),
        (
            D::NorthEast,
            rect(r - CORNER, t, r, t + EDGE),
            CursorIcon::ResizeNorthEast,
        ),
        (
            D::SouthWest,
            rect(l, b - CORNER, l + CORNER, b),
            CursorIcon::ResizeSouthWest,
        ),
        (
            D::SouthEast,
            rect(r - CORNER, b - CORNER, r, b),
            CursorIcon::ResizeSouthEast,
        ),
    ] {
        let id = Id::unique(("window-edge", format!("{direction:?}")));
        let edge = ui.interact(area, id, Sense::drag()).on_hover_cursor(cursor);
        if edge.drag_started_by(PointerButton::Primary) {
            hand_over(ui.ctx(), ViewportCommand::BeginResize(direction));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn window_button(ui: &mut Ui, glyph: Glyph) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(BUTTON_W, HEIGHT), Sense::click());
    let name = match glyph {
        Glyph::Minimize => "Minimize",
        Glyph::Maximize => "Maximize",
        Glyph::Restore => "Restore",
        Glyph::Close => "Close",
    };
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, name));
    let hot = response.hovered();
    if hot {
        let fill = if glyph == Glyph::Close {
            DANGER
        } else {
            CARD_HOVER
        };
        ui.painter().rect_filled(rect, 0, fill);
    }
    let line = Stroke::new(1.2, if hot { TEXT } else { TEXT_DIM });
    let icon = Rect::from_center_size(rect.center().round(), vec2(10.0, 10.0));
    let p = ui.painter();
    let square = |r: Rect| {
        p.rect_stroke(r, 1, line, egui::StrokeKind::Middle);
    };
    match glyph {
        Glyph::Minimize => {
            p.hline(icon.x_range(), icon.center().y, line);
        }
        Glyph::Maximize => square(icon),
        Glyph::Restore => {
            square(Rect::from_min_max(
                icon.min + vec2(0.0, 2.5),
                icon.max - vec2(2.5, 0.0),
            ));
            let back = [
                icon.min + vec2(2.5, 2.5),
                icon.min + vec2(2.5, 0.0),
                icon.right_top(),
                icon.max - vec2(0.0, 2.5),
                icon.max - vec2(2.5, 2.5),
            ];
            p.line(back.to_vec(), line);
        }
        Glyph::Close => {
            p.line_segment([icon.min, icon.max], line);
            p.line_segment([icon.right_top(), icon.left_bottom()], line);
        }
    }
    response
}
