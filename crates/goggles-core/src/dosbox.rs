//! GOG's DOS games on Linux, played with DOSBox Staging.
//!
//! GOG ships these with DOSBox 0.74 on SDL 1.2, whose 'overlay' output is
//! garbled on modern desktops, which can't go fullscreen reliably and lags.
//! Goggles runs the same game with DOSBox Staging instead, using GOG's own
//! `.conf` files unchanged plus a small settings file of its own, loaded
//! last. Nothing in the game folder is edited.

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
/// the script calls `run_dosbox "<name>.conf" "<name>_single.conf"`, or it
/// runs a second script in `game/` that starts DOSBox (Descent).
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

/// The script is untrusted: only names that are plain `.conf` files in
/// `dir` are accepted.
fn from_run_dosbox(dir: &Path, text: &str) -> Option<GogDosbox> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("run_dosbox ") || l.starts_with("run_dosbox\t"))?;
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
        let path = dir.join(name);
        // A regular file, not a symlink that could point anywhere.
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return None;
        }
        confs.push(path);
    }
    (!confs.is_empty() && confs.len() <= 4).then(|| GogDosbox {
        confs,
        cwd: dir.to_path_buf(),
    })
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

/// The `[cpu] cycles` value the game's own configs set (the last one wins,
/// as in DOSBox), lowercased.
fn gog_cycles(confs: &[PathBuf]) -> Option<String> {
    let mut value = None;
    for conf in confs {
        let Ok(text) = std::fs::read_to_string(conf) else {
            continue;
        };
        let mut in_cpu = false;
        for line in text.lines().map(str::trim) {
            if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                in_cpu = section.trim().eq_ignore_ascii_case("cpu");
            } else if in_cpu
                && let Some((key, v)) = line.split_once('=')
                && key.trim().eq_ignore_ascii_case("cycles")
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
/// layout, if a gamepad presses keys.
pub fn settings(
    game: &GogDosbox,
    picture: Picture,
    cpu: CpuSpeed,
    controller: Controller,
    mapper: Option<&Path>,
) -> String {
    let mut out =
        String::from("# Written by Goggles on every launch; loaded after GOG's own files.\n");
    // (real mode, protected mode)
    let speed = match cpu {
        CpuSpeed::I386 => Some((CYCLES_386, CYCLES_386)),
        CpuSpeed::I486 => Some((CYCLES_486, CYCLES_486)),
        CpuSpeed::Pentium => Some((CYCLES_PENTIUM, CYCLES_PENTIUM)),
        // GOG mostly says `max`; a fixed value is kept as is.
        CpuSpeed::Automatic => match gog_cycles(&game.confs) {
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
    if let Some(m) = mapper {
        out.push_str(&format!(
            "[sdl]\nmapperfile = {}\n[joystick]\njoysticktype = hidden\n",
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
        let get = |c, m| settings(&g, Picture::Sharp, CpuSpeed::Automatic, c, m);
        let map = Path::new("/d/5.map");
        let s = get(Controller::Automatic, Some(map));
        assert!(s.contains("mapperfile = /d/5.map\n") && s.contains("joysticktype = hidden\n"));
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
        );
        assert!(
            s.contains("\ncycles =\ncpu_cycles = 6000\ncpu_cycles_protected = 6000\n"),
            "{s}"
        );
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
