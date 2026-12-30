#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! goggles-core: everything a GOG client does, with no GUI dependency.
//!
//! The GUI shell talks only to [`Goggles`]. Every method takes plain IDs and
//! enums, never paths, URLs or commands, so a compromised UI cannot steer the
//! backend into touching arbitrary files or running arbitrary programs.

/// Reverse-DNS application ID: the Wayland app id, desktop-file and icon
/// name, and the Flatpak ID. Both binaries use it so they share one icon.
pub const APP_ID: &str = "io.github.nascencestudio.Goggles";

pub mod api;
pub mod auth;
pub mod cloud;
pub mod config;
pub mod covers;
pub mod dosbox;
pub mod download;
pub mod error;
pub mod fsutil;
pub mod gamepad;
pub mod gogscript;
pub mod http;
pub mod install;
pub mod launch;
pub mod proton;
pub mod protondb;
pub mod sandbox;
pub mod selfupdate;
pub mod store;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, oneshot};
use tokio_util::sync::CancellationToken;

pub use api::Account;
use api::{GogClient, Installer, OwnedProduct, WorksOn};
pub use config::{Paths, Runner, Settings, SettingsPatch};
pub use error::{Error, Result};

/// Callbacks from the core to the GUI. Implementations must be cheap and
/// must not block.
pub trait Events: Send + Sync + 'static {
    fn job(&self, progress: &JobProgress);
    fn library_changed(&self);
    fn game_state(&self, id: u64, running: bool);
    /// While a game starts: what has to happen first. `None` once the game runs.
    fn game_setup(&self, _id: u64, _step: Option<SetupStep>) {}
    /// The game closed right after starting; `reason` is a short sentence.
    fn game_failed(&self, _id: u64, _reason: String) {}
    /// Progress of an extra's download (see [`Goggles::download_extra`]).
    fn extra(&self, _progress: &ExtraProgress) {}
    /// A game's cloud saves are syncing, or have finished.
    fn cloud(&self, _id: u64, _event: &CloudEvent) {}
}

/// What a launch is waiting for before the game starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStep {
    /// Every launch of a game with cloud saves.
    CloudSaves,
    /// umu downloads or unpacks Proton: the first Windows launch, and when
    /// there's a new version. Holds umu's own progress line.
    Proton(String),
}

/// Where a cloud-save sync is at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum CloudEvent {
    Syncing,
    Synced {
        uploaded: usize,
        downloaded: usize,
    },
    /// The same saves changed on this computer and in the cloud; nothing
    /// was synced. `launch`: the play task the game was about to start
    /// with (start it again with [`Goggles::launch_keeping`]), `None` if it
    /// wasn't starting.
    Conflict {
        files: Vec<String>,
        launch: Option<Option<usize>>,
    },
    Failed(String),
}

/// A game's cloud saves, for the game's page.
#[derive(Debug, Clone, Serialize)]
pub struct CloudInfo {
    /// Where the saves are on this computer.
    pub folders: Vec<PathBuf>,
    /// Unix time of the last sync, if there was one.
    pub last_sync: Option<u64>,
}

/// How a sync went, for the launch that asked for it.
enum Synced {
    Skipped,
    Done,
    Conflict,
    Failed,
}

/// Where an extra's download is at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ExtraState {
    Downloading { done: u64, total: u64 },
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExtraProgress {
    pub game_id: u64,
    pub extra_id: u64,
    pub state: ExtraState,
}

/// How a supervised process ended.
enum Ended {
    Exited(Option<std::process::ExitStatus>),
    Killed,
}

/// A game that closes within this long of starting probably failed.
const QUICK_EXIT: Duration = Duration::from_secs(10);
/// Stop looking for umu's set-up messages after this long.
const SETUP_WATCH: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Queued,
    Preparing,
    Downloading,
    Installing,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobProgress {
    pub game_id: u64,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    /// Bytes per second, smoothed.
    pub speed: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledGame {
    pub id: u64,
    pub title: String,
    pub os: String,
    pub version: Option<String>,
    pub installer_id: String,
    /// The install root at the time of install. Safety checks use this, so
    /// changing the install folder later doesn't strand existing games.
    #[serde(default)]
    pub root: PathBuf,
    pub path: PathBuf,
    pub size: u64,
    pub installed_at: u64,
    #[serde(default)]
    pub options: GameOptions,
    /// DOS games: the user's keys for a gamepad, if they changed any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dos_keys: Option<gamepad::KeyMap>,
    /// Cover image base and description, kept so installed games still look
    /// right when signed out. Refreshed from GOG while signed in.
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub description: String,
    /// Windows games through umu: which Proton to use.
    #[serde(default)]
    pub proton: proton::ProtonChoice,
    /// DLC laid over the game folder.
    #[serde(default)]
    pub dlcs: Vec<InstalledDlc>,
    /// The exit code the game ends with after a normal session. Some games
    /// always crash on the way out (Victor Vran's Linux build: 139), so a
    /// quick exit with this code is the player quitting, not a failed start.
    #[serde(default)]
    pub usual_exit: Option<i32>,
}

/// A DLC installed into a game's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledDlc {
    pub id: u64,
    pub title: String,
    pub version: Option<String>,
    pub installer_id: String,
}

/// Per-game compatibility switches for Windows games. Plain booleans: the
/// UI can only flip them, never pass free-form values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameOptions {
    /// Use WineD3D (OpenGL) instead of DXVK for Direct3D 8-11
    /// (`PROTON_USE_WINED3D=1`). Helps some old games that draw oddly.
    pub wined3d: bool,
    /// Prefer the DirectX/sound wrapper DLLs the game ships with over
    /// Wine's built-ins (see [`launch::native_overrides`]).
    pub bundled_wrappers: bool,
    /// DOS games (DOSBox Staging): how the picture is drawn.
    pub dos_picture: dosbox::Picture,
    /// DOS games (DOSBox Staging): emulated CPU speed.
    pub dos_cpu: dosbox::CpuSpeed,
    /// DOS games (DOSBox Staging): what a gamepad does.
    pub dos_controller: gamepad::Controller,
    /// Windows games: sync GOG cloud saves before the game starts and
    /// after it quits.
    pub cloud_saves: bool,
}

impl Default for GameOptions {
    fn default() -> Self {
        GameOptions {
            wined3d: false,
            bundled_wrappers: true,
            dos_picture: dosbox::Picture::default(),
            dos_cpu: dosbox::CpuSpeed::default(),
            dos_controller: gamepad::Controller::default(),
            cloud_saves: true,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct InstalledDb {
    games: BTreeMap<u64, InstalledGame>,
}

/// Downloaded extras: game → extra → the files it was saved as.
#[derive(Debug, Default, Serialize, Deserialize)]
struct ExtrasDb {
    games: BTreeMap<u64, BTreeMap<u64, Vec<PathBuf>>>,
}

impl ExtrasDb {
    /// Downloaded, and its files are all still there.
    fn has(&self, game: u64, extra: u64) -> bool {
        self.games
            .get(&game)
            .and_then(|g| g.get(&extra))
            .is_some_and(|files| !files.is_empty() && files.iter().all(|f| f.is_file()))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LibraryCache {
    fetched_at: u64,
    games: Vec<OwnedProduct>,
}

/// What the UI shows for one game.
#[derive(Debug, Clone, Serialize)]
pub struct GameView {
    pub id: u64,
    pub title: String,
    pub category: String,
    pub platforms: WorksOn,
    pub has_cover: bool,
    pub installed: Option<InstalledView>,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledView {
    pub os: String,
    pub version: Option<String>,
    pub size: u64,
    pub path: String,
    /// False if the game folder is gone, e.g. its drive isn't mounted.
    pub available: bool,
    pub options: GameOptions,
    pub proton: proton::ProtonChoice,
    /// A newer version GOG offers, if the last check found one.
    pub update: Option<GameUpdate>,
}

/// What a gamepad's controls press in a DOS game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DosKeys {
    pub keys: gamepad::KeyMap,
    pub default: gamepad::KeyMap,
    /// The default is a layout made for this game, not the general one.
    pub ready: bool,
}

/// A newer version of an installed game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameUpdate {
    /// The game's version after the update: the one it has now when only
    /// DLC changed.
    pub version: String,
    /// Download size in bytes.
    pub size: u64,
    /// Installed DLC that GOG has a newer version of, laid over again too.
    pub dlcs: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryView {
    pub games: Vec<GameView>,
    pub fetched_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameDetails {
    pub id: u64,
    pub title: String,
    pub description: String,
    pub installers: Vec<InstallerView>,
    /// The installer we'd pick by default, if any is usable here.
    pub recommended: Option<String>,
    /// Extras GOG offers for the game (empty when signed out).
    pub extras: Vec<ExtraView>,
    /// The game's DLC (empty when signed out).
    pub dlcs: Vec<DlcView>,
}

/// One DLC of a game, as its page shows it.
#[derive(Debug, Clone, Serialize)]
pub struct DlcView {
    pub id: u64,
    pub title: String,
    pub owned: bool,
    /// The installed version ("" when GOG gave none), if installed.
    pub installed: Option<String>,
    /// Download size of the installer that fits the installed game: `None`
    /// when the game isn't installed or the DLC has none for it (e.g. a
    /// Windows-only DLC of a Linux install, or a "deluxe upgrade" with no
    /// installer at all).
    pub size: Option<u64>,
    /// Its store page on gog.com (checked to be one), to buy it.
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExtraView {
    pub id: u64,
    pub name: String,
    /// GOG's category: "manuals", "audio", "wallpapers", …
    pub kind: String,
    /// Rounded to whole MiB by GOG.
    pub size: u64,
    pub downloaded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallerView {
    pub id: String,
    pub os: String,
    pub language: String,
    pub version: Option<String>,
    pub size: u64,
    pub usable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub innoextract: bool,
    pub umu: bool,
    pub wine: bool,
}

pub struct Goggles {
    pub paths: Paths,
    api: Arc<GogClient>,
    covers: covers::CoverCache,
    events: Arc<dyn Events>,
    settings: RwLock<Settings>,
    library: RwLock<LibraryCache>,
    installed: Mutex<InstalledDb>,
    jobs: Mutex<HashMap<u64, CancellationToken>>,
    game_slots: GameSlots,
    running: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    /// What the account owned at the last library refresh, to count new
    /// purchases against (see `new_purchases`).
    owned_at_refresh: Mutex<Option<HashSet<u64>>>,
    /// Installed games GOG has a newer version of (see `check_updates`).
    updates: Mutex<HashMap<u64, GameUpdate>>,
    extras: Mutex<ExtrasDb>,
    extra_jobs: Mutex<HashMap<(u64, u64), CancellationToken>>,
    /// What GOG said about each game's cloud saves (`None`: it has none).
    cloud_games: Mutex<HashMap<u64, Option<Arc<cloud::CloudGame>>>>,
    /// One sync at a time.
    cloud_lock: tokio::sync::Mutex<()>,
    /// Cover bases of store games (wishlist, search), by ID.
    store_covers: Mutex<HashMap<u64, String>>,
    protondb: protondb::ProtonDb,
}

/// Install/update slots ("Games at once"), resizable while jobs run.
struct GameSlots {
    sem: Arc<Semaphore>,
    /// Slots still to take away after the setting was lowered while they
    /// were in use: each is dropped as it's handed back.
    debt: Mutex<usize>,
}

impl GameSlots {
    fn new(n: usize) -> Self {
        GameSlots {
            sem: Arc::new(Semaphore::new(n)),
            debt: Mutex::new(0),
        }
    }

    /// More slots are added at once; fewer take away free slots now and
    /// busy ones as their games finish.
    fn resize(&self, from: usize, to: usize) {
        let mut debt = lock(&self.debt);
        if to > from {
            let more = to - from;
            let repaid = more.min(*debt);
            *debt -= repaid;
            self.sem.add_permits(more - repaid);
        } else if from > to {
            let fewer = from - to;
            *debt += fewer - self.sem.forget_permits(fewer);
        }
    }

    /// Wait for a free slot.
    async fn acquire(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        loop {
            let p = Arc::clone(&self.sem)
                .acquire_owned()
                .await
                .map_err(|_| Error::Cancelled)?;
            let mut debt = lock(&self.debt);
            if *debt == 0 {
                return Ok(p);
            }
            *debt -= 1;
            p.forget();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn read<T>(m: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(PoisonError::into_inner)
}
fn write<T>(m: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(PoisonError::into_inner)
}

impl Goggles {
    pub fn new(paths: Paths, events: Arc<dyn Events>) -> Result<Arc<Self>> {
        let http = http::client()?;
        let http_for_protondb = http.clone();
        let settings = Settings::load(&paths);
        let library: LibraryCache = fsutil::load_json_or_default(&paths.library_file());
        let installed: InstalledDb = fsutil::load_json_or_default(&paths.installed_file());
        let extras: ExtrasDb = fsutil::load_json_or_default(&paths.extras_file());
        let slots = settings.parallel_games as usize;
        Ok(Arc::new(Goggles {
            covers: covers::CoverCache::new(paths.covers_dir(), http.clone()),
            api: GogClient::new(http, auth::TokenStore::new("goggles")),
            events,
            settings: RwLock::new(settings),
            library: RwLock::new(library),
            installed: Mutex::new(installed),
            jobs: Mutex::new(HashMap::new()),
            game_slots: GameSlots::new(slots),
            running: Mutex::new(HashMap::new()),
            owned_at_refresh: Mutex::new(None),
            updates: Mutex::new(HashMap::new()),
            extras: Mutex::new(extras),
            extra_jobs: Mutex::new(HashMap::new()),
            cloud_games: Mutex::new(HashMap::new()),
            cloud_lock: tokio::sync::Mutex::new(()),
            store_covers: Mutex::new(HashMap::new()),
            protondb: protondb::ProtonDb::new(http_for_protondb, paths.protondb_file()),
            paths,
        }))
    }

    // ---- session -------------------------------------------------------

    pub async fn restore_session(&self) -> Result<bool> {
        self.api.restore().await
    }

    pub async fn login_with_code(&self, code: &str) -> Result<Account> {
        self.api.login_with_code(code).await?;
        self.api.account().await
    }

    pub async fn account(&self) -> Result<Account> {
        self.api.account().await
    }

    pub async fn logout(&self) -> Result<()> {
        self.api.logout().await?;
        *write(&self.library) = LibraryCache::default();
        *lock(&self.owned_at_refresh) = None;
        lock(&self.updates).clear();
        let _ = std::fs::remove_file(self.paths.library_file());
        self.events.library_changed();
        Ok(())
    }

    pub async fn is_signed_in(&self) -> bool {
        self.api.is_signed_in().await
    }

    // ---- library -------------------------------------------------------

    /// Instant: served from the on-disk cache.
    pub fn library(&self) -> LibraryView {
        let lib = read(&self.library);
        let installed = lock(&self.installed);
        let running = lock(&self.running);
        let updates = lock(&self.updates);
        let mut games: Vec<GameView> = lib
            .games
            .iter()
            .map(|p| GameView {
                id: p.id,
                title: p.title.clone(),
                category: p.category.clone(),
                platforms: p.works_on,
                has_cover: !p.image.is_empty(),
                installed: installed
                    .games
                    .get(&p.id)
                    .map(|g| installed_view(g, &updates)),
                running: running.contains_key(&p.id),
            })
            .collect();
        // Installed games no longer in the library (e.g. refunded) stay visible.
        for g in installed.games.values() {
            if !lib.games.iter().any(|p| p.id == g.id) {
                games.push(GameView {
                    id: g.id,
                    title: g.title.clone(),
                    category: String::new(),
                    platforms: WorksOn::default(),
                    has_cover: !g.image.is_empty(),
                    installed: Some(installed_view(g, &updates)),
                    running: running.contains_key(&g.id),
                });
            }
        }
        LibraryView {
            games,
            fetched_at: lib.fetched_at,
        }
    }

    pub async fn refresh_library(&self) -> Result<LibraryView> {
        let (games, ids) =
            futures_util::future::join(self.api.owned_games(), self.api.owned_ids()).await;
        let games = games?;
        // Without the ID list the next purchase check sets it instead.
        *lock(&self.owned_at_refresh) = match ids {
            Ok(ids) => Some(ids.into_iter().collect()),
            Err(e) => {
                tracing::warn!("couldn't list owned IDs: {e}");
                None
            }
        };
        let cache = LibraryCache {
            fetched_at: auth::now(),
            games,
        };
        fsutil::save_json(&self.paths.library_file(), &cache)?;
        self.sync_installed(|g| {
            let image = cache
                .games
                .iter()
                .find(|p| p.id == g.id)
                .map(|p| &p.image)?;
            (!image.is_empty() && *image != g.image).then(|| g.image = image.clone())
        })?;
        *write(&self.library) = cache;
        // Installed games without a saved description get one now, so it's
        // there when signed out. Only once per game; failures are retried
        // on the next refresh.
        let missing: Vec<u64> = lock(&self.installed)
            .games
            .values()
            .filter(|g| g.description.is_empty())
            .map(|g| g.id)
            .collect();
        for id in missing {
            if let Err(e) = self.details(id).await {
                tracing::warn!("couldn't save the description of {id}: {e}");
            }
        }
        self.events.library_changed();
        Ok(self.library())
    }

    /// How many things were bought since the last library refresh. One
    /// small request; the library itself is left alone until a refresh.
    pub async fn new_purchases(&self) -> Result<usize> {
        let now = self.api.owned_ids().await?;
        let mut base = lock(&self.owned_at_refresh);
        Ok(count_new(&mut base, now))
    }

    pub async fn cover(&self, id: u64) -> Result<Vec<u8>> {
        let image = read(&self.library)
            .games
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.image.clone())
            .filter(|i| !i.is_empty())
            .or_else(|| {
                lock(&self.installed)
                    .games
                    .get(&id)
                    .map(|g| g.image.clone())
                    .filter(|i| !i.is_empty())
            })
            .or_else(|| lock(&self.store_covers).get(&id).cloned())
            .ok_or_else(|| Error::NotFound("cover".into()))?;
        self.covers.get(&image).await
    }

    // ---- store ---------------------------------------------------------

    /// The wishlist, sorted by title, with prices in `country` if given.
    /// A price lookup that fails leaves the prices out, not the list.
    pub async fn wishlist(&self, country: Option<String>) -> Result<Vec<store::StoreItem>> {
        let ids = store::wishlist_ids(&self.api).await?;
        let (mut items, covers) = store::products(&self.api, &ids).await?;
        lock(&self.store_covers).extend(covers);
        if let Some(c) = country {
            match store::prices(&self.api, &ids, &c).await {
                Ok(mut prices) => {
                    for it in &mut items {
                        it.price = prices.remove(&it.id);
                    }
                }
                Err(e) => tracing::warn!("couldn't get wishlist prices: {e}"),
            }
        }
        items.sort_by_cached_key(|i| i.title.to_lowercase());
        Ok(items)
    }

    /// Add a game to the wishlist or take it off; returns the IDs now on it.
    pub async fn set_wishlisted(&self, id: u64, on: bool) -> Result<Vec<u64>> {
        store::set_wishlisted(&self.api, id, on).await
    }

    /// The game's ProtonDB rating (see [`protondb`]), unless switched off
    /// in settings.
    pub async fn protondb(&self, id: u64) -> Result<Option<protondb::Rating>> {
        if !read(&self.settings).protondb {
            return Ok(None);
        }
        self.protondb.rating(id).await
    }

    /// A store game's description and credits. Public: no sign-in needed.
    pub async fn store_details(&self, id: u64) -> Result<store::StoreDetails> {
        store::details(&self.api, id).await
    }

    /// Search GOG's catalog. Public: works signed out too.
    pub async fn store_search(
        &self,
        query: String,
        country: Option<String>,
    ) -> Result<Vec<store::StoreItem>> {
        let (items, covers) = store::search(&self.api, &query, country.as_deref()).await?;
        lock(&self.store_covers).extend(covers);
        Ok(items)
    }

    /// A game's details from GOG. Signed out, or if GOG can't be reached, an
    /// installed game falls back to what was saved last time (no installers).
    pub async fn details(&self, id: u64) -> Result<GameDetails> {
        let live = if self.api.is_signed_in().await {
            self.live_details(id).await
        } else {
            Err(Error::NotFound("signed out".into()))
        };
        match live {
            Ok(d) => {
                self.sync_installed(|g| {
                    (g.id == id && !d.description.is_empty() && g.description != d.description)
                        .then(|| g.description = d.description.clone())
                })?;
                Ok(d)
            }
            Err(e) => {
                let saved = lock(&self.installed).games.get(&id).map(|g| GameDetails {
                    id,
                    title: g.title.clone(),
                    description: g.description.clone(),
                    installers: Vec::new(),
                    recommended: None,
                    extras: Vec::new(),
                    dlcs: Vec::new(),
                });
                saved.ok_or(e)
            }
        }
    }

    /// Apply `f` to every installed game and save if any call returned
    /// `Some(())` (i.e. changed something).
    fn sync_installed(&self, mut f: impl FnMut(&mut InstalledGame) -> Option<()>) -> Result<()> {
        let mut db = lock(&self.installed);
        let mut changed = false;
        for g in db.games.values_mut() {
            changed |= f(g).is_some();
        }
        if changed {
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        Ok(())
    }

    async fn live_details(&self, id: u64) -> Result<GameDetails> {
        let (p, owned) = futures_util::future::join(self.api.product(id), self.owned_now()).await;
        let p = p?;
        if self.note_update(id, &p) {
            self.events.library_changed();
        }
        let caps = self.capabilities();
        let lang = read(&self.settings).language.clone();
        let installers: Vec<InstallerView> = p
            .downloads
            .installers
            .iter()
            .map(|i| InstallerView {
                id: i.id.clone(),
                os: i.os.clone(),
                language: if i.language_full.is_empty() {
                    i.language.clone()
                } else {
                    i.language_full.clone()
                },
                version: i.version.clone(),
                size: i.total_size,
                usable: installer_usable(i, &caps),
            })
            .collect();
        let recommended =
            pick_installer(&p.downloads.installers, &lang, &caps).map(|i| i.id.clone());
        let description = p
            .description
            .as_ref()
            .and_then(|d| {
                d.lead
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(d.full.as_deref())
            })
            .map(|html| api::strip_placeholders(&api::html_to_text(html)))
            .unwrap_or_default();
        // Some products only have untranslated placeholder keys in GOG's
        // store API; GamesDB (what GOG Galaxy uses) has the real text.
        let description = if description.is_empty() {
            self.api
                .gamesdb_summary(id)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("GamesDB summary for {id} unavailable: {e}");
                    None
                })
                .unwrap_or_default()
        } else {
            description
        };
        let extras = {
            let db = lock(&self.extras);
            p.downloads
                .bonus_content
                .iter()
                .filter(|b| !b.files.is_empty())
                .map(|b| ExtraView {
                    id: b.id,
                    name: b.name.clone(),
                    kind: b.kind.clone(),
                    size: b
                        .files
                        .iter()
                        .map(|f| f.size)
                        .sum::<u64>()
                        .max(b.total_size),
                    downloaded: db.has(id, b.id),
                })
                .collect()
        };
        let dlcs = {
            let installed = lock(&self.installed);
            let g = installed.games.get(&id);
            p.expanded_dlcs
                .iter()
                .map(|d| DlcView {
                    id: d.id,
                    title: d.title.clone(),
                    owned: owned.contains(&d.id),
                    installed: g
                        .and_then(|g| g.dlcs.iter().find(|x| x.id == d.id))
                        .map(|x| x.version.clone().unwrap_or_default()),
                    size: g
                        .and_then(|g| dlc_installer(g, &p.downloads.installers, d, &lang))
                        .map(installer_size),
                    url: store::store_url(&d.links.product_card),
                })
                .collect()
        };
        Ok(GameDetails {
            id: p.id,
            title: p.title,
            description,
            installers,
            recommended,
            extras,
            dlcs,
        })
    }

    /// What the account owns, asked fresh (a DLC may have just been
    /// bought); the last refresh's list if GOG can't be reached.
    async fn owned_now(&self) -> HashSet<u64> {
        match self.api.owned_ids().await {
            Ok(ids) => ids.into_iter().collect(),
            Err(e) => {
                tracing::warn!("couldn't list owned IDs: {e}");
                lock(&self.owned_at_refresh).clone().unwrap_or_default()
            }
        }
    }

    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            innoextract: launch::which("innoextract").is_some(),
            umu: launch::which("umu-run").is_some(),
            wine: launch::which("wine").is_some(),
        }
    }

    // ---- settings ------------------------------------------------------

    pub fn settings(&self) -> Settings {
        read(&self.settings).clone()
    }

    pub fn update_settings(&self, patch: SettingsPatch) -> Result<Settings> {
        let mut s = write(&self.settings);
        let before = s.parallel_games as usize;
        s.apply(patch);
        s.save(&self.paths)?;
        self.game_slots.resize(before, s.parallel_games as usize);
        Ok(s.clone())
    }

    /// Only called by the shell with a folder the user picked in a native dialog.
    pub fn set_install_root(&self, root: PathBuf) -> Result<Settings> {
        if !root.is_absolute() {
            return Err(Error::UnsafePath(root.display().to_string()));
        }
        std::fs::create_dir_all(&root)?;
        let mut s = write(&self.settings);
        s.install_root = root;
        s.save(&self.paths)?;
        Ok(s.clone())
    }

    // ---- install / uninstall ------------------------------------------

    /// Queue an install. Returns immediately; progress arrives via [`Events`].
    pub fn install(self: &Arc<Self>, id: u64, installer_id: Option<String>) -> Result<()> {
        if lock(&self.installed).games.contains_key(&id) {
            return Err(Error::Busy("already installed".into()));
        }
        self.start_job(id, "install", move |this, cancel| async move {
            this.run_install(id, installer_id, &cancel).await
        })
    }

    /// Update an installed game to the version GOG offers now (see
    /// [`InstalledView::update`]). Progress arrives like an install's.
    pub fn update(self: &Arc<Self>, id: u64) -> Result<()> {
        if !lock(&self.installed).games.contains_key(&id) {
            return Err(Error::NotFound("installed game".into()));
        }
        if lock(&self.running).contains_key(&id) {
            return Err(Error::Busy("quit the game before updating it".into()));
        }
        self.start_job(id, "update", move |this, cancel| async move {
            this.run_update(id, &cancel).await
        })
    }

    /// Run a download job for `id` in the background, one per game.
    fn start_job<F, Fut>(self: &Arc<Self>, id: u64, what: &'static str, run: F) -> Result<()>
    where
        F: FnOnce(Arc<Self>, CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        {
            let mut jobs = lock(&self.jobs);
            if jobs.contains_key(&id) {
                return Err(Error::Busy("already downloading".into()));
            }
            jobs.insert(id, cancel.clone());
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.emit(id, Phase::Queued, 0, 0, 0, None);
            let result = run(Arc::clone(&this), cancel).await;
            lock(&this.jobs).remove(&id);
            match result {
                Ok(()) => {
                    this.emit(id, Phase::Done, 0, 0, 0, None);
                    this.events.library_changed();
                }
                Err(Error::Cancelled) => this.emit(id, Phase::Cancelled, 0, 0, 0, None),
                Err(e) => {
                    tracing::error!("{what} of {id} failed: {e}");
                    this.emit(id, Phase::Failed, 0, 0, 0, Some(e.to_string()));
                }
            }
        });
        Ok(())
    }

    pub fn cancel(&self, id: u64) {
        if let Some(c) = lock(&self.jobs).get(&id) {
            c.cancel();
        }
    }

    fn emit(
        &self,
        game_id: u64,
        phase: Phase,
        done: u64,
        total: u64,
        speed: u64,
        message: Option<String>,
    ) {
        self.events.job(&JobProgress {
            game_id,
            phase,
            done,
            total,
            speed,
            message,
        });
    }

    async fn run_install(
        &self,
        id: u64,
        installer_id: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let _slot = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            p = self.game_slots.acquire() => p?,
        };
        self.emit(id, Phase::Preparing, 0, 0, 0, None);

        let product = self.api.product(id).await?;
        let settings = self.settings();
        let caps = self.capabilities();
        let installer = match &installer_id {
            Some(want) => product.downloads.installers.iter().find(|i| &i.id == want),
            None => pick_installer(&product.downloads.installers, &settings.language, &caps),
        }
        .ok_or_else(|| {
            Error::Install("no installer for this game can be used on this system".into())
        })?
        .clone();
        if !installer_usable(&installer, &caps) {
            return Err(Error::Install(match installer.os.as_str() {
                "windows" => "installing Windows games needs innoextract".into(),
                os => format!("{os} installers are not supported on this system"),
            }));
        }

        let root = settings.install_root.clone();
        // Only the default folder is created here. A chosen one is created
        // when picked; if it's gone now, its drive is probably not mounted,
        // and creating it would quietly fill the system drive instead.
        if !root.is_dir() && root != Paths::default_install_root() {
            return Err(Error::Install(format!(
                "the install folder {} isn't there. If it's on another drive, check that the drive is mounted",
                root.display()
            )));
        }
        fsutil::create_private_dir(&root)?;
        let staging = root
            .join(".goggles-downloads")
            .join(format!("{id}-staging"));
        let dl_dir = self
            .fetch_and_unpack(id, &installer, &root, &staging, &settings, cancel)
            .await?;
        let dir_name = fsutil::safe_dir_name(&product.title, id);
        let final_dir = {
            let (s, r) = (staging.clone(), root.clone());
            tokio::task::spawn_blocking(move || install::finalize(&s, &r, &dir_name, id)).await??
        };
        let size = {
            let d = final_dir.clone();
            tokio::task::spawn_blocking(move || install::dir_size(&d)).await?
        };

        let record = InstalledGame {
            id,
            title: product.title.clone(),
            os: installer.os.clone(),
            version: installer.version.clone(),
            installer_id: installer.id.clone(),
            root: root.clone(),
            path: final_dir,
            size,
            installed_at: auth::now(),
            options: GameOptions::default(),
            dos_keys: None,
            image: read(&self.library)
                .games
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.image.clone())
                .unwrap_or_default(),
            description: String::new(),
            proton: proton::ProtonChoice::default(),
            dlcs: Vec::new(),
            usual_exit: None,
        };
        {
            let mut db = lock(&self.installed);
            db.games.insert(id, record);
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        if !settings.keep_installers {
            let _ = tokio::fs::remove_dir_all(&dl_dir).await;
        }
        Ok(())
    }

    async fn run_update(&self, id: u64, cancel: &CancellationToken) -> Result<()> {
        let _slot = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            p = self.game_slots.acquire() => p?,
        };
        self.emit(id, Phase::Preparing, 0, 0, 0, None);
        let record = self.installed_record(id)?;
        let product = self.api.product(id).await?;
        let base = update_from(&record, &product.downloads.installers);
        if base.is_some() {
            // Same installer as before (same OS and language), newer version.
            let installer = product
                .downloads
                .installers
                .iter()
                .find(|i| i.id == record.installer_id && i.os == record.os)
                .ok_or_else(|| {
                    Error::Install(
                        "GOG no longer offers the installer this game came from; reinstall it to get the new version"
                            .into(),
                    )
                })?
                .clone();
            if !installer_usable(&installer, &self.capabilities()) {
                return Err(Error::Install(
                    "updating Windows games needs innoextract".into(),
                ));
            }
            self.lay_over(&record, &installer, "update", cancel).await?;
            self.sync_installed(|g| {
                (g.id == id).then(|| g.version.clone_from(&installer.version))
            })?;
        }
        // Installed DLC with a newer version go over the game again, so they
        // stay in step with it.
        for d in record.dlcs.clone() {
            let Some(dlc) = product.expanded_dlcs.iter().find(|x| x.id == d.id) else {
                continue;
            };
            let Some(installer) = dlc
                .downloads
                .installers
                .iter()
                .find(|i| i.id == d.installer_id && i.os == record.os)
            else {
                continue;
            };
            if installer.version.as_deref().map(str::trim) == d.version.as_deref().map(str::trim) {
                continue;
            }
            self.install_one_dlc(&record, dlc, installer, cancel)
                .await?;
        }
        self.refresh_size(id).await?;
        lock(&self.updates).remove(&id);
        Ok(())
    }

    /// Install owned DLC into an installed game. Progress arrives like an
    /// install's, one DLC after another.
    pub fn install_dlc(self: &Arc<Self>, id: u64, dlcs: Vec<u64>) -> Result<()> {
        if !lock(&self.installed).games.contains_key(&id) {
            return Err(Error::NotFound("installed game".into()));
        }
        if lock(&self.running).contains_key(&id) {
            return Err(Error::Busy("quit the game before adding DLC".into()));
        }
        if dlcs.is_empty() {
            return Ok(());
        }
        self.start_job(id, "DLC install", move |this, cancel| async move {
            this.run_dlc_install(id, &dlcs, &cancel).await
        })
    }

    async fn run_dlc_install(
        &self,
        id: u64,
        dlcs: &[u64],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let _slot = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            p = self.game_slots.acquire() => p?,
        };
        self.emit(id, Phase::Preparing, 0, 0, 0, None);
        let record = self.installed_record(id)?;
        let (product, owned) =
            futures_util::future::join(self.api.product(id), self.api.owned_ids()).await;
        let (product, owned) = (product?, owned?);
        let lang = self.settings().language;
        let caps = self.capabilities();
        // Everything is checked before anything is downloaded.
        let mut todo = Vec::new();
        for &dlc_id in dlcs {
            let dlc = product
                .expanded_dlcs
                .iter()
                .find(|d| d.id == dlc_id)
                .ok_or_else(|| Error::NotFound("DLC".into()))?;
            if !owned.contains(&dlc_id) {
                return Err(Error::Install(format!(
                    "{} isn't in your library",
                    dlc.title
                )));
            }
            let installer = dlc_installer(&record, &product.downloads.installers, dlc, &lang)
                .ok_or_else(|| {
                    Error::Install(format!(
                        "{} has no {} installer, so it can't be added to this install",
                        dlc.title,
                        os_name(&record.os)
                    ))
                })?;
            if !installer_usable(installer, &caps) {
                return Err(Error::Install(
                    "adding DLC to Windows games needs innoextract".into(),
                ));
            }
            todo.push((dlc, installer));
        }
        for (dlc, installer) in todo {
            self.install_one_dlc(&record, dlc, installer, cancel)
                .await?;
        }
        self.refresh_size(id).await
    }

    /// Lay one DLC's installer over the game and record it.
    async fn install_one_dlc(
        &self,
        record: &InstalledGame,
        dlc: &api::DlcProduct,
        installer: &Installer,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.lay_over(record, installer, &format!("dlc-{}", dlc.id), cancel)
            .await?;
        let entry = InstalledDlc {
            id: dlc.id,
            title: dlc.title.clone(),
            version: installer.version.clone(),
            installer_id: installer.id.clone(),
        };
        self.sync_installed(|g| {
            (g.id == record.id).then(|| {
                g.dlcs.retain(|d| d.id != entry.id);
                g.dlcs.push(entry.clone());
            })
        })
    }

    /// Download and unpack `installer`, then merge it over the installed
    /// game's folder (see [`install::apply_update`]). `key` names its
    /// staging and backup folders. The game must not be running.
    async fn lay_over(
        &self,
        record: &InstalledGame,
        installer: &Installer,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let id = record.id;
        let root = self.record_root(record);
        if !fsutil::is_strictly_inside(&root, &record.path) {
            return Err(Error::Install(format!(
                "the game folder {} isn't there. If it's on another drive, check that the drive is mounted",
                record.path.display()
            )));
        }
        let downloads = root.join(".goggles-downloads");
        fsutil::create_private_dir(&downloads)?;
        let staging = downloads.join(format!("{id}-{key}"));
        let settings = self.settings();
        let dl_dir = self
            .fetch_and_unpack(id, installer, &root, &staging, &settings, cancel)
            .await?;

        // From here on the game folder changes, so the game must stay shut
        // (launch refuses while the job runs) and cancelling no longer
        // applies: the merge is quick and undoes itself if it fails.
        if lock(&self.running).contains_key(&id) {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(Error::Busy("quit the game first".into()));
        }
        let backup = downloads.join(format!("{id}-{key}-backup"));
        let merged = {
            let (s, g, b) = (staging.clone(), record.path.clone(), backup);
            tokio::task::spawn_blocking(move || install::apply_update(&s, &g, &b)).await?
        };
        // What's left in staging is empty folders (and everything, if the
        // merge failed).
        let _ = tokio::fs::remove_dir_all(&staging).await;
        merged?;
        if !settings.keep_installers {
            let _ = tokio::fs::remove_dir_all(&dl_dir).await;
        }
        Ok(())
    }

    fn installed_record(&self, id: u64) -> Result<InstalledGame> {
        lock(&self.installed)
            .games
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound("installed game".into()))
    }

    async fn refresh_size(&self, id: u64) -> Result<()> {
        let Some(path) = lock(&self.installed).games.get(&id).map(|g| g.path.clone()) else {
            return Ok(());
        };
        let size = tokio::task::spawn_blocking(move || install::dir_size(&path)).await?;
        self.sync_installed(|g| (g.id == id).then(|| g.size = size))
    }

    /// Ask GOG whether installed games have newer versions. One request per
    /// installed game, a few at a time. Returns how many have an update.
    pub async fn check_updates(&self) -> Result<usize> {
        use futures_util::StreamExt;
        if !self.api.is_signed_in().await {
            return Ok(0);
        }
        let ids: Vec<u64> = lock(&self.installed).games.keys().copied().collect();
        let products: Vec<_> = futures_util::stream::iter(ids)
            .map(|id| async move { (id, self.api.product(id).await) })
            .buffer_unordered(4)
            .collect()
            .await;
        let mut changed = false;
        for (id, product) in products {
            match product {
                Ok(p) => changed |= self.note_update(id, &p),
                Err(e) => tracing::warn!("couldn't check {id} for updates: {e}"),
            }
        }
        if changed {
            self.events.library_changed();
        }
        Ok(lock(&self.updates).len())
    }

    /// Record whether `installers` (fresh from GOG) has a newer version of
    /// installed game `id`. True if that changed what we knew.
    fn note_update(&self, id: u64, product: &api::ProductDetails) -> bool {
        let found = lock(&self.installed)
            .games
            .get(&id)
            .and_then(|g| game_update(g, product));
        let mut updates = lock(&self.updates);
        let before = updates.get(&id).cloned();
        match found.clone() {
            Some(u) => updates.insert(id, u),
            None => updates.remove(&id),
        };
        before != found
    }

    /// Download `installer` into the downloads folder under `root` and
    /// unpack it into `staging` (replaced if it's there). Returns the
    /// download folder, for `keep_installers`.
    async fn fetch_and_unpack(
        &self,
        id: u64,
        installer: &Installer,
        root: &std::path::Path,
        staging: &std::path::Path,
        settings: &Settings,
        cancel: &CancellationToken,
    ) -> Result<PathBuf> {
        let key = fsutil::safe_file_name(&installer.id)
            .ok_or_else(|| Error::UnsafePath(installer.id.clone()))?;
        let dl_dir = root.join(".goggles-downloads").join(format!("{id}-{key}"));

        // Progress reporter: samples the byte counter 4x a second.
        let progress = download::Progress::new(&installer.files, installer.total_size);
        let reporter_stop = cancel.child_token();
        let reporter = {
            let progress = Arc::clone(&progress);
            let stop = reporter_stop.clone();
            let events = Arc::clone(&self.events);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                let (mut last, mut last_t, mut speed) = (0u64, Instant::now(), 0f64);
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tick.tick() => {}
                    }
                    let now = progress.done();
                    let dt = last_t.elapsed().as_secs_f64().max(1e-3);
                    let inst = now.saturating_sub(last) as f64 / dt;
                    speed = if speed == 0.0 {
                        inst
                    } else {
                        speed * 0.8 + inst * 0.2
                    };
                    (last, last_t) = (now, Instant::now());
                    events.job(&JobProgress {
                        game_id: id,
                        phase: Phase::Downloading,
                        done: now,
                        total: progress.total(),
                        speed: speed as u64,
                        message: None,
                    });
                }
            })
        };
        let opts = download::DownloadOptions {
            parallel_files: settings.parallel_files as usize,
            require_checksums: settings.require_checksums,
        };
        let files =
            download::download_installer(&self.api, installer, &dl_dir, &opts, cancel, &progress)
                .await;
        reporter_stop.cancel();
        let _ = reporter.await;
        let files = files?;
        let first = files
            .first()
            .cloned()
            .ok_or_else(|| Error::Install("installer has no files".into()))?;

        // Install into a staging dir, then move into place.
        let total = progress.total();
        self.emit(id, Phase::Installing, total, total, 0, None);
        if staging.exists() {
            std::fs::remove_dir_all(staging)?;
        }
        let log = self.paths.logs_dir().join(format!("{id}-install.log"));
        let install_result = match installer.os.as_str() {
            "linux" => {
                let (src, dst) = (first.clone(), staging.to_path_buf());
                tokio::task::spawn_blocking(move || install::extract_linux_installer(&src, &dst))
                    .await?
            }
            "windows" => {
                let inno = launch::which("innoextract")
                    .ok_or_else(|| Error::Install("innoextract not found".into()))?;
                install::extract_windows_installer(&inno, &first, staging, &log).await
            }
            os => Err(Error::Install(format!("{os} installers are not supported"))),
        };
        if let Err(e) = install_result {
            let _ = std::fs::remove_dir_all(staging);
            return Err(e);
        }
        if cancel.is_cancelled() {
            let _ = std::fs::remove_dir_all(staging);
            return Err(Error::Cancelled);
        }
        Ok(dl_dir)
    }

    // ---- extras --------------------------------------------------------

    /// Download one of a game's extras into `Extras/<game>/` under the
    /// install folder. Progress arrives through [`Events::extra`].
    pub fn download_extra(self: &Arc<Self>, game: u64, extra: u64) -> Result<()> {
        let cancel = CancellationToken::new();
        {
            let mut jobs = lock(&self.extra_jobs);
            if jobs.contains_key(&(game, extra)) {
                return Err(Error::Busy("already downloading".into()));
            }
            jobs.insert((game, extra), cancel.clone());
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let result = this.run_extra(game, extra, &cancel).await;
            lock(&this.extra_jobs).remove(&(game, extra));
            let state = match result {
                Ok(()) => ExtraState::Done,
                Err(Error::Cancelled) => ExtraState::Cancelled,
                Err(e) => {
                    tracing::error!("download of extra {extra} of {game} failed: {e}");
                    ExtraState::Failed(e.to_string())
                }
            };
            this.events.extra(&ExtraProgress {
                game_id: game,
                extra_id: extra,
                state,
            });
        });
        Ok(())
    }

    pub fn cancel_extra(&self, game: u64, extra: u64) {
        if let Some(c) = lock(&self.extra_jobs).get(&(game, extra)) {
            c.cancel();
        }
    }

    /// The folder a game's extras were saved in, if any were.
    pub fn extras_dir(&self, game: u64) -> Option<PathBuf> {
        lock(&self.extras)
            .games
            .get(&game)?
            .values()
            .flatten()
            .find_map(|f| f.parent().filter(|d| d.is_dir()).map(PathBuf::from))
    }

    async fn run_extra(&self, game: u64, extra: u64, cancel: &CancellationToken) -> Result<()> {
        // Fresh from GOG: download links are only handed out to the owner.
        let product = self.api.product(game).await?;
        let bonus = product
            .downloads
            .bonus_content
            .iter()
            .find(|b| b.id == extra)
            .ok_or_else(|| Error::NotFound("extra".into()))?;
        // Ids name the partial files, so make them unique per extra.
        let files: Vec<api::InstallerFile> = bonus
            .files
            .iter()
            .map(|f| api::InstallerFile {
                id: format!("{extra}-{}", f.id),
                size: f.size,
                downlink: f.downlink.clone(),
            })
            .collect();
        if files.is_empty() {
            return Err(Error::Install("this extra has no files".into()));
        }
        let settings = self.settings();
        let root = settings.install_root.clone();
        if !root.is_dir() && root != Paths::default_install_root() {
            return Err(Error::Install(format!(
                "the install folder {} isn't there. If it's on another drive, check that the drive is mounted",
                root.display()
            )));
        }
        let work = root
            .join(".goggles-downloads")
            .join(format!("{game}-extra-{extra}"));
        let dest = root
            .join("Extras")
            .join(fsutil::safe_dir_name(&product.title, game));

        let progress = download::Progress::new(&files, bonus.total_size);
        let stop = cancel.child_token();
        let reporter = {
            let (progress, stop, events) = (
                Arc::clone(&progress),
                stop.clone(),
                Arc::clone(&self.events),
            );
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tick.tick() => {}
                    }
                    events.extra(&ExtraProgress {
                        game_id: game,
                        extra_id: extra,
                        state: ExtraState::Downloading {
                            done: progress.done(),
                            total: progress.total(),
                        },
                    });
                }
            })
        };
        let opts = download::DownloadOptions {
            parallel_files: settings.parallel_files as usize,
            require_checksums: settings.require_checksums,
        };
        let got =
            download::download_files(&self.api, &files, &work, &opts, cancel, &progress).await;
        stop.cancel();
        let _ = reporter.await;
        let got = got?;

        tokio::fs::create_dir_all(&dest).await?;
        let mut placed = Vec::with_capacity(got.len());
        for file in got {
            let name = file
                .file_name()
                .ok_or_else(|| Error::UnsafePath(file.display().to_string()))?;
            let to = dest.join(name);
            tokio::fs::rename(&file, &to).await?;
            placed.push(to);
        }
        let _ = tokio::fs::remove_dir_all(&work).await;
        let mut db = lock(&self.extras);
        db.games.entry(game).or_default().insert(extra, placed);
        fsutil::save_json(&self.paths.extras_file(), &*db)?;
        Ok(())
    }

    pub async fn uninstall(&self, id: u64) -> Result<()> {
        if lock(&self.running).contains_key(&id) {
            return Err(Error::Busy("quit the game before uninstalling it".into()));
        }
        if lock(&self.jobs).contains_key(&id) {
            return Err(Error::Busy("wait for the update to finish".into()));
        }
        let record = lock(&self.installed)
            .games
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound("installed game".into()))?;
        let root = self.record_root(&record);
        tokio::task::spawn_blocking(move || install::remove_game_dir(&root, &record.path))
            .await??;
        let _ = std::fs::remove_dir_all(self.paths.prefixes_dir().join(id.to_string()));
        // Saves come back from the cloud on a reinstall. Backups are kept.
        let _ = std::fs::remove_file(self.paths.cloud_dir().join(format!("{id}.json")));
        {
            let mut db = lock(&self.installed);
            db.games.remove(&id);
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        self.events.library_changed();
        Ok(())
    }

    // ---- launching -----------------------------------------------------

    pub fn launch(self: &Arc<Self>, id: u64) -> Result<()> {
        self.launch_task(id, None)
    }

    /// Launch after a cloud-save conflict, keeping `side`'s saves.
    pub fn launch_keeping(
        self: &Arc<Self>,
        id: u64,
        task: Option<usize>,
        side: cloud::Side,
    ) -> Result<()> {
        self.start_game(id, task, Some(side))
    }

    /// Other ways to start an installed Windows game (see
    /// [`launch::windows_tasks`]). Empty for Linux games or on any error.
    pub fn play_tasks(&self, id: u64) -> Vec<launch::PlayTaskInfo> {
        let Some(record) = lock(&self.installed).games.get(&id).cloned() else {
            return Vec::new();
        };
        if record.os == "linux" {
            return launch::linux_tasks(&record.path);
        }
        // Some launch options only exist once GOG's support files are in
        // place (DOS games' DOSBox configs). A one-off, small copy.
        self.apply_support_data(&record.path, id);
        launch::windows_tasks(&record.path, id).unwrap_or_default()
    }

    /// GOG's `supportData` script actions (files GOG keeps in `__support`
    /// that belong in the game folder), done once per script version, like
    /// GOG Galaxy does after installing. Failures are logged, not fatal.
    fn apply_support_data(&self, dir: &std::path::Path, id: u64) {
        use sha2::Digest;
        let Some(bytes) = gogscript::script_bytes(dir, id) else {
            return;
        };
        let hash = hex::encode(&sha2::Sha256::digest(&bytes)[..8]);
        let marker_dir = self.paths.data_dir.join("support");
        let marker = marker_dir.join(format!("{id}-{hash}"));
        if marker.exists() {
            return;
        }
        match gogscript::apply_support_data(dir, id) {
            Ok(n) => {
                tracing::info!("game {id}: copied {n} support file(s)");
                if fsutil::create_private_dir(&marker_dir).is_ok() {
                    let _ = std::fs::write(&marker, b"");
                }
            }
            Err(e) => tracing::warn!("game {id}: support files not copied: {e}"),
        }
    }

    /// Launch with a specific play task (`None` = the primary one).
    pub fn launch_task(self: &Arc<Self>, id: u64, task: Option<usize>) -> Result<()> {
        self.start_game(id, task, None)
    }

    fn start_game(
        self: &Arc<Self>,
        id: u64,
        task: Option<usize>,
        keep: Option<cloud::Side>,
    ) -> Result<()> {
        if lock(&self.running).contains_key(&id) {
            return Err(Error::Busy("already running".into()));
        }
        if lock(&self.jobs).contains_key(&id) {
            return Err(Error::Busy("wait for the update to finish".into()));
        }
        let record = lock(&self.installed)
            .games
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound("installed game".into()))?;
        let root = self.record_root(&record);
        if !fsutil::is_strictly_inside(&root, &record.path) {
            return Err(Error::UnsafePath(record.path.display().to_string()));
        }
        if !record.path.is_dir() {
            return Err(Error::Launch(format!(
                "the game folder {} isn't there. If it's on another drive, check that the drive is mounted",
                record.path.display()
            )));
        }
        let own = launch::OwnFiles {
            data_dir: &self.paths.data_dir,
            id,
            dos_keys: record.dos_keys.as_ref(),
        };
        let spec = match record.os.as_str() {
            "linux" => launch::linux_spec(&record.path, task, record.options, own)?,
            _ => {
                self.apply_support_data(&record.path, id);
                launch::windows_spec(&record.path, id, task, record.options, own)?
            }
        };
        // A game's own program must come from its folder. Engines (DevilutionX)
        // come from Goggles' folder or PATH, never from game files; their
        // working directory still has to be inside the game folder.
        if spec.engine
            && spec.cwd != record.path
            && !fsutil::is_strictly_inside(&record.path, &spec.cwd)
        {
            return Err(Error::UnsafePath(spec.cwd.display().to_string()));
        }
        if !spec.engine && !fsutil::is_strictly_inside(&record.path, &spec.program) {
            return Err(Error::UnsafePath(spec.program.display().to_string()));
        }
        let mut runner = if spec.windows {
            launch::resolve_runner(self.settings().runner)
        } else {
            None
        };
        if let Some(r) = runner.as_mut().filter(|r| r.is_umu) {
            r.protonpath = proton::protonpath(&record.proton)?;
        }
        let prefix = self.paths.prefixes_dir().join(id.to_string());
        let log = self.paths.logs_dir().join(format!("{id}.log"));
        let log_file = std::fs::File::create(&log)?;
        let mut game_cmd = launch::command(
            &spec,
            id,
            runner.as_ref(),
            &prefix,
            &log_file,
            record.options,
        )?;
        let umu = runner.as_ref().is_some_and(|r| r.is_umu);

        // GOG's install-script registry values (where the game finds its
        // data, default settings…), imported into the prefix once, and again
        // whenever the script changes (e.g. after an update).
        let mut registry = None;
        if let (true, Some(r)) = (spec.windows, runner.as_ref())
            && let Some(text) = gogscript::registry_file(&record.path, id)
        {
            use sha2::Digest;
            let hash = hex::encode(&sha2::Sha256::digest(text.as_bytes())[..8]);
            let marker = prefix.join(format!(".goggles-registry-{hash}"));
            if !marker.exists() {
                let reg_path = prefix.join("goggles-gog-script.reg");
                std::fs::write(&reg_path, gogscript::utf16_bytes(&text))?;
                registry = Some((
                    launch::regedit_command(id, r, &prefix, &reg_path, &log_file)?,
                    marker,
                ));
            }
        }

        let (kill_tx, mut kill_rx) = oneshot::channel();
        lock(&self.running).insert(id, kill_tx);
        self.events.game_state(id, true);
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let launched = Instant::now();
            let mut note: Option<SetupStep> = None;
            let mut ended = Ended::Killed;
            let mut started = None;
            let mut go = true;
            if this.cloud_wanted(id) {
                this.events.game_setup(id, Some(SetupStep::CloudSaves));
                let synced = this.sync_inner(id, keep, Some(task)).await;
                this.events.game_setup(id, None);
                let stopped =
                    !matches!(kill_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
                if stopped || matches!(synced, Synced::Conflict) {
                    lock(&this.running).remove(&id);
                    this.events.game_state(id, false);
                    return;
                }
            }
            if let Some((mut cmd, marker)) = registry {
                // On a first launch this is also where umu downloads Proton.
                let mut reg_started = None;
                match cmd.spawn() {
                    Ok(mut child) => {
                        let e = this
                            .supervise(
                                id,
                                &mut child,
                                &mut kill_rx,
                                &log,
                                umu,
                                launched,
                                &mut note,
                                &mut reg_started,
                            )
                            .await;
                        match e {
                            Ended::Killed => go = false,
                            Ended::Exited(Some(st)) if st.success() => {
                                let _ = std::fs::write(&marker, b"");
                            }
                            Ended::Exited(st) => {
                                tracing::warn!("game {id}: registry import failed ({st:?})")
                            }
                        }
                    }
                    Err(e) => tracing::warn!("game {id}: registry import didn't start: {e}"),
                }
            }
            if go {
                match game_cmd.spawn() {
                    Ok(mut child) => {
                        // umu may first spend minutes downloading Proton; the
                        // game only counts as started once umu hands over to it.
                        started = (!umu).then_some(Instant::now());
                        ended = this
                            .supervise(
                                id,
                                &mut child,
                                &mut kill_rx,
                                &log,
                                umu,
                                launched,
                                &mut note,
                                &mut started,
                            )
                            .await;
                    }
                    Err(e) => {
                        lock(&this.running).remove(&id);
                        this.events.game_state(id, false);
                        this.events
                            .game_failed(id, format!("it couldn't be started ({e})"));
                        return;
                    }
                }
            }
            if note.is_some() {
                this.events.game_setup(id, None);
            }
            lock(&this.running).remove(&id);
            this.events.game_state(id, false);
            if this.cloud_wanted(id) {
                this.sync_inner(id, None, None).await;
            }
            // Killed by the user never counts.
            let Ended::Exited(status) = ended else { return };
            let code = status.and_then(exit_number);
            let usual = lock(&this.installed)
                .games
                .get(&id)
                .and_then(|g| g.usual_exit);
            let is_usual = code.is_some() && code == usual;
            if let Some(s) = status {
                if is_usual && code != Some(0) {
                    tracing::info!("game {id} exited: {s} (its usual exit code)");
                } else {
                    tracing::info!("game {id} exited: {s}");
                }
            }
            let ran = started.is_some_and(|t| t.elapsed() >= QUICK_EXIT);
            if ran
                && let Some(c) = code
                && !is_usual
                && let Err(e) =
                    this.sync_installed(|g| (g.id == id).then(|| g.usual_exit = Some(c)))
            {
                tracing::warn!("couldn't save the exit code of {id}: {e}");
            }
            let quick = started.is_some_and(|t| t.elapsed() < QUICK_EXIT)
                || (umu && started.is_none() && status.is_some());
            if quick && !is_usual {
                let log = log.clone();
                if let Ok(reason) =
                    tokio::task::spawn_blocking(move || launch::quick_exit_reason(&log, status))
                        .await
                {
                    this.events.game_failed(id, reason);
                }
            }
        });
        Ok(())
    }

    /// Wait for a launched process, or kill it when asked. While umu sets
    /// up (and until `started` is set), its log is read for progress notes.
    /// The log is read, not piped through us, so games outlive Goggles.
    #[allow(clippy::too_many_arguments)]
    async fn supervise(
        &self,
        id: u64,
        child: &mut tokio::process::Child,
        kill_rx: &mut oneshot::Receiver<()>,
        log: &std::path::Path,
        watch_setup: bool,
        launched: Instant,
        note: &mut Option<SetupStep>,
        started: &mut Option<Instant>,
    ) -> Ended {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                status = child.wait() => return Ended::Exited(status.ok()),
                _ = &mut *kill_rx => {
                    let _ = child.kill().await;
                    return Ended::Killed;
                }
                _ = tick.tick(), if watch_setup && started.is_none() && launched.elapsed() < SETUP_WATCH => {
                    let log = log.to_path_buf();
                    let next = match tokio::task::spawn_blocking(move || launch::umu_setup(&log)).await {
                        Ok(launch::UmuSetup::Busy(msg)) => Some(SetupStep::Proton(msg)),
                        Ok(launch::UmuSetup::Started) => {
                            *started = Some(Instant::now());
                            None
                        }
                        _ => None,
                    };
                    if next != *note {
                        *note = next;
                        self.events.game_setup(id, note.clone());
                    }
                }
            }
        }
    }

    // ---- cloud saves ----------------------------------------------------

    /// Whether launching `id` should sync its cloud saves.
    fn cloud_wanted(&self, id: u64) -> bool {
        lock(&self.installed)
            .games
            .get(&id)
            .is_some_and(|g| g.os != "linux" && g.options.cloud_saves)
    }

    /// What GOG says about a game's cloud saves, asked once per run.
    async fn cloud_game(&self, id: u64) -> Result<Option<Arc<cloud::CloudGame>>> {
        if let Some(known) = lock(&self.cloud_games).get(&id) {
            return Ok(known.clone());
        }
        let found = cloud::lookup(&self.api, id).await?.map(Arc::new);
        lock(&self.cloud_games).insert(id, found.clone());
        Ok(found)
    }

    /// The game's save folders here, and whether its Wine prefix exists.
    fn cloud_places(
        &self,
        record: &InstalledGame,
        game: &cloud::CloudGame,
    ) -> (Vec<cloud::Folder>, Vec<PathBuf>) {
        let umu = launch::resolve_runner(self.settings().runner).is_some_and(|r| r.is_umu);
        let user = cloud::windows_user_name(umu, std::env::var("USER").ok().as_deref());
        let prefix = self.paths.prefixes_dir().join(record.id.to_string());
        let windows_user = prefix.join("drive_c").join("users").join(user);
        let places = cloud::Places {
            game_dir: &record.path,
            windows_user: &windows_user,
        };
        let ready = prefix.join("drive_c").is_dir();
        let usable = cloud::folders(game, &places, ready);
        let shown = cloud::folders(game, &places, true)
            .into_iter()
            .map(|f| f.root)
            .collect();
        (usable, shown)
    }

    /// A Windows game's cloud saves, or `None` if GOG keeps none for it.
    /// Needs to be signed in.
    pub async fn cloud_info(&self, id: u64) -> Result<Option<CloudInfo>> {
        let record = lock(&self.installed)
            .games
            .get(&id)
            .cloned()
            .ok_or_else(|| Error::NotFound("installed game".into()))?;
        if record.os == "linux" || !self.api.is_signed_in().await {
            return Ok(None);
        }
        let Some(game) = self.cloud_game(id).await? else {
            return Ok(None);
        };
        let (_, folders) = self.cloud_places(&record, &game);
        let state: cloud::SyncState =
            fsutil::load_json_or_default(&self.paths.cloud_dir().join(format!("{id}.json")));
        Ok(Some(CloudInfo {
            folders,
            last_sync: (state.last_sync > 0).then_some(state.last_sync),
        }))
    }

    /// Sync a game's cloud saves now. `keep` settles a conflict; without it
    /// a conflict changes nothing. Results arrive as [`Events::cloud`].
    pub async fn sync_saves(&self, id: u64, keep: Option<cloud::Side>) {
        if lock(&self.running).contains_key(&id) {
            self.events.cloud(
                id,
                &CloudEvent::Failed("saves sync when the game quits".into()),
            );
            return;
        }
        if let Synced::Skipped = self.sync_inner(id, keep, None).await {
            self.events.cloud(
                id,
                &CloudEvent::Failed(
                    "start the game once first, so its Windows folders exist".into(),
                ),
            );
        }
    }

    async fn sync_inner(
        &self,
        id: u64,
        keep: Option<cloud::Side>,
        launch: Option<Option<usize>>,
    ) -> Synced {
        let record = lock(&self.installed).games.get(&id).cloned();
        let Some(record) = record.filter(|r| r.os != "linux") else {
            return Synced::Skipped;
        };
        if !self.api.is_signed_in().await {
            return Synced::Skipped;
        }
        let game = match self.cloud_game(id).await {
            Ok(Some(g)) => g,
            Ok(None) => return Synced::Skipped,
            Err(e) => {
                tracing::warn!("game {id}: cloud saves not looked up: {e}");
                self.events.cloud(id, &CloudEvent::Failed(e.to_string()));
                return Synced::Failed;
            }
        };
        let _one_at_a_time = self.cloud_lock.lock().await;
        let (folders, _) = self.cloud_places(&record, &game);
        if folders.is_empty() {
            return Synced::Skipped;
        }
        self.events.cloud(id, &CloudEvent::Syncing);
        match self.run_sync(id, &game, &folders, keep).await {
            Ok(out) if !out.conflicts.is_empty() => {
                tracing::info!("game {id}: cloud saves conflict: {:?}", out.conflicts);
                self.events.cloud(
                    id,
                    &CloudEvent::Conflict {
                        files: out.conflicts,
                        launch,
                    },
                );
                Synced::Conflict
            }
            Ok(out) => {
                tracing::info!(
                    "game {id}: cloud saves synced ({} up, {} down)",
                    out.uploaded,
                    out.downloaded
                );
                self.events.cloud(
                    id,
                    &CloudEvent::Synced {
                        uploaded: out.uploaded,
                        downloaded: out.downloaded,
                    },
                );
                Synced::Done
            }
            Err(e) => {
                tracing::warn!("game {id}: cloud saves not synced: {e}");
                self.events.cloud(id, &CloudEvent::Failed(e.to_string()));
                Synced::Failed
            }
        }
    }

    async fn run_sync(
        &self,
        id: u64,
        game: &cloud::CloudGame,
        folders: &[cloud::Folder],
        keep: Option<cloud::Side>,
    ) -> Result<cloud::Outcome> {
        let dir = self.paths.cloud_dir();
        let backups = dir.join("backups").join(id.to_string());
        fsutil::create_private_dir(&backups)?;
        let state_file = dir.join(format!("{id}.json"));
        let mut state: cloud::SyncState = fsutil::load_json_or_default(&state_file);
        let session = cloud::Session::open(&self.api, game).await?;
        let out = cloud::sync(&session, folders, &mut state, keep, &backups).await?;
        if out.conflicts.is_empty() {
            fsutil::save_json(&state_file, &state)?;
        }
        Ok(out)
    }

    fn record_root(&self, record: &InstalledGame) -> PathBuf {
        if record.root.as_os_str().is_empty() {
            self.settings().install_root
        } else {
            record.root.clone()
        }
    }

    pub fn stop(&self, id: u64) {
        if let Some(tx) = lock(&self.running).remove(&id) {
            let _ = tx.send(());
        }
    }

    /// Change a game's compatibility switches; they apply from the next launch.
    pub fn set_game_options(&self, id: u64, options: GameOptions) -> Result<()> {
        {
            let mut db = lock(&self.installed);
            let game = db
                .games
                .get_mut(&id)
                .ok_or_else(|| Error::NotFound("installed game".into()))?;
            game.options = options;
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        self.events.library_changed();
        Ok(())
    }

    /// What a gamepad's controls press in a DOS game. Reads a few files.
    pub fn dos_keys(&self, id: u64) -> Option<DosKeys> {
        let record = lock(&self.installed).games.get(&id).cloned()?;
        let programs = launch::dos_programs(&record.path, id, record.os != "linux");
        let (default, ready) = gamepad::default_keys(dosbox::staging()?, id, &programs);
        Some(DosKeys {
            keys: record.dos_keys.unwrap_or_else(|| default.clone()),
            default,
            ready,
        })
    }

    /// Change what a gamepad's controls press in a DOS game, from its next
    /// launch; `None` for the default. Replaces changes made in DOSBox.
    pub fn set_dos_keys(&self, id: u64, keys: Option<gamepad::KeyMap>) -> Result<()> {
        {
            let mut db = lock(&self.installed);
            let game = db
                .games
                .get_mut(&id)
                .ok_or_else(|| Error::NotFound("installed game".into()))?;
            // They wouldn't do anything with a joystick.
            if game.options.dos_controller == gamepad::Controller::Joystick {
                game.options.dos_controller = gamepad::Controller::Keys;
            }
            game.dos_keys = keys;
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        gamepad::forget_mapper_files(&self.paths.data_dir.join("dosbox"), id)?;
        self.events.library_changed();
        Ok(())
    }

    /// Choose the Proton a Windows game runs with, from its next launch.
    pub fn set_game_proton(&self, id: u64, choice: proton::ProtonChoice) -> Result<()> {
        if let proton::ProtonChoice::Build(name) = &choice
            && !proton::valid_build_name(name)
        {
            return Err(Error::NotFound("Proton build".into()));
        }
        {
            let mut db = lock(&self.installed);
            let game = db
                .games
                .get_mut(&id)
                .ok_or_else(|| Error::NotFound("installed game".into()))?;
            game.proton = choice;
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
        }
        self.events.library_changed();
        Ok(())
    }

    /// What the game ran with last time.
    pub fn last_ran_with(&self, id: u64) -> proton::LastRun {
        proton::last_used(&self.log_file(id))
    }

    /// A newer version of Goggles itself, if there is one.
    pub async fn check_self_update(&self) -> Result<Option<selfupdate::Update>> {
        selfupdate::check(self.api.http()).await
    }

    /// Install a newer Goggles. It's used from the next start on
    /// ([`selfupdate::start_new`]).
    pub async fn self_update(
        &self,
        update: &selfupdate::Update,
        progress: impl Fn(u64, u64) + Send,
        cancel: &CancellationToken,
    ) -> Result<()> {
        use selfupdate::Method;
        match &update.method {
            Method::Flatpak => {
                selfupdate::update_flatpak(move |pct| progress(pct.into(), 100), cancel).await
            }
            Method::AppImage(file) => {
                selfupdate::update_appimage(self.api.http(), update, file, progress, cancel).await
            }
            Method::Manual => Err(Error::Install("this copy can't update itself".into())),
        }
    }

    /// Recent GE-Proton releases on GitHub.
    pub async fn ge_releases(&self) -> Result<Vec<proton::GeRelease>> {
        proton::ge_releases(self.api.http()).await
    }

    /// Download one GE-Proton release (checked, then unpacked).
    pub async fn install_proton(
        &self,
        release: &proton::GeRelease,
        progress: impl Fn(u64, u64) + Send,
        cancel: CancellationToken,
    ) -> Result<()> {
        let compat = proton::compat_dir().ok_or_else(|| Error::Api("no home folder".into()))?;
        proton::install_ge(self.api.http(), release, &compat, progress, cancel).await
    }

    /// Remove a Proton build Goggles downloaded. Games set to it go back to
    /// the default; returns how many.
    pub fn remove_proton(&self, name: &str) -> Result<usize> {
        proton::remove(name)?;
        let mut db = lock(&self.installed);
        let mut moved = 0;
        for g in db.games.values_mut() {
            if g.proton == proton::ProtonChoice::Build(name.to_string()) {
                g.proton = proton::ProtonChoice::Default;
                moved += 1;
            }
        }
        if moved > 0 {
            fsutil::save_json(&self.paths.installed_file(), &*db)?;
            drop(db);
            self.events.library_changed();
        }
        Ok(moved)
    }

    /// The game's output log (written on every launch).
    pub fn log_file(&self, id: u64) -> PathBuf {
        self.paths.logs_dir().join(format!("{id}.log"))
    }

    pub fn install_dir(&self, id: u64) -> Option<PathBuf> {
        lock(&self.installed).games.get(&id).map(|g| g.path.clone())
    }

    pub fn active_jobs(&self) -> Vec<u64> {
        lock(&self.jobs).keys().copied().collect()
    }
}

/// IDs in `now` that weren't owned at the last refresh. With no list from a
/// refresh yet, `now` becomes the list and nothing counts as new. Refunds
/// (IDs that went away) are ignored.
fn count_new(base: &mut Option<HashSet<u64>>, now: Vec<u64>) -> usize {
    match base {
        Some(base) => now
            .into_iter()
            .collect::<HashSet<_>>()
            .difference(base)
            .count(),
        None => {
            *base = Some(now.into_iter().collect());
            0
        }
    }
}

fn installed_view(g: &InstalledGame, updates: &HashMap<u64, GameUpdate>) -> InstalledView {
    InstalledView {
        os: g.os.clone(),
        version: g.version.clone(),
        size: g.size,
        path: g.path.display().to_string(),
        available: g.path.is_dir(),
        options: g.options,
        proton: g.proton.clone(),
        update: updates.get(&g.id).cloned(),
    }
}

/// The newer version in `installers` of installed game `g`, if there is
/// one: the same installer (OS and language) with a different version.
/// GOG version strings have no common format, so any change counts; with
/// no version on either side there's nothing to compare.
fn update_from(g: &InstalledGame, installers: &[Installer]) -> Option<GameUpdate> {
    let now = installers
        .iter()
        .find(|i| i.id == g.installer_id && i.os == g.os)?;
    let new = now.version.as_deref()?.trim();
    let old = g.version.as_deref()?.trim();
    (!new.is_empty() && new != old).then(|| GameUpdate {
        version: new.to_owned(),
        size: installer_size(now),
        dlcs: Vec::new(),
    })
}

/// The game's update (see [`update_from`]) together with its installed DLC
/// that have a newer version, each matched to its own installer by ID.
fn game_update(g: &InstalledGame, p: &api::ProductDetails) -> Option<GameUpdate> {
    let stale: Vec<(&str, u64)> = g
        .dlcs
        .iter()
        .filter_map(|d| {
            let dlc = p.expanded_dlcs.iter().find(|x| x.id == d.id)?;
            let now = dlc
                .downloads
                .installers
                .iter()
                .find(|i| i.id == d.installer_id && i.os == g.os)?;
            let new = now.version.as_deref()?.trim();
            let old = d.version.as_deref()?.trim();
            (!new.is_empty() && new != old).then_some((d.title.as_str(), installer_size(now)))
        })
        .collect();
    let mut u = match update_from(g, &p.downloads.installers) {
        Some(u) => u,
        None if stale.is_empty() => return None,
        None => GameUpdate {
            version: g.version.clone().unwrap_or_default(),
            size: 0,
            dlcs: Vec::new(),
        },
    };
    for (title, size) in stale {
        u.size += size;
        u.dlcs.push(title.to_owned());
    }
    Some(u)
}

/// The installer of `dlc` that fits installed game `g`: same OS, and the
/// language the game was installed in (else the preferred one, else
/// English, else any).
fn dlc_installer<'a>(
    g: &InstalledGame,
    game_installers: &[Installer],
    dlc: &'a api::DlcProduct,
    lang: &str,
) -> Option<&'a Installer> {
    let all = &dlc.downloads.installers;
    let game_lang = game_installers
        .iter()
        .find(|i| i.id == g.installer_id)
        .map(|i| i.language.as_str());
    let same_os = |want: Option<&str>| {
        all.iter()
            .find(|i| i.os == g.os && want.is_none_or(|l| i.language == l))
    };
    all.iter()
        .find(|i| i.id == g.installer_id && i.os == g.os)
        .or_else(|| game_lang.and_then(|l| same_os(Some(l))))
        .or_else(|| same_os(Some(lang)))
        .or_else(|| same_os(Some("en")))
        .or_else(|| same_os(None))
}

/// An exit status as one number: the exit code, or 128 + the signal that
/// ended it (as a shell reports it).
fn exit_number(s: std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    s.code().or_else(|| s.signal().map(|n| 128 + n))
}

fn os_name(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        "windows" => "Windows",
        "mac" => "macOS",
        o => o,
    }
}

/// An installer's download size (GOG's per-file sizes, else its total).
fn installer_size(i: &Installer) -> u64 {
    i.files
        .iter()
        .map(|f| f.size)
        .sum::<u64>()
        .max(i.total_size)
}

fn installer_usable(i: &Installer, caps: &Capabilities) -> bool {
    match i.os.as_str() {
        "linux" => cfg!(target_os = "linux"),
        "windows" => caps.innoextract,
        _ => false,
    }
}

/// Native Linux first, then Windows; preferred language, then English, then any.
fn pick_installer<'a>(
    all: &'a [Installer],
    lang: &str,
    caps: &Capabilities,
) -> Option<&'a Installer> {
    let score = |i: &Installer| {
        let os = match i.os.as_str() {
            "linux" => 2,
            "windows" => 1,
            _ => 0,
        };
        let l = if i.language == lang {
            2
        } else if i.language == "en" {
            1
        } else {
            0
        };
        (os, l)
    };
    all.iter()
        .filter(|i| installer_usable(i, caps))
        .max_by_key(|i| score(i))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn game_slots_resize_while_busy() {
        use super::GameSlots;
        use std::time::Duration;
        async fn blocked(slots: &GameSlots) -> bool {
            tokio::time::timeout(Duration::from_millis(20), slots.acquire())
                .await
                .is_err()
        }
        let slots = GameSlots::new(2);
        let a = slots.acquire().await.unwrap();
        let b = slots.acquire().await.unwrap();
        // Lowered to 1 while both are busy: when one finishes, the other
        // still fills the only slot.
        slots.resize(2, 1);
        drop(a);
        assert!(blocked(&slots).await);
        drop(b);
        let c = slots.acquire().await.unwrap();
        assert!(blocked(&slots).await);
        // Raised to 3: two more at once.
        slots.resize(1, 3);
        let _d = slots.acquire().await.unwrap();
        let _e = slots.acquire().await.unwrap();
        assert!(blocked(&slots).await);
        drop(c);
        let _f = slots.acquire().await.unwrap();

        // Lowered and raised back before anything finished: no change.
        let slots = GameSlots::new(2);
        let _a = slots.acquire().await.unwrap();
        let b = slots.acquire().await.unwrap();
        slots.resize(2, 1);
        slots.resize(1, 2);
        assert_eq!(*super::lock(&slots.debt), 0);
        assert!(blocked(&slots).await);
        drop(b);
        let _b = slots.acquire().await.unwrap();
    }

    use super::*;

    #[test]
    fn extras_count_as_downloaded_only_while_their_files_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("manual.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        let mut db = ExtrasDb::default();
        db.games
            .entry(1)
            .or_default()
            .insert(10, vec![file.clone()]);
        db.games.entry(1).or_default().insert(11, Vec::new());
        assert!(db.has(1, 10));
        assert!(!db.has(1, 11));
        assert!(!db.has(1, 12));
        assert!(!db.has(2, 10));
        std::fs::remove_file(&file).unwrap();
        assert!(!db.has(1, 10));
    }

    #[test]
    fn updates_need_the_same_installer_with_a_new_version() {
        let installer = |id: &str, os: &str, version: Option<&str>| Installer {
            id: id.into(),
            name: String::new(),
            os: os.into(),
            language: "en".into(),
            language_full: String::new(),
            version: version.map(Into::into),
            total_size: 700,
            files: vec![api::InstallerFile {
                id: "f".into(),
                size: 900,
                downlink: String::new(),
            }],
        };
        let game = |version: Option<&str>| InstalledGame {
            id: 1,
            title: "T".into(),
            os: "windows".into(),
            version: version.map(Into::into),
            installer_id: "installer_windows_en".into(),
            root: PathBuf::new(),
            path: PathBuf::new(),
            size: 0,
            installed_at: 0,
            options: GameOptions::default(),
            dos_keys: None,
            image: String::new(),
            description: String::new(),
            proton: proton::ProtonChoice::default(),
            dlcs: Vec::new(),
            usual_exit: None,
        };
        let now = [
            installer("installer_linux_en", "linux", Some("9.9")),
            installer("installer_windows_en", "windows", Some("1.0.3.8 ")),
        ];
        assert_eq!(
            update_from(&game(Some("1.0.3.7")), &now),
            Some(GameUpdate {
                version: "1.0.3.8".into(),
                size: 900,
                dlcs: Vec::new(),
            })
        );
        assert_eq!(update_from(&game(Some("1.0.3.8")), &now), None);
        assert_eq!(update_from(&game(None), &now), None);
        let gone = [installer("installer_windows_de", "windows", Some("2.0"))];
        assert_eq!(update_from(&game(Some("1.0")), &gone), None);
        let unversioned = [installer("installer_windows_en", "windows", None)];
        assert_eq!(update_from(&game(Some("1.0")), &unversioned), None);
    }

    fn test_installer(id: &str, os: &str, lang: &str, version: &str, size: u64) -> Installer {
        Installer {
            id: id.into(),
            name: String::new(),
            os: os.into(),
            language: lang.into(),
            language_full: String::new(),
            version: Some(version.into()),
            total_size: size,
            files: Vec::new(),
        }
    }

    fn test_game(os: &str, installer_id: &str, version: &str) -> InstalledGame {
        InstalledGame {
            id: 1,
            title: "T".into(),
            os: os.into(),
            version: Some(version.into()),
            installer_id: installer_id.into(),
            root: PathBuf::new(),
            path: PathBuf::new(),
            size: 0,
            installed_at: 0,
            options: GameOptions::default(),
            dos_keys: None,
            image: String::new(),
            description: String::new(),
            proton: proton::ProtonChoice::default(),
            dlcs: Vec::new(),
            usual_exit: None,
        }
    }

    fn test_dlc(id: u64, installers: Vec<Installer>) -> api::DlcProduct {
        api::DlcProduct {
            id,
            title: format!("DLC {id}"),
            downloads: api::Downloads {
                installers,
                ..Default::default()
            },
            links: Default::default(),
        }
    }

    #[test]
    fn exit_numbers_match_what_a_shell_reports() {
        use std::os::unix::process::ExitStatusExt;
        // A raw wait status: exit code in the high byte, signal in the low.
        assert_eq!(
            exit_number(std::process::ExitStatus::from_raw(139 << 8)),
            Some(139)
        );
        assert_eq!(exit_number(std::process::ExitStatus::from_raw(0)), Some(0));
        assert_eq!(
            exit_number(std::process::ExitStatus::from_raw(11)),
            Some(139)
        );
    }

    #[test]
    fn dlc_installer_follows_the_installed_game() {
        let base = [
            test_installer("installer_linux_de", "linux", "de", "2.0", 0),
            test_installer("installer_windows_en", "windows", "en", "2.0", 0),
        ];
        let dlc = test_dlc(
            9,
            vec![
                test_installer("installer_windows_en", "windows", "en", "2.0", 1),
                test_installer("installer_linux_en", "linux", "en", "2.0", 2),
                test_installer("installer_linux_de", "linux", "de", "2.0", 3),
            ],
        );
        let pick = |g: &InstalledGame, lang| dlc_installer(g, &base, &dlc, lang).map(|i| &*i.id);
        // Same installer ID as the game's.
        let linux_de = test_game("linux", "installer_linux_de", "2.0");
        assert_eq!(pick(&linux_de, "en"), Some("installer_linux_de"));
        assert_eq!(
            pick(&test_game("windows", "installer_windows_en", "2.0"), "de"),
            Some("installer_windows_en")
        );
        // Language the game was installed in, though the IDs differ.
        let base = [test_installer("en1installer0", "linux", "de", "2.0", 0)];
        assert_eq!(
            dlc_installer(
                &test_game("linux", "en1installer0", "2.0"),
                &base,
                &dlc,
                "en"
            )
            .map(|i| &*i.id),
            Some("installer_linux_de")
        );
        // No installer for the game's OS: nothing (never the wrong OS).
        let windows_only = test_dlc(
            8,
            vec![test_installer(
                "installer_windows_en",
                "windows",
                "en",
                "1",
                1,
            )],
        );
        assert!(dlc_installer(&linux_de, &base, &windows_only, "en").is_none());
        assert!(dlc_installer(&linux_de, &base, &test_dlc(7, vec![]), "en").is_none());
    }

    #[test]
    fn dlc_versions_count_as_updates() {
        let product = |game_v: &str, dlc_v: &str| api::ProductDetails {
            id: 1,
            title: "T".into(),
            downloads: api::Downloads {
                installers: vec![test_installer(
                    "installer_linux_en",
                    "linux",
                    "en",
                    game_v,
                    100,
                )],
                ..Default::default()
            },
            description: None,
            expanded_dlcs: vec![test_dlc(
                9,
                vec![test_installer(
                    "installer_linux_en",
                    "linux",
                    "en",
                    dlc_v,
                    10,
                )],
            )],
        };
        let mut g = test_game("linux", "installer_linux_en", "2.0");
        g.dlcs.push(InstalledDlc {
            id: 9,
            title: "Expansion".into(),
            version: Some("2.0".into()),
            installer_id: "installer_linux_en".into(),
        });
        assert_eq!(game_update(&g, &product("2.0", "2.0")), None);
        // Only the DLC is newer: the game keeps its version.
        assert_eq!(
            game_update(&g, &product("2.0", "2.1")),
            Some(GameUpdate {
                version: "2.0".into(),
                size: 10,
                dlcs: vec!["Expansion".into()],
            })
        );
        // Both: one update, sizes added up.
        assert_eq!(
            game_update(&g, &product("2.1", "2.1")),
            Some(GameUpdate {
                version: "2.1".into(),
                size: 110,
                dlcs: vec!["Expansion".into()],
            })
        );
        // DLC GOG doesn't list (any more) is left alone.
        g.dlcs[0].id = 5;
        assert_eq!(game_update(&g, &product("2.0", "2.1")), None);
    }

    #[test]
    fn new_purchases_are_counted_against_the_last_refresh() {
        let mut base = None;
        // First check without a refresh: sets the list, nothing is new.
        assert_eq!(count_new(&mut base, vec![1, 2]), 0);
        // Two bought (one listed twice), one refunded.
        assert_eq!(count_new(&mut base, vec![2, 3, 4, 4]), 2);
        // Still counted against the refresh, not the last check.
        assert_eq!(count_new(&mut base, vec![1, 2, 3, 4]), 2);
    }
}
