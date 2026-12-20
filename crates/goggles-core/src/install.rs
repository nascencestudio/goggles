//! Turning a verified installer into an installed game.
//!
//! * Linux `.sh` installers are MojoSetup/makeself scripts with a zip appended.
//!   We never run them: we read the zip directly and extract `data/noarch/`.
//! * Windows `.exe` installers are Inno Setup; we unpack them with
//!   `innoextract` (no Wine, no installer code executed).
//!
//! Everything is extracted into a staging directory first and renamed into
//! place only when complete, so a crash never leaves a half-installed game.

use std::fs::File;
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::error::{Error, Result};
use crate::fsutil::{self, join_confined};

const LINUX_PAYLOAD_PREFIX: &str = "data/noarch/";
/// Refuse archives claiming more than this much data (zip-bomb guard).
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000_000;

/// Extract a GOG Linux installer's game files into `target` (must not exist).
/// Runs on blocking threads; extraction is parallel across CPU cores.
pub fn extract_linux_installer(installer: &Path, target: &Path) -> Result<()> {
    let archive = zip::ZipArchive::new(File::open(installer)?)?;
    let n = archive.len();
    if n > MAX_ENTRIES {
        return Err(Error::Install("installer has too many entries".into()));
    }

    // Plan: validate every entry up front, before writing anything.
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut links = Vec::new();
    let mut total: u64 = 0;
    let mut archive = archive;
    for i in 0..n {
        let entry = archive.by_index_raw(i)?;
        let name = entry.name()?.into_owned();
        let Some(rel) = name.strip_prefix(LINUX_PAYLOAD_PREFIX) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        // enclosed_name rejects absolute paths and `..` traversal; we then
        // re-check against our own stricter join.
        if entry.enclosed_name().is_none() {
            return Err(Error::UnsafePath(name));
        }
        let dest = join_confined(target, Path::new(rel))?;
        total = total.saturating_add(entry.size());
        if total > MAX_TOTAL_BYTES {
            return Err(Error::Install(
                "installer claims an implausible size".into(),
            ));
        }
        if entry.is_dir() {
            dirs.push(dest);
        } else if entry.is_symlink() {
            links.push((i, rel.to_owned(), dest));
        } else {
            files.push((i, dest, entry.unix_mode()));
        }
    }
    if files.is_empty() {
        return Err(Error::Install("installer contains no game files".into()));
    }

    fsutil::create_private_dir(target)?;
    for d in &dirs {
        std::fs::create_dir_all(d)?;
    }

    // Each worker opens its own handle so reads don't contend on one seek
    // position. Work is split round-robin, which balances well because
    // archives interleave large and small files.
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    std::thread::scope(|scope| -> Result<()> {
        let handles: Vec<_> = (0..workers)
            .map(|w| {
                let mine: Vec<_> = files.iter().skip(w).step_by(workers).collect();
                scope.spawn(move || -> Result<()> {
                    let mut archive = zip::ZipArchive::new(File::open(installer)?)?;
                    let mut buf = vec![0u8; 256 * 1024];
                    for (idx, dest, mode) in mine {
                        let mut entry = archive.by_index(*idx)?;
                        if let Some(parent) = dest.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        let mut out = BufWriter::with_capacity(1 << 20, File::create(dest)?);
                        let mut written: u64 = 0;
                        loop {
                            let k = entry.read(&mut buf)?;
                            if k == 0 {
                                break;
                            }
                            written += k as u64;
                            if written > entry.size() {
                                return Err(Error::Install(
                                    "archive entry larger than declared".into(),
                                ));
                            }
                            std::io::Write::write_all(&mut out, &buf[..k])?;
                        }
                        let f = out.into_inner().map_err(|e| e.into_error())?;
                        set_mode(&f, *mode)?;
                    }
                    Ok(())
                })
            })
            .collect();
        for h in handles {
            h.join()
                .map_err(|_| Error::Install("extraction thread panicked".into()))??;
        }
        Ok(())
    })?;

    // Symlinks last, and only if they stay inside the game directory.
    for (idx, rel, dest) in links {
        let entry = archive.by_index(idx)?;
        let mut target_str = String::new();
        entry.take(4096).read_to_string(&mut target_str)?;
        let link_target = Path::new(&target_str);
        let parent_rel = Path::new(&rel).parent().unwrap_or(Path::new(""));
        if !symlink_stays_inside(parent_rel, link_target) || has_symlink_ancestor(target, &dest) {
            tracing::warn!("skipping symlink {rel} -> {target_str}: points outside the game");
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        make_symlink(link_target, &dest)?;
    }
    Ok(())
}

/// True if any directory between `root` and `path` is a symlink. Lexical
/// symlink checks are only sound when the link's parent chain is real
/// directories; otherwise `d -> .` followed by `d/e -> ..` would escape.
fn has_symlink_ancestor(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return true;
    };
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for c in comps.iter().take(comps.len().saturating_sub(1)) {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return true,
            _ => {}
        }
    }
    false
}

/// Lexically resolve `target` relative to `link_dir` (both relative to the
/// game root) and check it never climbs above the root.
fn symlink_stays_inside(link_dir: &Path, target: &Path) -> bool {
    use std::path::Component;
    if target.is_absolute() {
        return false;
    }
    let mut depth: i64 = link_dir
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count() as i64;
    for c in target.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

#[cfg(unix)]
fn make_symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}
#[cfg(not(unix))]
fn make_symlink(_target: &Path, _link: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_mode(f: &File, mode: Option<u32>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Keep only rwx bits (never setuid/setgid/sticky), drop group/other
    // write, and always let the owner read and write.
    let m = (mode.unwrap_or(0o644) & 0o755) | 0o600;
    f.set_permissions(std::fs::Permissions::from_mode(m))?;
    Ok(())
}
#[cfg(not(unix))]
fn set_mode(_f: &File, _mode: Option<u32>) -> Result<()> {
    Ok(())
}

/// Unpack a Windows (Inno Setup) installer with innoextract into `target`.
/// `setup` is the `.exe`; any `.bin` parts must sit next to it.
pub async fn extract_windows_installer(
    innoextract: &Path,
    setup: &Path,
    target: &Path,
    log: &Path,
) -> Result<()> {
    fsutil::create_private_dir(target)?;
    let log_file = std::fs::File::create(log)?;
    let status = tokio::process::Command::new(innoextract)
        .arg("--gog")
        .arg("--exclude-temp")
        .arg("--silent")
        .arg("--output-dir")
        .arg(target)
        .arg(setup)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file)
        .kill_on_drop(true)
        .status()
        .await?;
    if !status.success() {
        return Err(Error::Install(format!(
            "innoextract failed (exit {}); see {}",
            status.code().unwrap_or(-1),
            log.display()
        )));
    }
    // innoextract puts the {app} directory in `app/`; hoist it up.
    let app = target.join("app");
    if app.is_dir() {
        for entry in std::fs::read_dir(&app)? {
            let entry = entry?;
            let dest = target.join(entry.file_name());
            if !dest.exists() {
                std::fs::rename(entry.path(), dest)?;
            }
        }
        let _ = std::fs::remove_dir_all(&app);
    }
    sanitize_tree(target)?;
    Ok(())
}

/// After an external unpacker (innoextract) ran: remove any symlink (Inno
/// Setup installers have none, so one is never legitimate) and clear
/// setuid/setgid/sticky and group/world-write bits. Walks without following
/// links. Returns how many symlinks were removed.
fn sanitize_tree(root: &Path) -> Result<usize> {
    let mut removed = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_symlink() {
                tracing::warn!(
                    "removing symlink {} from unpacked installer",
                    path.display()
                );
                std::fs::remove_file(&path)?;
                removed += 1;
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = entry.metadata()?.permissions().mode();
                let safe = mode & 0o755 | if ft.is_dir() { 0o700 } else { 0o600 };
                if mode & 0o7777 != safe {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(safe))?;
                }
            }
            if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(removed)
}

/// Move a finished staging directory to its final home under `root`,
/// choosing a free name. Returns the final path.
pub fn finalize(staging: &Path, root: &Path, dir_name: &str, id: u64) -> Result<PathBuf> {
    let mut dest = root.join(dir_name);
    if dest.exists() {
        dest = root.join(format!("{dir_name} ({id})"));
    }
    if dest.exists() {
        return Err(Error::Install(format!("{} already exists", dest.display())));
    }
    std::fs::rename(staging, &dest)?;
    Ok(dest)
}

/// Delete an installed game's directory, but only if it really lives inside
/// the install root. Guards against a tampered install record.
pub fn remove_game_dir(root: &Path, dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !fsutil::is_strictly_inside(root, dir) {
        return Err(Error::UnsafePath(dir.display().to_string()));
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// One change `apply_update` made, kept so a failure can undo it. Paths are
/// relative to the game folder.
enum Step {
    /// Moved in from staging; nothing was there before.
    Added(PathBuf),
    /// The old entry was moved to the backup folder first.
    Replaced(PathBuf),
}

/// Lay an unpacked newer installer (`staging`) over an installed game.
///
/// Files the new installer has replace the old ones; everything else in the
/// game folder stays, so saves and settings that games keep next to
/// themselves survive. Each replaced entry is moved to `backup` first, and
/// if any step fails, every change is undone. `backup` is removed on
/// success.
///
/// Only real directories are descended into: a symlink in the game folder
/// is replaced, never followed. Everything here is renames, so `staging`,
/// `game` and `backup` must be on one filesystem.
pub fn apply_update(staging: &Path, game: &Path, backup: &Path) -> Result<()> {
    if !std::fs::symlink_metadata(game)?.is_dir() {
        return Err(Error::UnsafePath(game.display().to_string()));
    }
    // Left over from an update that was interrupted: the game holds a mix
    // of old and new files, and laying the new files over it again (which
    // this does) repairs it.
    if std::fs::symlink_metadata(backup).is_ok() {
        std::fs::remove_dir_all(backup)?;
    }
    fsutil::create_private_dir(backup)?;
    let mut journal = Vec::new();
    match merge_dir(staging, game, backup, Path::new(""), &mut journal) {
        Ok(()) => {
            if let Err(e) = std::fs::remove_dir_all(backup) {
                tracing::warn!("couldn't remove {}: {e}", backup.display());
            }
            Ok(())
        }
        Err(e) => {
            undo(game, backup, &journal);
            Err(e)
        }
    }
}

fn merge_dir(
    staging: &Path,
    game: &Path,
    backup: &Path,
    rel: &Path,
    journal: &mut Vec<Step>,
) -> Result<()> {
    let mut entries = std::fs::read_dir(staging.join(rel))?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let rel = rel.join(entry.file_name());
        let (src, dest) = (entry.path(), game.join(&rel));
        let src_is_dir = entry.file_type()?.is_dir();
        match std::fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::rename(&src, &dest)?;
                journal.push(Step::Added(rel));
            }
            Err(e) => return Err(e.into()),
            // `symlink_metadata` doesn't follow links, so this is a real dir.
            Ok(m) if m.is_dir() && src_is_dir => merge_dir(staging, game, backup, &rel, journal)?,
            Ok(_) => {
                let saved = backup.join(&rel);
                if let Some(parent) = saved.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::rename(&dest, &saved)?;
                journal.push(Step::Replaced(rel));
                std::fs::rename(&src, &dest)?;
            }
        }
    }
    Ok(())
}

fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Put the game folder back the way it was before `apply_update` started.
fn undo(game: &Path, backup: &Path, journal: &[Step]) {
    for step in journal.iter().rev() {
        let result = match step {
            Step::Added(rel) => remove_entry(&game.join(rel)),
            Step::Replaced(rel) => remove_entry(&game.join(rel))
                .and_then(|()| std::fs::rename(backup.join(rel), game.join(rel))),
        };
        if let Err(e) = result {
            let rel = match step {
                Step::Added(r) | Step::Replaced(r) => r,
            };
            tracing::error!("couldn't undo the update of {}: {e}", rel.display());
        }
    }
}

/// Total size of a directory tree in bytes (does not follow symlinks).
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[cfg(unix)]
    #[test]
    fn sanitize_removes_symlinks_and_risky_bits() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/game.exe"), b"x").unwrap();
        std::fs::set_permissions(
            root.join("sub/game.exe"),
            std::fs::Permissions::from_mode(0o6777),
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("sub/evil")).unwrap();
        std::os::unix::fs::symlink("..", root.join("up")).unwrap();
        assert_eq!(sanitize_tree(root).unwrap(), 2);
        assert!(std::fs::symlink_metadata(root.join("sub/evil")).is_err());
        assert!(std::fs::symlink_metadata(root.join("up")).is_err());
        let mode = std::fs::metadata(root.join("sub/game.exe"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, 0o755);
    }

    fn build_fake_installer(
        dir: &Path,
        entries: &[(&str, &[u8])],
        link: Option<(&str, &str)>,
    ) -> PathBuf {
        let mut zipbuf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut zipbuf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o755);
            for (name, data) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            if let Some((name, target)) = link {
                w.add_symlink(name, target, opts).unwrap();
            }
            w.finish().unwrap();
        }
        // Prepend a shell-script stub like makeself does.
        let mut bytes = b"#!/bin/sh\necho this must never run\nexit 1\n".repeat(50);
        bytes.extend_from_slice(zipbuf.get_ref());
        let p = dir.join("game.sh");
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn extracts_noarch_payload_from_script_with_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = build_fake_installer(
            tmp.path(),
            &[
                ("scripts/postinstall.sh", b"rm -rf /"),
                ("data/noarch/start.sh", b"#!/bin/sh\n"),
                ("data/noarch/game/data.pak", &vec![7u8; 300_000]),
                ("data/noarch/game/lib/libfoo.so.1", b"elf"),
            ],
            Some(("data/noarch/game/lib/libfoo.so", "libfoo.so.1")),
        );
        let target = tmp.path().join("out");
        extract_linux_installer(&inst, &target).unwrap();
        assert!(target.join("start.sh").is_file());
        assert!(!target.join("scripts").exists());
        assert_eq!(
            std::fs::read(target.join("game/data.pak")).unwrap().len(),
            300_000
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(target.join("start.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
            assert!(
                std::fs::symlink_metadata(target.join("game/lib/libfoo.so"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
    }

    #[test]
    fn refuses_escaping_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = build_fake_installer(
            tmp.path(),
            &[("data/noarch/start.sh", b"x")],
            Some(("data/noarch/evil", "../../../../etc/passwd")),
        );
        let target = tmp.path().join("out");
        extract_linux_installer(&inst, &target).unwrap();
        assert!(std::fs::symlink_metadata(target.join("evil")).is_err());
    }

    #[test]
    fn refuses_chained_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let mut zipbuf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut zipbuf);
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("data/noarch/start.sh", o).unwrap();
            w.write_all(b"x").unwrap();
            w.add_symlink("data/noarch/d", ".", o).unwrap();
            w.add_symlink("data/noarch/d/e", "..", o).unwrap();
            w.finish().unwrap();
        }
        let inst = tmp.path().join("g.sh");
        std::fs::write(&inst, zipbuf.get_ref()).unwrap();
        let target = tmp.path().join("out");
        extract_linux_installer(&inst, &target).unwrap();
        assert!(std::fs::symlink_metadata(target.join("e")).is_err());
    }

    #[test]
    fn symlink_logic() {
        assert!(symlink_stays_inside(Path::new("a/b"), Path::new("../c")));
        assert!(symlink_stays_inside(Path::new("a"), Path::new("../c")));
        assert!(!symlink_stays_inside(Path::new("a"), Path::new("../../c")));
        assert!(!symlink_stays_inside(Path::new(""), Path::new("/etc")));
    }

    #[test]
    fn remove_refuses_outside_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(root.join("game")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert!(remove_game_dir(&root, &other).is_err());
        assert!(remove_game_dir(&root, &root).is_err());
        assert!(remove_game_dir(&root, &root.join("game/..")).is_err());
        remove_game_dir(&root, &root.join("game")).unwrap();
        assert!(!root.join("game").exists());
        assert!(other.exists());
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    fn text(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn update_lays_new_files_over_the_game_and_keeps_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, new, backup) = (
            tmp.path().join("game"),
            tmp.path().join("new"),
            tmp.path().join("backup"),
        );
        let outside = tmp.path().join("outside");
        put(&game.join("game.exe"), "old");
        put(&game.join("save/slot1"), "my save");
        put(&game.join("data/a.pak"), "old a");
        put(&outside.join("keep"), "outside");
        std::os::unix::fs::symlink(&outside, game.join("linked")).unwrap();
        put(&new.join("game.exe"), "new");
        put(&new.join("data/a.pak"), "new a");
        put(&new.join("data/b.pak"), "new b");
        put(&new.join("linked/keep"), "replaced");

        apply_update(&new, &game, &backup).unwrap();
        assert_eq!(text(&game.join("game.exe")), "new");
        assert_eq!(text(&game.join("data/a.pak")), "new a");
        assert_eq!(text(&game.join("data/b.pak")), "new b");
        assert_eq!(text(&game.join("save/slot1")), "my save");
        // The symlink was replaced by the real folder, not written through.
        assert!(
            !std::fs::symlink_metadata(game.join("linked"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(text(&outside.join("keep")), "outside");
        assert!(!backup.exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_update_is_undone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (game, new, backup) = (
            tmp.path().join("game"),
            tmp.path().join("new"),
            tmp.path().join("backup"),
        );
        put(&game.join("a.exe"), "old");
        put(&game.join("z/old"), "old z");
        put(&new.join("a.exe"), "new");
        put(&new.join("b.dat"), "new");
        put(&new.join("z/new"), "new z");
        // Entries are applied in name order: a.exe and b.dat succeed, then
        // writing into the read-only z fails.
        std::fs::set_permissions(game.join("z"), std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = apply_update(&new, &game, &backup);
        std::fs::set_permissions(game.join("z"), std::fs::Permissions::from_mode(0o700)).unwrap();
        if nix_is_root() {
            return; // root ignores the read-only bit; nothing to test
        }
        assert!(result.is_err());
        assert_eq!(text(&game.join("a.exe")), "old");
        assert!(!game.join("b.dat").exists());
        assert!(!game.join("z/new").exists());
        assert_eq!(text(&game.join("z/old")), "old z");
    }

    #[cfg(unix)]
    fn nix_is_root() -> bool {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
    }

    #[test]
    fn update_refuses_a_symlinked_game_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let new = tmp.path().join("new");
            put(&new.join("x"), "x");
            assert!(apply_update(&new, &link, &tmp.path().join("b")).is_err());
            assert!(!real.join("x").exists());
        }
    }
}
