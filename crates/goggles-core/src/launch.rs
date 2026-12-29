//! Working out how to start an installed game, and starting it.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;

use crate::config::Runner;
use crate::error::{Error, Result};
use crate::fsutil::join_confined;

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub windows: bool,
    /// `program` is an engine Goggles ships or the system provides (not a
    /// file from the game folder), e.g. DevilutionX.
    pub engine: bool,
    /// Set for the program on top of the usual environment.
    pub env: Vec<(&'static str, std::ffi::OsString)>,
}

/// What Goggles itself keeps about a game, and where: the game's folder is
/// never written to.
#[derive(Clone, Copy)]
pub struct OwnFiles<'a> {
    pub data_dir: &'a Path,
    pub id: u64,
    /// The user's keys for a gamepad in a DOS game.
    pub dos_keys: Option<&'a crate::gamepad::KeyMap>,
}

// ---- native engines for Windows games ----------------------------------

/// GOG's Diablo (with Hellfire). Its menus never draw properly under Wine
/// (Wine bug 59782), so it is played with DevilutionX when that is present.
pub const DIABLO_GOG_ID: u64 = 1412601690;

/// Task indices from here up are native-engine tasks, not manifest entries
/// (GOG manifests have a handful of tasks).
const ENGINE_TASK_BASE: usize = 1 << 20;
const DEVILUTIONX_DIABLO: usize = ENGINE_TASK_BASE;
const DEVILUTIONX_HELLFIRE: usize = ENGINE_TASK_BASE + 1;
/// GOG's DOS games on Linux: DOSBox Staging (what Play starts), or GOG's
/// own `start.sh` with the DOSBox it bundles.
pub const DOSBOX_STAGING: usize = ENGINE_TASK_BASE + 2;
pub const DOSBOX_ORIGINAL: usize = ENGINE_TASK_BASE + 3;
/// GOG's NW.js games on Linux (CrossCode): the game's own binary started
/// directly with Chromium's GPU compositing off (what Play starts), or
/// GOG's `start.sh` as it is.
pub const NWJS_FIXED: usize = ENGINE_TASK_BASE + 4;
pub const NWJS_ORIGINAL: usize = ENGINE_TASK_BASE + 5;
/// Windows-installed GOG DOS games: manifest task `i` in DOSBox Staging.
const DOSBOX_WIN_BASE: usize = ENGINE_TASK_BASE + 1000;
const DOSBOX_WIN_MAX: usize = 1000;
/// Jazz Jackrabbit 2 (The Secret Files, The Christmas Chronicles).
const JAZZ2: usize = ENGINE_TASK_BASE + 6;
const _: () = assert!(
    ENGINE_TASK_BASE > 10_000,
    "must stay out of manifest index range"
);

/// An engine's program: next to Goggles' own (the Flatpak builds them into
/// /app/bin), else a system install on PATH.
fn engine(name: &str) -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(name)))
        .filter(|p| is_executable(p))
        .or_else(|| which(name))
}

fn devilutionx() -> Option<PathBuf> {
    engine("devilutionx")
}

/// Jazz² Resurrection, an open-source engine for Jazz Jackrabbit 2 with
/// gamepad support. Its own downloads come with two programs, one of them on
/// SDL like the one in the Flatpak.
fn jazz2() -> Option<PathBuf> {
    engine("jazz2_sdl2").or_else(|| engine("jazz2"))
}

/// Start Jazz² Resurrection on the GOG data. It wants the original files in
/// `Source` in its data folder; each game gets a data folder of its own,
/// with a link there instead of a copy. What it converts from them (`Cache`)
/// ends up next to the link.
fn jazz2_spec(dir: &Path, own: OwnFiles<'_>) -> Result<LaunchSpec> {
    match jazz2().filter(|_| is_jazz2(dir)) {
        Some(program) => jazz2_with(program, dir, own, crate::gamepad::connected().as_ref()),
        None => Err(Error::Launch(
            "Jazz² Resurrection or the game's data files aren't available".into(),
        )),
    }
}

fn jazz2_with(
    program: PathBuf,
    dir: &Path,
    own: OwnFiles<'_>,
    pad: Option<&crate::gamepad::Pad>,
) -> Result<LaunchSpec> {
    let home = own.data_dir.join("jazz2").join(own.id.to_string());
    // Builds differ in the folder's name, but all take this one if it has a
    // cache.
    let data = home.join("Jazz² Resurrection");
    let cache = data.join("Cache");
    // It starts in a small window until told otherwise; it remembers the
    // choice (F11), so only the first time.
    let first = !cache.exists();
    crate::fsutil::create_private_dir(&cache)?;
    let link = data.join("Source");
    if std::fs::read_link(&link).ok().as_deref() != Some(dir) {
        // Only ever a link; a real folder there makes this fail.
        if link.is_symlink() {
            std::fs::remove_file(&link)?;
        }
        std::os::unix::fs::symlink(dir, &link)?;
    }
    // Its list of pads doesn't have the IDs newer SDL versions report, and
    // then every pad is taken for an Xbox one. So it's told about this one,
    // numbered like the kernel does it, not like SDL's own drivers.
    let mut env = vec![
        ("XDG_DATA_HOME", home.into()),
        ("SDL_JOYSTICK_HIDAPI", "0".into()),
    ];
    env.extend(
        pad.and_then(|p| p.sdl_mapping())
            .map(|m| ("SDL_GAMECONTROLLERCONFIG", m.into())),
    );
    Ok(LaunchSpec {
        program,
        args: if first {
            vec!["/fullscreen".into()]
        } else {
            Vec::new()
        },
        cwd: dir.to_path_buf(),
        windows: false,
        engine: true,
        env,
    })
}

/// Jazz Jackrabbit 2's data is recognised by its animations.
fn is_jazz2(dir: &Path) -> bool {
    ["Anims.j2a", "AnimsSw.j2a"]
        .iter()
        .any(|f| find_file_ci(dir, f).is_some())
}

/// A regular file in `dir` named `name`, ignoring ASCII case (GOG's
/// archives are DIABDAT.MPQ but hellfire.mpq).
fn find_file_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let ok = e
            .file_name()
            .to_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && e.file_type().is_ok_and(|t| t.is_file());
        ok.then(|| e.path())
    })
}

/// The DevilutionX tasks a game folder supports: Diablo needs DIABDAT.MPQ in
/// the root, Hellfire also its archives in `hellfire/`.
fn engine_tasks(dir: &Path, id: u64) -> Vec<(usize, &'static str)> {
    if is_jazz2(dir) && jazz2().is_some() {
        return vec![(JAZZ2, "Jazz² Resurrection")];
    }
    engine_tasks_with(dir, id, || devilutionx().is_some())
}

fn engine_tasks_with(
    dir: &Path,
    id: u64,
    have_engine: impl FnOnce() -> bool,
) -> Vec<(usize, &'static str)> {
    if id != DIABLO_GOG_ID || find_file_ci(dir, "DIABDAT.MPQ").is_none() || !have_engine() {
        return Vec::new();
    }
    let mut tasks = vec![(DEVILUTIONX_DIABLO, "Diablo (DevilutionX)")];
    if find_file_ci(&dir.join("hellfire"), "hellfire.mpq").is_some() {
        tasks.push((DEVILUTIONX_HELLFIRE, "Hellfire (DevilutionX)"));
    }
    tasks
}

/// Start DevilutionX on the GOG data. It looks for DIABDAT.MPQ in
/// `--data-dir` and also in its working directory, so Hellfire runs from
/// `hellfire/` (where GOG keeps hellfire.mpq, hfmonk.mpq…) without copying
/// or linking anything. Saves and settings stay in DevilutionX's own folder.
fn engine_spec(dir: &Path, id: u64, task: usize, own: OwnFiles<'_>) -> Result<LaunchSpec> {
    if task == JAZZ2 {
        return jazz2_spec(dir, own);
    }
    if !engine_tasks(dir, id).iter().any(|(t, _)| *t == task) {
        return Err(Error::Launch(
            "DevilutionX or the game's data files aren't available".into(),
        ));
    }
    let program =
        devilutionx().ok_or_else(|| Error::Launch("DevilutionX isn't installed".into()))?;
    let data = dir
        .to_str()
        .ok_or_else(|| Error::Launch("the game folder's path isn't valid UTF-8".into()))?
        .to_owned();
    let (mode, cwd) = match task {
        DEVILUTIONX_HELLFIRE => ("--hellfire", dir.join("hellfire")),
        _ => ("--diablo", dir.to_path_buf()),
    };
    Ok(LaunchSpec {
        program,
        args: vec![mode.into(), "--data-dir".into(), data],
        cwd,
        windows: false,
        engine: true,
        env: Vec::new(),
    })
}

/// Find an executable on PATH. Only absolute PATH entries are considered, so
/// a relative entry like "." can never make us run a file from the game dir.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

pub(crate) fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GogGameInfo {
    #[serde(default)]
    play_tasks: Vec<PlayTask>,
}

// GOG's manifests use `null` as freely as missing keys, so every field is
// optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayTask {
    #[serde(default)]
    is_primary: Option<bool>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    working_dir: Option<String>,
}

impl PlayTask {
    fn path(&self) -> &str {
        self.path.as_deref().unwrap_or("")
    }
    fn primary(&self) -> bool {
        self.is_primary.unwrap_or(false)
    }
    /// A program we can start: an .exe file task that isn't a document.
    fn launchable(&self) -> bool {
        self.kind.as_deref() == Some("FileTask")
            && self.category.as_deref() != Some("document")
            && self.path().to_ascii_lowercase().ends_with(".exe")
    }
}

/// One way to start a Windows game, from its GOG manifest: the game itself,
/// GOG's launcher, an expansion, a settings tool…
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PlayTaskInfo {
    /// Position in the manifest's `playTasks`; pass back to launch it.
    pub index: usize,
    pub name: String,
    /// What Play starts (see [`default_task`]).
    pub is_default: bool,
    /// Runs in DOSBox Staging (the DOS game options apply).
    pub dosbox: bool,
}

/// The task Play starts: GOG's primary one, unless that is only a launcher
/// (a menu in front of the real game, which often fails under Wine) and a
/// real game task exists; then the first of those.
fn default_task(tasks: &[PlayTask]) -> Option<usize> {
    let launchable = || tasks.iter().enumerate().filter(|(_, t)| t.launchable());
    let primary = launchable().max_by_key(|(i, t)| (t.primary(), std::cmp::Reverse(*i)))?;
    if primary.1.category.as_deref() == Some("launcher")
        && let Some((i, _)) = launchable().find(|(_, t)| t.category.as_deref() == Some("game"))
    {
        return Some(i);
    }
    Some(primary.0)
}

pub fn native_linux_spec(dir: &Path) -> Result<LaunchSpec> {
    let start = dir.join("start.sh");
    if !start.is_file() {
        return Err(Error::Launch(
            "start.sh not found in the game folder".into(),
        ));
    }
    Ok(LaunchSpec {
        program: start,
        args: vec![],
        cwd: dir.to_path_buf(),
        windows: false,
        engine: false,
        env: Vec::new(),
    })
}

/// An NW.js game (a bundled Chromium running the game's HTML), as GOG
/// packs one: `game/package.json`, NW.js's resource pack, and a `start.sh`
/// that runs `./"<name>"` from `game/`. Returns the binary to start.
///
/// Why they're started directly: with NVIDIA under XWayland, Chromium's
/// GPU compositing (running in-process, as these games ask for) doesn't
/// follow the window when it grows, so a fullscreen game draws at its
/// first size in the top-left corner (CrossCode). Started with
/// `--disable-gpu-compositing` it fills the window; the game itself still
/// renders on the GPU. GOG's `start.sh` passes no arguments, hence the
/// direct start, with the same working folder it uses.
pub fn nwjs_binary(dir: &Path) -> Option<PathBuf> {
    let game = dir.join("game");
    if !game.join("package.json").is_file() || !game.join("nw_100_percent.pak").is_file() {
        return None;
    }
    let start = std::fs::read_to_string(dir.join("start.sh")).ok()?;
    let name = start_sh_binary(&start)?;
    let bin = game.join(name);
    (bin.is_file() && crate::fsutil::is_strictly_inside(dir, &bin)).then_some(bin)
}

/// The program GOG's `start.sh` runs from the game folder: its `./"Name"`
/// (or `./Name`) line. Only a plain file name counts.
pub(crate) fn start_sh_binary(script: &str) -> Option<&str> {
    script.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("./")?;
        let name = match rest.strip_prefix('"') {
            Some(q) => q.split('"').next()?,
            None => rest.split_whitespace().next()?,
        };
        let plain = !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\', '$', '`', '*', '?']);
        plain.then_some(name)
    })
}

/// Launch options of a native Linux game: none, unless it's a GOG DOSBox
/// game and DOSBox Staging is available, or an NW.js game.
pub fn linux_tasks(dir: &Path) -> Vec<PlayTaskInfo> {
    if nwjs_binary(dir).is_some() {
        return vec![
            PlayTaskInfo {
                index: NWJS_FIXED,
                name: "Play (fills the window)".into(),
                is_default: true,
                dosbox: false,
            },
            PlayTaskInfo {
                index: NWJS_ORIGINAL,
                name: "GOG's start.sh (original)".into(),
                is_default: false,
                dosbox: false,
            },
        ];
    }
    if crate::dosbox::staging().is_none() || crate::dosbox::detect(dir).is_none() {
        return Vec::new();
    }
    vec![
        PlayTaskInfo {
            index: DOSBOX_STAGING,
            name: "DOSBox Staging".into(),
            is_default: true,
            dosbox: true,
        },
        PlayTaskInfo {
            index: DOSBOX_ORIGINAL,
            name: "GOG's DOSBox (original)".into(),
            is_default: false,
            dosbox: false,
        },
    ]
}

/// A native Linux game: DOSBox Staging for GOG's DOS games (unless the
/// original was picked), else GOG's `start.sh`.
pub fn linux_spec(
    dir: &Path,
    task: Option<usize>,
    options: crate::GameOptions,
    own: OwnFiles<'_>,
) -> Result<LaunchSpec> {
    if task == Some(NWJS_ORIGINAL) {
        return native_linux_spec(dir);
    }
    if let Some(bin) = nwjs_binary(dir) {
        return Ok(LaunchSpec {
            program: bin,
            args: vec!["--disable-gpu-compositing".into()],
            cwd: dir.join("game"),
            windows: false,
            engine: false,
            env: Vec::new(),
        });
    }
    let staging = match task {
        Some(DOSBOX_ORIGINAL) => None,
        _ => crate::dosbox::staging().zip(crate::dosbox::detect(dir)),
    };
    let Some((program, game)) = staging else {
        if task == Some(DOSBOX_STAGING) {
            return Err(Error::Launch(
                "DOSBox Staging or the game's DOSBox settings aren't available".into(),
            ));
        }
        return native_linux_spec(dir);
    };
    staging_spec(program, dir, game, options, own)
}

/// GOG's DOS game in DOSBox Staging, with Goggles' settings (written here).
fn staging_spec(
    program: &Path,
    root: &Path,
    game: crate::dosbox::GogDosbox,
    options: crate::GameOptions,
    own: OwnFiles<'_>,
) -> Result<LaunchSpec> {
    let dir = own.data_dir.join("dosbox");
    crate::fsutil::create_private_dir(&dir)?;
    let mapper = crate::gamepad::mapper_file(
        program,
        &dir,
        own.id,
        &crate::dosbox::programs(&game.confs),
        options.dos_controller,
        own.dos_keys,
        crate::gamepad::connected().as_ref(),
    )
    // A game without its gamepad beats no game.
    .unwrap_or_else(|e| {
        tracing::warn!("game {}: no gamepad layout: {e}", own.id);
        None
    });
    let game = crate::dosbox::readable(game, root, &dir, own.id)?;
    let settings_file = dir.join(format!("{}.conf", own.id));
    let text = crate::dosbox::settings(
        &game,
        options.dos_picture,
        options.dos_cpu,
        options.dos_controller,
        mapper.as_deref(),
        crate::dosbox::soundfont(),
    );
    crate::fsutil::write_atomic(&settings_file, text.as_bytes())?;
    let args = crate::dosbox::args(&game, &settings_file)
        .ok_or_else(|| Error::Launch("the game folder's path isn't valid UTF-8".into()))?;
    // SDL's own drivers number buttons their own way; the layout goes by the
    // kernel's.
    let env = mapper.map(|_| ("SDL_JOYSTICK_HIDAPI", "0".into()));
    Ok(LaunchSpec {
        program: program.to_path_buf(),
        args,
        cwd: game.cwd,
        windows: false,
        engine: true,
        env: env.into_iter().collect(),
    })
}

fn read_manifest(dir: &Path, id: u64) -> Result<GogGameInfo> {
    let preferred = dir.join(format!("goggame-{id}.info"));
    let info_path = if preferred.is_file() {
        preferred
    } else {
        std::fs::read_dir(dir)?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("goggame-") && n.ends_with(".info"))
            })
            .ok_or_else(|| Error::Launch("no goggame-*.info manifest in the game folder".into()))?
    };
    let bytes = std::fs::read(&info_path)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Launch("game manifest is implausibly large".into()));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// The launchable play tasks of a Windows game, primary first. Native-engine
/// tasks (DevilutionX) come first and are what Play starts; GOG DOSBox tasks
/// get a DOSBox Staging variant that replaces them as the default.
pub fn windows_tasks(dir: &Path, id: u64) -> Result<Vec<PlayTaskInfo>> {
    let info = read_manifest(dir, id)?;
    let engines = engine_tasks(dir, id);
    let default = match engines.first() {
        Some(_) => None,
        None => default_task(&info.play_tasks),
    };
    let engine_infos = engines
        .iter()
        .enumerate()
        .map(|(i, (index, name))| PlayTaskInfo {
            index: *index,
            name: (*name).to_owned(),
            is_default: i == 0,
            dosbox: false,
        });
    let staging = crate::dosbox::staging().is_some();
    let mut tasks: Vec<PlayTaskInfo> = Vec::new();
    for (index, t) in info
        .play_tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.launchable())
    {
        let name: String = t
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| t.path().rsplit(['\\', '/']).next().unwrap_or("").to_owned())
            .chars()
            .take(80)
            .collect();
        let is_default = Some(index) == default;
        let dos = staging
            && resolve_task(dir, t)
                .ok()
                .and_then(|r| dosbox_game(dir, &r))
                .is_some();
        if dos && index < DOSBOX_WIN_MAX {
            tasks.push(PlayTaskInfo {
                index: DOSBOX_WIN_BASE + index,
                name: format!("{name} (DOSBox Staging)"),
                is_default,
                dosbox: true,
            });
        }
        tasks.push(PlayTaskInfo {
            index,
            name: if dos {
                format!("{name} (GOG's DOSBox, via Wine)")
            } else {
                name
            },
            is_default: is_default && !dos,
            dosbox: false,
        });
    }
    tasks.sort_by_key(|t| !t.is_default);
    Ok(engine_infos.chain(tasks).collect())
}

/// A manifest task's program, working folder and arguments, resolved
/// inside the game folder (case-insensitively, as on Windows).
struct ResolvedTask {
    program: PathBuf,
    cwd: PathBuf,
    args: Vec<String>,
}

fn resolve_task(dir: &Path, task: &PlayTask) -> Result<ResolvedTask> {
    let rel = windows_rel(task.path());
    join_confined(dir, &rel)?;
    let program = crate::fsutil::resolve_ci(dir, &rel);
    if !program.is_file() {
        return Err(Error::Launch(format!("{} is missing", task.path())));
    }
    let cwd = match task.working_dir.as_deref().filter(|w| !w.is_empty()) {
        Some(w) => {
            let rel = windows_rel(w);
            join_confined(dir, &rel)?;
            crate::fsutil::resolve_ci(dir, &rel)
        }
        None => program
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.to_path_buf()),
    };
    let args = split_windows_args(task.arguments.as_deref().unwrap_or(""));
    Ok(ResolvedTask { program, cwd, args })
}

/// The programs an installed DOS game starts (the default task's, for a
/// Windows install), as [`crate::dosbox::programs`] has them.
pub fn dos_programs(dir: &Path, id: u64, windows: bool) -> Vec<String> {
    let game = if windows {
        read_manifest(dir, id).ok().and_then(|info| {
            let task = info.play_tasks.get(default_task(&info.play_tasks)?)?;
            dosbox_game(dir, &resolve_task(dir, task).ok()?)
        })
    } else {
        crate::dosbox::detect(dir)
    };
    game.map(|g| crate::dosbox::programs(&g.confs))
        .unwrap_or_default()
}

/// GOG's `DOSBOX\dosbox.exe -conf "..\x.conf" …` task as a DOSBox Staging game.
fn dosbox_game(dir: &Path, task: &ResolvedTask) -> Option<crate::dosbox::GogDosbox> {
    let is_dosbox = task
        .program
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("dosbox.exe"));
    if !is_dosbox {
        return None;
    }
    crate::dosbox::from_windows(dir, &task.cwd, &task.args)
}

/// Split a Windows command line the way most programs (MSVC's runtime) do:
/// whitespace separates, double quotes group, `\"` is a literal quote.
fn split_windows_args(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
                any = true;
            }
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    args.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        args.push(cur);
    }
    args
}

/// A play task from GOG's `goggame-<id>.info` manifest: `task` (an index
/// from [`windows_tasks`]) or the primary one. Paths in the manifest are
/// untrusted and confined to the game directory.
pub fn windows_spec(
    dir: &Path,
    id: u64,
    task: Option<usize>,
    options: crate::GameOptions,
    own: OwnFiles<'_>,
) -> Result<LaunchSpec> {
    match task {
        Some(t) if t >= DOSBOX_WIN_BASE => {}
        Some(t) if t >= ENGINE_TASK_BASE => return engine_spec(dir, id, t, own),
        None => {
            if let Some((t, _)) = engine_tasks(dir, id).first() {
                return engine_spec(dir, id, *t, own);
            }
        }
        Some(_) => {}
    }
    let info = read_manifest(dir, id)?;
    let (index, want_staging) = match task {
        Some(t) if t >= DOSBOX_WIN_BASE => (t - DOSBOX_WIN_BASE, true),
        Some(i) => (i, false),
        None => (
            default_task(&info.play_tasks)
                .ok_or_else(|| Error::Launch("the game manifest has no launchable task".into()))?,
            crate::dosbox::staging().is_some(),
        ),
    };
    let entry = info
        .play_tasks
        .get(index)
        .filter(|t| t.launchable())
        .ok_or_else(|| {
            Error::Launch("that launch option is no longer in the game manifest".into())
        })?;
    let resolved = resolve_task(dir, entry)?;

    if want_staging
        && let Some(program) = crate::dosbox::staging()
        && let Some(game) = dosbox_game(dir, &resolved)
    {
        return staging_spec(program, dir, game, options, own);
    }
    if task.is_some_and(|t| t >= DOSBOX_WIN_BASE) {
        return Err(Error::Launch(
            "DOSBox Staging or the game's DOSBox settings aren't available".into(),
        ));
    }
    Ok(LaunchSpec {
        program: resolved.program,
        args: resolved.args,
        cwd: resolved.cwd,
        windows: true,
        engine: false,
        env: Vec::new(),
    })
}

fn windows_rel(p: &str) -> PathBuf {
    p.split(['\\', '/']).filter(|s| !s.is_empty()).collect()
}

pub struct ResolvedRunner {
    pub program: PathBuf,
    pub is_umu: bool,
    /// umu only: `$PROTONPATH` (see [`crate::proton::protonpath`]).
    pub protonpath: Option<std::ffi::OsString>,
}

pub fn resolve_runner(pref: Runner) -> Option<ResolvedRunner> {
    let umu = || {
        which("umu-run").map(|program| ResolvedRunner {
            program,
            is_umu: true,
            protonpath: None,
        })
    };
    let wine = || {
        which("wine").map(|program| ResolvedRunner {
            program,
            is_umu: false,
            protonpath: None,
        })
    };
    match pref {
        Runner::Auto => umu().or_else(wine),
        Runner::Umu => umu(),
        Runner::Wine => wine(),
    }
}

/// What umu is doing before the game starts, read from the game log.
#[derive(Debug, PartialEq, Eq)]
pub enum UmuSetup {
    /// Nothing recognisable yet.
    Pending,
    /// Downloading or unpacking Proton / the Steam Linux Runtime.
    Busy(String),
    /// umu handed over to the game.
    Started,
}

/// Bytes read from the start or end of a log; logs can grow large.
const LOG_SCAN: u64 = 64 * 1024;

fn read_log(log: &Path, tail: bool) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(log) else {
        return String::new();
    };
    if tail {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(LOG_SCAN)));
    }
    let mut buf = Vec::new();
    let _ = f.take(LOG_SCAN).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Parse umu's start-up lines ("Downloading steamrt4 (…), please wait...",
/// "Extracting …", "Running '…' using runtime …").
pub fn umu_setup(log: &Path) -> UmuSetup {
    let text = read_log(log, false);
    let mut state = UmuSetup::Pending;
    for line in text.lines() {
        let line = line.trim();
        let msg = line.strip_prefix("INFO:").map(str::trim).unwrap_or(line);
        if msg.starts_with("Running '") {
            return UmuSetup::Started;
        }
        if msg.starts_with("Downloading ") || msg.starts_with("Extracting ") {
            let msg = msg
                .trim_end_matches("please wait...")
                .trim_end_matches([',', ' ', '.']);
            state = UmuSetup::Busy(msg.chars().take(160).collect());
        }
    }
    state
}

/// Why a game that closed right after starting did so, from its log.
pub fn quick_exit_reason(log: &Path, status: Option<std::process::ExitStatus>) -> String {
    let text = read_log(log, true);
    const MISSING: &str = "error while loading shared libraries: ";
    if let Some(i) = text.rfind(MISSING) {
        let lib: String = text[i + MISSING.len()..]
            .chars()
            .take_while(|c| *c != ':' && !c.is_whitespace())
            .take(100)
            .collect();
        return format!("it needs the library {lib}, which isn't available");
    }
    match status.and_then(|s| s.code()) {
        Some(code) if code != 0 => format!("it exited with error code {code}"),
        _ => "no error was reported".into(),
    }
}

/// A command through the Windows runner, in the game's own prefix.
fn runner_command(r: &ResolvedRunner, id: u64, prefix: &Path) -> Result<tokio::process::Command> {
    crate::fsutil::create_private_dir(prefix)?;
    let mut c = tokio::process::Command::new(&r.program);
    c.env("WINEPREFIX", prefix);
    if r.is_umu {
        c.env("GAMEID", format!("umu-{id}")).env("STORE", "gog");
        if let Some(p) = &r.protonpath {
            c.env("PROTONPATH", p);
        }
    }
    Ok(c)
}

fn with_log(cmd: &mut tokio::process::Command, log: &std::fs::File) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .kill_on_drop(false);
    #[cfg(unix)]
    cmd.process_group(0);
    Ok(())
}

/// System DLLs that GOG commonly replaces with a wrapper shipped next to the
/// game (GOG's dxcfg DirectX layer, cnc-ddraw, dgVoodoo, CD-audio `winmm`
/// shims). On Windows a DLL in the game folder wins; Wine prefers its
/// built-in one, which for old DirectDraw games often means a white screen.
/// Networking DLLs (e.g. IPX wrappers) are left to Wine on purpose.
const WRAPPER_DLLS: &[&str] = &[
    "ddraw", "d3d8", "d3d9", "d3dimm", "dinput", "dinput8", "dsound", "winmm",
];

/// `WINEDLLOVERRIDES` value preferring the game's own copy of any
/// [`WRAPPER_DLLS`] found in `dirs`, or `None` if there are none.
pub fn native_overrides(dirs: &[&Path]) -> Option<String> {
    let mut found: Vec<&str> = WRAPPER_DLLS
        .iter()
        .copied()
        .filter(|dll| {
            dirs.iter().any(|d| {
                std::fs::read_dir(d).is_ok_and(|rd| {
                    rd.flatten().any(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.eq_ignore_ascii_case(&format!("{dll}.dll")))
                            && e.file_type().is_ok_and(|t| t.is_file())
                    })
                })
            })
        })
        .collect();
    found.dedup();
    (!found.is_empty()).then(|| {
        found
            .iter()
            .map(|d| format!("{d}=n,b"))
            .collect::<Vec<_>>()
            .join(";")
    })
}

/// The system's libxcb, loaded ahead of the copy a native game bundles.
/// GOG's Linux games ship their own (often years old) X libraries and put
/// them first on the library path, but today's GL drivers need a newer
/// libxcb (`xcb_send_request_with_fds`, libxcb 1.12+): with the old one, GL
/// fails to start and the game quits (Victor Vran: exit code 139). libxcb
/// keeps its ABI, so the newer one serves the game too. `$LIB` is expanded
/// by the dynamic loader to each program's own library folder, so one value
/// covers 32- and 64-bit games, in the Flatpak (`lib/i386-linux-gnu`,
/// `lib/x86_64-linux-gnu`) and on distros (`lib32`/`lib`, `lib`/`lib64`).
/// Anything the user preloads themselves is kept, after ours.
const SYSTEM_XCB: &str = "/usr/$LIB/libxcb.so.1";

fn with_system_xcb(user: Option<&str>) -> String {
    match user.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) if u.split([' ', ':']).any(|x| x == SYSTEM_XCB) => u.to_owned(),
        Some(u) => format!("{SYSTEM_XCB}:{u}"),
        None => SYSTEM_XCB.to_owned(),
    }
}

/// Build the process for a launch spec. No shell is involved anywhere.
pub fn command(
    spec: &LaunchSpec,
    id: u64,
    runner: Option<&ResolvedRunner>,
    prefix: &Path,
    log: &std::fs::File,
    options: crate::GameOptions,
) -> Result<tokio::process::Command> {
    let mut cmd = if spec.windows {
        let r = runner.ok_or_else(|| {
            Error::Launch("this is a Windows game; install umu-launcher or wine to play it".into())
        })?;
        let mut c = runner_command(r, id, prefix)?;
        if options.wined3d {
            c.env("PROTON_USE_WINED3D", "1");
        }
        let exe_dir = spec.program.parent().unwrap_or(&spec.cwd);
        if let Some(ov) =
            native_overrides(&[exe_dir, &spec.cwd]).filter(|_| options.bundled_wrappers)
        {
            // Keep anything the user set themselves; theirs comes last and wins.
            let value = match std::env::var("WINEDLLOVERRIDES") {
                Ok(user) if !user.is_empty() => format!("{ov};{user}"),
                _ => ov,
            };
            c.env("WINEDLLOVERRIDES", value);
        }
        c.arg(&spec.program);
        c
    } else {
        let mut c = tokio::process::Command::new(&spec.program);
        if !spec.engine {
            c.env(
                "LD_PRELOAD",
                with_system_xcb(std::env::var("LD_PRELOAD").ok().as_deref()),
            );
        }
        c
    };
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .envs(spec.env.iter().map(|(k, v)| (k, v)));
    with_log(&mut cmd, log)?;
    Ok(cmd)
}

/// Import a `.reg` file into the game's prefix (silently: `regedit /S`).
pub fn regedit_command(
    id: u64,
    runner: &ResolvedRunner,
    prefix: &Path,
    reg_file: &Path,
    log: &std::fs::File,
) -> Result<tokio::process::Command> {
    let reg = reg_file
        .to_str()
        .filter(|s| s.starts_with('/'))
        .ok_or_else(|| Error::Launch("registry file path is not usable".into()))?;
    let mut cmd = runner_command(runner, id, prefix)?;
    cmd.arg("regedit")
        .arg("/S")
        .arg(format!("Z:{}", reg.replace('/', "\\")));
    with_log(&mut cmd, log)?;
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(data_dir: &Path) -> OwnFiles<'_> {
        OwnFiles {
            data_dir,
            id: 5,
            dos_keys: None,
        }
    }

    #[test]
    fn jazz2_gets_its_own_data_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, data) = (tmp.path().join("game"), tmp.path().join("data"));
        std::fs::create_dir(&game).unwrap();
        assert!(!is_jazz2(&game));
        std::fs::write(game.join("ANIMS.J2A"), b"x").unwrap();
        assert!(is_jazz2(&game));
        let program = tmp.path().join("jazz2");
        let spec = jazz2_with(program.clone(), &game, own(&data), None).unwrap();
        assert_eq!((&spec.program, &spec.cwd), (&program, &game));
        assert!(spec.engine);
        let home = data.join("jazz2/5");
        assert!(spec.env.contains(&("XDG_DATA_HOME", home.clone().into())));
        assert!(home.join("Jazz² Resurrection/Cache").is_dir());
        let link = home.join("Jazz² Resurrection/Source");
        assert_eq!(std::fs::read_link(&link).unwrap(), game);

        // The game moved: the link follows. A real folder is left alone.
        let moved = tmp.path().join("moved");
        std::fs::rename(&game, &moved).unwrap();
        assert_eq!(spec.args, ["/fullscreen"]);
        let spec = jazz2_with(program.clone(), &moved, own(&data), None).unwrap();
        assert!(spec.args.is_empty());
        assert_eq!(std::fs::read_link(&link).unwrap(), moved);
        std::fs::remove_file(&link).unwrap();
        std::fs::create_dir(&link).unwrap();
        std::fs::write(link.join("keep"), b"x").unwrap();
        assert!(jazz2_with(program, &moved, own(&data), None).is_err());
        assert!(link.join("keep").exists());
    }

    #[test]
    fn start_sh_binaries() {
        let crosscode = "cd \"${CURRENT_DIR}/game\" \nchmod +x * \n ./\"CrossCode\" \n";
        assert_eq!(start_sh_binary(crosscode), Some("CrossCode"));
        assert_eq!(
            start_sh_binary("  ./game.x86_64 --flag\n"),
            Some("game.x86_64")
        );
        assert_eq!(start_sh_binary("./\"../evil\"\n"), None);
        assert_eq!(start_sh_binary("./\"$BIN\"\n"), None);
        assert_eq!(start_sh_binary("echo hi\n"), None);
    }

    #[test]
    fn nwjs_games_are_found_and_started_directly() {
        let d = std::env::temp_dir().join(format!("goggles-nwjs-{}", std::process::id()));
        let game = d.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            d.join("start.sh"),
            "run_game() {\ncd game\n ./\"Cross Code\" \n}\n",
        )
        .unwrap();
        // Not NW.js yet: no package.json / resource pack.
        std::fs::write(game.join("Cross Code"), b"x").unwrap();
        assert!(nwjs_binary(&d).is_none());
        std::fs::write(game.join("package.json"), b"{}").unwrap();
        std::fs::write(game.join("nw_100_percent.pak"), b"").unwrap();
        assert_eq!(nwjs_binary(&d), Some(game.join("Cross Code")));
        let tasks = linux_tasks(&d);
        assert_eq!(
            tasks.iter().map(|t| t.index).collect::<Vec<_>>(),
            [NWJS_FIXED, NWJS_ORIGINAL]
        );
        let none = own(Path::new("/nonexistent"));
        let spec = linux_spec(&d, None, crate::GameOptions::default(), none).unwrap();
        assert_eq!(spec.program, game.join("Cross Code"));
        assert_eq!(spec.args, ["--disable-gpu-compositing"]);
        assert_eq!(spec.cwd, game);
        assert!(!spec.engine);
        let orig =
            linux_spec(&d, Some(NWJS_ORIGINAL), crate::GameOptions::default(), none).unwrap();
        assert_eq!(orig.program, d.join("start.sh"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn system_xcb_goes_first_and_once() {
        assert_eq!(with_system_xcb(None), "/usr/$LIB/libxcb.so.1");
        assert_eq!(with_system_xcb(Some("  ")), "/usr/$LIB/libxcb.so.1");
        assert_eq!(
            with_system_xcb(Some("/opt/mine.so")),
            "/usr/$LIB/libxcb.so.1:/opt/mine.so"
        );
        let already = "/opt/a.so /usr/$LIB/libxcb.so.1";
        assert_eq!(with_system_xcb(Some(already)), already);
    }

    #[test]
    fn windows_args_respect_quotes() {
        assert_eq!(
            split_windows_args(r#"-conf "..\a b.conf" -noconsole  -c "exit" "" x\"y"#),
            [
                "-conf",
                r"..\a b.conf",
                "-noconsole",
                "-c",
                "exit",
                "",
                "x\"y"
            ]
        );
        assert!(split_windows_args("   ").is_empty());
    }

    #[test]
    fn manifest_paths_ignore_case() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("DOSBox")).unwrap();
        std::fs::write(dir.join("DOSBox/DOSBox.exe"), b"").unwrap();
        let rel = windows_rel(r"DOSBOX\dosbox.exe");
        assert_eq!(
            crate::fsutil::resolve_ci(dir, &rel),
            dir.join("DOSBox/DOSBox.exe")
        );
        // Unknown names are kept as written.
        assert_eq!(
            crate::fsutil::resolve_ci(dir, Path::new("nope/x")),
            dir.join("nope/x")
        );
        assert_eq!(
            crate::fsutil::resolve_relative(dir, &dir.join("DOSBox"), r"..\dosbox\DOSBOX.EXE"),
            Some(dir.join("DOSBox/DOSBox.exe"))
        );
        assert_eq!(
            crate::fsutil::resolve_relative(dir, &dir.join("DOSBox"), r"..\..\x"),
            None
        );
    }

    #[test]
    fn devilutionx_tasks_need_the_data_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(engine_tasks_with(dir, DIABLO_GOG_ID, || true).is_empty());
        std::fs::write(dir.join("DIABDAT.MPQ"), b"").unwrap();
        // Other games, or no engine installed: nothing.
        assert!(engine_tasks_with(dir, 1, || true).is_empty());
        assert!(engine_tasks_with(dir, DIABLO_GOG_ID, || false).is_empty());
        let ids = |v: Vec<(usize, &str)>| v.into_iter().map(|(i, _)| i).collect::<Vec<_>>();
        assert_eq!(
            ids(engine_tasks_with(dir, DIABLO_GOG_ID, || true)),
            [DEVILUTIONX_DIABLO]
        );
        std::fs::create_dir(dir.join("hellfire")).unwrap();
        std::fs::write(dir.join("hellfire").join("HELLFIRE.MPQ"), b"").unwrap();
        assert_eq!(
            ids(engine_tasks_with(dir, DIABLO_GOG_ID, || true)),
            [DEVILUTIONX_DIABLO, DEVILUTIONX_HELLFIRE]
        );
        // A directory with the right name doesn't count.
        let tmp2 = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp2.path().join("diabdat.mpq")).unwrap();
        assert!(engine_tasks_with(tmp2.path(), DIABLO_GOG_ID, || true).is_empty());
    }

    #[test]
    fn umu_setup_states() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("g.log");
        assert_eq!(umu_setup(&log), UmuSetup::Pending);
        std::fs::write(&log, "INFO: umu-launcher version 1.4.4\nINFO: Downloading steamrt4 (SteamLinuxRuntime_4.tar.xz), please wait...\n").unwrap();
        assert_eq!(
            umu_setup(&log),
            UmuSetup::Busy("Downloading steamrt4 (SteamLinuxRuntime_4.tar.xz)".into())
        );
        std::fs::write(
            &log,
            "INFO: Downloading x...\nINFO: Running 'UMU-Proton' using runtime 'steamrt4'\n",
        )
        .unwrap();
        assert_eq!(umu_setup(&log), UmuSetup::Started);
    }

    #[test]
    fn quick_exit_names_missing_library() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("g.log");
        std::fs::write(&log, "Starting ScummVM\n/x/scummvm_x86_64: error while loading shared libraries: libjpeg.so.8: cannot open shared object file\nDone.\n").unwrap();
        assert_eq!(
            quick_exit_reason(&log, None),
            "it needs the library libjpeg.so.8, which isn't available"
        );
        std::fs::write(&log, "hi\n").unwrap();
        assert_eq!(quick_exit_reason(&log, None), "no error was reported");
    }

    #[test]
    fn manifest_paths_are_confined() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/game.exe"), b"MZ").unwrap();
        std::fs::write(
            dir.join("goggame-42.info"),
            r#"{"playTasks":[{"isPrimary":false,"type":"URLTask","path":"","link":"x"},
                {"isPrimary":true,"type":"FileTask","path":"bin\\game.exe","arguments":"-windowed"}]}"#,
        )
        .unwrap();
        let s = windows_spec(dir, 42, None, crate::GameOptions::default(), own(dir)).unwrap();
        assert_eq!(s.program, dir.join("bin/game.exe"));
        assert_eq!(s.args, vec!["-windowed"]);

        std::fs::write(
            dir.join("goggame-42.info"),
            r#"{"playTasks":[{"isPrimary":true,"type":"FileTask","path":"..\\..\\evil.exe"}]}"#,
        )
        .unwrap();
        assert!(windows_spec(dir, 42, None, crate::GameOptions::default(), own(dir)).is_err());
    }

    #[test]
    fn prefers_bundled_wrapper_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for f in ["DDRAW.dll", "wsock32.dll", "Storm.dll", "SMACKW32.DLL"] {
            std::fs::write(dir.join(f), b"MZ").unwrap();
        }
        std::fs::create_dir(dir.join("winmm.dll")).unwrap(); // a folder, not a DLL
        assert_eq!(native_overrides(&[dir, dir]).as_deref(), Some("ddraw=n,b"));
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(native_overrides(&[empty.path()]), None);
    }

    #[test]
    fn lists_launchable_tasks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("dx")).unwrap();
        std::fs::create_dir_all(dir.join("hellfire")).unwrap();
        std::fs::write(dir.join("dx/DiabloLauncher.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("hellfire/hellfire.exe"), b"MZ").unwrap();
        // Shape of Diablo's real manifest, nulls included.
        std::fs::write(
            dir.join("goggame-7.info"),
            r#"{"playTasks":[
                {"isPrimary":true,"type":"FileTask","name":"Diablo","path":"dx/DiabloLauncher.exe","arguments":null,"workingDir":"dx","category":"launcher"},
                {"type":"FileTask","name":"Hellfire","path":"hellfire/hellfire.exe","workingDir":"hellfire","category":"game"},
                {"type":"FileTask","name":"Manual","path":"MANUAL.PDF","category":"document"},
                {"type":"URLTask","name":"Support","category":"document"}]}"#,
        )
        .unwrap();
        let tasks = windows_tasks(dir, 7).unwrap();
        // GOG's primary task is only a launcher, so Play starts the game.
        assert_eq!(
            tasks
                .iter()
                .map(|t| (t.index, t.name.as_str(), t.is_default))
                .collect::<Vec<_>>(),
            vec![(1, "Hellfire", true), (0, "Diablo", false)]
        );
        assert_eq!(
            windows_spec(dir, 7, None, crate::GameOptions::default(), own(dir))
                .unwrap()
                .program,
            dir.join("hellfire/hellfire.exe")
        );
        let s = windows_spec(dir, 7, Some(1), crate::GameOptions::default(), own(dir)).unwrap();
        assert_eq!(s.program, dir.join("hellfire/hellfire.exe"));
        assert_eq!(s.cwd, dir.join("hellfire"));
        assert!(
            windows_spec(dir, 7, Some(2), crate::GameOptions::default(), own(dir)).is_err(),
            "documents can't be launched"
        );
        assert!(windows_spec(dir, 7, Some(9), crate::GameOptions::default(), own(dir)).is_err());
    }
}
