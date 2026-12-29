//! "Controller buttons": which key each control of a gamepad presses in a
//! DOS game.

use eframe::egui::{self, Color32, Layout, RichText, vec2};
use goggles_core::DosKeys;
use goggles_core::gamepad::{Control, KEYS, KeyMap, key_label};

use crate::app::{accent_button, row_button};
use crate::icons as ic;
use crate::theme::{ACCENT, PLAY, TEXT, TEXT_DIM, TEXT_FAINT};

const BUTTONS: &[Control] = &[
    Control::A,
    Control::B,
    Control::X,
    Control::Y,
    Control::Lb,
    Control::Rb,
    Control::Lt,
    Control::Rt,
    Control::Back,
    Control::Start,
    Control::Guide,
    Control::LeftClick,
    Control::RightClick,
];

/// Up, down, left and right of the d-pad and the sticks.
const DIRECTIONS: &[(&str, [Control; 4])] = &[
    (
        "D-pad",
        [
            Control::PadUp,
            Control::PadDown,
            Control::PadLeft,
            Control::PadRight,
        ],
    ),
    (
        "Left stick",
        [
            Control::LeftUp,
            Control::LeftDown,
            Control::LeftLeft,
            Control::LeftRight,
        ],
    ),
    (
        "Right stick",
        [
            Control::RightUp,
            Control::RightDown,
            Control::RightLeft,
            Control::RightRight,
        ],
    ),
];

/// The open window.
pub struct Editor {
    pub id: u64,
    title: String,
    keys: DosKeys,
    /// Name buttons as on a PlayStation pad.
    sony: bool,
    /// The control the next key press is for.
    waiting: Option<Control>,
}

/// What the user decided.
pub enum Done {
    Cancel,
    /// `None`: the default.
    Save(Option<KeyMap>),
}

impl Editor {
    pub fn new(id: u64, title: String, keys: DosKeys, sony: bool) -> Self {
        Editor {
            id,
            title,
            keys,
            sony,
            waiting: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Done> {
        // Before the window, so Esc, Space, Enter… don't also work its
        // buttons.
        let esc = if let Some(control) = self.waiting {
            if let Some(key) = take_key(ctx) {
                self.set(control, key);
                // Or a held Space would click the button again.
                ctx.memory_mut(|m| {
                    if let Some(f) = m.focused() {
                        m.surrender_focus(f);
                    }
                });
            }
            false
        } else {
            ctx.input(|i| i.events.iter().any(is_new_esc))
        };

        let mut done = esc.then_some(Done::Cancel);
        egui::Modal::new(egui::Id::unique("dos-keys")).show(ctx, |ui| {
            ui.set_width(540.0);
            ui.label(
                RichText::new("Controller buttons")
                    .size(17.0)
                    .strong()
                    .color(TEXT),
            );
            ui.label(RichText::new(&self.title).color(TEXT_DIM));
            ui.add_space(8.0);
            // Leaves room for the rest of the window and the title bar.
            let height = (ctx.content_rect().height() - 330.0).max(120.0);
            egui::ScrollArea::vertical()
                .max_height(height)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.columns(2, |cols| {
                        heading(&mut cols[0], "Buttons");
                        for c in BUTTONS {
                            self.row(&mut cols[0], *c, button_name(*c, self.sony));
                        }
                        for (name, controls) in DIRECTIONS {
                            heading(&mut cols[1], name);
                            for (c, dir) in controls.iter().zip(["Up", "Down", "Left", "Right"]) {
                                self.row(&mut cols[1], *c, dir);
                            }
                            cols[1].add_space(4.0);
                        }
                    });
                });
            ui.add_space(6.0);
            ui.separator();
            self.hint(ui);
            ui.add_space(6.0);
            let [back, start] = [Control::Back, Control::Start].map(|c| button_name(c, self.sony));
            ui.label(
                RichText::new(format!(
                    "{back} and {start} together quit the game. Saving replaces changes made with Ctrl+F1 in the game."
                ))
                .color(TEXT_FAINT)
                .size(12.0),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(accent_button(ic::CHECK_CIRCLE, "Save", PLAY)).clicked() {
                    // The general keys are saved as they are: without them,
                    // the pad would be a joystick.
                    let default = self.keys.ready && self.keys.keys == self.keys.default;
                    done = Some(Done::Save((!default).then(|| self.keys.keys.clone())));
                }
                let button = |text: &'static str| row_button(text).min_size(vec2(0.0, 34.0));
                if ui.add(button("Cancel")).clicked() {
                    done = Some(Done::Cancel);
                }
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    let changed = self.keys.keys != self.keys.default;
                    let hint = if self.keys.ready {
                        "The layout made for this game"
                    } else {
                        "The general layout; there's none made for this game"
                    };
                    if ui
                        .add_enabled(changed, button("Reset to default"))
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.keys.keys = self.keys.default.clone();
                        self.waiting = None;
                    }
                });
            });
        });
        done
    }

    fn set(&mut self, control: Control, key: &str) {
        self.keys.keys.insert(control, vec![key.to_owned()]);
        self.waiting = None;
    }

    /// A control, its key as a button to change it, and one to clear it.
    fn row(&mut self, ui: &mut egui::Ui, control: Control, name: &str) {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                vec2(96.0, 26.0),
                Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(96.0);
                    ui.label(RichText::new(name).color(TEXT));
                },
            );
            let waiting = self.waiting == Some(control);
            let keys = self.keys.keys.get(&control).filter(|k| !k.is_empty());
            let text = match keys {
                _ if waiting => RichText::new("Press a key…").color(Color32::WHITE),
                Some(k) => {
                    let labels: Vec<&str> = k.iter().map(|k| key_label(k)).collect();
                    RichText::new(labels.join(" + ")).color(TEXT)
                }
                None => RichText::new("Nothing").color(TEXT_FAINT),
            };
            let mut button = row_button(text).min_size(vec2(112.0, 26.0));
            if waiting {
                button = button.fill(ACCENT.gamma_multiply(0.7));
            }
            let has_keys = keys.is_some();
            if ui.add(button).clicked() {
                self.waiting = (!waiting).then_some(control);
            }
            if has_keys
                && ui
                    .add(egui::Button::new(ic::icon(ic::XMARK).color(TEXT_FAINT)).frame(false))
                    .on_hover_text("Clear")
                    .clicked()
            {
                self.keys.keys.remove(&control);
                self.waiting = None;
            }
        });
    }

    /// One line, always there so the window doesn't jump: what to do, and a
    /// list for keys that can't be pressed or told apart (the keypad's).
    fn hint(&mut self, ui: &mut egui::Ui) {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 28.0),
            Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_height(28.0);
                let Some(control) = self.waiting else {
                    ui.label(
                        RichText::new("Click a key to change it, then press the new one.")
                            .color(TEXT_DIM),
                    );
                    return;
                };
                ui.label(
                    RichText::new(
                        "Press the key on your keyboard, or pick it (keypad keys only here):",
                    )
                    .color(TEXT),
                );
                let mut picked = None;
                egui::ComboBox::from_id_salt("dos-key-list")
                    .selected_text("Pick a key")
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for (name, label) in KEYS {
                            if ui.selectable_label(false, *label).clicked() {
                                picked = Some(*name);
                            }
                        }
                    });
                if let Some(key) = picked {
                    self.set(control, key);
                }
            },
        );
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(TEXT_DIM).size(12.0).strong());
}

fn button_name(control: Control, sony: bool) -> &'static str {
    match (control, sony) {
        (Control::A, false) => "A",
        (Control::A, true) => "Cross",
        (Control::B, false) => "B",
        (Control::B, true) => "Circle",
        (Control::X, false) => "X",
        (Control::X, true) => "Square",
        (Control::Y, false) => "Y",
        (Control::Y, true) => "Triangle",
        (Control::Lb, false) => "LB",
        (Control::Lb, true) => "L1",
        (Control::Rb, false) => "RB",
        (Control::Rb, true) => "R1",
        (Control::Lt, false) => "LT",
        (Control::Lt, true) => "L2",
        (Control::Rt, false) => "RT",
        (Control::Rt, true) => "R2",
        (Control::Back, false) => "View (Back)",
        (Control::Back, true) => "Share",
        (Control::Start, false) => "Menu (Start)",
        (Control::Start, true) => "Options",
        (Control::Guide, false) => "Xbox button",
        (Control::Guide, true) => "PS button",
        (Control::LeftClick, _) => "Left stick in",
        (Control::RightClick, _) => "Right stick in",
        // Shown as directions.
        _ => "",
    }
}

fn is_new_esc(e: &egui::Event) -> bool {
    matches!(
        e,
        egui::Event::Key {
            key: egui::Key::Escape,
            pressed: true,
            repeat: false,
            ..
        }
    )
}

/// The key just pressed, by its place on the keyboard, like DOSBox takes
/// them. Nothing else sees the keyboard meanwhile.
fn take_key(ctx: &egui::Context) -> Option<&'static str> {
    ctx.input_mut(|i| {
        let key = i.events.iter().find_map(|e| match e {
            egui::Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                ..
            } => dos_key(physical_key.unwrap_or(*key)),
            _ => None,
        });
        i.events.retain(|e| {
            !matches!(
                e,
                egui::Event::Key { .. }
                    | egui::Event::Text(_)
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Paste(_)
            )
        });
        key
    })
}

/// DOSBox's name for a key. The numbers of the keypad arrive as the ones
/// above the letters.
fn dos_key(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    let name = match key {
        Key::ArrowUp => "up",
        Key::ArrowDown => "down",
        Key::ArrowLeft => "left",
        Key::ArrowRight => "right",
        Key::Escape => "esc",
        Key::Backspace => "bspace",
        Key::ControlLeft => "lctrl",
        Key::ControlRight => "rctrl",
        Key::AltLeft => "lalt",
        Key::AltRight => "ralt",
        Key::ShiftLeft => "lshift",
        Key::ShiftRight => "rshift",
        // The only plus with a key of its own.
        Key::Plus => "kp_plus",
        Key::Minus => "minus",
        Key::Equals => "equals",
        Key::Comma => "comma",
        Key::Period => "period",
        Key::Slash => "slash",
        Key::Backslash => "backslash",
        Key::Semicolon => "semicolon",
        Key::Quote => "quote",
        Key::OpenBracket => "lbracket",
        Key::CloseBracket => "rbracket",
        Key::Backtick => "grave",
        Key::IntlBackslash => "lessthan",
        // Letters, digits, F1…, Enter, Page Up…: the same in lower case.
        other => {
            let name = other.name().to_ascii_lowercase();
            return KEYS.iter().find(|(n, _)| *n == name).map(|k| k.0);
        }
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_dosbox_names() {
        for key in egui::Key::ALL {
            if let Some(name) = dos_key(*key) {
                assert!(KEYS.iter().any(|(n, _)| *n == name), "{name}");
            }
        }
        use egui::Key;
        for (key, name) in [
            (Key::A, "a"),
            (Key::Num5, "5"),
            (Key::F11, "f11"),
            (Key::Enter, "enter"),
            (Key::Space, "space"),
            (Key::Tab, "tab"),
            (Key::PageUp, "pageup"),
            (Key::PageDown, "pagedown"),
            (Key::Insert, "insert"),
            (Key::Delete, "delete"),
            (Key::Home, "home"),
            (Key::End, "end"),
            (Key::Pause, "pause"),
            (Key::CapsLock, "capslock"),
            (Key::ScrollLock, "scrolllock"),
            (Key::NumLock, "numlock"),
            (Key::PrintScreen, "printscreen"),
            (Key::ControlLeft, "lctrl"),
        ] {
            assert_eq!(dos_key(key), Some(name), "{key:?}");
        }
        assert_eq!(dos_key(Key::F20), None);
    }

    #[test]
    fn every_control_is_listed_once() {
        let mut all: Vec<Control> = BUTTONS.to_vec();
        all.extend(DIRECTIONS.iter().flat_map(|(_, c)| c));
        all.sort_unstable();
        let mut known: Vec<Control> = goggles_core::gamepad::CONTROLS
            .iter()
            .map(|c| c.0)
            .collect();
        known.sort_unstable();
        assert_eq!(all, known);
        for c in BUTTONS {
            assert!(!button_name(*c, false).is_empty() && !button_name(*c, true).is_empty());
        }
    }
}
