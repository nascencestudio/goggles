//! Proton builds for Windows games run through umu-launcher.
//!
//! umu keeps its Proton builds in `<data>/Steam/compatibilitytools.d` and
//! picks one through `$PROTONPATH`: unset means the latest UMU-Proton,
//! `GE-Proton` the latest GE-Proton, and a folder path that exact build.
//! Goggles adds a per-game choice on top, and can download specific
//! GE-Proton releases into the same folder (checked against both the SHA-512
//! file GE publishes and the SHA-256 digest GitHub reports).

use std::ffi::OsString;
use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::io::AsyncWriteExt;
pub use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};

/// Which Proton a Windows game runs with (through umu).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtonChoice {
    /// umu's default: the latest UMU-Proton, kept up to date by umu.
    #[default]
    Default,
    /// The latest GE-Proton, downloaded and updated by umu.
    GeLatest,
    /// One installed build, by folder name; it never changes by itself.
    Build(String),
}

impl ProtonChoice {
    pub fn label(&self) -> String {
        match self {
            ProtonChoice::Default => "Default (UMU-Proton, latest)".into(),
            ProtonChoice::GeLatest => "GE-Proton (latest)".into(),
            ProtonChoice::Build(name) => name.clone(),
        }
    }
}

/// A Proton build found in the compatibility tools folder.
#[derive(Debug, Clone, Serialize)]
pub struct ProtonBuild {
    pub name: String,
    pub size: u64,
    /// Downloaded by Goggles, so Goggles may remove it. Builds umu fetched
    /// (or Steam tools on a native install) are left alone.
    pub downloaded_here: bool,
}

/// Written into each build Goggles downloads.
const MARKER: &str = ".goggles-downloaded";
const GE_REPO: &str = "GloriousEggroll/proton-ge-custom";
/// GE-Proton tarballs are ~0.5 GB; anything far bigger isn't one.
const MAX_TARBALL: u64 = 3 << 30;
const MAX_UNPACKED: u64 = 12 << 30;
const MAX_ENTRIES: usize = 400_000;

/// Where umu keeps Proton: the same rules umu-launcher uses.
pub fn compat_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let data = if std::env::var_os("container").is_some_and(|v| v == "flatpak") {
        env("HOST_XDG_DATA_HOME")
    } else {
        env("XDG_DATA_HOME")
    }
    .filter(|p| p.is_absolute())
    .or_else(|| env("HOME").map(|h| h.join(".local/share")))?;
    Some(data.join("Steam").join("compatibilitytools.d"))
}

/// A folder name we are willing to use as a build name.
pub fn valid_build_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

/// Installed Proton builds, newest first. Only folders that hold a `proton`
/// script count; umu's runtime tools (umu-scout and the like) don't.
pub fn installed() -> Vec<ProtonBuild> {
    let Some(dir) = compat_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut builds: Vec<ProtonBuild> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let path = e.path();
            (valid_build_name(&name) && path.join("proton").is_file()).then(|| ProtonBuild {
                size: 0,
                downloaded_here: path.join(MARKER).is_file(),
                name,
            })
        })
        .collect();
    builds.sort_by_cached_key(|b| std::cmp::Reverse(natural_key(&b.name)));
    builds
}

/// Disk use of a build (slow-ish: walks the tree; call off the UI thread).
pub fn build_size(name: &str) -> u64 {
    fn walk(p: &Path) -> u64 {
        let Ok(rd) = std::fs::read_dir(p) else {
            return 0;
        };
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => 0,
            })
            .sum()
    }
    match compat_dir() {
        Some(d) if valid_build_name(name) => walk(&d.join(name)),
        _ => 0,
    }
}

/// "GE-Proton10-9" sorts below "GE-Proton10-34".
fn natural_key(s: &str) -> Vec<(u64, String)> {
    let mut key = Vec::new();
    let mut digits = String::new();
    let mut text = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !text.is_empty() {
                key.push((0, std::mem::take(&mut text).to_lowercase()));
            }
            digits.push(c);
        } else {
            if !digits.is_empty() {
                key.push((
                    std::mem::take(&mut digits).parse().unwrap_or(u64::MAX),
                    String::new(),
                ));
            }
            text.push(c);
        }
    }
    if !digits.is_empty() {
        key.push((digits.parse().unwrap_or(u64::MAX), String::new()));
    }
    if !text.is_empty() {
        key.push((0, text.to_lowercase()));
    }
    key
}

/// The `$PROTONPATH` for a choice: `None` leaves umu's default.
pub fn protonpath(choice: &ProtonChoice) -> Result<Option<OsString>> {
    match choice {
        ProtonChoice::Default => Ok(None),
        ProtonChoice::GeLatest => Ok(Some("GE-Proton".into())),
        ProtonChoice::Build(name) => {
            let dir = compat_dir()
                .filter(|_| valid_build_name(name))
                .map(|d| d.join(name))
                .filter(|d| d.join("proton").is_file())
                .ok_or_else(|| {
                    Error::Launch(format!(
                        "the Proton build {name} isn't installed any more; pick another one under Compatibility"
                    ))
                })?;
            Ok(Some(dir.into_os_string()))
        }
    }
}

/// What a game ran with last time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastRun {
    /// No log: never started.
    Never,
    /// Through umu, and with which build if it got that far.
    Proton(Option<String>),
    /// DOSBox Staging, with its version if the log says.
    DosboxStaging(Option<String>),
    /// Something that doesn't name itself: DevilutionX, plain Wine.
    Other,
}

/// What the game ran with last time, from the start of its log: umu's
/// `Running 'UMU-Proton-11.0-2e-x86_64' using runtime 'steamrt4'`, or
/// DOSBox Staging's `... | dosbox-staging version 0.83.1 ()`.
pub fn last_used(log: &Path) -> LastRun {
    let Ok(file) = std::fs::File::open(log) else {
        return LastRun::Never;
    };
    // Both print this before the game starts; the start of the log is enough.
    let reader = std::io::BufReader::new(file.take(512 * 1024));
    let mut found = LastRun::Other;
    for line in reader.split(b'\n').map_while(std::result::Result::ok) {
        let line = String::from_utf8_lossy(&line);
        if found == LastRun::Other {
            if let Some((_, v)) = line.split_once("| dosbox-staging version ") {
                let version = v.split_whitespace().next().filter(|v| {
                    v.len() <= 32
                        && v.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
                });
                return LastRun::DosboxStaging(version.map(str::to_owned));
            }
            if line.contains("umu-launcher version ") {
                found = LastRun::Proton(None);
            }
        }
        let Some(rest) = line.split_once("Running '").map(|(_, r)| r) else {
            continue;
        };
        let Some((name, runtime)) = rest.split_once("' using runtime '") else {
            continue;
        };
        // "Running 'steamrt4' using runtime 'host'" is the container itself.
        if runtime.starts_with("host") || name.starts_with("steamrt") {
            continue;
        }
        if valid_build_name(name) {
            found = LastRun::Proton(Some(name.to_string()));
        }
    }
    found
}

// ---- GE-Proton downloads ----------------------------------------------------

/// A GE-Proton release that can be downloaded.
#[derive(Debug, Clone, Serialize)]
pub struct GeRelease {
    pub tag: String,
    /// The folder it unpacks to and is installed as: the tarball's name
    /// without `.tar.gz` (`GE-Proton11-19-x86_64`, or `GE-Proton10-34`).
    pub folder: String,
    pub published: String,
    pub size: u64,
    tarball: String,
    sha512_file: String,
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn is_github_download(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("github.com")
            && u.path()
                .starts_with(&format!("/{GE_REPO}/releases/download/"))
    })
}

/// GE-Proton tags look like `GE-Proton10-34`.
fn valid_ge_tag(tag: &str) -> bool {
    tag.strip_prefix("GE-Proton").is_some_and(|rest| {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }) && valid_build_name(tag)
}

fn parse_releases(json: &[u8]) -> Result<Vec<GeRelease>> {
    let releases: Vec<GhRelease> = serde_json::from_slice(json)?;
    Ok(releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease && valid_ge_tag(&r.tag_name))
        .filter_map(|r| {
            // Newer releases name the file per architecture; older ones
            // were x86_64 only and unsuffixed.
            let arch = std::env::consts::ARCH;
            let mut folders = vec![format!("{}-{arch}", r.tag_name)];
            if arch == "x86_64" {
                folders.push(r.tag_name.clone());
            }
            let (folder, tar, sum) = folders.into_iter().find_map(|f| {
                let tar = r.assets.iter().find(|a| a.name == format!("{f}.tar.gz"))?;
                let sum = r
                    .assets
                    .iter()
                    .find(|a| a.name == format!("{f}.sha512sum"))?;
                Some((f, tar, sum))
            })?;
            if !valid_build_name(&folder) {
                return None;
            }
            if !is_github_download(&tar.browser_download_url)
                || !is_github_download(&sum.browser_download_url)
                || tar.size == 0
                || tar.size > MAX_TARBALL
            {
                return None;
            }
            let sha256 = tar
                .digest
                .as_deref()
                .and_then(|d| d.strip_prefix("sha256:"))
                .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase);
            Some(GeRelease {
                published: r.published_at.chars().take(10).collect(),
                size: tar.size,
                tarball: tar.browser_download_url.clone(),
                sha512_file: sum.browser_download_url.clone(),
                sha256,
                folder,
                tag: r.tag_name,
            })
        })
        .collect())
}

/// Recent GE-Proton releases, newest first.
pub async fn ge_releases(http: &reqwest::Client) -> Result<Vec<GeRelease>> {
    let url = format!("https://api.github.com/repos/{GE_REPO}/releases?per_page=25");
    let body = http
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    parse_releases(&body)
}

/// Download, check and unpack one GE-Proton release into `compat` (the
/// compatibility tools folder, [`compat_dir`]). `progress(done, total)` is
/// called as bytes arrive.
pub async fn install_ge(
    http: &reqwest::Client,
    release: &GeRelease,
    compat: &Path,
    progress: impl Fn(u64, u64) + Send,
    cancel: CancellationToken,
) -> Result<()> {
    let tag = release.folder.clone();
    if !valid_ge_tag(&release.tag) || !valid_build_name(&tag) {
        return Err(Error::Api("unexpected GE-Proton release name".into()));
    }
    std::fs::create_dir_all(compat)?;
    let dest = compat.join(&tag);
    if dest.exists() {
        return Err(Error::Api(format!("{tag} is already installed")));
    }
    let work = compat.join(format!(".goggles-download-{tag}"));
    let _ = std::fs::remove_dir_all(&work);
    crate::fsutil::create_private_dir(&work)?;
    let result = async {
        // The published SHA-512 first: small, and nothing is worth
        // downloading without it.
        let sums = http
            .get(&release.sha512_file)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let want512 = sha512_for(&sums, &format!("{tag}.tar.gz"))
            .ok_or_else(|| Error::Api("GE-Proton's checksum file is unreadable".into()))?;

        let tarball = work.join(format!("{tag}.tar.gz"));
        let mut file = tokio::fs::File::create(&tarball).await?;
        let mut resp = http
            .get(&release.tarball)
            .send()
            .await?
            .error_for_status()?;
        let total = release.size;
        let (mut done, mut h512, mut h256) = (0u64, sha2::Sha512::new(), sha2::Sha256::new());
        loop {
            let chunk = tokio::select! {
                () = cancel.cancelled() => return Err(Error::Cancelled),
                c = resp.chunk() => c?,
            };
            let Some(chunk) = chunk else { break };
            done += chunk.len() as u64;
            if done > total {
                return Err(Error::Api("the download is bigger than GitHub said".into()));
            }
            h512.update(&chunk);
            h256.update(&chunk);
            file.write_all(&chunk).await?;
            progress(done, total);
        }
        file.flush().await?;
        drop(file);
        if done != total {
            return Err(Error::Api("the download was cut short".into()));
        }
        if hex::encode(h512.finalize()) != want512 {
            return Err(Error::Api(
                "checksum mismatch (SHA-512): download discarded".into(),
            ));
        }
        if let Some(want256) = &release.sha256
            && hex::encode(h256.finalize()) != *want256
        {
            return Err(Error::Api(
                "checksum mismatch (SHA-256): download discarded".into(),
            ));
        }

        let unpack = work.join("unpacked");
        let (tag2, unpack2) = (tag.clone(), unpack.clone());
        let cancel2 = cancel.clone();
        tokio::task::spawn_blocking(move || unpack_tarball(&tarball, &unpack2, &tag2, &cancel2))
            .await
            .map_err(|_| Error::Cancelled)??;
        let built = unpack.join(&tag);
        if !built.join("proton").is_file() {
            return Err(Error::Api(
                "the download doesn't contain a Proton build".into(),
            ));
        }
        std::fs::write(built.join(MARKER), b"")?;
        std::fs::rename(&built, &dest)?;
        Ok(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The hash for `file` in a `sha512sum`-style listing.
fn sha512_for(listing: &[u8], file: &str) -> Option<String> {
    let text = std::str::from_utf8(listing).ok()?;
    text.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        let name = name.rsplit('/').next().unwrap_or(name);
        (name == file && hash.len() == 128 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Unpack a Proton tarball, refusing anything that isn't plainly a folder
/// tree under `top`: no absolute or `..` paths, no devices, and links that
/// stay inside the build.
fn unpack_tarball(tarball: &Path, out: &Path, top: &str, cancel: &CancellationToken) -> Result<()> {
    crate::fsutil::create_private_dir(out)?;
    let gz = flate2::read::GzDecoder::new(std::io::BufReader::new(std::fs::File::open(tarball)?));
    let mut archive = tar::Archive::new(gz);
    archive.set_preserve_permissions(false);
    archive.set_mask(0o022);
    archive.set_unpack_xattrs(false);
    archive.set_overwrite(false);
    let (mut count, mut bytes) = (0usize, 0u64);
    let bad = |why: &str| Error::Api(format!("refusing the Proton download: {why}"));
    for entry in archive.entries()? {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut entry = entry?;
        count += 1;
        bytes += entry.header().size()?;
        if count > MAX_ENTRIES || bytes > MAX_UNPACKED {
            return Err(bad("it unpacks to far more than a Proton build"));
        }
        let path = entry.path()?.into_owned();
        if !inside_top(&path, top) {
            return Err(bad("a file outside the build folder"));
        }
        use tar::EntryType as T;
        match entry.header().entry_type() {
            T::Regular | T::Continuous | T::Directory => {}
            T::Symlink => {
                let target = entry.link_name()?.ok_or_else(|| bad("an empty link"))?;
                let parent = path.parent().unwrap_or(Path::new(""));
                if !link_stays_inside(parent, &target, top) {
                    return Err(bad("a link that points outside the build"));
                }
            }
            T::Link => {
                let target = entry.link_name()?.ok_or_else(|| bad("an empty link"))?;
                if !inside_top(&target, top) {
                    return Err(bad("a link that points outside the build"));
                }
            }
            // PAX/GNU headers are handled by the tar reader itself.
            T::XHeader | T::XGlobalHeader | T::GNULongName | T::GNULongLink => continue,
            _ => return Err(bad("a device or other special file")),
        }
        if !entry.unpack_in(out)? {
            return Err(bad("a file outside the build folder"));
        }
    }
    Ok(())
}

/// `path` is `top` or below it, with plain components only.
fn inside_top(path: &Path, top: &str) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(first)) if first == top)
        && parts.all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// A relative symlink in `parent` pointing at `target` stays under `top`.
fn link_stays_inside(parent: &Path, target: &Path, top: &str) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut stack: Vec<&std::ffi::OsStr> = Vec::new();
    for c in parent.components().chain(target.components()) {
        match c {
            Component::Normal(p) => stack.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return false;
                }
            }
            _ => return false,
        }
    }
    stack.first().is_some_and(|f| *f == top)
}

/// Remove a build Goggles downloaded. Others (umu's own, Steam's) are kept.
pub fn remove(name: &str) -> Result<()> {
    let dir = compat_dir()
        .filter(|_| valid_build_name(name))
        .map(|d| d.join(name))
        .ok_or_else(|| Error::NotFound("Proton build".into()))?;
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || !dir.join(MARKER).is_file() {
        return Err(Error::Api(format!(
            "{name} wasn't downloaded by Goggles, so it's left in place"
        )));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_umu_ran() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("1.log");
        std::fs::write(
            &log,
            "INFO: umu-launcher version 1.4.4\n\
             INFO: Running 'UMU-Proton-11.0-2e-x86_64' using runtime 'steamrt4'\n\
             INFO: Running 'steamrt4' using runtime 'host'\n\
             game output\n",
        )
        .unwrap();
        assert_eq!(
            last_used(&log),
            LastRun::Proton(Some("UMU-Proton-11.0-2e-x86_64".into()))
        );
        std::fs::write(
            &log,
            "wine: hello\nRunning '../x' using runtime 'steamrt4'\n",
        )
        .unwrap();
        assert_eq!(last_used(&log), LastRun::Other);
        // Still downloading Proton, say.
        std::fs::write(&log, "INFO: umu-launcher version 1.4.4\n").unwrap();
        assert_eq!(last_used(&log), LastRun::Proton(None));
        std::fs::write(
            &log,
            "date       time         | \n\
             2026-12-29 09:14:35.844 | arguments: /app/bin/dosbox -c exit\n\
             2026-12-29 09:14:35.844 | dosbox-staging version 0.83.1 ()\n",
        )
        .unwrap();
        assert_eq!(
            last_used(&log),
            LastRun::DosboxStaging(Some("0.83.1".into()))
        );
        assert_eq!(last_used(&tmp.path().join("2.log")), LastRun::Never);
    }

    #[test]
    fn build_names_and_order() {
        assert!(valid_build_name("GE-Proton10-34"));
        assert!(!valid_build_name("../x"));
        assert!(!valid_build_name(".hidden"));
        assert!(!valid_build_name("a/b"));
        assert!(valid_ge_tag("GE-Proton10-34"));
        assert!(!valid_ge_tag("UMU-Proton-11.0"));
        assert!(!valid_ge_tag("GE-Proton"));
        let mut v = vec!["GE-Proton10-9", "GE-Proton9-27", "GE-Proton10-34"];
        v.sort_by_cached_key(|s| std::cmp::Reverse(natural_key(s)));
        assert_eq!(v, ["GE-Proton10-34", "GE-Proton10-9", "GE-Proton9-27"]);
    }

    #[test]
    fn links_must_stay_in_the_build() {
        let p = Path::new;
        assert!(link_stays_inside(
            p("GE/files/lib"),
            p("../lib64/x.so"),
            "GE"
        ));
        assert!(!link_stays_inside(
            p("GE/files"),
            p("../../../etc/passwd"),
            "GE"
        ));
        assert!(!link_stays_inside(p("GE"), p("/etc/passwd"), "GE"));
        assert!(inside_top(p("GE/files/bin/wine"), "GE"));
        assert!(!inside_top(p("GE/../x"), "GE"));
        assert!(!inside_top(p("other/x"), "GE"));
        assert!(!inside_top(p("/GE/x"), "GE"));
    }

    #[test]
    fn checksum_listing() {
        let h = "a".repeat(128);
        let listing = format!("{h}  GE-Proton10-34.tar.gz\n");
        assert_eq!(
            sha512_for(listing.as_bytes(), "GE-Proton10-34.tar.gz"),
            Some(h.clone())
        );
        assert_eq!(sha512_for(listing.as_bytes(), "other.tar.gz"), None);
        assert_eq!(
            sha512_for(b"short  GE-Proton10-34.tar.gz", "GE-Proton10-34.tar.gz"),
            None
        );
    }

    #[test]
    fn release_list_keeps_only_github_assets() {
        let json = br#"[
          {"tag_name":"GE-Proton11-19","assets":[
            {"name":"GE-Proton11-19-aarch64.tar.gz","size":700,
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-19/GE-Proton11-19-aarch64.tar.gz"},
            {"name":"GE-Proton11-19-aarch64.sha512sum","size":10,
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-19/GE-Proton11-19-aarch64.sha512sum"},
            {"name":"GE-Proton11-19-x86_64.tar.gz","size":600,
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-19/GE-Proton11-19-x86_64.tar.gz"},
            {"name":"GE-Proton11-19-x86_64.sha512sum","size":10,
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton11-19/GE-Proton11-19-x86_64.sha512sum"}]},
          {"tag_name":"GE-Proton10-34","published_at":"2026-11-30T10:00:00Z","assets":[
            {"name":"GE-Proton10-34.tar.gz","size":500,"digest":"sha256:ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton10-34/GE-Proton10-34.tar.gz"},
            {"name":"GE-Proton10-34.sha512sum","size":10,
             "browser_download_url":"https://github.com/GloriousEggroll/proton-ge-custom/releases/download/GE-Proton10-34/GE-Proton10-34.sha512sum"}]},
          {"tag_name":"GE-Proton10-33","assets":[
            {"name":"GE-Proton10-33.tar.gz","size":500,"browser_download_url":"https://evil.example/GE-Proton10-33.tar.gz"},
            {"name":"GE-Proton10-33.sha512sum","size":10,"browser_download_url":"https://evil.example/x"}]},
          {"tag_name":"GE-Proton11-1-rc","prerelease":true,"assets":[]}
        ]"#;
        let r = parse_releases(json).unwrap();
        assert_eq!(r.len(), 2);
        let arch = std::env::consts::ARCH;
        assert_eq!(r[0].folder, format!("GE-Proton11-19-{arch}"));
        if arch == "x86_64" {
            assert_eq!(r[0].size, 600);
        }
        assert_eq!(r[1].tag, "GE-Proton10-34");
        assert_eq!(r[1].folder, "GE-Proton10-34");
        assert_eq!(r[1].published, "2026-11-30");
        assert_eq!(r[1].sha256.as_deref().map(str::len), Some(64));
    }

    /// Downloads ~0.6 GB: `cargo test -p goggles-core real_ge -- --ignored`.
    #[tokio::test]
    #[ignore = "network, large download"]
    async fn real_ge_download() {
        let http = crate::http::client().unwrap();
        let rel = ge_releases(&http)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        install_ge(&http, &rel, tmp.path(), |_, _| {}, CancellationToken::new())
            .await
            .unwrap();
        let dir = tmp.path().join(&rel.folder);
        assert!(dir.join("proton").is_file());
        assert!(dir.join(MARKER).is_file());
        assert!(dir.join("files/bin/wine").is_file());
        assert!(
            !tmp.path()
                .join(format!(".goggles-download-{}", rel.folder))
                .exists()
        );
    }

    #[test]
    fn unpack_refuses_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let make =
            |name: &str, f: &dyn Fn(&mut tar::Builder<flate2::write::GzEncoder<std::fs::File>>)| {
                let path = tmp.path().join(name);
                let gz = flate2::write::GzEncoder::new(
                    std::fs::File::create(&path).unwrap(),
                    flate2::Compression::fast(),
                );
                let mut b = tar::Builder::new(gz);
                f(&mut b);
                b.into_inner().unwrap().finish().unwrap();
                path
            };
        let file = |b: &mut tar::Builder<_>, path: &str| {
            let mut h = tar::Header::new_gnu();
            h.set_size(2);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, path, &b"hi"[..]).unwrap();
        };
        let link = |b: &mut tar::Builder<_>, path: &str, target: &str| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, path, target).unwrap();
        };
        let none = CancellationToken::new();

        let good = make("good.tar.gz", &|b| {
            file(b, "GE/proton");
            link(b, "GE/files/lib/x", "../../proton");
        });
        unpack_tarball(&good, &tmp.path().join("g"), "GE", &none).unwrap();
        assert!(tmp.path().join("g/GE/proton").is_file());

        let out = make("out.tar.gz", &|b| file(b, "other/proton"));
        assert!(unpack_tarball(&out, &tmp.path().join("o"), "GE", &none).is_err());

        let esc = make("esc.tar.gz", &|b| link(b, "GE/etc", "../../../etc"));
        assert!(unpack_tarball(&esc, &tmp.path().join("e"), "GE", &none).is_err());
    }
}
