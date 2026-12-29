//! Playing DOS games with a gamepad.
//!
//! Most DOS games only know the keyboard. DOSBox Staging can press keys for
//! a pad's buttons, and ships such layouts ("mapper files") for many games,
//! but they're made for one pad: a wired Xbox controller. Others number
//! their buttons and axes differently, so Goggles reads the connected pad's
//! numbering from the kernel (sysfs; nothing is opened) and translates the
//! layout to it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::error::Result;

/// What a gamepad does in a DOS game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Controller {
    /// The layout made for this game if there is one, else like `Joystick`.
    #[default]
    Automatic,
    /// Press keys: the game's own layout, else a general one.
    Keys,
    /// A DOS joystick, for games that support one.
    Joystick,
}

/// A control of a gamepad, named after an Xbox pad's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    Back,
    Start,
    Guide,
    LeftClick,
    RightClick,
    PadUp,
    PadDown,
    PadLeft,
    PadRight,
    LeftUp,
    LeftDown,
    LeftLeft,
    LeftRight,
    RightUp,
    RightDown,
    RightLeft,
    RightRight,
}

/// Every control, with what layouts for a wired Xbox pad call it.
pub const CONTROLS: [(Control, &str); 25] = [
    (Control::A, "button 0"),
    (Control::B, "button 1"),
    (Control::X, "button 2"),
    (Control::Y, "button 3"),
    (Control::Lb, "button 4"),
    (Control::Rb, "button 5"),
    (Control::Lt, "axis 2 2"),
    (Control::Rt, "axis 5 2"),
    (Control::Back, "button 6"),
    (Control::Start, "button 7"),
    (Control::Guide, "button 8"),
    (Control::LeftClick, "button 9"),
    (Control::RightClick, "button 10"),
    (Control::PadUp, "hat 0 1"),
    (Control::PadDown, "hat 0 4"),
    (Control::PadLeft, "hat 0 8"),
    (Control::PadRight, "hat 0 2"),
    (Control::LeftUp, "axis 1 0"),
    (Control::LeftDown, "axis 1 1"),
    (Control::LeftLeft, "axis 0 0"),
    (Control::LeftRight, "axis 0 1"),
    (Control::RightUp, "axis 4 0"),
    (Control::RightDown, "axis 4 1"),
    (Control::RightLeft, "axis 3 0"),
    (Control::RightRight, "axis 3 1"),
];

/// Keys (names from [`KEYS`]) for a pad's controls.
pub type KeyMap = BTreeMap<Control, Vec<String>>;

/// The keys DOSBox can press: its name for them, and what to call them.
pub const KEYS: &[(&str, &str)] = &[
    ("up", "Up"),
    ("down", "Down"),
    ("left", "Left"),
    ("right", "Right"),
    ("enter", "Enter"),
    ("esc", "Esc"),
    ("space", "Space"),
    ("tab", "Tab"),
    ("bspace", "Backspace"),
    ("lctrl", "Ctrl"),
    ("lalt", "Alt"),
    ("lshift", "Shift"),
    ("rctrl", "Right Ctrl"),
    ("ralt", "Right Alt"),
    ("rshift", "Right Shift"),
    ("a", "A"),
    ("b", "B"),
    ("c", "C"),
    ("d", "D"),
    ("e", "E"),
    ("f", "F"),
    ("g", "G"),
    ("h", "H"),
    ("i", "I"),
    ("j", "J"),
    ("k", "K"),
    ("l", "L"),
    ("m", "M"),
    ("n", "N"),
    ("o", "O"),
    ("p", "P"),
    ("q", "Q"),
    ("r", "R"),
    ("s", "S"),
    ("t", "T"),
    ("u", "U"),
    ("v", "V"),
    ("w", "W"),
    ("x", "X"),
    ("y", "Y"),
    ("z", "Z"),
    ("0", "0"),
    ("1", "1"),
    ("2", "2"),
    ("3", "3"),
    ("4", "4"),
    ("5", "5"),
    ("6", "6"),
    ("7", "7"),
    ("8", "8"),
    ("9", "9"),
    ("f1", "F1"),
    ("f2", "F2"),
    ("f3", "F3"),
    ("f4", "F4"),
    ("f5", "F5"),
    ("f6", "F6"),
    ("f7", "F7"),
    ("f8", "F8"),
    ("f9", "F9"),
    ("f10", "F10"),
    ("f11", "F11"),
    ("f12", "F12"),
    ("kp_0", "Keypad 0"),
    ("kp_1", "Keypad 1"),
    ("kp_2", "Keypad 2"),
    ("kp_3", "Keypad 3"),
    ("kp_4", "Keypad 4"),
    ("kp_5", "Keypad 5"),
    ("kp_6", "Keypad 6"),
    ("kp_7", "Keypad 7"),
    ("kp_8", "Keypad 8"),
    ("kp_9", "Keypad 9"),
    ("kp_plus", "Keypad +"),
    ("kp_minus", "Keypad -"),
    ("kp_multiply", "Keypad *"),
    ("kp_divide", "Keypad /"),
    ("kp_period", "Keypad ."),
    ("kp_enter", "Keypad Enter"),
    ("insert", "Insert"),
    ("delete", "Delete"),
    ("home", "Home"),
    ("end", "End"),
    ("pageup", "Page Up"),
    ("pagedown", "Page Down"),
    ("minus", "-"),
    ("equals", "="),
    ("comma", ","),
    ("period", "."),
    ("slash", "/"),
    ("backslash", "\\"),
    ("semicolon", ";"),
    ("quote", "'"),
    ("lbracket", "["),
    ("rbracket", "]"),
    ("grave", "`"),
    ("lessthan", "<"),
    ("capslock", "Caps Lock"),
    ("numlock", "Num Lock"),
    ("scrolllock", "Scroll Lock"),
    ("printscreen", "Print Screen"),
    ("pause", "Pause"),
];

/// What to call a key; its name if it isn't in [`KEYS`].
pub fn key_label(name: &str) -> &str {
    KEYS.iter().find(|(n, _)| *n == name).map_or(name, |k| k.1)
}

// linux/input-event-codes.h
const BTN_JOYSTICK: usize = 0x120;
const BTN_SOUTH: usize = 0x130;
const BTN_EAST: usize = 0x131;
/// `BTN_NORTH`, which Xbox pads use for X (on the left).
const BTN_X: usize = 0x133;
/// `BTN_WEST`, which Xbox pads use for Y (on top).
const BTN_Y: usize = 0x134;
const BTN_TL: usize = 0x136;
const BTN_TR: usize = 0x137;
const BTN_TL2: usize = 0x138;
const BTN_TR2: usize = 0x139;
const BTN_SELECT: usize = 0x13a;
const BTN_START: usize = 0x13b;
const BTN_MODE: usize = 0x13c;
const BTN_THUMBL: usize = 0x13d;
const BTN_THUMBR: usize = 0x13e;
/// Up, down, left, right.
const BTN_DPAD: [usize; 4] = [0x220, 0x221, 0x222, 0x223];
const KEY_MAX: usize = 0x2ff;
const ABS_X: usize = 0;
const ABS_Y: usize = 1;
const ABS_Z: usize = 2;
const ABS_RX: usize = 3;
const ABS_RY: usize = 4;
const ABS_RZ: usize = 5;
const ABS_GAS: usize = 9;
const ABS_BRAKE: usize = 10;
const ABS_HAT0X: usize = 0x10;
const ABS_HAT3Y: usize = 0x17;
const ABS_MAX: usize = 0x3f;
/// "AC Back", which some Bluetooth Xbox pads send for the View button.
const KEY_BACK: usize = 158;
const MICROSOFT: u16 = 0x045e;
const SONY: u16 = 0x054c;
const NINTENDO: u16 = 0x057e;

/// A connected gamepad: where SDL (so DOSBox) finds each control of a wired
/// Xbox pad on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pad {
    pub name: String,
    /// Bus, vendor, product and version, as the kernel has them.
    id: [u16; 4],
    /// By Xbox button number: A, B, X, Y, LB, RB, Back, Start, Guide, left
    /// and right stick.
    buttons: [Option<usize>; 11],
    /// By Xbox axis number: left x and y, LT, right x and y, RT.
    axes: [Option<usize>; 6],
    /// Triggers that are plain buttons (LT, RT), if they aren't axes.
    trigger_buttons: [Option<usize>; 2],
    hat: bool,
    /// Up, down, left, right, if they are buttons instead of a hat.
    dpad: [Option<usize>; 4],
}

/// A kernel capability bitmap: hex words, most significant first.
struct Bits(Vec<u64>);

impl Bits {
    fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let words: Option<Vec<u64>> = text
            .split_whitespace()
            .rev()
            .map(|w| u64::from_str_radix(w, 16).ok())
            .collect();
        words.map(Bits)
    }

    fn has(&self, bit: usize) -> bool {
        self.0
            .get(bit / 64)
            .is_some_and(|w| w >> (bit % 64) & 1 == 1)
    }
}

/// The gamepad DOSBox would use: the first one, if it isn't some other kind
/// of joystick.
pub fn connected() -> Option<Pad> {
    connected_in(Path::new("/sys/class/input"))
}

fn connected_in(class: &Path) -> Option<Pad> {
    let mut events: Vec<(u32, PathBuf)> = std::fs::read_dir(class)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e
                .file_name()
                .to_str()?
                .strip_prefix("event")?
                .parse()
                .ok()?;
            Some((n, e.path().join("device")))
        })
        .collect();
    events.sort();
    let first = events.iter().find_map(|(_, dev)| {
        let keys = Bits::read(&dev.join("capabilities/key"))?;
        let abs = Bits::read(&dev.join("capabilities/abs"))?;
        let stick =
            abs.has(ABS_X) && abs.has(ABS_Y) && (keys.has(BTN_SOUTH) || keys.has(BTN_JOYSTICK));
        stick.then_some((dev, keys, abs))
    });
    let (dev, keys, abs) = first?;
    let text = |f: &str| std::fs::read_to_string(dev.join(f)).unwrap_or_default();
    let id = ["id/bustype", "id/vendor", "id/product", "id/version"]
        .map(|f| u16::from_str_radix(text(f).trim(), 16).unwrap_or(0));
    // Only the line end: spaces are part of the name.
    pad(text("name").trim_end_matches('\n'), id, &keys, &abs)
}

fn pad(name: &str, id: [u16; 4], keys: &Bits, abs: &Bits) -> Option<Pad> {
    if !keys.has(BTN_SOUTH) {
        return None;
    }
    // SDL's numbering: the buttons a pad has, from BTN_JOYSTICK up, then the
    // ones below; the axes it has, without the hats.
    let button = |code: usize| {
        let count = |r: std::ops::Range<usize>| r.filter(|b| keys.has(*b)).count();
        (code < KEY_MAX && keys.has(code)).then(|| {
            if code < BTN_JOYSTICK {
                count(BTN_JOYSTICK..KEY_MAX) + count(0..code)
            } else {
                count(BTN_JOYSTICK..code)
            }
        })
    };
    let axis = |code: usize| {
        let real = |a: &usize| abs.has(*a) && !(ABS_HAT0X..=ABS_HAT3Y).contains(a);
        (code <= ABS_MAX && real(&code)).then(|| (0..code).filter(real).count())
    };
    // These two name buttons by position, everyone else like Xbox pads.
    let (x, y) = if [SONY, NINTENDO].contains(&id[1]) {
        (BTN_Y, BTN_X)
    } else {
        (BTN_X, BTN_Y)
    };
    // Such a pad has BTN_SELECT too, but never sends it.
    let back = if id[1] == MICROSOFT && keys.has(KEY_BACK) {
        KEY_BACK
    } else {
        BTN_SELECT
    };
    // Bluetooth Xbox pads have the right stick on Z/RZ.
    let (rx, ry, lt, rt) = if abs.has(ABS_RX) && abs.has(ABS_RY) {
        (ABS_RX, ABS_RY, ABS_Z, ABS_RZ)
    } else {
        (ABS_Z, ABS_RZ, ABS_BRAKE, ABS_GAS)
    };
    Some(Pad {
        name: name.to_owned(),
        id,
        buttons: [
            BTN_SOUTH, BTN_EAST, x, y, BTN_TL, BTN_TR, back, BTN_START, BTN_MODE, BTN_THUMBL,
            BTN_THUMBR,
        ]
        .map(button),
        axes: [ABS_X, ABS_Y, lt, rx, ry, rt].map(axis),
        trigger_buttons: [BTN_TL2, BTN_TR2].map(button),
        hat: abs.has(ABS_HAT0X) && abs.has(ABS_HAT0X + 1),
        dpad: BTN_DPAD.map(button),
    })
}

impl Pad {
    /// PlayStation pads name their buttons differently.
    pub fn is_sony(&self) -> bool {
        self.id[1] == SONY
    }

    /// This pad's layout as an SDL gamepad mapping
    /// (`SDL_GAMECONTROLLERCONFIG`), for engines whose own list doesn't have
    /// the pad. Two lines: SDL 2.26 and later put a checksum of the name in
    /// a pad's ID, older ones don't.
    pub fn sdl_mapping(&self) -> Option<String> {
        let [bus, vendor, product, version] = self.id;
        if vendor == 0 {
            // Named by something else than numbers.
            return None;
        }
        let button = |b: Option<usize>| b.map(|n| format!("b{n}"));
        let axis = |a: Option<usize>| a.map(|n| format!("a{n}"));
        let hat = |dir: u8| self.hat.then(|| format!("h0.{dir}"));
        let (b, a) = (&self.buttons, &self.axes);
        let [up, down, left, right] = self.dpad;
        let controls = [
            ("a", button(b[0])),
            ("b", button(b[1])),
            ("x", button(b[2])),
            ("y", button(b[3])),
            ("leftshoulder", button(b[4])),
            ("rightshoulder", button(b[5])),
            ("back", button(b[6])),
            ("start", button(b[7])),
            ("guide", button(b[8])),
            ("leftstick", button(b[9])),
            ("rightstick", button(b[10])),
            ("leftx", axis(a[0])),
            ("lefty", axis(a[1])),
            ("rightx", axis(a[3])),
            ("righty", axis(a[4])),
            (
                "lefttrigger",
                axis(a[2]).or(button(self.trigger_buttons[0])),
            ),
            (
                "righttrigger",
                axis(a[5]).or(button(self.trigger_buttons[1])),
            ),
            ("dpup", hat(1).or(button(up))),
            ("dpdown", hat(4).or(button(down))),
            ("dpleft", hat(8).or(button(left))),
            ("dpright", hat(2).or(button(right))),
        ];
        let layout: String = controls
            .into_iter()
            .filter_map(|(name, to)| Some(format!("{name}:{},", to?)))
            .collect();
        let line = |checksum: u16| {
            let id: String = [bus, checksum, vendor, 0, product, 0, version, 0]
                .iter()
                .map(|n| hex::encode(n.to_le_bytes()))
                .collect();
            format!("{id},Gamepad,{layout}platform:Linux,")
        };
        Some(format!(
            "{}\n{}",
            line(crc16(self.name.as_bytes())),
            line(0)
        ))
    }

    /// One binding of a layout (`button 0`, `axis 2 1`, `hat 0 8`, with
    /// flags like `mod3` after it), for this pad. `None`: it has no such
    /// control.
    fn translate(&self, binding: &str) -> Option<String> {
        let mut words = binding.split_whitespace();
        let kind = words.next()?;
        let mut number = || words.next()?.parse::<usize>().ok();
        let new = match kind {
            "button" => format!("button {}", (*self.buttons.get(number()?)?)?),
            "axis" => {
                let (axis, to) = (number()?, number()?);
                match (*self.axes.get(axis)?, axis) {
                    (Some(a), _) => format!("axis {a} {to}"),
                    // A trigger, pressed.
                    (None, 2 | 5) if to > 0 => {
                        format!("button {}", self.trigger_buttons[usize::from(axis == 5)]?)
                    }
                    _ => return None,
                }
            }
            "hat" => {
                let (hat, dir) = (number()?, number()?);
                if self.hat {
                    format!("hat {hat} {dir}")
                } else {
                    // SDL's directions.
                    let which = match dir {
                        1 => 0,
                        4 => 1,
                        8 => 2,
                        2 => 3,
                        _ => return None,
                    };
                    format!("button {}", self.dpad[which]?)
                }
            }
            _ => return None,
        };
        Some(words.fold(new, |s, flag| s + " " + flag))
    }
}

/// CRC-16/ARC, which SDL uses for names.
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, b| {
        (0..8).fold(crc ^ u16::from(*b), |c, _| {
            (c >> 1) ^ if c & 1 == 1 { 0xa001 } else { 0 }
        })
    })
}

/// A line of a mapper file: the event, and what triggers it.
fn parse_line(line: &str) -> Option<(&str, Vec<&str>)> {
    let line = line.trim();
    let (event, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let plain = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+- ".contains(&b))
    };
    let binds: Vec<&str> = rest.split('"').skip(1).step_by(2).collect();
    (!event.is_empty() && plain(event) && binds.iter().all(|b| plain(b))).then_some((event, binds))
}

/// For games without a layout of their own: directions, and the keys DOS
/// games mostly use.
const GENERAL: &[(Control, &str)] = &[
    (Control::PadUp, "up"),
    (Control::PadDown, "down"),
    (Control::PadLeft, "left"),
    (Control::PadRight, "right"),
    (Control::LeftUp, "up"),
    (Control::LeftDown, "down"),
    (Control::LeftLeft, "left"),
    (Control::LeftRight, "right"),
    (Control::A, "lctrl"),
    (Control::B, "lalt"),
    (Control::X, "space"),
    (Control::Y, "lshift"),
    (Control::Lb, "tab"),
    (Control::Rb, "enter"),
    (Control::Start, "enter"),
    (Control::Back, "esc"),
];

fn general_keys() -> KeyMap {
    let own = |(c, k): &(Control, &str)| (*c, vec![(*k).to_owned()]);
    GENERAL.iter().map(own).collect()
}

/// The keys in a layout made for a wired Xbox pad.
fn keys_in(layout: &str) -> KeyMap {
    let mut keys = KeyMap::new();
    for (event, binds) in layout.lines().filter_map(parse_line) {
        let Some(key) = event.strip_prefix("key_") else {
            continue;
        };
        for b in binds.iter().filter_map(|b| b.strip_prefix("stick_0 ")) {
            if let Some((control, _)) = CONTROLS.iter().find(|(_, name)| *name == b) {
                keys.entry(*control).or_default().push(key.to_owned());
            }
        }
    }
    keys
}

/// `layout` (a mapper file for a wired Xbox pad) for `pad`. `keys` replaces
/// the keys it gives the pad; the rest (Back + Start quits) stays.
fn translated(layout: &str, pad: &Pad, keys: Option<&KeyMap>) -> String {
    let mut out = String::new();
    for (event, binds) in layout.lines().filter_map(parse_line) {
        let key = event.strip_prefix("key_");
        // `j…` events are the emulated joystick, which stays hidden: the
        // game would get everything twice.
        let from_pad = !(event.starts_with('j') || key.is_some() && keys.is_some());
        let mut all: Vec<String> = Vec::new();
        for b in binds {
            match b.strip_prefix("stick_0 ") {
                Some(b) if from_pad => {
                    all.extend(pad.translate(b).map(|b| format!("stick_0 {b}")));
                }
                Some(_) => {}
                None if b.starts_with("stick_") => {}
                None => all.push(b.to_owned()),
            }
        }
        if let (Some(key), Some(keys)) = (key, keys) {
            let pressed_by = |c: &Control| keys.get(c).is_some_and(|k| k.iter().any(|k| k == key));
            all.extend(
                CONTROLS
                    .iter()
                    .filter(|(c, _)| pressed_by(c))
                    .filter_map(|(_, name)| pad.translate(name))
                    .map(|b| format!("stick_0 {b}")),
            );
        }
        out.push_str(event);
        for b in all {
            out.push_str(&format!(" \"{b}\""));
        }
        out.push('\n');
    }
    out
}

/// Where DOSBox Staging keeps its layouts, seen from its program.
fn layouts_dir(staging: &Path) -> Option<PathBuf> {
    let bin = staging.canonicalize().ok()?;
    let dir = bin
        .parent()?
        .parent()?
        .join("share/dosbox-staging/mapperfiles/xbox");
    dir.is_dir().then_some(dir)
}

/// Layouts by GOG ID, where the program's name doesn't lead to one.
const BY_ID: &[(u64, &str)] = &[
    // Jazz Jackrabbit Collection
    (1808582759, "jazz"),
];

/// The layout for a game that runs one of `programs` (DOS file names
/// without their ending, in lower case).
fn layout_for(dir: &Path, id: u64, programs: &[String]) -> Option<PathBuf> {
    let file = |name: &str| {
        let f = dir.join(format!("{name}.map"));
        (name.bytes().all(|b| b.is_ascii_alphanumeric()) && f.is_file()).then_some(f)
    };
    programs
        .iter()
        // Shorter names say too little ("d", "mm").
        .filter(|p| p.len() >= 3)
        .find_map(|p| file(p))
        .or_else(|| file(BY_ID.iter().find(|(i, _)| *i == id)?.1))
}

/// A layout with every key in it, for games without one of their own.
const ANY_LAYOUT: &str = "jazz.map";

/// The keys a game's controls press if the user doesn't change them, and
/// whether they're from a layout made for the game.
pub fn default_keys(staging: &Path, id: u64, programs: &[String]) -> (KeyMap, bool) {
    let ready = layouts_dir(staging)
        .and_then(|dir| layout_for(&dir, id, programs))
        .and_then(|f| std::fs::read_to_string(f).ok());
    match ready {
        Some(text) => (keys_in(&text), true),
        None => (general_keys(), false),
    }
}

/// Delete a game's mapper files, with the changes made in DOSBox's mapper.
pub fn forget_mapper_files(own: &Path, id: u64) -> Result<()> {
    let dir = match std::fs::read_dir(own) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        dir => dir?,
    };
    let start = format!("{id}-");
    for f in dir.flatten() {
        let name = f.file_name();
        if name.to_str().is_some_and(|n| {
            n.starts_with(&start) && (n.ends_with(".map") || n.ends_with(".map.orig"))
        }) {
            std::fs::remove_file(f.path())?;
        }
    }
    Ok(())
}

/// Write the mapper file for a game, if a pad is connected and should press
/// keys: the user's `keys`, else the game's layout. `own` is Goggles' own
/// DOSBox folder.
///
/// Changes made in DOSBox's mapper (Ctrl+F1) are kept: next to the file is
/// a copy of what Goggles wrote, and only an unchanged file is replaced.
pub fn mapper_file(
    staging: &Path,
    own: &Path,
    id: u64,
    programs: &[String],
    controller: Controller,
    keys: Option<&KeyMap>,
    pad: Option<&Pad>,
) -> Result<Option<PathBuf>> {
    let (Some(pad), Some(dir)) = (pad, layouts_dir(staging)) else {
        return Ok(None);
    };
    if controller == Controller::Joystick {
        return Ok(None);
    }
    let ready = layout_for(&dir, id, programs);
    let keys = match (keys, &ready, controller) {
        (Some(k), ..) => Some(k.clone()),
        (None, Some(_), _) => None,
        (None, None, Controller::Keys) => Some(general_keys()),
        (None, None, _) => return Ok(None),
    };
    let layout = ready.unwrap_or_else(|| dir.join(ANY_LAYOUT));
    let text = translated(&std::fs::read_to_string(&layout)?, pad, keys.as_ref());
    // One file per layout and kind of pad.
    let kind = format!(
        "{:?} {keys:?} {:?}",
        (
            &pad.buttons,
            &pad.axes,
            &pad.trigger_buttons,
            pad.hat,
            &pad.dpad
        ),
        // Not its folder: an AppImage's changes with every start.
        layout.file_name()
    );
    let kind = hex::encode(&sha2::Sha256::digest(kind.as_bytes())[..4]);
    let file = own.join(format!("{id}-{kind}.map"));
    let copy = own.join(format!("{id}-{kind}.map.orig"));
    let edited = match (std::fs::read(&file), std::fs::read(&copy)) {
        (Ok(now), Ok(was)) => now != was,
        _ => false,
    };
    if !edited {
        crate::fsutil::write_atomic(&file, text.as_bytes())?;
        crate::fsutil::write_atomic(&copy, text.as_bytes())?;
    }
    tracing::info!(
        "game {id}: {} presses keys ({}{})",
        pad.name,
        if keys.is_some() {
            "general or own keys"
        } else {
            "the game's layout"
        },
        if edited { ", changed by the user" } else { "" }
    );
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/sys/class/input` with one device, as the kernel prints it.
    fn sysfs(devices: &[(&str, &str, &[usize], &[usize])]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let bitmap = |bits: &[usize]| {
            let mut words = vec![0u64; bits.iter().max().map_or(1, |m| m / 64 + 1)];
            for b in bits {
                words[b / 64] |= 1 << (b % 64);
            }
            let hex: Vec<String> = words.iter().rev().map(|w| format!("{w:x}")).collect();
            hex.join(" ") + "\n"
        };
        for (i, (name, vendor, keys, abs)) in devices.iter().enumerate() {
            let d = tmp.path().join(format!("event{}/device", i + 9));
            std::fs::create_dir_all(d.join("capabilities")).unwrap();
            std::fs::create_dir(d.join("id")).unwrap();
            std::fs::write(d.join("name"), format!("{name}\n")).unwrap();
            for (f, v) in [
                ("bustype", "0005"),
                ("vendor", *vendor),
                ("product", "09cc"),
                ("version", "8100"),
            ] {
                std::fs::write(d.join("id").join(f), format!("{v}\n")).unwrap();
            }
            std::fs::write(d.join("capabilities/key"), bitmap(keys)).unwrap();
            std::fs::write(d.join("capabilities/abs"), bitmap(abs)).unwrap();
        }
        tmp
    }

    const XBOX_KEYS: &[usize] = &[
        0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e,
    ];
    const XBOX_ABS: &[usize] = &[0, 1, 2, 3, 4, 5, 0x10, 0x11];
    const PS4_KEYS: &[usize] = &[
        0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e,
    ];

    fn xbox() -> Pad {
        let sys = sysfs(&[("X-Box One", "045e", XBOX_KEYS, XBOX_ABS)]);
        connected_in(sys.path()).unwrap()
    }

    fn ps4() -> Pad {
        let sys = sysfs(&[("Wireless Controller", "054c", PS4_KEYS, XBOX_ABS)]);
        connected_in(sys.path()).unwrap()
    }

    #[test]
    fn wired_xbox_pads_are_what_layouts_are_made_for() {
        let pad = xbox();
        for same in [
            "button 0",
            "button 10",
            "axis 0 0",
            "axis 5 2",
            "hat 0 8",
            "button 7 mod3",
        ] {
            assert_eq!(pad.translate(same).as_deref(), Some(same));
        }
        for bad in ["button 11", "button x", "axis 6 0", "axis 1", "ball 0", ""] {
            assert_eq!(pad.translate(bad), None, "{bad}");
        }
    }

    #[test]
    fn other_pads_are_translated() {
        let t = |p: &Pad, b| p.translate(b).unwrap();
        let p = ps4();
        // X is Square, Y is Triangle; the triggers are also buttons.
        assert_eq!(
            [t(&p, "button 2"), t(&p, "button 3")],
            ["button 3", "button 2"]
        );
        assert_eq!(t(&p, "button 7 mod3"), "button 9 mod3");
        assert_eq!(t(&p, "axis 5 2"), "axis 5 2");

        // An Xbox pad over Bluetooth: gaps in the buttons, other axes.
        let keys: Vec<usize> = (0x130..=0x13e).collect();
        let sys = sysfs(&[(
            "Xbox Wireless Controller",
            "045e",
            &keys,
            &[0, 1, 2, 5, 9, 10, 0x10, 0x11],
        )]);
        let p = connected_in(sys.path()).unwrap();
        assert_eq!(
            [t(&p, "button 2"), t(&p, "button 3"), t(&p, "button 7")],
            ["button 3", "button 4", "button 11"]
        );
        assert_eq!(
            [t(&p, "axis 3 1"), t(&p, "axis 4 0")],
            ["axis 2 1", "axis 3 0"]
        );
        assert_eq!(
            [t(&p, "axis 2 2"), t(&p, "axis 5 2")],
            ["axis 5 2", "axis 4 2"]
        );

        // A real one, firmware 9.03: View is a key, numbered after the
        // buttons (SDL's list says b15 for it, too).
        let keys: Vec<usize> = [158, 172].into_iter().chain(0x130..=0x13e).collect();
        let sys = sysfs(&[(
            "Xbox Wireless Controller",
            "045e",
            &keys,
            &[0, 1, 2, 5, 9, 10, 0x10, 0x11],
        )]);
        let p = connected_in(sys.path()).unwrap();
        assert_eq!(
            [t(&p, "button 6"), t(&p, "button 7"), t(&p, "button 8")],
            ["button 15", "button 11", "button 12"]
        );

        // A Switch-style pad: triggers and directions are buttons.
        let keys: Vec<usize> = PS4_KEYS.iter().copied().chain(0x220..=0x223).collect();
        let sys = sysfs(&[("Pad", "057e", &keys, &[0, 1, 3, 4])]);
        let p = connected_in(sys.path()).unwrap();
        assert_eq!(t(&p, "axis 5 2"), "button 7");
        assert_eq!(p.translate("axis 5 0"), None);
        assert_eq!(
            [t(&p, "hat 0 1"), t(&p, "hat 0 2")],
            ["button 13", "button 16"]
        );
    }

    #[test]
    fn sdl_mappings() {
        let map = ps4().sdl_mapping().unwrap();
        let layout = "Gamepad,a:b0,b:b1,x:b3,y:b2,leftshoulder:b4,rightshoulder:b5,back:b8,\
            start:b9,guide:b10,leftstick:b11,rightstick:b12,leftx:a0,lefty:a1,rightx:a3,\
            righty:a4,lefttrigger:a2,righttrigger:a5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,\
            dpright:h0.2,platform:Linux,";
        let (new, old) = map.split_once('\n').unwrap();
        assert_eq!(old, format!("050000004c050000cc09000000810000,{layout}"));
        assert_eq!(new[8..], old[8..]);
        // As SDL has it for this name.
        let name = b"Sony Interactive Entertainment Wireless Controller";
        assert_eq!(crc16(name), 0x42d0);
    }

    #[test]
    fn finds_only_gamepads() {
        let mouse: (&str, &str, &[usize], &[usize]) = ("Tablet", "1", &[0x110, 0x140], &[0, 1]);
        let stick: (&str, &str, &[usize], &[usize]) = ("HOTAS", "2", &[0x120, 0x121], &[0, 1, 2]);
        let pad = ("Pad", "045e", XBOX_KEYS, XBOX_ABS);
        let found = |d: &[_]| connected_in(sysfs(d).path()).map(|p| p.name);
        assert_eq!(found(&[mouse, pad]).as_deref(), Some("Pad"));
        assert_eq!(found(&[mouse]), None);
        // DOSBox would use the joystick, which a pad's layout doesn't fit.
        assert_eq!(found(&[stick, pad]), None);
        assert_eq!(connected_in(Path::new("/nonexistent")), None);
    }

    const LAYOUT: &str = "hand_shutdown \"key 66 mod1\" \"stick_0 button 7 mod3\" \n\
        key_up \"key 82\" \"stick_0 hat 0 1\" \"stick_0 axis 1 0\"\n\
        key_t \"key 23\" \"stick_0 button 2\"\r\n\
        key_lctrl \"key 224\"  \n\
        jbutton_0_0 \"stick_0 button 0\" \njaxis_1_0- \nmod_3 \"stick_0 button 6\"\n";

    #[test]
    fn whole_layouts() {
        assert_eq!(
            translated(LAYOUT, &ps4(), None),
            "hand_shutdown \"key 66 mod1\" \"stick_0 button 9 mod3\"\n\
             key_up \"key 82\" \"stick_0 hat 0 1\" \"stick_0 axis 1 0\"\n\
             key_t \"key 23\" \"stick_0 button 3\"\n\
             key_lctrl \"key 224\"\n\
             jbutton_0_0\njaxis_1_0-\nmod_3 \"stick_0 button 8\"\n"
        );
        assert_eq!(
            translated(LAYOUT, &xbox(), Some(&general_keys())),
            "hand_shutdown \"key 66 mod1\" \"stick_0 button 7 mod3\"\n\
             key_up \"key 82\" \"stick_0 hat 0 1\" \"stick_0 axis 1 0\"\n\
             key_t \"key 23\"\n\
             key_lctrl \"key 224\" \"stick_0 button 0\"\n\
             jbutton_0_0\njaxis_1_0-\nmod_3 \"stick_0 button 6\"\n"
        );
    }

    #[test]
    fn picks_layouts_and_keeps_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let maps = tmp.path().join("share/dosbox-staging/mapperfiles/xbox");
        std::fs::create_dir_all(&maps).unwrap();
        std::fs::create_dir(tmp.path().join("bin")).unwrap();
        let staging = tmp.path().join("bin/dosbox");
        std::fs::write(&staging, "").unwrap();
        for m in ["jazz", "descent", "d"] {
            std::fs::write(maps.join(format!("{m}.map")), LAYOUT).unwrap();
        }
        let own = tmp.path().join("own");
        std::fs::create_dir(&own).unwrap();
        let pad = ps4();
        let get = |id, programs: &[&str], c, pad| {
            let programs: Vec<String> = programs.iter().map(|p| (*p).into()).collect();
            mapper_file(&staging, &own, id, &programs, c, None, pad).unwrap()
        };
        use Controller::*;
        let f = get(1, &["setup", "descent"], Automatic, Some(&pad)).unwrap();
        assert!(std::fs::read_to_string(&f).unwrap().contains("button 9"));
        assert!(get(1808582759, &["menu"], Automatic, Some(&pad)).is_some());
        // Nothing to go by, too short a name, not a file name, no pad.
        assert_eq!(get(1, &["war"], Automatic, Some(&pad)), None);
        assert_eq!(get(1, &["d"], Automatic, Some(&pad)), None);
        assert_eq!(get(1, &["../xbox/jazz"], Automatic, Some(&pad)), None);
        assert_eq!(get(1, &["descent"], Automatic, None), None);
        assert_eq!(get(1, &["descent"], Joystick, Some(&pad)), None);
        let general = get(1, &["war"], Keys, Some(&pad)).unwrap();
        assert_ne!(general, f);
        let other = xbox();
        assert_ne!(get(1, &["descent"], Keys, Some(&other)).unwrap(), f);

        std::fs::write(&f, "mine").unwrap();
        assert_eq!(get(1, &["descent"], Automatic, Some(&pad)), Some(f.clone()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "mine");
        std::fs::remove_file(&f).unwrap();
        get(1, &["descent"], Automatic, Some(&pad));
        assert_ne!(std::fs::read_to_string(&f).unwrap(), "mine");
    }

    #[test]
    fn own_keys() {
        let keys = keys_in(LAYOUT);
        assert_eq!(keys[&Control::X], ["t"]);
        assert_eq!(keys[&Control::PadUp], ["up"]);
        assert!(!keys.contains_key(&Control::Start), "not a key");

        // Two keys on one button, one key on two; the rest is gone.
        let own: KeyMap = [
            (Control::X, vec!["t".into(), "up".into()]),
            (Control::Lt, vec!["t".into(), "x\" \"stick".into()]),
        ]
        .into();
        let text = translated(LAYOUT, &ps4(), Some(&own));
        assert!(text.contains("key_up \"key 82\" \"stick_0 button 3\"\n"));
        assert!(text.contains("key_t \"key 23\" \"stick_0 button 3\" \"stick_0 axis 2 2\"\n"));
        assert!(text.contains("hand_shutdown \"key 66 mod1\" \"stick_0 button 9 mod3\"\n"));
        assert!(!text.contains("x\" "));

        // Names are stable: they're saved.
        let json = serde_json::to_string(&own).unwrap();
        assert!(json.starts_with(r#"{"x":["t","up"],"lt""#), "{json}");
        assert_eq!(serde_json::from_str::<KeyMap>(&json).unwrap(), own);
        for (_, key) in GENERAL {
            assert!(KEYS.iter().any(|(k, _)| k == key));
        }
    }

    #[test]
    fn forgets_only_its_own_files() {
        let tmp = tempfile::tempdir().unwrap();
        let all = [
            "5-ab.map",
            "5-ab.map.orig",
            "5.conf",
            "55-ab.map",
            "5-notes.txt",
        ];
        for f in all {
            std::fs::write(tmp.path().join(f), "").unwrap();
        }
        forget_mapper_files(tmp.path(), 5).unwrap();
        let left: Vec<_> = all.iter().filter(|f| tmp.path().join(f).exists()).collect();
        assert_eq!(left, [&"5.conf", &"55-ab.map", &"5-notes.txt"]);
        forget_mapper_files(&tmp.path().join("none"), 5).unwrap();
    }

    /// Every layout DOSBox Staging ships: GOGGLES_LAYOUTS=…/mapperfiles/xbox
    #[test]
    #[ignore = "needs DOSBox Staging's files"]
    fn shipped_layouts_survive_the_editor() {
        let (pad, mut n) = (xbox(), 0);
        for f in std::fs::read_dir(std::env::var("GOGGLES_LAYOUTS").unwrap()).unwrap() {
            let text =
                String::from_utf8_lossy(&std::fs::read(f.unwrap().path()).unwrap()).into_owned();
            let keys = keys_in(&text);
            for k in keys.values().flatten() {
                assert!(KEYS.iter().any(|(n, _)| n == k), "{k}");
            }
            let sorted = |keys: Option<&KeyMap>| {
                let text = translated(&text, &pad, keys);
                let line = |l: &str| {
                    let mut b: Vec<String> = l.split('"').map(|s| s.trim().to_owned()).collect();
                    b.sort();
                    b.dedup();
                    b
                };
                text.lines().map(line).collect::<Vec<_>>()
            };
            assert_eq!(sorted(None), sorted(Some(&keys)));
            n += 1;
        }
        println!("{n} layouts");
    }

    /// Prints the real one: cargo test real_pad -- --ignored --nocapture
    #[test]
    #[ignore = "depends on what's plugged in"]
    fn real_pad() {
        let pad = connected();
        println!("{pad:#?}");
        println!("{}", pad.and_then(|p| p.sdl_mapping()).unwrap_or_default());
    }
}
