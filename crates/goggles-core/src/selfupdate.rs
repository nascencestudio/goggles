//! Updating Goggles itself.
//!
//! GitHub's public release list says whether there's a newer version and
//! what changed. How it's then installed depends on how Goggles was:
//!
//! - Flatpak: Flatpak's own update portal, from the repository this copy was
//!   installed from. Flatpak checks its signature (GPG).
//! - AppImage: downloaded next to the running file and swapped in under the
//!   same name, so menu entries and pinned icons keep working. Nothing is
//!   installed unless a small manifest, signed with a key only the
//!   maintainer has, vouches for the exact file ([`UPDATE_KEY`]).
//! - Anything else (a distribution package, a build from source): Goggles
//!   only says there's a new version.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::Digest;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};

const REPO: &str = "nascencestudio/goggles";
const MANIFEST: &str = "goggles-update.json";
const SIGNATURE: &str = "goggles-update.json.sig";
/// Ed25519 public key (hex) that signs the manifest. Empty until the
/// maintainer has made one (docs/RELEASING.md): AppImages then aren't
/// updated from inside Goggles.
const UPDATE_KEY: &str = include_str!("../update-key.pub");
const MAX_LIST: usize = 4 * 1024 * 1024;
const MAX_MANIFEST: usize = 16 * 1024;
const MAX_APPIMAGE: u64 = 512 * 1024 * 1024;
const MAX_NOTES: usize = 64 * 1024;
/// Passed to the new copy: wait for the old one to quit.
pub const RESTARTED_ARG: &str = "--restarted";

/// `major.minor.patch`; pre-releases aren't offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split('.').map(|p| {
            let digits = !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| p.parse().ok()).flatten()
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }

    /// The version that's running.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(u32::MAX, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// How this copy can be updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Flatpak,
    /// The AppImage file to replace.
    AppImage(PathBuf),
    /// Not from here; the user gets a link to the download page.
    Manual,
}

/// A newer Goggles.
#[derive(Debug, Clone)]
pub struct Update {
    pub version: Version,
    /// What changed in every version since the running one, newest first.
    pub notes: Vec<(Version, String)>,
    pub method: Method,
}

impl Update {
    pub fn page(&self) -> String {
        format!("https://github.com/{REPO}/releases/tag/v{}", self.version)
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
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
}

/// A newer release, if there is one.
pub async fn check(http: &reqwest::Client) -> Result<Option<Update>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=30");
    let mut resp = http
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await?
        .error_for_status()?;
    let body = read_capped(&mut resp, MAX_LIST).await?;
    let releases: Vec<GhRelease> = serde_json::from_slice(&body)?;
    Ok(newer(releases, Version::current(), method()))
}

fn newer(releases: Vec<GhRelease>, current: Version, method: Method) -> Option<Update> {
    let mut found: Vec<(Version, GhRelease)> = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((Version::parse(r.tag_name.strip_prefix('v')?)?, r)))
        .filter(|(v, _)| *v > current)
        .collect();
    found.sort_by_key(|(v, _)| std::cmp::Reverse(*v));
    let (version, latest) = found.first()?;
    // The signed manifest is added once the update can be fetched, a few
    // minutes after a release is published.
    let has = |name: &str| latest.assets.iter().any(|a| a.name == name);
    let ready = has(MANIFEST) && has(SIGNATURE);
    let mut left = MAX_NOTES;
    Some(Update {
        version: *version,
        method: if ready { method } else { Method::Manual },
        notes: found
            .iter()
            .filter_map(|(v, r)| {
                let text: String = what_is_new(r.body.as_deref()?).chars().take(left).collect();
                left -= text.chars().count();
                (!text.is_empty()).then_some((*v, text))
            })
            .collect(),
    })
}

/// The part of the release notes about what changed: without the
/// installation and verification instructions that follow.
fn what_is_new(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let heading = line.trim().strip_prefix("## ").map(str::trim);
        match heading {
            Some("Install" | "Verify") => break,
            Some("What's new") => {}
            _ => {
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
    }
    out.trim().to_owned()
}

/// How the running copy was installed.
pub fn method() -> Method {
    if crate::sandbox::flatpak_id().is_some() {
        return if crate::sandbox::flatpak_id().as_deref() == Some(crate::APP_ID) {
            Method::Flatpak
        } else {
            Method::Manual
        };
    }
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    match (var("APPIMAGE"), var("APPDIR"), exe) {
        (Some(file), Some(dir), Some(exe)) if update_key().is_some() => {
            appimage(&file, &dir, &exe).map_or(Method::Manual, Method::AppImage)
        }
        _ => Method::Manual,
    }
}

/// The AppImage we run from, if it's ours to replace. The variables are
/// inherited by programs an AppImage starts, so our own binary must be
/// inside that AppImage.
fn appimage(file: &Path, dir: &Path, exe: &Path) -> Option<PathBuf> {
    if !crate::fsutil::is_strictly_inside(dir, exe) {
        return None;
    }
    // A symlink to it stays: the file itself is replaced.
    let file = file.canonicalize().ok()?;
    file.is_file().then_some(file)
}

fn update_key() -> Option<[u8; 32]> {
    let line = UPDATE_KEY.lines().find(|l| !l.starts_with('#'))?.trim();
    hex::decode(line).ok()?.try_into().ok()
}

async fn read_capped(resp: &mut reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body.len() + chunk.len() > max {
            return Err(Error::Install("the answer is implausibly large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

// ---- AppImage -----------------------------------------------------------------

/// What the maintainer signs: exactly which file is this version.
#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    /// File name → size and SHA-256.
    files: HashMap<String, ManifestFile>,
}

#[derive(Debug, Clone, Deserialize)]
struct ManifestFile {
    size: u64,
    sha256: String,
}

fn appimage_name(version: Version) -> String {
    format!("Goggles-{version}-{}.AppImage", std::env::consts::ARCH)
}

/// Check the manifest's signature first, then that it's for `version`.
fn verified_file(
    manifest: &[u8],
    signature: &[u8],
    key: &[u8; 32],
    version: Version,
) -> Result<ManifestFile> {
    use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
    let bad = |why: &str| Error::Install(format!("the update was refused: {why}"));
    UnparsedPublicKey::new(&ED25519, key)
        .verify(manifest, signature)
        .map_err(|_| bad("its signature isn't valid"))?;
    let m: Manifest = serde_json::from_slice(manifest)?;
    // An old, validly signed manifest must not pass for a new version.
    if Version::parse(&m.version) != Some(version) {
        return Err(bad("it's signed for another version"));
    }
    let file = m
        .files
        .get(&appimage_name(version))
        .ok_or_else(|| bad("it has no file for this computer"))?;
    if file.size == 0 || file.size > MAX_APPIMAGE {
        return Err(bad("its size is implausible"));
    }
    Ok(file.clone())
}

/// Download, verify and swap in a new AppImage. The running one keeps
/// working (its file stays open) until Goggles is restarted.
pub async fn update_appimage(
    http: &reqwest::Client,
    update: &Update,
    file: &Path,
    progress: impl Fn(u64, u64) + Send,
    cancel: &CancellationToken,
) -> Result<()> {
    let key = update_key().ok_or_else(|| Error::Install("no update key in this build".into()))?;
    if update.version <= Version::current() {
        return Err(Error::Install("that isn't a newer version".into()));
    }
    let base = format!(
        "https://github.com/{REPO}/releases/download/v{}",
        update.version
    );
    fetch_and_swap(http, &base, &key, update.version, file, progress, cancel).await
}

async fn fetch_and_swap(
    http: &reqwest::Client,
    base: &str,
    key: &[u8; 32],
    version: Version,
    file: &Path,
    progress: impl Fn(u64, u64) + Send,
    cancel: &CancellationToken,
) -> Result<()> {
    let small = async |name: &str| {
        let mut r = http
            .get(format!("{base}/{name}"))
            .send()
            .await?
            .error_for_status()?;
        read_capped(&mut r, MAX_MANIFEST).await
    };
    let manifest = small(MANIFEST).await?;
    let signature = small(SIGNATURE).await?;
    let want = verified_file(&manifest, &signature, key, version)?;

    let dir = file
        .parent()
        .ok_or_else(|| Error::UnsafePath(file.display().to_string()))?;
    let mode = std::fs::metadata(file)?.permissions();
    // Same folder, so the swap is one atomic rename. Removed on any error.
    let tmp = TempFile::create(dir)?;
    let mut out = &tmp.file;
    let mut resp = http
        .get(format!("{base}/{}", appimage_name(version)))
        .send()
        .await?
        .error_for_status()?;
    let (mut done, mut hash) = (0u64, sha2::Sha256::new());
    loop {
        let chunk = tokio::select! {
            // Cancel wins, even if the last piece is already here.
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            c = resp.chunk() => c?,
        };
        let Some(chunk) = chunk else { break };
        done += chunk.len() as u64;
        if done > want.size {
            return Err(Error::Install(
                "the update is bigger than it should be".into(),
            ));
        }
        hash.update(&chunk);
        out.write_all(&chunk)?;
        progress(done, want.size);
    }
    if done != want.size {
        return Err(Error::Incomplete);
    }
    if !hex::encode(hash.finalize()).eq_ignore_ascii_case(&want.sha256) {
        return Err(Error::Checksum("the update".into()));
    }
    tmp.file.set_permissions(mode)?;
    tmp.file.sync_all()?;
    std::fs::rename(&tmp.path, file)?;
    Ok(())
}

/// A private file that's deleted when dropped (a no-op once renamed).
struct TempFile {
    path: PathBuf,
    file: std::fs::File,
}

impl TempFile {
    fn create(dir: &Path) -> Result<Self> {
        let path = dir.join(".goggles-update.part");
        let _ = std::fs::remove_file(&path);
        let mut opts = std::fs::OpenOptions::new();
        // `create_new`: never through a file or link someone else put there.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(&path)
            .map_err(|e| Error::Install(format!("can't write to {}: {e}", dir.display())))?;
        Ok(TempFile { path, file })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---- Flatpak ------------------------------------------------------------------

const PORTAL: &str = "org.freedesktop.portal.Flatpak";
const PORTAL_PATH: &str = "/org/freedesktop/portal/Flatpak";
const MONITOR: &str = "org.freedesktop.portal.Flatpak.UpdateMonitor";
/// Spawn the latest installed version, not the running one.
const SPAWN_LATEST: u32 = 2;

type Vardict = HashMap<String, zbus::zvariant::OwnedValue>;

fn portal_error(e: zbus::Error) -> Error {
    let not_supported =
        matches!(&e, zbus::Error::MethodError(name, ..) if name.ends_with(".NotSupported"));
    Error::Install(if not_supported {
        NEW_PERMISSIONS.into()
    } else {
        format!("Flatpak couldn't update Goggles: {e}")
    })
}

const NEW_PERMISSIONS: &str = "This version needs a new permission, so Flatpak wants you to install it yourself: use your software center, or run \"flatpak update\"";

/// One `Progress` signal: overall percent, or how it ended.
#[derive(Debug, PartialEq)]
enum Step {
    Running(u8),
    Nothing,
    Done,
    Failed(String),
}

fn step(info: &Vardict) -> Step {
    let num = |k: &str| {
        info.get(k)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or_default()
    };
    let text = |k: &str| {
        info.get(k)
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect::<String>()
    };
    match num("status") {
        0 => {
            let ops = u64::from(num("n_ops").max(1));
            let pct = (u64::from(num("op")) * 100 + u64::from(num("progress").min(100))) / ops;
            Step::Running(u8::try_from(pct.min(100)).unwrap_or(100))
        }
        1 => Step::Nothing,
        2 => Step::Done,
        _ if text("error").ends_with(".NotSupported") => Step::Failed(NEW_PERMISSIONS.into()),
        _ => {
            let why = text("error_message");
            Step::Failed(if why.is_empty() {
                "Flatpak couldn't install the update".into()
            } else {
                format!("Flatpak couldn't install the update: {why}")
            })
        }
    }
}

/// Have Flatpak update Goggles. The first time, the desktop may ask whether
/// Goggles may update itself. The running copy stays until it's restarted.
pub async fn update_flatpak(
    progress: impl Fn(u8) + Send,
    cancel: &CancellationToken,
) -> Result<()> {
    use futures_util::StreamExt;
    let conn = zbus::Connection::session().await.map_err(portal_error)?;
    let portal = zbus::Proxy::new(&conn, PORTAL, PORTAL_PATH, PORTAL)
        .await
        .map_err(portal_error)?;
    let none: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    let handle: zbus::zvariant::OwnedObjectPath = portal
        .call("CreateUpdateMonitor", &(&none,))
        .await
        .map_err(portal_error)?;
    let monitor = zbus::Proxy::new(&conn, PORTAL, handle, MONITOR)
        .await
        .map_err(portal_error)?;
    let result = async {
        // Listening before asking, so no signal is missed.
        let mut signals = monitor.receive_signal("Progress").await.map_err(portal_error)?;
        monitor
            .call::<_, _, ()>("Update", &("", &none))
            .await
            .map_err(portal_error)?;
        loop {
            let msg = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                m = signals.next() => m,
            };
            let msg = msg.ok_or_else(|| Error::Install("lost touch with Flatpak".into()))?;
            let info: Vardict = msg.body().deserialize().map_err(portal_error)?;
            match step(&info) {
                Step::Running(pct) => progress(pct),
                Step::Done => return Ok(()),
                Step::Nothing => {
                    return Err(Error::Install(
                        "Flatpak has no newer version for this copy. If it was installed from a file, download the new one once; after that, updates work from here".into(),
                    ));
                }
                Step::Failed(why) => return Err(Error::Install(why)),
            }
        }
    }
    .await;
    // Also cancels an installation that's still going.
    let _ = monitor.call::<_, _, ()>("Close", &()).await;
    result
}

// ---- restart --------------------------------------------------------------------

/// Start the updated copy. It waits for this one to quit, which the caller
/// does next.
pub async fn start_new(method: &Method) -> Result<()> {
    match method {
        Method::Flatpak => {
            let conn = zbus::Connection::session().await.map_err(portal_error)?;
            let portal = zbus::Proxy::new(&conn, PORTAL, PORTAL_PATH, PORTAL)
                .await
                .map_err(portal_error)?;
            // Byte strings, NUL-terminated.
            let argv: Vec<&[u8]> = vec![b"goggles\0", b"--restarted\0"];
            let fds: HashMap<u32, zbus::zvariant::Fd<'_>> = HashMap::new();
            let envs: HashMap<&str, &str> = HashMap::new();
            let options: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
            let cwd: &[u8] = b"/\0";
            let _pid: u32 = portal
                .call("Spawn", &(cwd, argv, fds, envs, SPAWN_LATEST, options))
                .await
                .map_err(portal_error)?;
            Ok(())
        }
        Method::AppImage(file) => {
            let mut cmd = std::process::Command::new(file);
            cmd.arg(RESTARTED_ARG)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // Set by the old AppImage's runtime; the new one sets its own.
            for v in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
                cmd.env_remove(v);
            }
            cmd.spawn()?;
            Ok(())
        }
        Method::Manual => Err(Error::Install("nothing to restart into".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    fn release(tag: &str, body: &str, assets: &[&str]) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            body: Some(body.into()),
            draft: false,
            prerelease: false,
            assets: assets
                .iter()
                .map(|n| GhAsset { name: (*n).into() })
                .collect(),
        }
    }

    #[test]
    fn versions() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.99.0"));
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.3-rc1",
            "+1.2.3",
            "1..3",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_ne!(Version::current(), Version(u32::MAX, 0, 0));
    }

    #[test]
    fn finds_newer_releases_and_their_notes() {
        let signed = [MANIFEST, SIGNATURE];
        let mut draft = release("v9.0.0", "draft", &signed);
        draft.draft = true;
        let mut pre = release("v8.0.0", "pre", &signed);
        pre.prerelease = true;
        let list = vec![
            release(
                "v0.3.0",
                "## What's new\n\n- **A**: b\n\n## Install\n\nrun this",
                &signed,
            ),
            draft,
            pre,
            release("v0.4.0", "## What's new\n- C\n## Verify\nx", &signed),
            release("v0.2.0", "old", &signed),
            release("nightly", "?", &signed),
        ];
        let u = newer(list, Version(0, 2, 0), Method::Flatpak).unwrap();
        assert_eq!(u.version, Version(0, 4, 0));
        assert_eq!(u.method, Method::Flatpak);
        assert_eq!(
            u.notes,
            [
                (Version(0, 4, 0), "- C".to_owned()),
                (Version(0, 3, 0), "- **A**: b".to_owned())
            ]
        );
        assert!(
            newer(
                vec![release("v0.2.0", "", &signed)],
                Version(0, 2, 0),
                Method::Flatpak
            )
            .is_none()
        );
        // Not signed (yet): only a link.
        let u = newer(
            vec![release("v0.3.0", "", &[])],
            Version(0, 2, 0),
            Method::Flatpak,
        )
        .unwrap();
        assert_eq!(u.method, Method::Manual);
    }

    #[test]
    fn only_our_own_appimage() {
        let tmp = tempfile::tempdir().unwrap();
        let (mount, other) = (tmp.path().join("mnt"), tmp.path().join("other"));
        std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
        std::fs::create_dir(&other).unwrap();
        let file = tmp.path().join("G.AppImage");
        for f in [
            &file,
            &mount.join("usr/bin/goggles"),
            &other.join("goggles"),
        ] {
            std::fs::write(f, "x").unwrap();
        }
        assert_eq!(
            appimage(&file, &mount, &mount.join("usr/bin/goggles")),
            Some(file.canonicalize().unwrap())
        );
        // Started by some other program's AppImage.
        assert_eq!(appimage(&file, &mount, &other.join("goggles")), None);
        assert_eq!(
            appimage(
                &tmp.path().join("gone"),
                &mount,
                &mount.join("usr/bin/goggles")
            ),
            None
        );
    }

    fn signed(version: Version, content: &[u8]) -> (Vec<u8>, Vec<u8>, [u8; 32]) {
        let pair = Ed25519KeyPair::generate().unwrap();
        let manifest = serde_json::to_vec(&serde_json::json!({
            "version": version.to_string(),
            "files": { appimage_name(version): {
                "size": content.len(),
                "sha256": hex::encode(sha2::Sha256::digest(content)),
            }},
        }))
        .unwrap();
        let sig = pair.sign(&manifest).as_ref().to_vec();
        let key = pair.public_key().as_ref().try_into().unwrap();
        (manifest, sig, key)
    }

    #[test]
    fn refuses_anything_not_signed_for_this_version() {
        let v = Version(1, 0, 0);
        let (m, sig, key) = signed(v, b"new");
        assert_eq!(verified_file(&m, &sig, &key, v).unwrap().size, 3);
        let mut tampered = m.clone();
        *tampered.last_mut().unwrap() = b' ';
        assert!(verified_file(&tampered, &sig, &key, v).is_err());
        assert!(verified_file(&m, &sig[1..], &key, v).is_err());
        assert!(verified_file(&m, &[], &key, v).is_err());
        let (_, _, other) = signed(v, b"new");
        assert!(verified_file(&m, &sig, &other, v).is_err());
        assert!(verified_file(&m, &sig, &key, Version(1, 0, 1)).is_err());
    }

    /// Made by scripts/sign-update.sh (openssl) with a throwaway key.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn accepts_what_the_release_script_signs() {
        let manifest = r#"{
  "version": "0.2.1",
  "files": {
    "Goggles-0.2.1-x86_64.AppImage": {
      "size": 9452024,
      "sha256": "51ed918d8ab9efe2bbd808c5f936343c0a7c92bf68e5447726b1a5a6c94a7f7b"
    }
  }
}
"#;
        let key = hex::decode("be06a40bdd828dbf921dbc3f0242ef8e3e789a90e674a69985cba450bd48383c")
            .unwrap();
        let sig = hex::decode(
            "a166b6c6b312fcb254a1d82058c90af35bea06856b893c9d10600759368e6921\
             dad5506ebdce3fdd3929bc9780e4236f8132cca1dd36617b82d78091e2fe7904",
        )
        .unwrap();
        let file = verified_file(
            manifest.as_bytes(),
            &sig,
            &key.try_into().unwrap(),
            Version(0, 2, 1),
        );
        assert_eq!(file.unwrap().size, 9_452_024);
    }

    /// A tiny web server that hands out `files` by name.
    async fn serve(files: HashMap<String, Vec<u8>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let n = c.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let name = req.split(' ').nth(1).unwrap_or("").trim_start_matches('/');
                let (code, body) = match files.get(name) {
                    Some(b) => ("200 OK", b.clone()),
                    None => ("404 Not Found", vec![]),
                };
                let head = format!(
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = c.write_all(head.as_bytes()).await;
                let _ = c.write_all(&body).await;
            }
        });
        base
    }

    #[tokio::test]
    async fn swaps_in_a_verified_appimage_and_nothing_else() {
        use std::os::unix::fs::PermissionsExt;
        let v = Version(1, 0, 0);
        let (m, sig, key) = signed(v, b"new version");
        let http = reqwest::Client::new();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("My Goggles.AppImage");
        let reset = || {
            std::fs::write(&file, "old").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = async |served: &[u8], cancel: &CancellationToken| {
            reset();
            let base = serve(HashMap::from([
                (MANIFEST.to_owned(), m.clone()),
                (SIGNATURE.to_owned(), sig.clone()),
                (appimage_name(v), served.to_vec()),
            ]))
            .await;
            let r = fetch_and_swap(&http, &base, &key, v, &file, |_, _| {}, cancel).await;
            // Never a leftover, whatever happened.
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
            (r.is_ok(), std::fs::read(&file).unwrap())
        };
        let go = CancellationToken::new();
        assert_eq!(
            run(b"new version", &go).await,
            (true, b"new version".to_vec())
        );
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        for bad in [&b"new versioN"[..], b"new", b"new version and more"] {
            assert_eq!(run(bad, &go).await, (false, b"old".to_vec()));
        }
        let stop = CancellationToken::new();
        stop.cancel();
        assert_eq!(run(b"new version", &stop).await, (false, b"old".to_vec()));
    }

    #[test]
    fn flatpak_progress() {
        let info = |pairs: &[(&str, u32)]| -> Vardict {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), zbus::zvariant::OwnedValue::from(*v)))
                .collect()
        };
        assert_eq!(
            step(&info(&[("n_ops", 2), ("op", 1), ("progress", 50)])),
            Step::Running(75)
        );
        assert_eq!(step(&info(&[])), Step::Running(0));
        assert_eq!(step(&info(&[("status", 1)])), Step::Nothing);
        assert_eq!(step(&info(&[("status", 2)])), Step::Done);
        assert!(matches!(step(&info(&[("status", 3)])), Step::Failed(_)));
    }

    /// Asks the real GitHub (read-only): cargo test live_self_update -- --ignored
    #[tokio::test]
    #[ignore = "uses the network"]
    async fn live_self_update_check() {
        let http = crate::http::client().unwrap();
        println!("{:#?}", check(&http).await.unwrap());
    }
}
