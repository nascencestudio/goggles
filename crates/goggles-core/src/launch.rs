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
const _: () = assert!(
    ENGINE_TASK_BASE > 10_000,
    "must stay out of manifest index range"
);

/// The DevilutionX binary: next to Goggles' own (the Flatpak builds it into
/// /app/bin), else a system install on PATH.
fn devilutionx() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("devilutionx")))
        .filter(|p| is_executable(p))
        .or_else(|| which("devilutionx"))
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
fn engine_spec(dir: &Path, id: u64, task: usize) -> Result<LaunchSpec> {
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

fn is_executable(p: &Path) -> bool {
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
/// tasks (DevilutionX) come first and are what Play starts.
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
        });
    let mut tasks: Vec<PlayTaskInfo> = info
        .play_tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.launchable())
        .map(|(index, t)| PlayTaskInfo {
            index,
            name: t
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| t.path().rsplit(['\\', '/']).next().unwrap_or("").to_owned())
                .chars()
                .take(80)
                .collect(),
            is_default: Some(index) == default,
        })
        .collect();
    tasks.sort_by_key(|t| !t.is_default);
    Ok(engine_infos.chain(tasks).collect())
}

/// A play task from GOG's `goggame-<id>.info` manifest: `task` (an index
/// from [`windows_tasks`]) or the primary one. Paths in the manifest are
/// untrusted and confined to the game directory.
pub fn windows_spec(dir: &Path, id: u64, task: Option<usize>) -> Result<LaunchSpec> {
    match task {
        Some(t) if t >= ENGINE_TASK_BASE => return engine_spec(dir, id, t),
        None => {
            if let Some((t, _)) = engine_tasks(dir, id).first() {
                return engine_spec(dir, id, *t);
            }
        }
        Some(_) => {}
    }
    let info = read_manifest(dir, id)?;
    let task = match task {
        Some(i) => info
            .play_tasks
            .get(i)
            .filter(|t| t.launchable())
            .ok_or_else(|| {
                Error::Launch("that launch option is no longer in the game manifest".into())
            })?,
        None => default_task(&info.play_tasks)
            .and_then(|i| info.play_tasks.get(i))
            .ok_or_else(|| Error::Launch("the game manifest has no launchable task".into()))?,
    };

    let program = join_confined(dir, &windows_rel(task.path()))?;
    if !program.is_file() {
        return Err(Error::Launch(format!("{} is missing", task.path())));
    }
    let cwd = match task.working_dir.as_deref().filter(|w| !w.is_empty()) {
        Some(w) => join_confined(dir, &windows_rel(w))?,
        None => program
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.to_path_buf()),
    };
    let args = task
        .arguments
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    Ok(LaunchSpec {
        program,
        args,
        cwd,
        windows: true,
        engine: false,
    })
}

fn windows_rel(p: &str) -> PathBuf {
    p.split(['\\', '/']).filter(|s| !s.is_empty()).collect()
}

pub struct ResolvedRunner {
    pub program: PathBuf,
    pub is_umu: bool,
}

pub fn resolve_runner(pref: Runner) -> Option<ResolvedRunner> {
    let umu = || {
        which("umu-run").map(|program| ResolvedRunner {
            program,
            is_umu: true,
        })
    };
    let wine = || {
        which("wine").map(|program| ResolvedRunner {
            program,
            is_umu: false,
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
        tokio::process::Command::new(&spec.program)
    };
    cmd.args(&spec.args).current_dir(&spec.cwd);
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
        let s = windows_spec(dir, 42, None).unwrap();
        assert_eq!(s.program, dir.join("bin/game.exe"));
        assert_eq!(s.args, vec!["-windowed"]);

        std::fs::write(
            dir.join("goggame-42.info"),
            r#"{"playTasks":[{"isPrimary":true,"type":"FileTask","path":"..\\..\\evil.exe"}]}"#,
        )
        .unwrap();
        assert!(windows_spec(dir, 42, None).is_err());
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
            windows_spec(dir, 7, None).unwrap().program,
            dir.join("hellfire/hellfire.exe")
        );
        let s = windows_spec(dir, 7, Some(1)).unwrap();
        assert_eq!(s.program, dir.join("hellfire/hellfire.exe"));
        assert_eq!(s.cwd, dir.join("hellfire"));
        assert!(
            windows_spec(dir, 7, Some(2)).is_err(),
            "documents can't be launched"
        );
        assert!(windows_spec(dir, 7, Some(9)).is_err());
    }
}
