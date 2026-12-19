//! Small filesystem helpers: private directories, atomic writes, path checks.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};

/// Create `dir` (and parents) readable only by the current user.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `bytes` to `path` atomically: temp file in the same directory,
/// fsync, then rename. Readers never see a half-written file, and a crash
/// mid-write leaves the previous version intact. The file is mode 0600.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::UnsafePath(path.display().to_string()))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::UnsafePath(path.display().to_string()))?;
    let mut tmp_name = name.to_os_string();
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp = dir.join(tmp_name);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Load JSON from `path`, or `T::default()` if the file does not exist.
/// A corrupt file is moved aside (not silently overwritten) and defaults used.
pub fn load_json_or_default<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("{} is corrupt ({e}); moving it aside", path.display());
                let _ = std::fs::rename(path, path.with_extension("corrupt"));
                T::default()
            }
        },
        Err(_) => T::default(),
    }
}

pub fn save_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
}

/// Turn a game title into a safe, human-readable directory name.
/// Only ASCII alphanumerics, space, dash, underscore and dot survive; the
/// result never starts with a dot and is never empty.
pub fn safe_dir_name(title: &str, fallback_id: u64) -> String {
    let mut out = String::with_capacity(title.len());
    for c in title.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
            out.push(c);
        } else if c == ':' || c == '/' || c == '\\' {
            out.push(' ');
        }
    }
    let collapsed: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c == '.' || c == ' ');
    let trimmed: String = trimmed.chars().take(100).collect();
    if trimmed.is_empty() {
        format!("game-{fallback_id}")
    } else {
        trimmed
    }
}

/// Make a single file name taken from a URL safe to create on disk.
pub fn safe_file_name(raw: &str) -> Option<String> {
    let decoded = percent_decode(raw);
    let name: String = decoded
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '(' | ')' | '+'))
        .take(200)
        .collect();
    let name = name.trim_start_matches('.').to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// Join a relative path from untrusted data (archive entry, game manifest)
/// onto `root`, rejecting absolute paths, `..`, and anything else that could
/// point outside `root`. Purely lexical: does not touch the filesystem.
pub fn join_confined(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut out = root.to_path_buf();
    let mut depth = 0usize;
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                out.push(part);
                depth += 1;
            }
            Component::CurDir => {}
            _ => return Err(Error::UnsafePath(rel.display().to_string())),
        }
    }
    if depth == 0 {
        return Err(Error::UnsafePath(rel.display().to_string()));
    }
    Ok(out)
}

/// `root.join(rel)` with each component matched case-insensitively against
/// what's on disk, as Windows would (GOG's manifests say `DOSBOX\dosbox.exe`
/// for a file installed as `DOSBOX/DOSBox.exe`). An exact match wins; a
/// component with no match is kept as written. `rel` must already be
/// confined (see [`join_confined`]).
pub fn resolve_ci(root: &Path, rel: &Path) -> PathBuf {
    let mut out = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            continue;
        };
        let exact = out.join(part);
        if std::fs::symlink_metadata(&exact).is_ok() {
            out = exact;
            continue;
        }
        let found = part.to_str().and_then(|want| {
            std::fs::read_dir(&out).ok()?.flatten().find_map(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(want))
                    .then(|| e.path())
            })
        });
        out = found.unwrap_or(exact);
    }
    out
}

/// A Windows-style relative path (`..\x.conf`) taken from `base` (a folder
/// inside `root`), resolved lexically and case-insensitively. `None` if it
/// would leave `root`, is absolute, or names a drive.
pub fn resolve_relative(root: &Path, base: &Path, path: &str) -> Option<PathBuf> {
    if path.contains(':') || path.starts_with(['\\', '/']) {
        return None;
    }
    let mut parts: Vec<String> = base
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| match c {
            Component::Normal(p) => p.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Option<_>>()?;
    for part in path.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p.to_owned()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let rel: PathBuf = parts.iter().collect();
    Some(resolve_ci(root, &rel))
}

/// True if `child` resolves (following symlinks) to a path strictly inside
/// `root`. Both paths must exist.
pub fn is_strictly_inside(root: &Path, child: &Path) -> bool {
    match (root.canonicalize(), child.canonicalize()) {
        (Ok(r), Ok(c)) => c != r && c.starts_with(&r),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_names_are_safe() {
        assert_eq!(
            safe_dir_name("The Witcher 3: Wild Hunt", 1),
            "The Witcher 3 Wild Hunt"
        );
        assert_eq!(safe_dir_name("../../etc", 7), "etc");
        assert_eq!(safe_dir_name("...", 7), "game-7");
        assert_eq!(safe_dir_name("Ōkami™", 9), "kami");
        assert_eq!(safe_dir_name("a/b\\c", 1), "a b c");
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(
            safe_file_name("setup_game_1.0.exe").as_deref(),
            Some("setup_game_1.0.exe")
        );
        assert_eq!(
            safe_file_name("..%2F..%2Fpasswd").as_deref(),
            Some("passwd")
        );
        assert_eq!(safe_file_name("%2E%2E"), None);
        assert_eq!(
            safe_file_name("game%20name.sh").as_deref(),
            Some("gamename.sh")
        );
    }

    #[test]
    fn confined_join_rejects_escapes() {
        let root = Path::new("/games/x");
        assert!(join_confined(root, Path::new("a/b.txt")).is_ok());
        assert!(join_confined(root, Path::new("./a")).is_ok());
        assert!(join_confined(root, Path::new("../a")).is_err());
        assert!(join_confined(root, Path::new("a/../../b")).is_err());
        assert!(join_confined(root, Path::new("/etc/passwd")).is_err());
        assert!(join_confined(root, Path::new("")).is_err());
    }
}
