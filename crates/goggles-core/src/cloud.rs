//! GOG cloud saves.
//!
//! GOG keeps a game's saves in its cloud storage under the game's own GOG
//! client, signed in with a token made for that client from the session's
//! refresh token. Which folders are synced comes from the game's GOG
//! Galaxy config: names like `saves` with a template such as
//! `<?SAVED_GAMES?>/Nightdive Studios/DOOM/saves`. A cloud file is named
//! `<location name>/<path inside that folder>`.
//!
//! Syncing is cautious:
//! * What changed is judged per file against what both sides held at the
//!   last sync (size and modification time here, checksum in the cloud), so
//!   clocks never matter. GOG's checksum is the MD5 of the gzipped file, and
//!   gzip output differs between implementations, so when both sides have a
//!   file and its checksum differs, the contents are compared instead.
//! * A file changed on both sides is a conflict: nothing at all is synced
//!   until the user picks a side.
//! * Nothing is ever deleted, here or in the cloud.
//! * Before a download replaces a local file, the old one is copied to a
//!   backup folder.
//! * Cloud file names are untrusted: they're confined to the save folder,
//!   and symlinks there are never followed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::api::GogClient;
use crate::error::{Error, Result};
use crate::{fsutil, http};

const STORAGE: &str = "https://cloudstorage.gog.com/v1";
/// GOG's checksum for a file that was deleted from the cloud.
const DELETED: &str = "aadd86936a80ee8a369579c3926f1b3c";
/// Largest save file synced either way.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;
/// Most files one save folder may hold.
const MAX_FILES: usize = 20_000;
/// Backups kept per game (one per sync that replaced local files).
const KEEP_BACKUPS: usize = 10;
/// Our temporary files in save folders start with this; never synced.
const TEMP_PREFIX: &str = ".goggles-";

/// What GOG says about a game's cloud saves.
#[derive(Clone)]
pub struct CloudGame {
    pub client_id: String,
    client_secret: String,
    pub locations: Vec<Location>,
}

// The client secret stays out of logs.
impl std::fmt::Debug for CloudGame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudGame")
            .field("client_id", &self.client_id)
            .field("locations", &self.locations)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// First part of the cloud file names: `saves`.
    pub name: String,
    /// Where it is on Windows: `<?INSTALL?>/Save`. GOG calls it `location`.
    #[serde(rename = "location")]
    pub template: String,
}

#[derive(Deserialize)]
struct Builds {
    #[serde(default)]
    items: Vec<Build>,
}
#[derive(Deserialize)]
struct Build {
    link: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildMeta {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
}
#[derive(Deserialize)]
struct RemoteConfig {
    #[serde(default)]
    content: BTreeMap<String, serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudStorage {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    locations: Vec<Location>,
}

/// Ask GOG whether it keeps cloud saves for the Windows version of
/// `product`, and where. `None`: it doesn't.
pub async fn lookup(api: &GogClient, product: u64) -> Result<Option<CloudGame>> {
    let mut u = Url::parse(&format!(
        "https://content-system.gog.com/products/{product}/os/windows/builds"
    ))
    .map_err(|_| Error::Api("bad URL".into()))?;
    u.query_pairs_mut().append_pair("generation", "2");
    let builds: Builds = api.get_json(u).await?;
    let Some(build) = builds.items.first() else {
        return Ok(None);
    };
    let link = http::parse_https(&build.link)?;
    if !is_gog_host(&link) {
        return Err(Error::UntrustedUrl);
    }
    let meta: BuildMeta = get_zlib_json(api.http(), link).await?;
    let (id, secret) = (meta.client_id, meta.client_secret);
    let valid_id = !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit());
    let valid_secret =
        !secret.is_empty() && secret.len() <= 128 && secret.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_id || !valid_secret {
        return Ok(None);
    }

    let mut u = Url::parse(&format!(
        "https://remote-config.gog.com/components/galaxy_client/clients/{id}"
    ))
    .map_err(|_| Error::Api("bad URL".into()))?;
    u.query_pairs_mut()
        .append_pair("component_version", "2.0.45");
    let resp = api.http().get(u).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(Error::Status(resp.status().as_u16()));
    }
    let config: RemoteConfig = serde_json::from_slice(&read_capped(resp, 4 << 20).await?)?;
    let Some(storage) = config
        .content
        .get("Windows")
        .and_then(|w| w.get("cloudStorage"))
        .and_then(|c| serde_json::from_value::<CloudStorage>(c.clone()).ok())
    else {
        return Ok(None);
    };
    let locations: Vec<Location> = storage
        .locations
        .into_iter()
        .filter(|l| valid_segment(&l.name))
        .collect();
    if !storage.enabled || locations.is_empty() {
        return Ok(None);
    }
    Ok(Some(CloudGame {
        client_id: id,
        client_secret: secret,
        locations,
    }))
}

fn is_gog_host(u: &Url) -> bool {
    u.host_str().is_some_and(|h| {
        h == "gog.com" || h.ends_with(".gog.com") || h.ends_with(".gog-statics.com")
    })
}

/// Build metadata is zlib-compressed JSON (older builds: plain JSON).
async fn get_zlib_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: Url,
) -> Result<T> {
    let resp = http.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(Error::Status(resp.status().as_u16()));
    }
    let raw = read_capped(resp, 16 << 20).await?;
    let mut text = Vec::new();
    let unpacked = flate2::read::ZlibDecoder::new(raw.as_slice())
        .take(64 << 20)
        .read_to_end(&mut text);
    let json = if unpacked.is_ok() { &text } else { &raw };
    Ok(serde_json::from_slice(json)?)
}

async fn read_capped(resp: reqwest::Response, cap: u64) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > cap) {
        return Err(Error::Api("response too large".into()));
    }
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if (out.len() + chunk.len()) as u64 > cap {
            return Err(Error::Api("response too large".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

// ---- where saves are -----------------------------------------------------

/// The folders a location template can start from.
pub struct Places<'a> {
    pub game_dir: &'a Path,
    /// `drive_c/users/<name>` in the game's Wine prefix.
    pub windows_user: &'a Path,
}

/// Turn a template like `<?SAVED_GAMES?>/Nightdive Studios/DOOM/saves`
/// into a folder. `None` for a folder Goggles doesn't know, or a template
/// that would leave it.
/// The save folders of `game` that Goggles can place. Folders inside the
/// Wine prefix are left out while `prefix_ready` is false: creating them
/// before Wine has set the prefix up could get in its way.
pub fn folders(game: &CloudGame, places: &Places<'_>, prefix_ready: bool) -> Vec<Folder> {
    game.locations
        .iter()
        .filter(|l| prefix_ready || l.template.trim().starts_with("<?INSTALL?>"))
        .filter_map(|l| {
            Some(Folder {
                name: l.name.clone(),
                root: resolve(&l.template, places)?,
            })
        })
        .collect()
}

/// A Windows user name for the prefix's `drive_c/users` folder.
pub fn windows_user_name(umu: bool, unix_user: Option<&str>) -> String {
    match unix_user {
        Some(u) if !umu && valid_segment(u) => u.to_owned(),
        _ => "steamuser".to_owned(),
    }
}

pub fn resolve(template: &str, places: &Places<'_>) -> Option<PathBuf> {
    let rest = template.trim().strip_prefix("<?")?;
    let (var, rest) = rest.split_once("?>")?;
    let user = places.windows_user;
    let base = match var {
        "INSTALL" => places.game_dir.to_path_buf(),
        "SAVED_GAMES" => user.join("Saved Games"),
        "DOCUMENTS" => user.join("Documents"),
        "APPLICATION_DATA_ROAMING" => user.join("AppData").join("Roaming"),
        "APPLICATION_DATA_LOCAL" => user.join("AppData").join("Local"),
        "APPLICATION_DATA_LOCAL_LOW" => user.join("AppData").join("LocalLow"),
        _ => return None,
    };
    let mut rel = PathBuf::new();
    for part in rest
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if part == "." {
            continue;
        }
        if !valid_segment(part) {
            return None;
        }
        rel.push(part);
    }
    if rel.as_os_str().is_empty() {
        return Some(base);
    }
    // Windows names are case-insensitive: match what the game created.
    Some(fsutil::resolve_ci(&base, &rel))
}

/// One part of a cloud file name or folder: no separators, no `..`, no
/// control characters, nothing Windows can't name.
fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s != "."
        && s != ".."
        && !s.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

/// Split a cloud file name into its location and the path inside it.
fn split_name(name: &str) -> Option<(&str, PathBuf)> {
    let mut parts = name.split('/');
    let location = parts.next().filter(|l| valid_segment(l))?;
    let mut rel = PathBuf::new();
    for p in parts {
        if !valid_segment(p) {
            return None;
        }
        rel.push(p);
    }
    (!rel.as_os_str().is_empty()).then_some((location, rel))
}

// ---- local files ---------------------------------------------------------

/// What a local file looked like: enough to notice it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub size: u64,
    /// Nanoseconds since 1970.
    pub mtime_ns: u64,
}

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Stamp {
        size: meta.len(),
        mtime_ns,
    }
}

/// Every file under `root`, named as in the cloud (`<location>/a/b.sav`).
/// Symlinks and our own temporary files are skipped; a missing `root` has
/// no files.
pub fn scan(root: &Path, location: &str) -> Result<BTreeMap<String, Stamp>> {
    let mut out = BTreeMap::new();
    match std::fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(Error::UnsafePath(root.display().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    }
    let mut stack = vec![(root.to_path_buf(), location.to_owned())];
    while let Some((dir, name)) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let Some(file) = entry.file_name().to_str().map(str::to_owned) else {
                tracing::warn!(
                    "skipping save file with a non-UTF-8 name in {}",
                    dir.display()
                );
                continue;
            };
            if file.starts_with(TEMP_PREFIX) || !valid_segment(&file) {
                continue;
            }
            let ft = entry.file_type()?;
            let child = format!("{name}/{file}");
            if ft.is_dir() {
                stack.push((entry.path(), child));
            } else if ft.is_file() {
                out.insert(child, stamp(&entry.metadata()?));
                if out.len() > MAX_FILES {
                    return Err(Error::Api(format!(
                        "{} has more than {MAX_FILES} files; not syncing it",
                        root.display()
                    )));
                }
            }
        }
    }
    Ok(out)
}

/// Read a regular file (not a symlink), at most [`MAX_FILE`] bytes.
fn read_local(path: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(Error::UnsafePath(path.display().to_string()));
    }
    if meta.len() > MAX_FILE {
        return Err(Error::Api(format!(
            "{} is too large to sync",
            path.display()
        )));
    }
    Ok(std::fs::read(path)?)
}

/// `root/rel`, with every folder on the way created as needed and checked
/// to be a real folder, so a symlink planted in the save folder can't steer
/// a write elsewhere. `rel` comes from [`split_name`].
fn prepare_path(root: &Path, rel: &Path) -> Result<PathBuf> {
    let target = fsutil::join_confined(root, rel)?;
    let mut dir = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        let Component::Normal(part) = c else {
            return Err(Error::UnsafePath(rel.display().to_string()));
        };
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(Error::UnsafePath(dir.display().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&dir)?,
            Err(e) => return Err(e.into()),
        }
    }
    if std::fs::symlink_metadata(&target).is_ok_and(|m| !m.is_file()) {
        return Err(Error::UnsafePath(target.display().to_string()));
    }
    Ok(target)
}

/// Replace `target` with `data` in one step (temp file, then rename).
fn write_atomic(target: &Path, data: &[u8]) -> Result<()> {
    let dir = target
        .parent()
        .ok_or_else(|| Error::UnsafePath(target.display().to_string()))?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!("{TEMP_PREFIX}{name}.tmp"));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

/// GOG's checksum for `data`: MD5 of it gzipped at level 6, no timestamp.
pub fn gzip(data: &[u8]) -> Result<(Vec<u8>, String)> {
    let mut e = flate2::GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), flate2::Compression::new(6));
    e.write_all(data)?;
    let packed = e.finish()?;
    let md5 = hex::encode(Md5::digest(&packed));
    Ok((packed, md5))
}

/// `2024-05-01T12:30:00+00:00` for a file's modification time.
fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

// ---- the cloud -----------------------------------------------------------

/// Signed in to one game's cloud storage.
pub struct Session {
    http: reqwest::Client,
    base: Url,
    token: String,
}

#[derive(Deserialize)]
struct CloudFile {
    name: String,
    #[serde(default)]
    hash: String,
}

impl Session {
    pub async fn open(api: &GogClient, game: &CloudGame) -> Result<Session> {
        let tok = api.game_token(&game.client_id, &game.client_secret).await?;
        if tok.user_id.is_empty() || !tok.user_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Api("GOG sent an unexpected user id".into()));
        }
        let base = Url::parse(&format!("{STORAGE}/{}/{}", tok.user_id, game.client_id))
            .map_err(|_| Error::Api("bad URL".into()))?;
        Ok(Session {
            http: api.http().clone(),
            base,
            token: tok.access_token,
        })
    }

    fn file_url(&self, name: &str) -> Result<Url> {
        split_name(name).ok_or_else(|| Error::UnsafePath(name.to_owned()))?;
        let mut u = self.base.clone();
        u.path_segments_mut()
            .map_err(|()| Error::Api("bad URL".into()))?
            .extend(name.split('/'));
        Ok(u)
    }

    fn request(&self, method: reqwest::Method, url: Url) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(&self.token)
            .header(
                "X-Object-Meta-User-Agent",
                concat!(
                    "Goggles/",
                    env!("CARGO_PKG_VERSION"),
                    " (Linux) dont_sync_marker/true installation_source/gog"
                ),
            )
    }

    /// Cloud file name → checksum, without deleted files.
    pub async fn list(&self) -> Result<BTreeMap<String, String>> {
        let resp = self
            .request(reqwest::Method::GET, self.base.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(BTreeMap::new());
        }
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        let files: Vec<CloudFile> = serde_json::from_slice(&read_capped(resp, 32 << 20).await?)?;
        Ok(files
            .into_iter()
            .filter(|f| f.hash != DELETED && split_name(&f.name).is_some())
            .map(|f| (f.name, f.hash.to_ascii_lowercase()))
            .collect())
    }

    pub async fn get(&self, name: &str) -> Result<Vec<u8>> {
        let resp = self
            .request(reqwest::Method::GET, self.file_url(name)?)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        read_capped(resp, MAX_FILE).await
    }

    /// Upload; returns the checksum the cloud now has for it.
    pub async fn put(&self, name: &str, data: &[u8], modified: SystemTime) -> Result<String> {
        let (packed, md5) = gzip(data)?;
        let resp = self
            .request(reqwest::Method::PUT, self.file_url(name)?)
            .header("X-Object-Meta-LocalLastModified", rfc3339(modified))
            .header(reqwest::header::ETAG, &md5)
            .header(reqwest::header::CONTENT_ENCODING, "gzip")
            .body(packed)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Error::Status(resp.status().as_u16()));
        }
        Ok(md5)
    }

    /// Tell GOG a batch of uploads is complete.
    pub async fn commit(&self) {
        match self
            .request(reqwest::Method::POST, self.base.clone())
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::warn!("cloud save commit: HTTP {}", r.status()),
            Err(e) => tracing::warn!("cloud save commit failed: {e}"),
        }
    }
}

// ---- deciding what to do -------------------------------------------------

/// What both sides held at the last sync, per cloud file name.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub files: BTreeMap<String, Known>,
    /// Unix seconds; 0 = never synced.
    #[serde(default)]
    pub last_sync: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub local: Option<Stamp>,
    pub cloud: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Upload,
    Download,
    /// Both sides changed (or both are new): compare the contents.
    Compare,
}

/// Which side wins a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Cloud,
    Local,
}

/// What to do with each file that needs anything done.
pub fn plan(
    state: &SyncState,
    local: &BTreeMap<String, Stamp>,
    cloud: &BTreeMap<String, String>,
) -> BTreeMap<String, Step> {
    let names: BTreeSet<&String> = local.keys().chain(cloud.keys()).collect();
    let mut out = BTreeMap::new();
    for name in names {
        let (l, c) = (local.get(name), cloud.get(name));
        let known = state.files.get(name);
        let local_changed = l != known.and_then(|k| k.local.as_ref());
        let cloud_changed = c != known.and_then(|k| k.cloud.as_ref());
        // A deletion on either side is never passed on.
        let step = match (local_changed, cloud_changed, l.is_some(), c.is_some()) {
            (true, true, true, true) => Some(Step::Compare),
            (true, _, true, _) => Some(Step::Upload),
            (_, true, _, true) => Some(Step::Download),
            _ => None,
        };
        if let Some(step) = step {
            out.insert(name.clone(), step);
        }
    }
    out
}

/// How a sync went.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Outcome {
    pub uploaded: usize,
    pub downloaded: usize,
    /// Files changed on both sides. When non-empty, nothing was synced.
    pub conflicts: Vec<String>,
}

/// A location and the folder it is on this computer.
pub struct Folder {
    pub name: String,
    pub root: PathBuf,
}

/// Sync `folders` with the cloud. `state` is updated when anything was
/// synced; `backups` gets a dated folder of replaced local files.
pub async fn sync(
    session: &Session,
    folders: &[Folder],
    state: &mut SyncState,
    prefer: Option<Side>,
    backups: &Path,
) -> Result<Outcome> {
    let root_of = |name: &str| -> Option<(&Path, PathBuf)> {
        let (loc, rel) = split_name(name)?;
        let f = folders.iter().find(|f| f.name == loc)?;
        Some((f.root.as_path(), rel))
    };
    let rescan = || -> Result<BTreeMap<String, Stamp>> {
        let mut all = BTreeMap::new();
        for f in folders {
            all.extend(scan(&f.root, &f.name)?);
        }
        Ok(all)
    };
    // Save folders are small: plain file I/O is fine here.
    let local = rescan()?;
    let mut cloud = session.list().await?;
    cloud.retain(|name, _| root_of(name).is_some());
    let steps = plan(state, &local, &cloud);

    // Settle comparisons first: same contents isn't a conflict.
    let mut fetched: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut actions: Vec<(String, Step)> = Vec::new();
    let mut conflicts = Vec::new();
    for (name, step) in steps {
        let Some((root, rel)) = root_of(&name) else {
            continue;
        };
        if step != Step::Compare {
            actions.push((name, step));
            continue;
        }
        let remote = session.get(&name).await?;
        let here = read_local(&fsutil::join_confined(root, &rel)?)?;
        if remote != here {
            conflicts.push(name.clone());
            fetched.insert(name.clone(), remote);
            match prefer {
                Some(Side::Cloud) => actions.push((name, Step::Download)),
                Some(Side::Local) => actions.push((name, Step::Upload)),
                None => {}
            }
        }
    }
    if !conflicts.is_empty() && prefer.is_none() {
        return Ok(Outcome {
            conflicts,
            ..Outcome::default()
        });
    }

    let mut out = Outcome::default();
    let mut backed_up = false;
    let stamp_dir = backups.join(crate::auth::now().to_string());
    for (name, step) in actions {
        let Some((root, rel)) = root_of(&name) else {
            continue;
        };
        match step {
            Step::Download => {
                let data = match fetched.remove(&name) {
                    Some(d) => d,
                    None => session.get(&name).await?,
                };
                let target = prepare_path(root, &rel)?;
                if target.is_file() {
                    let old = read_local(&target)?;
                    if old == data {
                        continue;
                    }
                    keep_backup(&stamp_dir.join("this-computer"), &name, &old)?;
                    backed_up = true;
                }
                write_atomic(&target, &data)?;
                out.downloaded += 1;
            }
            Step::Upload => {
                let path = fsutil::join_confined(root, &rel)?;
                let data = read_local(&path)?;
                let modified = std::fs::metadata(&path)?
                    .modified()
                    .unwrap_or_else(|_| SystemTime::now());
                // Settling a conflict for this computer: the cloud's copy
                // is kept too, so the choice can be undone.
                if let Some(theirs) = fetched.remove(&name) {
                    keep_backup(&stamp_dir.join("cloud"), &name, &theirs)?;
                    backed_up = true;
                }
                let md5 = session.put(&name, &data, modified).await?;
                cloud.insert(name, md5);
                out.uploaded += 1;
            }
            Step::Compare => {}
        }
    }
    if out.uploaded > 0 {
        session.commit().await;
    }
    if backed_up {
        prune_backups(backups);
    }

    // Both sides as they are now become the new baseline.
    let local = rescan()?;
    let names: BTreeSet<&String> = local.keys().chain(cloud.keys()).collect();
    state.files = names
        .into_iter()
        .map(|n| {
            (
                n.clone(),
                Known {
                    local: local.get(n).copied(),
                    cloud: cloud.get(n).cloned(),
                },
            )
        })
        .collect();
    // A file deleted on one side keeps the other side's entry, so a later
    // sync doesn't bring it back (see `plan`).
    state.last_sync = crate::auth::now();
    Ok(out)
}

/// Save `data` as `dir/<cloud name>`.
fn keep_backup(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let saved = fsutil::join_confined(dir, Path::new(name))?;
    if let Some(p) = saved.parent() {
        fsutil::create_private_dir(p)?;
    }
    fsutil::write_atomic(&saved, data)
}

/// Keep only the newest [`KEEP_BACKUPS`] backup folders.
fn prune_backups(backups: &Path) {
    let Ok(rd) = std::fs::read_dir(backups) else {
        return;
    };
    let mut dirs: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
        .collect();
    dirs.sort_unstable_by_key(|d| std::cmp::Reverse(d.0));
    for (_, d) in dirs.into_iter().skip(KEEP_BACKUPS) {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(size: u64, mtime_ns: u64) -> Stamp {
        Stamp { size, mtime_ns }
    }

    #[test]
    fn templates_resolve_inside_the_prefix_or_game() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path().join("game");
        let user = tmp.path().join("pfx/drive_c/users/steamuser");
        std::fs::create_dir_all(game.join("SAVE")).unwrap();
        let p = Places {
            game_dir: &game,
            windows_user: &user,
        };
        // Case-insensitive, like Windows: the game made SAVE.
        assert_eq!(resolve("<?INSTALL?>/Save", &p), Some(game.join("SAVE")));
        assert_eq!(
            resolve("<?SAVED_GAMES?>/Nightdive Studios/DOOM/saves", &p),
            Some(user.join("Saved Games/Nightdive Studios/DOOM/saves"))
        );
        assert_eq!(
            resolve("<?APPLICATION_DATA_LOCAL?>\\Studio\\Game", &p),
            Some(user.join("AppData/Local/Studio/Game"))
        );
        assert_eq!(resolve("<?INSTALL?>", &p), Some(game.clone()));
        assert_eq!(resolve("<?INSTALL?>/../x", &p), None);
        assert_eq!(resolve("<?HOME?>/x", &p), None);
        assert_eq!(resolve("C:/x", &p), None);
    }

    #[test]
    fn cloud_names_stay_inside_their_folder() {
        assert_eq!(
            split_name("saves/slot1/a.sav"),
            Some(("saves", PathBuf::from("slot1/a.sav")))
        );
        for bad in [
            "saves",
            "saves/",
            "saves/../x",
            "../x/y",
            "saves/a\\b",
            "saves//a",
            "saves/a:b",
            "/abs",
        ] {
            assert_eq!(split_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn plan_follows_what_changed_since_the_last_sync() {
        let mut state = SyncState::default();
        state.files.insert(
            "s/same".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h1".into()),
            },
        );
        state.files.insert(
            "s/local".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h2".into()),
            },
        );
        state.files.insert(
            "s/cloud".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h3".into()),
            },
        );
        state.files.insert(
            "s/both".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h4".into()),
            },
        );
        state.files.insert(
            "s/deleted-here".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h5".into()),
            },
        );
        state.files.insert(
            "s/deleted-there".into(),
            Known {
                local: Some(st(1, 1)),
                cloud: Some("h6".into()),
            },
        );
        let local = BTreeMap::from([
            ("s/same".into(), st(1, 1)),
            ("s/local".into(), st(2, 9)),
            ("s/cloud".into(), st(1, 1)),
            ("s/both".into(), st(2, 9)),
            ("s/deleted-there".into(), st(1, 1)),
            ("s/new-here".into(), st(1, 1)),
            ("s/new-both".into(), st(1, 1)),
        ]);
        let cloud = BTreeMap::from([
            ("s/same".into(), "h1".into()),
            ("s/local".into(), "h2".into()),
            ("s/cloud".into(), "x3".into()),
            ("s/both".into(), "x4".into()),
            ("s/deleted-here".into(), "h5".into()),
            ("s/new-there".into(), "n".into()),
            ("s/new-both".into(), "n".into()),
        ]);
        let p = plan(&state, &local, &cloud);
        let expect = BTreeMap::from([
            ("s/local".to_string(), Step::Upload),
            ("s/cloud".to_string(), Step::Download),
            ("s/both".to_string(), Step::Compare),
            ("s/new-here".to_string(), Step::Upload),
            ("s/new-there".to_string(), Step::Download),
            ("s/new-both".to_string(), Step::Compare),
        ]);
        assert_eq!(p, expect);
    }

    #[test]
    fn deletions_are_not_brought_back() {
        // Deleted here after the last sync, cloud unchanged: once synced,
        // the state remembers the cloud copy and nothing is downloaded.
        let mut state = SyncState::default();
        state.files.insert(
            "s/old".into(),
            Known {
                local: None,
                cloud: Some("h".into()),
            },
        );
        let cloud = BTreeMap::from([("s/old".into(), "h".into())]);
        assert!(plan(&state, &BTreeMap::new(), &cloud).is_empty());
    }

    #[test]
    fn scan_skips_links_and_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("saves");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.sav"), b"a").unwrap();
        std::fs::write(root.join("sub/b.sav"), b"bb").unwrap();
        std::fs::write(root.join(".goggles-a.sav.tmp"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
        let files = scan(&root, "saves").unwrap();
        let names: Vec<_> = files.keys().map(String::as_str).collect();
        assert_eq!(names, ["saves/a.sav", "saves/sub/b.sav"]);
        assert_eq!(files["saves/sub/b.sav"].size, 2);
        assert!(
            scan(&tmp.path().join("missing"), "saves")
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn writes_never_follow_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("saves");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        assert!(prepare_path(&root, Path::new("sub/x.sav")).is_err());
        let p = prepare_path(&root, Path::new("new/dir/x.sav")).unwrap();
        write_atomic(&p, b"data").unwrap();
        assert_eq!(std::fs::read(root.join("new/dir/x.sav")).unwrap(), b"data");
        assert_eq!(std::fs::read_dir(root.join("new/dir")).unwrap().count(), 1);
    }

    #[test]
    fn checksums_and_dates() {
        // Python: hashlib.md5(gzip.compress(b"", 6, mtime=0)).hexdigest()
        assert_eq!(gzip(b"").unwrap().1, "163be0a88c70ca629fd516dbaadad96a");
        let (packed, _) = gzip(b"hello").unwrap();
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(packed.as_slice())
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, b"hello");
        let t = UNIX_EPOCH + std::time::Duration::from_secs(1_714_566_600);
        assert_eq!(rfc3339(t), "2024-05-01T12:30:00+00:00");
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00+00:00");
    }

    /// Read-only check against GOG with the signed-in account: looks up
    /// DOOM + DOOM II's cloud saves and lists them. Quit Goggles first (the
    /// sign-in here rotates the stored refresh token).
    /// `cargo test -p goggles-core live_cloud -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "uses the signed-in GOG account"]
    async fn live_cloud_listing() {
        let api = GogClient::new(
            crate::http::client().unwrap(),
            crate::auth::TokenStore::new("goggles"),
        );
        assert!(api.restore().await.unwrap(), "not signed in");
        let game = lookup(&api, 1_413_291_984)
            .await
            .unwrap()
            .expect("DOOM + DOOM II has cloud saves");
        println!("{game:?}");
        let session = Session::open(&api, &game).await.unwrap();
        let files = session.list().await.unwrap();
        println!("{} files in the cloud", files.len());
        for (name, hash) in &files {
            println!("  {name}  {hash}");
        }
    }

    #[test]
    fn prefix_folders_wait_for_the_prefix() {
        let game = CloudGame {
            client_id: "1".into(),
            client_secret: "a".into(),
            locations: vec![
                Location {
                    name: "a".into(),
                    template: "<?INSTALL?>/Save".into(),
                },
                Location {
                    name: "b".into(),
                    template: "<?SAVED_GAMES?>/X".into(),
                },
            ],
        };
        let tmp = tempfile::tempdir().unwrap();
        let places = Places {
            game_dir: tmp.path(),
            windows_user: &tmp.path().join("u"),
        };
        let names = |ready| -> Vec<String> {
            folders(&game, &places, ready)
                .into_iter()
                .map(|f| f.name)
                .collect()
        };
        assert_eq!(names(false), ["a"]);
        assert_eq!(names(true), ["a", "b"]);
        assert_eq!(windows_user_name(true, Some("sam")), "steamuser");
        assert_eq!(windows_user_name(false, Some("sam")), "sam");
        assert_eq!(windows_user_name(false, Some("../x")), "steamuser");
        assert_eq!(windows_user_name(false, None), "steamuser");
    }

    #[test]
    fn remote_config_parses() {
        let config: RemoteConfig = serde_json::from_str(
            r#"{"content":{"Windows":{"cloudStorage":{"enabled":true,"locations":[
                {"name":"saves","location":"<?INSTALL?>/Save"}]}}}}"#,
        )
        .unwrap();
        let storage: CloudStorage =
            serde_json::from_value(config.content["Windows"]["cloudStorage"].clone()).unwrap();
        assert!(storage.enabled);
        assert_eq!(storage.locations[0].template, "<?INSTALL?>/Save");
    }

    #[test]
    fn backups_are_pruned_to_the_newest() {
        let tmp = tempfile::tempdir().unwrap();
        for t in 0..15u64 {
            std::fs::create_dir_all(tmp.path().join((1000 + t).to_string())).unwrap();
        }
        prune_backups(tmp.path());
        let mut left: Vec<u64> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_str().unwrap().parse().unwrap())
            .collect();
        left.sort_unstable();
        assert_eq!(left, (1005..1015).collect::<Vec<_>>());
    }
}
