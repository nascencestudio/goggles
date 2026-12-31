//! GOG's DOS games on Linux, played with DOSBox Staging.
//!
//! GOG ships these with DOSBox 0.74 on SDL 1.2, whose 'overlay' output is
//! garbled on modern desktops, which can't go fullscreen reliably and lags.
//! Goggles runs the same game with DOSBox Staging instead, using GOG's own
//! `.conf` files (or a corrected copy, see [`readable`]) plus a small settings
//! file of its own, loaded last. Nothing in the game folder is edited.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::gamepad::Controller;
use serde::{Deserialize, Serialize};

/// How DOS games are drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Picture {
    /// Crisp pixels at the right aspect ratio.
    #[default]
    Sharp,
    /// Scanlines and glow, like a CRT monitor.
    Crt,
    /// Bilinear filtering.
    Smooth,
}

/// Speed of the emulated CPU.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuSpeed {
    /// GOG's setting, except that "as fast as possible" becomes a fixed
    /// speed, since it makes DOSBox lag and some games run too fast (Descent
    /// 2): a 486 for `max`; for `auto`, which is only that fast for
    /// protected-mode programs, a Pentium for those.
    #[default]
    Automatic,
    I386,
    I486,
    Pentium,
}

/// Cycles per millisecond for each speed (DOSBox Staging's own ballpark
/// table: 386DX-33 ≈ 6000, 486DX/2-66 ≈ 25000, Pentium 90 ≈ 50000).
const CYCLES_386: u32 = 6000;
const CYCLES_486: u32 = 20000;
const CYCLES_PENTIUM: u32 = 60000;

/// A GOG DOSBox game: the `.conf` files GOG passes to DOSBox, in order, and
/// the folder DOSBox starts in (their `mount` paths are relative to it).
/// Every path is inside the game folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GogDosbox {
    pub confs: Vec<PathBuf>,
    pub cwd: PathBuf,
}

/// Largest start.sh we read.
const MAX_SCRIPT: u64 = 64 * 1024;

/// Recognise a GOG DOSBox game by its `start.sh`. GOG packs them two ways:
/// the script calls `run_dosbox "<name>.conf" "<name>_single.conf"` (some
/// after a `cd game`, like Jazz Jackrabbit), or it runs a second script in `game/` that starts DOSBox (Descent).
pub fn detect(dir: &Path) -> Option<GogDosbox> {
    let text = read_script(&dir.join("start.sh"))?;
    from_run_dosbox(dir, &text).or_else(|| from_inner_script(dir, &text))
}

/// A script's text, if it's a regular file (not a symlink that could point
/// anywhere) of a sensible size.
fn read_script(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SCRIPT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `./"PlayGame.sh"` in `start.sh`, run from `game/`, whose DOSBox line is
/// `"${CURRENT_DIR}/dosbox/dosbox" "-conf" "./config/x.conf" ...`. DOSBox
/// starts in `game/`. Each `-conf` must be a regular file inside `dir`.
fn from_inner_script(dir: &Path, start: &str) -> Option<GogDosbox> {
    let name = crate::launch::start_sh_binary(start)?;
    let game = dir.join("game");
    if !name.ends_with(".sh") || !crate::fsutil::is_strictly_inside(dir, &game) {
        return None;
    }
    let inner = read_script(&game.join(name))?;
    let args = inner.lines().map(str::trim).find_map(|l| {
        let mut words = quoted_args(l).into_iter();
        let program = words.next()?;
        (l.starts_with('"')
            && matches!(program, "${CURRENT_DIR}/dosbox/dosbox" | "./dosbox/dosbox"))
        .then(|| words.map(str::to_owned).collect::<Vec<_>>())
    })?;
    from_args(dir, &game, &args)
}

/// The folder a script is in after `lines`, started in `dir`. As in the
/// shell, a `cd` to a folder that doesn't exist changes nothing (Jazz
/// Jackrabbit has `cd game`, then `cd game/dosbox`). Never leaves `dir`.
fn folder_after<'a>(dir: &Path, lines: impl Iterator<Item = &'a str>) -> PathBuf {
    let mut cwd = dir.to_path_buf();
    for to in lines.filter_map(|l| l.trim().strip_prefix("cd ")) {
        let to = to.trim().trim_matches('"');
        let (from, to) = match to.strip_prefix("${CURRENT_DIR}") {
            Some(rest) => (dir.to_path_buf(), rest.trim_start_matches('/')),
            None => (cwd.clone(), to),
        };
        if to.is_empty() {
            cwd = from;
        } else if let Some(path) = crate::fsutil::resolve_relative(dir, &from, to)
            && path.is_dir()
            && crate::fsutil::is_strictly_inside(dir, &path)
        {
            cwd = path;
        }
    }
    cwd
}

/// The script is untrusted: only names that are plain `.conf` files in
/// `dir`, or the folder in it the script changes to, are accepted.
fn from_run_dosbox(dir: &Path, text: &str) -> Option<GogDosbox> {
    let calls = |l: &str| l.starts_with("run_dosbox ") || l.starts_with("run_dosbox\t");
    let line = text.lines().map(str::trim).find(|l| calls(l))?;
    let cwd = folder_after(dir, text.lines().take_while(|l| !calls(l.trim())));
    let mut confs = Vec::new();
    for name in quoted_args(line) {
        let ok = !name.is_empty()
            && name.len() <= 255
            && name.to_ascii_lowercase().ends_with(".conf")
            && !name.contains(['/', '\\'])
            && !name.starts_with('.');
        if !ok {
            return None;
        }
        let path = cwd.join(name);
        // A regular file, not a symlink that could point anywhere.
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return None;
        }
        confs.push(path);
    }
    (!confs.is_empty() && confs.len() <= 4).then_some(GogDosbox { confs, cwd })
}

/// A Windows-installed GOG DOS game: the arguments of its
/// `DOSBOX\dosbox.exe` task (`-conf "..\x.conf" -conf … -noconsole -c exit`),
/// relative to its working folder `cwd`. Each `-conf` must resolve inside
/// `dir` to a regular `.conf` file.
pub fn from_windows(dir: &Path, cwd: &Path, args: &[String]) -> Option<GogDosbox> {
    from_args(dir, cwd, args)
}

fn from_args(dir: &Path, cwd: &Path, args: &[String]) -> Option<GogDosbox> {
    if cwd != dir && !crate::fsutil::is_strictly_inside(dir, cwd) {
        return None;
    }
    let mut confs = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !a.eq_ignore_ascii_case("-conf") {
            continue;
        }
        let name = it.next()?;
        if !name.to_ascii_lowercase().ends_with(".conf") {
            return None;
        }
        let path = crate::fsutil::resolve_relative(dir, cwd, name)?;
        let regular = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
        if !regular || !crate::fsutil::is_strictly_inside(dir, &path) {
            return None;
        }
        confs.push(path);
    }
    (!confs.is_empty() && confs.len() <= 4).then(|| GogDosbox {
        confs,
        cwd: cwd.to_path_buf(),
    })
}

/// The double-quoted words of a shell line (GOG's scripts quote every
/// argument; anything fancier isn't one of theirs).
fn quoted_args(line: &str) -> Vec<&str> {
    line.split('"').skip(1).step_by(2).collect()
}

/// DOSBox Staging: next to Goggles' own binary (the Flatpak builds it into
/// /app/bin as `dosbox`), else `dosbox-staging` on PATH, else a `dosbox` on
/// PATH that really is Staging (plain DOSBox would bring the old problems
/// back). Looked up once.
pub fn staging() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let beside = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|d| d.join("dosbox")))
                .filter(|p| crate::launch::is_executable(p) && is_staging(p));
            beside
                .or_else(|| crate::launch::which("dosbox-staging"))
                .or_else(|| crate::launch::which("dosbox").filter(|p| is_staging(p)))
        })
        .as_deref()
}

fn is_staging(program: &Path) -> bool {
    std::process::Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("dosbox-staging")
        })
}

/// A General MIDI instrument set for DOSBox's software synthesizer. Many DOS
/// games play their music over MIDI, and a Linux desktop has nothing that
/// would turn that into sound. The Flatpak brings one; else the usual places
/// of distributions are tried. Looked up once.
pub fn soundfont() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let bundled = std::env::current_exe().ok().and_then(|exe| {
                Some(
                    exe.parent()?
                        .parent()?
                        .join("share/goggles/GeneralUser-GS.sf2"),
                )
            });
            let system = [
                "soundfonts/default.sf2",
                "soundfonts/FluidR3_GM.sf2",
                "sounds/sf2/default-GM.sf2",
                "sounds/sf2/FluidR3_GM.sf2",
                "sounds/sf2/TimGM6mb.sf2",
            ]
            .map(|f| Path::new("/usr/share").join(f));
            bundled.into_iter().chain(system).find(|f| f.is_file())
        })
        .as_deref()
}

/// Largest `.conf` file that gets corrected.
const MAX_CONF: u64 = 1024 * 1024;

/// The upper half of code page 437, the character set of DOS.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐\
                     └┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn from_cp437(bytes: &[u8]) -> String {
    let upper: Vec<char> = CP437.chars().collect();
    bytes
        .iter()
        .map(|b| match b.checked_sub(0x80) {
            None => char::from(*b),
            Some(i) => upper.get(usize::from(i)).copied().unwrap_or('?'),
        })
        .collect()
}

/// A `mount` command whose folder is written with backslashes, with slashes
/// instead (and names as they are on disk). `None` for any other line, and if
/// the folder doesn't exist in the game's folder `root`.
fn mount_with_slashes(line: &str, root: &Path, cwd: &Path) -> Option<String> {
    let command = line.trim_start().trim_start_matches('@');
    let start = &line[..line.len() - command.len()];
    let (mount, rest) = command.split_once([' ', '\t'])?;
    let (drive, rest) = rest.trim_start().split_once([' ', '\t'])?;
    if !mount.eq_ignore_ascii_case("mount") || drive.starts_with('-') {
        return None;
    }
    let rest = rest.trim_start();
    let (path, options) = match rest.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => rest.split_at(rest.find([' ', '\t', '\r']).unwrap_or(rest.len())),
    };
    if !path.contains('\\') {
        return None;
    }
    let on_disk = crate::fsutil::resolve_relative(root, cwd, path)?;
    if !on_disk.is_dir() || !crate::fsutil::is_strictly_inside(root, &on_disk) {
        return None;
    }
    // Still relative, as GOG has it: an overlay must be if its drive is.
    let mut parts: Vec<&str> = path
        .split(['\\', '/'])
        .filter(|p| !matches!(*p, "" | "."))
        .collect();
    let up = parts.iter().take_while(|p| **p == "..").count();
    let names = parts.split_off(up);
    if names.contains(&"..") {
        return None;
    }
    let on_disk: Vec<&str> = on_disk.iter().map(|p| p.to_str()).collect::<Option<_>>()?;
    parts.extend(on_disk.get(on_disk.len().checked_sub(names.len())?..)?);
    let path = parts.join("/");
    Some(format!("{start}{mount} {drive} \"{path}\"{options}"))
}

/// `game` with its `.conf` files as DOSBox Staging can read them; those that
/// need a change are copied to Goggles' own folder `own`.
///
/// - Text is UTF-8 there, but GOG draws its menus in the DOS character set:
///   every line of the frame would be a "?".
/// - `mount` takes backslashes for part of the name. GOG has
///   `mount C "..\cloud_saves" -t overlay` in some games, to keep saves apart
///   from the game for its cloud; without it they'd never get there.
pub fn readable(
    mut game: GogDosbox,
    root: &Path,
    own: &Path,
    id: u64,
) -> crate::error::Result<GogDosbox> {
    for (i, conf) in game.confs.iter_mut().enumerate() {
        if std::fs::metadata(&*conf)?.len() > MAX_CONF {
            continue;
        }
        let bytes = std::fs::read(&*conf)?;
        let text = String::from_utf8(bytes.clone()).unwrap_or_else(|_| from_cp437(&bytes));
        let text: String = text
            .split_inclusive('\n')
            .map(|l| mount_with_slashes(l, root, &game.cwd).unwrap_or_else(|| l.to_owned()))
            .collect();
        if text.as_bytes() != bytes {
            let copy = own.join(format!("{id}-gog{}.conf", i + 1));
            crate::fsutil::write_atomic(&copy, text.as_bytes())?;
            *conf = copy;
        }
    }
    Ok(game)
}

/// A value the game's own configs set (the last one wins, as in DOSBox),
/// lowercased.
fn gog_value(confs: &[PathBuf], section: &str, key: &str) -> Option<String> {
    let mut value = None;
    for conf in confs {
        let Ok(bytes) = std::fs::read(conf) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut in_section = false;
        for line in text.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                in_section = name.trim().eq_ignore_ascii_case(section);
            } else if in_section
                && let Some((k, v)) = line.split_once('=')
                && k.trim().eq_ignore_ascii_case(key)
            {
                value = Some(v.trim().to_ascii_lowercase());
            }
        }
    }
    value
}

/// The programs the game's `[autoexec]` commands start: names without
/// folder and ending, in lower case.
pub fn programs(confs: &[PathBuf]) -> Vec<String> {
    let mut found = Vec::new();
    for conf in confs {
        let Ok(bytes) = std::fs::read(conf) else {
            continue;
        };
        // Menus are drawn in a DOS code page, not UTF-8.
        let text = String::from_utf8_lossy(&bytes);
        let mut in_autoexec = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') && line.ends_with(']') {
                in_autoexec = line.eq_ignore_ascii_case("[autoexec]");
                continue;
            }
            let line = line.trim_start_matches('@').to_ascii_lowercase();
            let line = line.strip_prefix("call ").unwrap_or(&line);
            let Some(word) = line.split_whitespace().next().filter(|_| in_autoexec) else {
                continue;
            };
            let name = word.rsplit(['\\', '/', ':']).next().unwrap_or(word);
            let stem = match name.rsplit_once('.') {
                Some((stem, "exe" | "com" | "bat")) => stem,
                Some(_) => continue,
                None => name,
            };
            found.push(stem.to_owned());
        }
    }
    found
}

/// Goggles' own settings, loaded after GOG's files. `mapper`: the gamepad
/// layout, if a gamepad presses keys. `soundfont`: see [`soundfont`].
pub fn settings(
    game: &GogDosbox,
    picture: Picture,
    cpu: CpuSpeed,
    controller: Controller,
    mapper: Option<&Path>,
    soundfont: Option<&Path>,
) -> String {
    let mut out =
        String::from("# Written by Goggles on every launch; loaded after GOG's own files.\n");
    // (real mode, protected mode)
    let speed = match cpu {
        CpuSpeed::I386 => Some((CYCLES_386, CYCLES_386)),
        CpuSpeed::I486 => Some((CYCLES_486, CYCLES_486)),
        CpuSpeed::Pentium => Some((CYCLES_PENTIUM, CYCLES_PENTIUM)),
        // GOG mostly says `max`; a fixed value is kept as is.
        CpuSpeed::Automatic => match gog_value(&game.confs, "cpu", "cycles") {
            Some(c) if c.starts_with("auto") => Some((CYCLES_486, CYCLES_PENTIUM)),
            Some(c) if !c.is_empty() && !c.starts_with("max") => None,
            _ => Some((CYCLES_486, CYCLES_486)),
        },
    };
    if let Some((real, protected)) = speed {
        // `cycles`, which GOG's files set, must be blanked: while it has a
        // value, DOSBox Staging ignores the two settings that replaced it.
        out.push_str(&format!(
            "[cpu]\ncycles =\ncpu_cycles = {real}\ncpu_cycles_protected = {protected}\n"
        ));
    }
    let shader = match picture {
        Picture::Sharp => "sharp",
        Picture::Crt => "crt-auto",
        Picture::Smooth => "bilinear",
    };
    out.push_str(&format!("[render]\nshader = {shader}\n"));
    // GOG means "whatever Windows has" by `default`. A particular synthesizer
    // (or none) stays.
    let midi = gog_value(&game.confs, "midi", "mididevice").unwrap_or_default();
    if let Some(font) = soundfont
        && matches!(
            midi.as_str(),
            "" | "default" | "auto" | "port" | "win32" | "alsa" | "oss" | "coreaudio" | "coremidi"
        )
    {
        out.push_str(&format!(
            "[midi]\nmididevice = fluidsynth\n[fluidsynth]\nsoundfont = {}\n",
            font.display()
        ));
    }
    if let Some(m) = mapper {
        out.push_str(&format!(
            "[sdl]\nmapperfile = {}\n[joystick]\njoysticktype = hidden\nbuttonwrap = false\n",
            m.display()
        ));
    } else if controller == Controller::Joystick {
        out.push_str("[joystick]\njoysticktype = auto\n");
    }
    out
}

/// Arguments for DOSBox Staging, as GOG's `run_dosbox` passes them to its
/// own DOSBox, plus `settings_file` last. Staging's own primary and local
/// configs are skipped, so only these files apply.
pub fn args(game: &GogDosbox, settings_file: &Path) -> Option<Vec<String>> {
    let mut args = vec!["--noprimaryconf".to_owned(), "--nolocalconf".to_owned()];
    for conf in game
        .confs
        .iter()
        .map(PathBuf::as_path)
        .chain([settings_file])
    {
        args.push("--conf".to_owned());
        args.push(conf.to_str()?.to_owned());
    }
    args.extend(["-c".to_owned(), "exit".to_owned()]);
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_and_writes_the_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let conf = tmp.path().join("a.conf");
        std::fs::write(
            &conf,
            b"[sdl]\nmapperfile=x.map\n[AutoExec]\r\n@echo off\r\nmount C \"..\"\r\nC:\r\n\
              \xb0\xb1 menu\r\nCall Descent.BAT -x\r\nc:\\games\\WAR.EXE\r\nreadme.txt\r\n",
        )
        .unwrap();
        let p = programs(&[tmp.path().join("none.conf"), conf.clone()]);
        assert!(p.contains(&"descent".to_owned()) && p.contains(&"war".to_owned()));
        assert!(
            !p.iter()
                .any(|p| p.contains("readme") || p.contains("mapper"))
        );

        let g = GogDosbox {
            confs: vec![conf],
            cwd: tmp.path().into(),
        };
        let get = |c, m| settings(&g, Picture::Sharp, CpuSpeed::Automatic, c, m, None);
        let map = Path::new("/d/5.map");
        let s = get(Controller::Automatic, Some(map));
        assert!(s.contains("mapperfile = /d/5.map\n") && s.contains("joysticktype = hidden\n"));
        // GOG's files for Descent turn it on: R2 would press what X presses.
        assert!(s.contains("buttonwrap = false\n"));
        assert!(get(Controller::Joystick, None).contains("joysticktype = auto\n"));
        assert!(!get(Controller::Automatic, None).contains("joystick"));
    }

    fn game_dir(script: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("start.sh"), script).unwrap();
        tmp
    }

    const GOG_SCRIPT: &str = "#!/bin/bash\nrun_game() {\n run_dosbox \"dosboxGame.conf\" \"dosboxGame_single.conf\"\n}\n";

    #[test]
    fn detects_gog_dosbox_games() {
        let tmp = game_dir(GOG_SCRIPT);
        // The configs must exist.
        assert_eq!(detect(tmp.path()), None);
        std::fs::write(tmp.path().join("dosboxGame.conf"), "[cpu]\ncycles=max\n").unwrap();
        std::fs::write(tmp.path().join("dosboxGame_single.conf"), "[autoexec]\n").unwrap();
        let g = detect(tmp.path()).unwrap();
        assert_eq!(g.cwd, tmp.path());
        assert_eq!(
            g.confs,
            [
                tmp.path().join("dosboxGame.conf"),
                tmp.path().join("dosboxGame_single.conf")
            ]
        );
    }

    #[test]
    fn detects_dosbox_games_in_a_subfolder() {
        // Jazz Jackrabbit Collection; the second `cd` fails in the shell too.
        let script = |cd: &str| {
            format!(
                "cd \"${{CURRENT_DIR}}\"\nrun_game() {{\n cd {cd}\t\n cd game/dosbox\n chmod +x *\n run_dosbox \"a.conf\" \"b.conf\"\n}}\n"
            )
        };
        let tmp = game_dir(&script("game"));
        let dir = tmp.path();
        let game = dir.join("game");
        std::fs::create_dir_all(game.join("dosbox")).unwrap();
        assert_eq!(detect(dir), None);
        for conf in ["a.conf", "b.conf"] {
            std::fs::write(game.join(conf), "").unwrap();
        }
        let expected = Some(GogDosbox {
            confs: vec![game.join("a.conf"), game.join("b.conf")],
            cwd: game.clone(),
        });
        assert_eq!(detect(dir), expected);
        std::fs::write(dir.join("start.sh"), script("\"${CURRENT_DIR}/game\"")).unwrap();
        assert_eq!(detect(dir), expected);
        // Out of the game folder, directly or through a link.
        let outside = tempfile::tempdir().unwrap();
        for conf in ["a.conf", "b.conf"] {
            std::fs::write(outside.path().join(conf), "").unwrap();
        }
        std::os::unix::fs::symlink(outside.path(), dir.join("link")).unwrap();
        let abs = outside.path().display().to_string();
        let name = outside.path().file_name().unwrap().to_str().unwrap();
        for bad in ["link", &abs, &format!("../{name}")] {
            std::fs::write(dir.join("start.sh"), script(bad)).unwrap();
            assert_eq!(detect(dir), None, "{bad}");
        }
    }

    #[test]
    fn detects_dosbox_behind_a_second_script() {
        let start = "cd \"${CURRENT_DIR}/game\" \nchmod +x * \n ./\"PlayGame.sh\" \n";
        let play = |conf: &str| {
            format!(
                "#!/bin/bash\ncd \"${{CURRENT_DIR}}\"\n\n\"${{CURRENT_DIR}}/dosbox/dosbox\" \"-conf\" \"./config/a.conf\" \"-conf\" \"{conf}\" \"-noconsole\"\n"
            )
        };
        let tmp = game_dir(start);
        let dir = tmp.path();
        // No game folder or script yet.
        assert_eq!(detect(dir), None);
        let game = dir.join("game");
        std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(dir.join("outside.txt"), "").unwrap();
        std::fs::write(game.join("config/a.conf"), "").unwrap();
        std::fs::write(game.join("config/a_single.conf"), "").unwrap();
        std::fs::write(game.join("PlayGame.sh"), play("./config/a_single.conf")).unwrap();
        let g = detect(dir).unwrap();
        assert_eq!(g.cwd, game);
        assert_eq!(
            g.confs,
            [
                game.join("config/a.conf"),
                game.join("config/a_single.conf")
            ]
        );
        for bad in [
            "/etc/x.conf",
            "../../x.conf",
            "../outside.txt",
            "$HOME/x.conf",
            "./config/missing.conf",
        ] {
            std::fs::write(game.join("PlayGame.sh"), play(bad)).unwrap();
            assert_eq!(detect(dir), None, "{bad}");
        }
        // Some other program isn't DOSBox.
        let other = play("./config/a_single.conf").replace("dosbox/dosbox", "bin/game");
        std::fs::write(game.join("PlayGame.sh"), other).unwrap();
        assert_eq!(detect(dir), None);
    }

    #[test]
    fn rejects_unsafe_conf_names() {
        for bad in [
            "../x.conf",
            "/etc/x.conf",
            "sub/x.conf",
            "x.sh",
            ".hidden.conf",
            "",
        ] {
            let tmp = game_dir(&format!("run_dosbox \"{bad}\"\n"));
            assert_eq!(detect(tmp.path()), None, "{bad}");
        }
        // The function definition itself isn't a call.
        let tmp = game_dir("run_dosbox() {\n  ./dosbox/dosbox -conf \"${1}\"\n}\n");
        assert_eq!(detect(tmp.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_confs() {
        let tmp = game_dir("run_dosbox \"a.conf\"\n");
        std::os::unix::fs::symlink("/etc/hostname", tmp.path().join("a.conf")).unwrap();
        assert_eq!(detect(tmp.path()), None);
    }

    #[test]
    fn automatic_speed_replaces_max_only() {
        let tmp = game_dir(GOG_SCRIPT);
        let conf = tmp.path().join("dosboxGame.conf");
        std::fs::write(&conf, "[cpu]\ncore=auto\ncycles=max\n").unwrap();
        let g = GogDosbox {
            confs: vec![conf.clone()],
            cwd: tmp.path().to_path_buf(),
        };
        let s = settings(
            &g,
            Picture::Sharp,
            CpuSpeed::Automatic,
            Controller::Automatic,
            None,
            None,
        );
        assert!(
            s.contains("\ncycles =\ncpu_cycles = 20000\ncpu_cycles_protected = 20000\n")
                && s.contains("shader = sharp"),
            "{s}"
        );
        std::fs::write(&conf, "[cpu]\ncycles=auto\n").unwrap();
        let s = settings(
            &g,
            Picture::Sharp,
            CpuSpeed::Automatic,
            Controller::Automatic,
            None,
            None,
        );
        assert!(
            s.contains("\ncycles =\ncpu_cycles = 20000\ncpu_cycles_protected = 60000\n"),
            "{s}"
        );
        std::fs::write(&conf, "[CPU]\r\ncycles = fixed 8000\r\n").unwrap();
        let s = settings(
            &g,
            Picture::Crt,
            CpuSpeed::Automatic,
            Controller::Automatic,
            None,
            None,
        );
        assert!(
            !s.contains("cycles") && s.contains("shader = crt-auto"),
            "{s}"
        );
        let s = settings(
            &g,
            Picture::Smooth,
            CpuSpeed::I386,
            Controller::Automatic,
            None,
            None,
        );
        assert!(
            s.contains("\ncycles =\ncpu_cycles = 6000\ncpu_cycles_protected = 6000\n"),
            "{s}"
        );
    }

    #[test]
    fn midi_music_gets_instruments() {
        let tmp = tempfile::tempdir().unwrap();
        let conf = tmp.path().join("a.conf");
        let get = |text: &str, font| {
            std::fs::write(&conf, text).unwrap();
            let g = GogDosbox {
                confs: vec![conf.clone()],
                cwd: tmp.path().into(),
            };
            let auto = CpuSpeed::Automatic;
            settings(&g, Picture::Sharp, auto, Controller::Automatic, None, font)
        };
        let font = Some(Path::new("/s/a b.sf2"));
        for gog in ["", "[midi]\r\nmididevice=default\r\n"] {
            let s = get(gog, font);
            assert!(
                s.contains("mididevice = fluidsynth\n[fluidsynth]\nsoundfont = /s/a b.sf2\n"),
                "{s}"
            );
            assert!(!get(gog, None).contains("midi"));
        }
        for gog in ["none", "mt32"] {
            assert!(!get(&format!("[midi]\nmididevice={gog}\n"), font).contains("midi"));
        }
    }

    #[test]
    fn corrects_menus_and_folders_in_a_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, own) = (tmp.path().join("game"), tmp.path().join("own"));
        for d in ["game/DOSBOX", "game/cloud_saves", "game/My Data/x", "own"] {
            std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        }
        let plain = root.join("a.conf");
        std::fs::write(&plain, "[cpu]\r\ncycles=max\r\n").unwrap();
        // Tyrian 2000's.
        let menu = root.join("a_single.conf");
        let gog = b"[autoexec]\r\nmount C \"..\"\r\n@mount C \"..\\Cloud_Saves\" -t overlay\r\n\
            MOUNT d ..\\my?data\\X\r\nmount e \"..\\..\\out\"\r\nmount f \"..\\none\"\r\n\
            mount g \"C:\\x\"\r\nimgmount h \"..\\a.cue\"\r\nECHO \x1b[42m\xc9\xcd\xbb\xff\r\nmount";
        std::fs::write(&menu, gog).unwrap();
        let game = GogDosbox {
            confs: vec![plain.clone(), menu.clone()],
            cwd: root.join("DOSBOX"),
        };
        let g = readable(game.clone(), &root, &own, 5).unwrap();
        assert_eq!(g.confs, [plain, own.join("5-gog2.conf")]);
        assert_eq!(
            std::fs::read_to_string(&g.confs[1]).unwrap(),
            "[autoexec]\r\nmount C \"..\"\r\n@mount C \"../cloud_saves\" -t overlay\r\n\
             MOUNT d ..\\my?data\\X\r\nmount e \"..\\..\\out\"\r\nmount f \"..\\none\"\r\n\
             mount g \"C:\\x\"\r\nimgmount h \"..\\a.cue\"\r\nECHO \x1b[42m╔═╗\u{a0}\r\nmount"
        );
        assert_eq!(
            std::fs::read(&menu).unwrap(),
            gog,
            "GOG's file is untouched"
        );

        let fixed = |l: &str| mount_with_slashes(l, &root, &game.cwd);
        assert_eq!(
            fixed("mount d \"..\\my data\\X\\\" -t cdrom\n").unwrap(),
            "mount d \"../My Data/x\" -t cdrom\n"
        );
        assert_eq!(
            fixed("mount d ..\\CLOUD_SAVES\r\n").unwrap(),
            "mount d \"../cloud_saves\"\r\n"
        );
        assert_eq!(CP437.chars().count(), 128);
    }

    #[test]
    fn args_keep_gog_order_and_add_ours_last() {
        let g = GogDosbox {
            confs: vec![PathBuf::from("/g/a.conf"), PathBuf::from("/g/b.conf")],
            cwd: PathBuf::from("/g"),
        };
        let a = args(&g, Path::new("/d/goggles.conf")).unwrap();
        assert_eq!(
            a,
            [
                "--noprimaryconf",
                "--nolocalconf",
                "--conf",
                "/g/a.conf",
                "--conf",
                "/g/b.conf",
                "--conf",
                "/d/goggles.conf",
                "-c",
                "exit"
            ]
        );
    }

    #[test]
    fn windows_dosbox_tasks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("DOSBOX")).unwrap();
        std::fs::write(dir.join("dosbox_war.conf"), "").unwrap();
        std::fs::write(dir.join("dosbox_war_single.conf"), "").unwrap();
        let args: Vec<String> = [
            "-conf",
            "..\\DOSBOX_WAR.conf",
            "-conf",
            "..\\dosbox_war_single.conf",
            "-noconsole",
            "-c",
            "exit",
        ]
        .map(String::from)
        .to_vec();
        let g = from_windows(dir, &dir.join("DOSBOX"), &args).unwrap();
        assert_eq!(
            g.confs,
            [
                dir.join("dosbox_war.conf"),
                dir.join("dosbox_war_single.conf")
            ]
        );
        assert_eq!(g.cwd, dir.join("DOSBOX"));
        // Out of the game folder, absolute, or not a .conf: refused.
        for bad in [
            "..\\..\\x.conf",
            "C:\\x.conf",
            "\\x.conf",
            "..\\dosbox_war.txt",
        ] {
            let a = vec!["-conf".to_owned(), bad.to_owned()];
            assert_eq!(from_windows(dir, &dir.join("DOSBOX"), &a), None, "{bad}");
        }
    }
}
