//! The egui application: state, background work, and views.
//!
//! Views never mutate state directly; they push [`Action`]s, which are applied
//! once per frame. Background work runs on the tokio runtime and reports back
//! through [`Msg`] over a channel, waking the UI with `request_repaint`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, TextureHandle, TextureOptions, Vec2, vec2,
};
use goggles_core::cloud::Side;
use goggles_core::{
    Account, Capabilities, CloudEvent, CloudInfo, Events, ExtraProgress, ExtraState, GameDetails,
    GameView, Goggles, JobProgress, LibraryView, Paths, Phase, Runner, Settings, SettingsPatch,
    SetupStep, auth, launch,
};

use goggles_core::api::WorksOn;
use goggles_core::proton::{
    self, CancellationToken, GeRelease, LastRun, ProtonBuild, ProtonChoice,
};
use goggles_core::protondb::Rating;
use goggles_core::store::{StoreDetails, StoreItem};

use crate::clipboard_watch;
use crate::icons as ic;
use crate::theme::*;
use crate::tray::{Command, Tray};
use crate::updater::{self, Updater};
use crate::wake::Waker;

const CARD_MIN_W: f32 = 230.0;
const GAP: f32 = 16.0;
const COVER_ASPECT: f32 = 220.0 / 392.0;
const MAX_TEXTURES: usize = 360;
const EVICT_TO: usize = 280;

// ---- messages from background work ---------------------------------------

enum Msg {
    Job(JobProgress),
    LibraryChanged,
    GameState(u64, bool),
    GameSetup(u64, Option<SetupStep>),
    GameFailed(u64, String),
    Library(Result<LibraryView, String>),
    Session(Result<Option<Account>, String>),
    LoginDone(Result<Account, String>),
    /// A sign-in address spotted on the clipboard.
    LoginUrl(String),
    /// The sign-in window was closed without signing in.
    LoginWindowClosed,
    /// The sign-in window couldn't run (not installed, no WebKitGTK, …).
    LoginWindowUnavailable(String),
    Details(u64, Result<GameDetails, String>),
    Cover(u64, Option<egui::ColorImage>),
    Settings(Result<Settings, String>),
    Toast(String, bool),
    /// Things bought since the last library refresh.
    NewPurchases(usize),
    GeReleases(Result<Vec<GeRelease>, String>),
    /// A GE-Proton download: folder, bytes done, bytes in all.
    ProtonProgress(String, u64, u64),
    ProtonInstalled(String, Result<(), String>),
    /// How many installed games have an update, after a check.
    UpdatesChecked(Result<usize, String>),
    Extra(ExtraProgress),
    Cloud(u64, CloudEvent),
    CloudInfo(u64, Result<Option<CloudInfo>, String>),
    Wishlist(Result<Vec<StoreItem>, String>),
    /// A wishlist change: the game (when added), on or off, the new IDs.
    Wishlisted(u64, Option<StoreItem>, bool, Result<Vec<u64>, String>),
    /// Catalog search results for a query.
    StoreSearch(String, Result<Vec<StoreItem>, String>),
    StoreDetails(u64, Result<StoreDetails, String>),
    ProtonDb(u64, Result<Option<Rating>, String>),
    /// About a newer Goggles.
    Updater(updater::Event),
}

struct UiEvents {
    tx: Sender<Msg>,
    waker: Waker,
}

impl UiEvents {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.waker.wake();
    }
}

impl Events for UiEvents {
    fn job(&self, p: &JobProgress) {
        self.send(Msg::Job(p.clone()));
    }
    fn library_changed(&self) {
        self.send(Msg::LibraryChanged);
    }
    fn game_state(&self, id: u64, running: bool) {
        self.send(Msg::GameState(id, running));
    }
    fn game_setup(&self, id: u64, note: Option<SetupStep>) {
        self.send(Msg::GameSetup(id, note));
    }
    fn game_failed(&self, id: u64, reason: String) {
        self.send(Msg::GameFailed(id, reason));
    }
    fn extra(&self, p: &ExtraProgress) {
        self.send(Msg::Extra(p.clone()));
    }
    fn cloud(&self, id: u64, event: &CloudEvent) {
        self.send(Msg::Cloud(id, event.clone()));
    }
}

// ---- UI actions ----------------------------------------------------------

enum Action {
    Updater(updater::Choice),
    Select(u64),
    CloseDetails,
    Install(u64, Option<String>),
    Update(u64),
    Cancel(u64),
    /// Game, DLC to install into it.
    InstallDlc(u64, Vec<u64>),
    /// Game, extra.
    DownloadExtra(u64, u64),
    CancelExtra(u64, u64),
    OpenExtras(u64),
    SyncSaves(u64),
    /// Settle a cloud-save conflict: game, side kept, play task to launch.
    KeepSaves(u64, Side, Option<Option<usize>>),
    DismissConflict,
    ArmUninstall(u64),
    Uninstall(u64),
    Launch(u64),
    /// Launch with a specific play task from the game's manifest.
    LaunchTask(u64, usize),
    SetGameOptions(u64, goggles_core::GameOptions),
    /// Open the window for a DOS game's controller buttons.
    EditDosKeys(u64),
    /// It was closed.
    DosKeysDone(u64, crate::keymap::Done),
    SetProton(u64, ProtonChoice),
    LoadGeReleases,
    DownloadProton(GeRelease),
    CancelProton(String),
    RemoveProton(String),
    Stop(u64),
    OpenFolder(u64),
    OpenLog(u64),
    Refresh,
    Login,
    LoginBrowser,
    LoginPaste,
    LoginCancel,
    Logout,
    ToggleSettings,
    ToggleDownloads,
    Patch(SettingsPatch),
    ChooseRoot,
    LoadWishlist,
    /// Open a store game's side panel.
    SelectStore(StoreItem),
    CloseStore,
    /// Put a game on the wishlist or take it off.
    Wishlist(u64, bool),
    SearchStore,
    ClearStoreSearch,
    /// Open a gog.com page (already checked to be one by the core).
    OpenStorePage(String),
    /// Open a page Goggles built itself (e.g. a game's ProtonDB page).
    OpenLink(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Installed,
    Linux,
    Windows,
    Wishlist,
}

enum Cover {
    Loading,
    Ready(TextureHandle, u64),
    Missing,
}

enum DetailState {
    Loading,
    Ready(GameDetails),
    Failed(String),
}

enum Login {
    Idle,
    /// Sign-in in progress. `busy` while the code is being exchanged.
    Waiting {
        mode: LoginMode,
        paste: String,
        busy: bool,
    },
}

enum LoginMode {
    /// `goggles-login` is open; dropping `_kill` closes it.
    Window {
        _kill: tokio::sync::oneshot::Sender<()>,
    },
    /// The user closed the sign-in window.
    WindowClosed,
    /// Sign-in in the user's own browser; `_watch` keeps the clipboard
    /// watcher alive for as long as this mode lasts.
    Browser {
        _watch: Option<clipboard_watch::Watch>,
    },
}

/// A game's cloud saves, as its page shows them.
#[derive(Default)]
struct CloudUi {
    /// `None` while GOG is being asked.
    info: Option<Result<Option<CloudInfo>, String>>,
    asking: bool,
    syncing: bool,
    /// How the last sync this run went, if it didn't simply work.
    problem: Option<String>,
}

/// Saves that changed both here and in the cloud, waiting for a choice.
struct Conflict {
    id: u64,
    files: Vec<String>,
    launch: Option<Option<usize>>,
}

/// Something fetched from the store when first wanted.
enum Fetch<T> {
    NotLoaded,
    Loading,
    Ready(T),
    Failed(String),
}

/// GE-Proton releases, fetched from GitHub only when asked for.
enum GeList {
    NotLoaded,
    Loading,
    Ready(Vec<GeRelease>),
    Failed(String),
}

struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

/// What to do when a window has closed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfterClose {
    Quit,
    /// Open a new window right away: the way to bring Goggles to the front
    /// on Wayland, where apps can't raise their own window.
    Reopen,
    Tray,
}

/// A menu button's label: icon, text and a small arrow.
fn menu_label(icon: &str, text: &str) -> egui::text::LayoutJob {
    let mut job = ic::label(icon, text);
    job.append(
        ic::CHEVRON_DOWN,
        ic::BODY * 0.6,
        egui::TextFormat {
            font_id: FontId::new(ic::BODY * 0.75, ic::family()),
            color: TEXT_DIM,
            valign: Align::Center,
            ..Default::default()
        },
    );
    job
}

/// The search box's width when the top bar is one row.
const SEARCH_W: f32 = 260.0;

/// Measured widths of the top bar's parts.
#[derive(Clone, Copy, Default, PartialEq)]
struct TopWidths {
    tabs: f32,
    buttons: f32,
}

impl TopWidths {
    /// What one row needs: the parts, the search box, and gaps.
    fn one_row(self) -> f32 {
        SEARCH_W + self.tabs + self.buttons + 40.0
    }
}

pub struct GogglesApp {
    core: Arc<Goggles>,
    /// The open window's context; an unused one while in the tray.
    ctx: egui::Context,
    waker: Waker,
    tray: Tray,
    commands: Receiver<Command>,
    /// A window is open (not just the tray icon).
    window_open: bool,
    /// What happens once the window has closed, if not the usual.
    after_close: Option<AfterClose>,
    /// The last window's size, whether it was maximized, and egui's state
    /// (scroll positions, ...), for the next one.
    window_size: Option<Vec2>,
    window_maximized: bool,
    window_memory: Option<egui::Memory>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,

    games: Vec<GameView>,
    titles_lower: Vec<String>,
    index: HashMap<u64, usize>,
    account: Option<Account>,
    session_checked: bool,
    settings: Settings,
    caps: Capabilities,
    jobs: HashMap<u64, JobProgress>,
    details: HashMap<u64, DetailState>,
    covers: HashMap<u64, Cover>,
    frame_no: u64,

    selected: Option<u64>,
    filter: Filter,
    query: String,
    installer_pick: HashMap<u64, String>,
    uninstall_armed: Option<(u64, Instant)>,
    /// What a starting game is waiting on (e.g. the first Proton download).
    setup_notes: HashMap<u64, SetupStep>,
    /// Why a game closed right after starting, until the next launch.
    launch_failures: HashMap<u64, String>,
    /// Ways to start each installed Windows game, read on first view.
    play_tasks: HashMap<u64, Vec<goggles_core::launch::PlayTaskInfo>>,
    show_settings: bool,
    show_downloads: bool,
    refreshing: bool,
    /// Bought since the last refresh: shown as a badge on Refresh.
    new_purchases: usize,
    /// Games whose running job is an update, not an install.
    updating: HashSet<u64>,
    /// Games whose running job is adding DLC.
    adding_dlc: HashSet<u64>,
    /// Whether the window had focus last frame, to catch the user coming
    /// back (e.g. from the store).
    was_focused: bool,
    last_purchase_check: Option<Instant>,
    /// After a store page was opened from Goggles: until then, purchases
    /// are checked for more eagerly (see `check_purchases_on_focus`).
    store_watch_until: Option<Instant>,
    /// Proton builds umu can use (refreshed when they may have changed).
    proton_builds: Vec<ProtonBuild>,
    /// What each game ran with last time, read from its log on first view.
    last_ran: HashMap<u64, LastRun>,
    ge_releases: GeList,
    /// GE-Proton downloads in progress, by folder: done, total, cancel.
    proton_jobs: HashMap<String, (u64, u64, CancellationToken)>,
    /// Extra downloads: (game, extra) → (bytes done, bytes in all).
    extra_jobs: HashMap<(u64, u64), (u64, u64)>,
    cloud: HashMap<u64, CloudUi>,
    conflict: Option<Conflict>,
    dos_keys: Option<crate::keymap::Editor>,
    wishlist: Fetch<Vec<StoreItem>>,
    /// What's on the wishlist, as GOG last said.
    wish_ids: HashSet<u64>,
    /// Wishlist changes in flight.
    wish_busy: HashSet<u64>,
    store_query: String,
    /// The last catalog search: query and results.
    store_hits: Fetch<(String, Vec<StoreItem>)>,
    /// The store game in the side panel (kept whole, so it stays open
    /// after it's taken off the wishlist).
    store_selected: Option<StoreItem>,
    store_details: HashMap<u64, Fetch<StoreDetails>>,
    /// ProtonDB ratings of games that need Proton, asked when opened.
    protondb: HashMap<u64, Fetch<Option<Rating>>>,
    login: Login,
    toasts: Vec<Toast>,
    actions: Vec<Action>,
    top_widths: TopWidths,
    updater: Updater,
    /// The updated Goggles has started and waits for this one to quit.
    replaced: bool,
}

fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl GogglesApp {
    pub fn new(
        paths: Paths,
        waker: Waker,
        tray: Tray,
        commands: Receiver<Command>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (tx, rx) = channel();
        let events = Arc::new(UiEvents {
            tx: tx.clone(),
            waker: waker.clone(),
        });
        let core = Goggles::new(paths, events).map_err(|e| e.to_string())?;
        let updater = Updater::new(Arc::clone(&core), {
            let (tx, waker) = (tx.clone(), waker.clone());
            Arc::new(move |e| {
                let _ = tx.send(Msg::Updater(e));
                waker.wake();
            })
        });
        let mut app = GogglesApp {
            updater,
            replaced: false,
            settings: core.settings(),
            caps: core.capabilities(),
            core,
            ctx: egui::Context::default(),
            waker,
            tray,
            commands,
            window_open: false,
            after_close: None,
            window_size: None,
            window_maximized: false,
            window_memory: None,
            tx,
            rx,
            games: Vec::new(),
            titles_lower: Vec::new(),
            index: HashMap::new(),
            account: None,
            session_checked: false,
            jobs: HashMap::new(),
            details: HashMap::new(),
            covers: HashMap::new(),
            frame_no: 0,
            selected: None,
            filter: Filter::All,
            query: String::new(),
            installer_pick: HashMap::new(),
            uninstall_armed: None,
            setup_notes: HashMap::new(),
            launch_failures: HashMap::new(),
            play_tasks: HashMap::new(),
            show_settings: false,
            show_downloads: false,
            refreshing: false,
            new_purchases: 0,
            updating: HashSet::new(),
            adding_dlc: HashSet::new(),
            was_focused: true,
            last_purchase_check: None,
            store_watch_until: None,
            proton_builds: proton::installed(),
            last_ran: HashMap::new(),
            ge_releases: GeList::NotLoaded,
            proton_jobs: HashMap::new(),
            extra_jobs: HashMap::new(),
            cloud: HashMap::new(),
            conflict: None,
            dos_keys: None,
            wishlist: Fetch::NotLoaded,
            wish_ids: HashSet::new(),
            wish_busy: HashSet::new(),
            store_query: String::new(),
            store_hits: Fetch::NotLoaded,
            store_selected: None,
            store_details: HashMap::new(),
            protondb: HashMap::new(),
            login: Login::Idle,
            toasts: Vec::new(),
            actions: Vec::new(),
            top_widths: TopWidths::default(),
        };
        // Cached library on screen immediately; the network catches up.
        let lib = app.core.library();
        app.set_library(lib);
        app.spawn(|core| async move { Msg::Session(core_session(&core).await) });
        Ok(app)
    }

    /// Run `f` on the runtime and deliver its message to the UI.
    fn spawn<F, Fut>(&self, f: F)
    where
        F: FnOnce(Arc<Goggles>) -> Fut,
        Fut: std::future::Future<Output = Msg> + Send + 'static,
    {
        let fut = f(Arc::clone(&self.core));
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        tokio::spawn(async move {
            let _ = tx.send(fut.await);
            waker.wake();
        });
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        let secs = if error { 7 } else { 3 };
        self.toasts.push(Toast {
            text: text.into(),
            error,
            until: Instant::now() + Duration::from_secs(secs),
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    fn set_library(&mut self, lib: LibraryView) {
        self.titles_lower = lib.games.iter().map(|g| g.title.to_lowercase()).collect();
        self.index = lib
            .games
            .iter()
            .enumerate()
            .map(|(i, g)| (g.id, i))
            .collect();
        self.games = lib.games;
    }

    fn game(&self, id: u64) -> Option<&GameView> {
        self.index.get(&id).and_then(|&i| self.games.get(i))
    }

    fn refresh(&mut self) {
        if self.account.is_none() || self.refreshing {
            return;
        }
        self.refreshing = true;
        self.spawn(|core| async move { Msg::Library(core.refresh_library().await.map_err(s)) });
    }

    fn load_wishlist(&mut self) {
        if self.account.is_none() || matches!(self.wishlist, Fetch::Loading) {
            return;
        }
        self.wishlist = Fetch::Loading;
        let country = self.account.as_ref().and_then(|a| a.country.clone());
        self.spawn(|core| async move { Msg::Wishlist(core.wishlist(country).await.map_err(s)) });
    }

    /// A store page was opened: look out for a purchase for a while.
    fn watch_store(&mut self) {
        self.store_watch_until = Some(Instant::now() + STORE_WATCH);
    }

    /// Notice purchases (say, from buying something in the browser) with
    /// one small request for what's owned. Normally when the window gets
    /// focus back, at most once a minute. For a while after a store page was
    /// opened from Goggles, also every 30 s (focus isn't reported
    /// everywhere, and GOG can take a moment to list a purchase), and on
    /// focus at most every 3 s. Only when signed in.
    fn check_purchases_on_focus(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        let regained = focused && !self.was_focused;
        self.was_focused = focused;
        let watching = self.store_watch_until.is_some_and(|t| Instant::now() < t);
        let since = self.last_purchase_check.map(|t| t.elapsed());
        let past = |d: u64| since.is_none_or(|s| s >= Duration::from_secs(d));
        let due = if watching {
            ctx.request_repaint_after(Duration::from_secs(30));
            (regained && past(3)) || past(30)
        } else {
            regained && past(60)
        };
        if !due || self.account.is_none() || self.refreshing {
            return;
        }
        self.last_purchase_check = Some(Instant::now());
        self.spawn(|core| async move {
            match core.new_purchases().await {
                Ok(n) => {
                    tracing::info!("purchase check: {n} new since the last refresh");
                    Msg::NewPurchases(n)
                }
                Err(e) => {
                    tracing::warn!("couldn't check for new purchases: {e}");
                    Msg::NewPurchases(0)
                }
            }
        });
    }

    // ---- window and tray -------------------------------------------------

    /// The size the next window should have, and whether it's maximized.
    pub fn window_shape(&self) -> (Option<Vec2>, bool) {
        (self.window_size, self.window_maximized)
    }

    pub fn window_opened(&mut self, ctx: &egui::Context) {
        if let Some(memory) = self.window_memory.take() {
            ctx.memory_mut(|m| *m = memory);
        }
        self.ctx = ctx.clone();
        self.window_open = true;
        self.was_focused = true;
        self.after_close = None;
        self.waker.window_opened(ctx.clone());
    }

    /// The window is gone: drop what belonged to it (cover textures, egui's
    /// state) and say what comes next.
    pub fn window_closed(&mut self) -> AfterClose {
        self.waker.window_closed();
        self.window_open = false;
        self.window_memory = Some(self.ctx.memory(Clone::clone));
        self.covers.clear();
        self.ctx = egui::Context::default();
        let next = self.after_close.take().unwrap_or_else(|| {
            if self.settings.close_to_tray && self.tray.visible() {
                AfterClose::Tray
            } else {
                AfterClose::Quit
            }
        });
        // Nobody is left to finish a sign-in; a code already being
        // exchanged may still arrive.
        if next == AfterClose::Tray && matches!(self.login, Login::Waiting { busy: false, .. }) {
            self.login = Login::Idle;
        }
        next
    }

    /// Without a window: keep handling background work (downloads, games
    /// ending, cloud saves) until asked to show the window (`true`) or quit.
    pub fn wait_in_tray(&mut self) -> bool {
        tracing::info!("window closed; staying in the tray");
        loop {
            self.waker.wait();
            self.drain_messages();
            self.apply_actions();
            if self.replaced {
                return false;
            }
            match self.commands.try_iter().last() {
                Some(Command::Show) => return true,
                Some(Command::Quit) => return false,
                None => {}
            }
        }
    }

    /// Tray commands while a window is open.
    fn window_commands(&mut self, ctx: &egui::Context) {
        if self.replaced {
            self.close_window(ctx, AfterClose::Quit);
            return;
        }
        let Some(command) = self.commands.try_iter().last() else {
            return;
        };
        match command {
            Command::Quit => self.close_window(ctx, AfterClose::Quit),
            Command::Show if ctx.input(|i| i.viewport().focused) == Some(true) => {}
            Command::Show if on_wayland() => self.close_window(ctx, AfterClose::Reopen),
            Command::Show => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    fn close_window(&mut self, ctx: &egui::Context, then: AfterClose) {
        self.after_close = Some(then);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn remember_window(&mut self, ctx: &egui::Context) {
        let (rect, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.maximized)
        });
        self.window_maximized = maximized.unwrap_or(false);
        if !self.window_maximized {
            // On Wayland windows have no known position, so no rect either.
            let size = rect.map_or_else(|| ctx.content_rect().size(), |r| r.size());
            self.window_size = Some(size);
        }
    }

    // ---- message handling ----------------------------------------------

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Job(job) => {
                    let id = job.game_id;
                    match job.phase {
                        Phase::Done => {
                            self.jobs.remove(&id);
                            let t = self.game(id).map(|g| g.title.clone()).unwrap_or_default();
                            let dlc = self.adding_dlc.remove(&id);
                            let done = if self.updating.remove(&id) {
                                "updated"
                            } else if dlc {
                                "DLC installed"
                            } else {
                                "installed"
                            };
                            self.toast(format!("{t}: {done}"), false);
                            // The DLC list (what's installed) changed.
                            self.details.remove(&id);
                            if self.selected == Some(id) {
                                self.actions.push(Action::Select(id));
                            }
                        }
                        Phase::Failed => {
                            self.jobs.remove(&id);
                            self.updating.remove(&id);
                            self.adding_dlc.remove(&id);
                            let t = self
                                .game(id)
                                .map(|g| g.title.clone())
                                .unwrap_or_else(|| "Install".into());
                            let why = job.message.unwrap_or_else(|| "unknown error".into());
                            self.toast(format!("{t} failed: {why}"), true);
                        }
                        Phase::Cancelled => {
                            self.jobs.remove(&id);
                            self.updating.remove(&id);
                            self.adding_dlc.remove(&id);
                        }
                        _ => {
                            self.jobs.insert(id, job);
                        }
                    }
                }
                Msg::LibraryChanged => {
                    self.play_tasks.clear();
                    let lib = self.core.library();
                    self.set_library(lib);
                }
                Msg::GameSetup(id, note) => match note {
                    Some(n) => {
                        self.setup_notes.insert(id, n);
                    }
                    None => {
                        self.setup_notes.remove(&id);
                    }
                },
                Msg::GameFailed(id, reason) => {
                    let title = self
                        .game(id)
                        .map(|g| g.title.clone())
                        .unwrap_or_else(|| "The game".into());
                    self.toast(format!("{title} closed right after starting"), true);
                    self.launch_failures.insert(id, reason);
                }
                Msg::GameState(id, running) => {
                    // The log is rewritten on every launch.
                    self.last_ran.remove(&id);
                    if let Some(&i) = self.index.get(&id) {
                        self.games[i].running = running;
                    }
                }
                Msg::Library(r) => {
                    self.refreshing = false;
                    match r {
                        Ok(lib) => {
                            self.new_purchases = 0;
                            self.set_library(lib);
                            self.spawn(|core| async move {
                                Msg::UpdatesChecked(core.check_updates().await.map_err(s))
                            });
                        }
                        Err(e) => self.toast(format!("Couldn't refresh library: {e}"), true),
                    }
                }
                Msg::Wishlist(r) => {
                    self.wishlist = match r {
                        Ok(items) => {
                            self.wish_ids = items.iter().map(|i| i.id).collect();
                            Fetch::Ready(items)
                        }
                        Err(e) => Fetch::Failed(e),
                    };
                }
                Msg::Wishlisted(id, item, on, r) => {
                    self.wish_busy.remove(&id);
                    match r {
                        Ok(ids) => {
                            self.wish_ids = ids.into_iter().collect();
                            if let Fetch::Ready(items) = &mut self.wishlist {
                                items.retain(|i| self.wish_ids.contains(&i.id));
                                if let Some(item) = item
                                    && !items.iter().any(|i| i.id == id)
                                {
                                    items.push(item);
                                    items.sort_by_cached_key(|i| i.title.to_lowercase());
                                }
                            }
                        }
                        Err(e) => {
                            let what = if on { "add to" } else { "remove from" };
                            self.toast(format!("Couldn't {what} the wishlist: {e}"), true);
                        }
                    }
                }
                Msg::ProtonDb(id, r) => {
                    let st = match r {
                        Ok(rating) => Fetch::Ready(rating),
                        Err(e) => {
                            tracing::warn!("ProtonDB rating of {id} unavailable: {e}");
                            Fetch::Failed(e)
                        }
                    };
                    self.protondb.insert(id, st);
                }
                Msg::StoreDetails(id, r) => {
                    let st = match r {
                        Ok(d) => Fetch::Ready(d),
                        Err(e) => Fetch::Failed(e),
                    };
                    self.store_details.insert(id, st);
                }
                Msg::StoreSearch(q, r) => {
                    // Only the latest search counts.
                    if matches!(self.store_hits, Fetch::Loading) {
                        self.store_hits = match r {
                            Ok(hits) => Fetch::Ready((q, hits)),
                            Err(e) => Fetch::Failed(e),
                        };
                    }
                }
                Msg::Updater(e) => {
                    let effect = self.updater.event(e);
                    self.updater_effect(effect);
                }
                Msg::GeReleases(r) => {
                    self.ge_releases = match r {
                        Ok(v) => GeList::Ready(v),
                        Err(e) => GeList::Failed(e),
                    };
                }
                Msg::ProtonProgress(folder, done, total) => {
                    if let Some(j) = self.proton_jobs.get_mut(&folder) {
                        (j.0, j.1) = (done, total);
                    }
                }
                Msg::ProtonInstalled(folder, r) => {
                    self.proton_jobs.remove(&folder);
                    self.proton_builds = proton::installed();
                    match r {
                        Ok(()) => self.toast(format!("{folder} is ready"), false),
                        Err(e) if e == goggles_core::Error::Cancelled.to_string() => {}
                        Err(e) => self.toast(format!("{folder}: {e}"), true),
                    }
                }
                Msg::Extra(p) => {
                    let key = (p.game_id, p.extra_id);
                    match p.state {
                        // A late tick after the job ended mustn't bring it back.
                        ExtraState::Downloading { done, total } => {
                            if let Some(j) = self.extra_jobs.get_mut(&key) {
                                *j = (done, total);
                            }
                        }
                        ExtraState::Done => {
                            self.extra_jobs.remove(&key);
                            let mut name = String::from("the extra");
                            if let Some(DetailState::Ready(d)) = self.details.get_mut(&p.game_id)
                                && let Some(x) = d.extras.iter_mut().find(|x| x.id == p.extra_id)
                            {
                                x.downloaded = true;
                                name = extra_name(&x.name);
                            }
                            self.toast(format!("Saved {name}"), false);
                        }
                        ExtraState::Failed(e) => {
                            self.extra_jobs.remove(&key);
                            self.toast(format!("Couldn't download the extra: {e}"), true);
                        }
                        ExtraState::Cancelled => {
                            self.extra_jobs.remove(&key);
                        }
                    }
                }
                Msg::Cloud(id, event) => {
                    let title = self
                        .game(id)
                        .map(|g| g.title.clone())
                        .unwrap_or_else(|| "The game".into());
                    let c = self.cloud.entry(id).or_default();
                    c.syncing = event == CloudEvent::Syncing;
                    match event {
                        CloudEvent::Syncing => {}
                        CloudEvent::Synced {
                            uploaded,
                            downloaded,
                        } => {
                            c.problem = None;
                            self.spawn(move |core| async move {
                                Msg::CloudInfo(id, core.cloud_info(id).await.map_err(s))
                            });
                            if let Some(t) = saves_moved(uploaded, downloaded) {
                                self.toast(format!("{title}: {t}"), false);
                            }
                        }
                        CloudEvent::Conflict { files, launch } => {
                            c.problem = Some("Saves changed here and in the cloud.".into());
                            self.conflict = Some(Conflict { id, files, launch });
                        }
                        CloudEvent::Failed(why) => {
                            c.problem = Some(format!("Not synced: {why}"));
                            self.toast(format!("{title}: cloud saves not synced ({why})"), true);
                        }
                    }
                }
                Msg::CloudInfo(id, r) => {
                    let c = self.cloud.entry(id).or_default();
                    c.info = Some(r);
                    c.asking = false;
                }
                Msg::UpdatesChecked(r) => match r {
                    // The library reloads by itself if anything changed.
                    Ok(n) => tracing::info!("{n} installed games have updates"),
                    Err(e) => tracing::warn!("couldn't check for updates: {e}"),
                },
                Msg::NewPurchases(n) => {
                    if !self.refreshing {
                        // Something new (a DLC, say): the open game's page
                        // asks GOG again, so it shows as owned.
                        if n > self.new_purchases
                            && let Some(id) = self.selected
                        {
                            self.details.remove(&id);
                            self.actions.push(Action::Select(id));
                        }
                        self.new_purchases = n;
                    }
                }
                Msg::Session(r) => {
                    self.session_checked = true;
                    self.new_purchases = 0;
                    match r {
                        Ok(acct) => {
                            self.account = acct;
                            self.refresh();
                        }
                        Err(e) => self.toast(format!("Couldn't restore session: {e}"), true),
                    }
                }
                Msg::LoginDone(r) => match r {
                    Ok(acct) => {
                        self.login = Login::Idle;
                        self.toast(format!("Signed in as {}", acct.username), false);
                        if !acct.remembered {
                            self.toast("System keyring unavailable: you'll need to sign in again next launch", true);
                        }
                        self.account = Some(acct);
                        self.details.clear();
                        self.refresh();
                    }
                    Err(e) => {
                        let next = if matches!(
                            self.login,
                            Login::Waiting {
                                mode: LoginMode::Browser { .. },
                                ..
                            }
                        ) {
                            // Watch again, so the next copied address just works.
                            LoginMode::Browser {
                                _watch: self.watch_clipboard(),
                            }
                        } else {
                            LoginMode::WindowClosed
                        };
                        if let Login::Waiting { mode, busy, .. } = &mut self.login {
                            *busy = false;
                            *mode = next;
                        }
                        self.toast(e, true);
                    }
                },
                Msg::LoginUrl(url) => {
                    if matches!(
                        self.login,
                        Login::Waiting {
                            mode: LoginMode::Browser { .. },
                            busy: false,
                            ..
                        }
                    ) {
                        // Pull Goggles back in front of the browser.
                        self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        self.submit_login_url(url);
                    }
                }
                Msg::LoginWindowClosed => {
                    if let Login::Waiting {
                        mode: mode @ LoginMode::Window { .. },
                        ..
                    } = &mut self.login
                    {
                        *mode = LoginMode::WindowClosed;
                    }
                }
                Msg::LoginWindowUnavailable(e) => {
                    if matches!(
                        self.login,
                        Login::Waiting {
                            mode: LoginMode::Window { .. },
                            ..
                        }
                    ) {
                        tracing::info!("sign-in window unavailable ({e}); using the browser");
                        self.login_in_browser();
                    }
                }
                Msg::Details(id, r) => {
                    let st = match r {
                        Ok(d) => {
                            if let Some(rec) = &d.recommended {
                                self.installer_pick.entry(id).or_insert_with(|| rec.clone());
                            }
                            DetailState::Ready(d)
                        }
                        Err(e) => DetailState::Failed(e),
                    };
                    self.details.insert(id, st);
                }
                // Asked for again when a window needs it.
                Msg::Cover(id, _) if !self.window_open => {
                    self.covers.remove(&id);
                }
                Msg::Cover(id, img) => {
                    let c = match img {
                        Some(img) => Cover::Ready(
                            self.ctx.load_texture(
                                format!("cover-{id}"),
                                img,
                                TextureOptions::LINEAR,
                            ),
                            self.frame_no,
                        ),
                        None => Cover::Missing,
                    };
                    self.covers.insert(id, c);
                }
                Msg::Settings(r) => match r {
                    Ok(st) => self.settings = st,
                    Err(e) => self.toast(e, true),
                },
                Msg::Toast(t, err) => self.toast(t, err),
            }
        }
    }

    // ---- actions ---------------------------------------------------------

    fn updater_effect(&mut self, effect: updater::Effect) {
        use updater::Effect;
        match effect {
            Effect::None => {}
            Effect::Toast(text, error) => self.toast(text, error),
            Effect::OpenPage(url) => open_external(url.as_ref(), &mut self.toasts),
            Effect::Quit => self.replaced = true,
        }
    }

    /// What a restart of Goggles would interrupt.
    fn restart_blocker(&self) -> Option<&'static str> {
        if self.games.iter().any(|g| g.running) {
            Some("Close your game first, then restart Goggles.")
        } else if !(self.jobs.is_empty()
            && self.extra_jobs.is_empty()
            && self.proton_jobs.is_empty())
        {
            Some("Goggles can restart once the downloads are done.")
        } else if self.cloud.values().any(|c| c.syncing) {
            Some("Goggles can restart once your saves are synced.")
        } else {
            None
        }
    }

    fn apply_actions(&mut self) {
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Select(id) => {
                    self.selected = Some(id);
                    // Signed out, installed games still get their saved description.
                    if !matches!(
                        self.details.get(&id),
                        Some(DetailState::Ready(_) | DetailState::Loading)
                    ) {
                        self.details.insert(id, DetailState::Loading);
                        self.spawn(move |core| async move {
                            Msg::Details(id, core.details(id).await.map_err(s))
                        });
                    }
                }
                Action::CloseDetails => self.selected = None,
                Action::Updater(c) => {
                    let effect = self.updater.choose(c);
                    self.updater_effect(effect);
                }
                Action::Install(id, installer) => {
                    if let Err(e) = self.core.install(id, installer) {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::Update(id) => match self.core.update(id) {
                    Ok(()) => {
                        self.updating.insert(id);
                    }
                    Err(e) => self.toast(e.to_string(), true),
                },
                Action::Cancel(id) => self.core.cancel(id),
                Action::InstallDlc(id, dlcs) => match self.core.install_dlc(id, dlcs) {
                    Ok(()) => {
                        self.adding_dlc.insert(id);
                    }
                    Err(e) => self.toast(e.to_string(), true),
                },
                Action::DownloadExtra(game, extra) => match self.core.download_extra(game, extra) {
                    Ok(()) => {
                        self.extra_jobs.insert((game, extra), (0, 0));
                    }
                    Err(e) => self.toast(e.to_string(), true),
                },
                Action::CancelExtra(game, extra) => self.core.cancel_extra(game, extra),
                Action::OpenExtras(game) => match self.core.extras_dir(game) {
                    Some(dir) => open_external(dir.as_os_str(), &mut self.toasts),
                    None => self.toast("No extras downloaded yet", true),
                },
                Action::SyncSaves(id) => {
                    self.cloud.entry(id).or_default().syncing = true;
                    let core = Arc::clone(&self.core);
                    tokio::spawn(async move { core.sync_saves(id, None).await });
                }
                Action::KeepSaves(id, side, launch) => {
                    self.conflict = None;
                    match launch {
                        Some(task) => {
                            self.launch_failures.remove(&id);
                            if let Err(e) = self.core.launch_keeping(id, task, side) {
                                self.toast(e.to_string(), true);
                            }
                        }
                        None => {
                            self.cloud.entry(id).or_default().syncing = true;
                            let core = Arc::clone(&self.core);
                            tokio::spawn(async move { core.sync_saves(id, Some(side)).await });
                        }
                    }
                }
                Action::DismissConflict => self.conflict = None,
                Action::ArmUninstall(id) => {
                    self.uninstall_armed = Some((id, Instant::now() + Duration::from_secs(3)))
                }
                Action::Uninstall(id) => {
                    self.uninstall_armed = None;
                    let title = self.game(id).map(|g| g.title.clone()).unwrap_or_default();
                    self.spawn(move |core| async move {
                        match core.uninstall(id).await {
                            Ok(()) => Msg::Toast(format!("{title} uninstalled"), false),
                            Err(e) => Msg::Toast(e.to_string(), true),
                        }
                    });
                }
                Action::Launch(id) => {
                    self.launch_failures.remove(&id);
                    if let Err(e) = self.core.launch(id) {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::Stop(id) => self.core.stop(id),
                Action::OpenFolder(id) => match self.core.install_dir(id) {
                    Some(dir) => open_external(dir.as_os_str(), &mut self.toasts),
                    None => self.toast("Game is not installed", true),
                },
                Action::LaunchTask(id, task) => {
                    self.launch_failures.remove(&id);
                    if let Err(e) = self.core.launch_task(id, Some(task)) {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::SetGameOptions(id, options) => {
                    if let Err(e) = self.core.set_game_options(id, options) {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::EditDosKeys(id) => match self.core.dos_keys(id) {
                    Some(keys) => {
                        let title = self.game(id).map(|g| g.title.clone()).unwrap_or_default();
                        let sony = goggles_core::gamepad::connected().is_some_and(|p| p.is_sony());
                        self.dos_keys = Some(crate::keymap::Editor::new(id, title, keys, sony));
                    }
                    None => self.toast("DOSBox Staging isn't available", true),
                },
                Action::DosKeysDone(id, done) => {
                    self.dos_keys = None;
                    if let crate::keymap::Done::Save(keys) = done
                        && let Err(e) = self.core.set_dos_keys(id, keys)
                    {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::SetProton(id, choice) => {
                    if let Err(e) = self.core.set_game_proton(id, choice) {
                        self.toast(e.to_string(), true);
                    }
                }
                Action::LoadGeReleases => {
                    self.ge_releases = GeList::Loading;
                    self.spawn(|core| async move {
                        Msg::GeReleases(core.ge_releases().await.map_err(s))
                    });
                }
                Action::DownloadProton(rel) => {
                    if self.proton_jobs.contains_key(&rel.folder) {
                        continue;
                    }
                    let cancel = CancellationToken::new();
                    self.proton_jobs
                        .insert(rel.folder.clone(), (0, rel.size, cancel.clone()));
                    let (tx, waker) = (self.tx.clone(), self.waker.clone());
                    self.spawn(move |core| async move {
                        let folder = rel.folder.clone();
                        // A message per whole percent, not per network chunk.
                        let last = std::sync::atomic::AtomicU64::new(u64::MAX);
                        let progress = |done: u64, total: u64| {
                            let pct = done * 100 / total.max(1);
                            if last.swap(pct, std::sync::atomic::Ordering::Relaxed) != pct {
                                let _ = tx.send(Msg::ProtonProgress(folder.clone(), done, total));
                                waker.wake();
                            }
                        };
                        let r = core.install_proton(&rel, progress, cancel).await.map_err(s);
                        Msg::ProtonInstalled(rel.folder.clone(), r)
                    });
                }
                Action::CancelProton(folder) => {
                    if let Some((_, _, cancel)) = self.proton_jobs.get(&folder) {
                        cancel.cancel();
                    }
                }
                Action::RemoveProton(name) => {
                    match self.core.remove_proton(&name) {
                        Ok(0) => self.toast(format!("{name} removed"), false),
                        Ok(n) => self.toast(
                            format!(
                                "{name} removed; {n} game{} set back to the default Proton",
                                if n == 1 { "" } else { "s" }
                            ),
                            false,
                        ),
                        Err(e) => self.toast(e.to_string(), true),
                    }
                    self.proton_builds = proton::installed();
                }
                Action::OpenLog(id) => {
                    let log = self.core.log_file(id);
                    open_external(log.as_os_str(), &mut self.toasts);
                }
                Action::Refresh => {
                    self.refresh();
                    if self.filter == Filter::Wishlist {
                        self.load_wishlist();
                    }
                }
                Action::LoadWishlist => self.load_wishlist(),
                Action::SelectStore(item) => {
                    let id = item.id;
                    self.store_selected = Some(item);
                    if !matches!(
                        self.store_details.get(&id),
                        Some(Fetch::Ready(_) | Fetch::Loading)
                    ) {
                        self.store_details.insert(id, Fetch::Loading);
                        self.spawn(move |core| async move {
                            Msg::StoreDetails(id, core.store_details(id).await.map_err(s))
                        });
                    }
                }
                Action::CloseStore => self.store_selected = None,
                Action::Wishlist(id, on) => {
                    if self.wish_busy.insert(id) {
                        let hits = match &self.store_hits {
                            Fetch::Ready((_, hits)) => hits.as_slice(),
                            _ => &[],
                        };
                        let item = on
                            .then(|| {
                                hits.iter()
                                    .chain(self.store_selected.iter())
                                    .find(|h| h.id == id)
                                    .cloned()
                            })
                            .flatten();
                        self.spawn(move |core| async move {
                            Msg::Wishlisted(
                                id,
                                item,
                                on,
                                core.set_wishlisted(id, on).await.map_err(s),
                            )
                        });
                    }
                }
                Action::SearchStore => {
                    let q = self.store_query.trim().to_string();
                    if !q.is_empty() && !matches!(self.store_hits, Fetch::Loading) {
                        self.store_hits = Fetch::Loading;
                        let country = self.account.as_ref().and_then(|a| a.country.clone());
                        self.spawn(move |core| async move {
                            let r = core.store_search(q.clone(), country).await.map_err(s);
                            Msg::StoreSearch(q, r)
                        });
                    }
                }
                Action::ClearStoreSearch => {
                    self.store_query.clear();
                    self.store_hits = Fetch::NotLoaded;
                }
                Action::OpenLink(url) => open_external(url.as_ref(), &mut self.toasts),
                Action::OpenStorePage(url) => {
                    self.watch_store();
                    open_external(url.as_ref(), &mut self.toasts);
                }
                Action::Login => self.start_login(),
                Action::LoginBrowser => self.login_in_browser(),
                Action::LoginPaste => {
                    if let Login::Waiting { paste, .. } = &mut self.login {
                        let text = std::mem::take(paste);
                        self.submit_login_url(text);
                    }
                }
                Action::LoginCancel => self.login = Login::Idle,
                Action::Logout => {
                    self.spawn(|core| async move {
                        match core.logout().await {
                            Ok(()) => Msg::Session(Ok(None)),
                            Err(e) => Msg::Toast(e.to_string(), true),
                        }
                    });
                    self.account = None;
                    self.wishlist = Fetch::NotLoaded;
                    self.wish_ids.clear();
                    self.store_selected = None;
                    self.details.clear();
                    self.show_settings = false;
                    self.selected = None;
                }
                Action::ToggleSettings => {
                    self.show_settings = !self.show_settings;
                    if self.show_settings {
                        self.caps = self.core.capabilities();
                        self.proton_builds = proton::installed();
                    }
                }
                Action::ToggleDownloads => self.show_downloads = !self.show_downloads,
                Action::Patch(p) => match self.core.update_settings(p) {
                    Ok(st) => self.settings = st,
                    Err(e) => self.toast(e.to_string(), true),
                },
                Action::ChooseRoot => {
                    let current = self.settings.install_root.clone();
                    self.spawn(move |core| async move {
                        let picked = tokio::task::spawn_blocking(move || {
                            let mut d = rfd::FileDialog::new()
                                .set_title("Choose where games are installed");
                            if current.is_dir() {
                                d = d.set_directory(&current);
                            }
                            d.pick_folder()
                        })
                        .await
                        .ok()
                        .flatten();
                        match picked {
                            Some(p) => match goggles_core::sandbox::resolve_picked_dir(p).await {
                                Ok(p) => Msg::Settings(core.set_install_root(p).map_err(s)),
                                Err(e) => Msg::Settings(Err(e)),
                            },
                            None => Msg::Settings(Ok(core.settings())),
                        }
                    });
                }
            }
        }
    }

    /// Sign-in: GOG's page in the `goggles-login` window, which catches the
    /// redirect itself. Without it, falls back to the user's browser.
    fn start_login(&mut self) {
        if matches!(
            self.login,
            Login::Waiting {
                mode: LoginMode::Window { .. } | LoginMode::Browser { .. },
                ..
            }
        ) {
            return;
        }
        let Some(exe) = login_window_exe() else {
            self.login_in_browser();
            return;
        };
        let (kill_tx, kill_rx) = tokio::sync::oneshot::channel();
        self.login = Login::Waiting {
            mode: LoginMode::Window { _kill: kill_tx },
            paste: String::new(),
            busy: false,
        };
        self.spawn(move |core| async move {
            match run_login_window(exe, kill_rx).await {
                Ok(Some(url)) => Msg::LoginDone(login_from_url(&core, &url).await),
                Ok(None) => Msg::LoginWindowClosed,
                Err(e) => Msg::LoginWindowUnavailable(e),
            }
        });
    }

    /// Open GOG's page in the user's own browser and wait for the redirect
    /// address to show up on the clipboard (or be pasted).
    fn login_in_browser(&mut self) {
        // Already in browser mode: the watcher keeps running; just reopen the page.
        if !matches!(
            self.login,
            Login::Waiting {
                mode: LoginMode::Browser { .. },
                ..
            }
        ) {
            let mode = LoginMode::Browser {
                _watch: self.watch_clipboard(),
            };
            match &mut self.login {
                // Replacing `Window` drops its kill handle, closing the window.
                Login::Waiting { mode: m, .. } => *m = mode,
                Login::Idle => {
                    self.login = Login::Waiting {
                        mode,
                        paste: String::new(),
                        busy: false,
                    }
                }
            }
        }
        open_external(auth::login_url().as_str().as_ref(), &mut self.toasts);
    }

    fn watch_clipboard(&self) -> Option<clipboard_watch::Watch> {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        clipboard_watch::start(move |url| {
            let _ = tx.send(Msg::LoginUrl(url));
            waker.wake();
        })
    }

    fn submit_login_url(&mut self, text: String) {
        let Login::Waiting { busy, .. } = &mut self.login else {
            return;
        };
        if *busy {
            return;
        }
        *busy = true;
        self.spawn(move |core| async move { Msg::LoginDone(login_from_url(&core, &text).await) });
    }

    // ---- views -------------------------------------------------------------

    /// One row while everything fits; else the tabs get a row of their own.
    /// Goes by last frame's measured widths, so a long user name or a
    /// download count can't make things overlap.
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                let mut widths = self.top_widths;
                let stacked = widths.one_row() > ui.available_width();
                ui.horizontal(|ui| {
                    if !stacked {
                        self.search_box(ui, SEARCH_W);
                        ui.add_space(8.0);
                        widths.tabs = self.filter_tabs(ui);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let right = ui.max_rect().right();
                        self.top_buttons(ui);
                        widths.buttons = right - ui.min_rect().left();
                        if stacked {
                            ui.add_space(8.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                // Less the box's own margins.
                                let w = (ui.available_width() - 8.0).clamp(80.0, 420.0);
                                self.search_box(ui, w);
                            });
                        }
                    });
                });
                if stacked {
                    ui.horizontal(|ui| widths.tabs = self.filter_tabs(ui));
                }
                if widths != self.top_widths {
                    self.top_widths = widths;
                    ui.ctx().request_repaint();
                }
            });
    }

    fn search_box(&mut self, ui: &mut egui::Ui, width: f32) {
        let search = egui::TextEdit::singleline(&mut self.query)
            .id(egui::Id::unique("search"))
            .hint_text(ic::styled(
                ic::SEARCH,
                if self.filter == Filter::Wishlist {
                    "Search wishlist"
                } else {
                    "Search library"
                },
                ic::BODY,
                TEXT_FAINT,
            ))
            .desired_width(width);
        ui.add(search).on_hover_text("Ctrl+F or /");
    }

    /// The library filters and the wishlist; returns their width.
    fn filter_tabs(&mut self, ui: &mut egui::Ui) -> f32 {
        let left = ui.cursor().left();
        for (f, label) in [
            (
                Filter::All,
                egui::text::LayoutJob::simple_singleline(
                    "All".into(),
                    FontId::proportional(ic::BODY),
                    TEXT,
                ),
            ),
            (Filter::Installed, ic::label(ic::CHECK_CIRCLE, "Installed")),
            (Filter::Linux, ic::label(ic::LINUX, "Linux")),
            (Filter::Windows, ic::label(ic::WINDOWS, "Windows")),
            (
                Filter::Wishlist,
                ic::styled(ic::HEART, "Wishlist", ic::BODY, TEXT),
            ),
        ] {
            ui.selectable_value(&mut self.filter, f, label);
        }
        ui.cursor().left() - left
    }

    /// Account, settings, refresh, downloads and store, from the right.
    /// The account menu's last entry: really quit, also when closing the
    /// window would keep Goggles in the tray.
    fn quit_item(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        let quit = egui::Button::new(ic::label(ic::POWER, "Quit Goggles")).shortcut_text("Ctrl+Q");
        if ui.add(quit).clicked() {
            ui.close();
            let ctx = ui.ctx().clone();
            self.close_window(&ctx, AfterClose::Quit);
        }
    }

    fn top_buttons(&mut self, ui: &mut egui::Ui) {
        // Account: a menu with who you are, sign-out and quit.
        // (Settings has its own button; they no longer overlap.)
        let account = self
            .account
            .as_ref()
            .map(|a| (a.username.clone(), a.remembered));
        match account {
            Some((mut name, remembered)) => {
                if name.is_empty() {
                    name = "Account".to_string();
                }
                ui.menu_button(menu_label(ic::USER, &name), |ui| {
                    ui.set_min_width(220.0);
                    ui.label(RichText::new(format!("Signed in as {name}")).strong());
                    let note = if remembered {
                        "Session stored in your system keyring"
                    } else {
                        "Keyring unavailable: sign-in won't be remembered"
                    };
                    ui.label(RichText::new(note).color(TEXT_FAINT).size(12.0));
                    ui.separator();
                    if ui.button(ic::label(ic::SIGN_OUT, "Sign out")).clicked() {
                        self.actions.push(Action::Logout);
                        ui.close();
                    }
                    self.quit_item(ui);
                });
            }
            None => {
                ui.menu_button(menu_label(ic::USER, "Sign in"), |ui| {
                    ui.set_min_width(180.0);
                    if ui
                        .button(ic::label(ic::SIGN_IN, "Sign in to GOG"))
                        .clicked()
                    {
                        self.actions.push(Action::Login);
                        ui.close();
                    }
                    self.quit_item(ui);
                });
            }
        }
        if ui
            .button(ic::icon(ic::GEAR))
            .on_hover_text("Settings")
            .clicked()
        {
            self.actions.push(Action::ToggleSettings);
        }
        if self.refreshing {
            ui.add(egui::Spinner::new());
        } else {
            let r = ui
                .add_enabled(
                    self.account.is_some(),
                    egui::Button::new(ic::icon(ic::REFRESH)),
                )
                .on_hover_text(match self.new_purchases {
                    0 => "Refresh library (Ctrl+R)".to_string(),
                    1 => "1 new item on GOG: refresh to add it (Ctrl+R)".into(),
                    n => format!("{n} new items on GOG: refresh to add them (Ctrl+R)"),
                });
            if self.new_purchases > 0 {
                count_badge(ui, r.rect, self.new_purchases);
            }
            if r.clicked() {
                self.actions.push(Action::Refresh);
            }
        }
        let n = self.jobs.len();
        let label: egui::WidgetText = if n > 0 {
            ic::styled(ic::DOWNLOAD, &n.to_string(), ic::BODY, BUSY).into()
        } else {
            ic::icon(ic::DOWNLOAD).into()
        };
        if ui.button(label).on_hover_text("Downloads").clicked() {
            self.actions.push(Action::ToggleDownloads);
        }
        // Buying happens on gog.com in the user's own browser:
        // GOG has no purchase API, and card details shouldn't
        // pass through a web view Goggles controls.
        if store_button(ui)
            .on_hover_text("Open the GOG store in your browser")
            .clicked()
        {
            self.watch_store();
            open_external(STORE_URL.as_ref(), &mut self.toasts);
        }
    }

    fn visible_games(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        (0..self.games.len())
            .filter(|&i| {
                let g = &self.games[i];
                (q.is_empty() || self.titles_lower[i].contains(&q))
                    && match self.filter {
                        Filter::All => true,
                        Filter::Installed => g.installed.is_some(),
                        Filter::Linux => g.platforms.linux,
                        Filter::Windows => g.platforms.windows,
                        Filter::Wishlist => false,
                    }
            })
            .collect()
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        if self.games.is_empty() {
            self.empty_state(ui);
            return;
        }
        let visible = self.visible_games();
        if visible.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("No games match.").color(TEXT_DIM)));
            return;
        }

        let avail = ui.available_width() - 4.0;
        let cols = (((avail + GAP) / (CARD_MIN_W + GAP)).floor() as usize).max(1);
        let card_w = ((avail - GAP * (cols as f32 - 1.0)) / cols as f32).floor();
        let card_h = card_size(card_w).y;
        let rows = visible.len().div_ceil(cols);

        let mut want_covers = Vec::new();
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show_rows(ui, card_h, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for col in 0..cols {
                            let Some(&i) = visible.get(row * cols + col) else {
                                break;
                            };
                            let g = &self.games[i];
                            let cover = match self.covers.get_mut(&g.id) {
                                Some(Cover::Ready(tex, used)) => {
                                    *used = self.frame_no;
                                    Some(&*tex)
                                }
                                Some(_) => None,
                                None => {
                                    if g.has_cover {
                                        want_covers.push(g.id);
                                    }
                                    None
                                }
                            };
                            let resp = game_card(
                                ui,
                                card_w,
                                g,
                                cover,
                                self.jobs.get(&g.id),
                                self.selected == Some(g.id),
                            );
                            let resp = match g
                                .installed
                                .as_ref()
                                .and_then(|i| i.update.as_ref().map(|u| (i.version.as_deref(), u)))
                            {
                                Some((now, u)) if now.map(str::trim) == Some(u.version.trim()) => {
                                    resp.on_hover_text("DLC update available")
                                }
                                Some((_, u)) => resp.on_hover_text(format!(
                                    "Update available: {}",
                                    version_label(&u.version)
                                )),
                                None => resp,
                            };
                            if resp.clicked() {
                                self.actions.push(Action::Select(g.id));
                            }
                        }
                    });
                }
            });
        for id in want_covers {
            self.load_cover(id);
        }
    }

    fn load_cover(&mut self, id: u64) {
        if self.covers.contains_key(&id) {
            return;
        }
        self.covers.insert(id, Cover::Loading);
        self.spawn(move |core| async move {
            let img = match core.cover(id).await {
                Ok(bytes) => tokio::task::spawn_blocking(move || decode_cover(&bytes))
                    .await
                    .ok()
                    .flatten(),
                Err(_) => None,
            };
            Msg::Cover(id, img)
        });
    }

    /// Keep GPU memory bounded: drop the least recently drawn covers.
    fn evict_covers(&mut self) {
        let ready = self
            .covers
            .values()
            .filter(|c| matches!(c, Cover::Ready(..)))
            .count();
        if ready <= MAX_TEXTURES {
            return;
        }
        let mut by_age: Vec<(u64, u64)> = self
            .covers
            .iter()
            .filter_map(|(&id, c)| match c {
                Cover::Ready(_, used) => Some((*used, id)),
                _ => None,
            })
            .collect();
        by_age.sort_unstable();
        let keep_selected = self.selected;
        for (_, id) in by_age.into_iter().take(ready - EVICT_TO) {
            if Some(id) != keep_selected {
                self.covers.remove(&id);
            }
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(ui.available_height() * 0.25);
        ui.vertical_centered(|ui| {
            if self.account.is_some() || !self.session_checked {
                ui.add(egui::Spinner::new().size(28.0));
                ui.label(RichText::new("Loading your library…").color(TEXT_DIM));
                return;
            }
            ui.label(ic::icon(ic::GAMEPAD).size(44.0).color(TEXT_FAINT));
            ui.add_space(8.0);
            ui.label(RichText::new("Your GOG library, fast.").size(24.0).strong());
            ui.add_space(6.0);
            ui.label(
                RichText::new("Sign in on GOG's page in your own browser. Goggles never sees your password,\nand your session is kept in your system keyring.")
                    .color(TEXT_DIM),
            );
            ui.add_space(16.0);
            if ui.add(accent_button(ic::SIGN_IN, "Sign in to GOG", ACCENT)).clicked() {
                self.actions.push(Action::Login);
            }
        });
    }

    // ---- wishlist -------------------------------------------------------

    fn wishlist_view(&mut self, ui: &mut egui::Ui) {
        if self.account.is_none() {
            ui.add_space(ui.available_height() * 0.25);
            ui.vertical_centered(|ui| {
                ui.label(ic::icon(ic::HEART).size(44.0).color(TEXT_FAINT));
                ui.add_space(8.0);
                ui.label(RichText::new("Sign in to see your wishlist.").color(TEXT_DIM));
                ui.add_space(12.0);
                if ui
                    .add(accent_button(ic::SIGN_IN, "Sign in to GOG", ACCENT))
                    .clicked()
                {
                    self.actions.push(Action::Login);
                }
            });
            return;
        }
        if matches!(self.wishlist, Fetch::NotLoaded) {
            self.actions.push(Action::LoadWishlist);
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                self.store_search(ui);
                ui.add_space(18.0);
                self.wishlist_grid(ui);
            });
    }

    /// "Find games on GOG" and its results.
    fn store_search(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.store_query)
                    .hint_text(ic::styled(
                        ic::SEARCH,
                        "Find games on GOG to add",
                        ic::BODY,
                        TEXT_FAINT,
                    ))
                    .desired_width(320.0),
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let can = !self.store_query.trim().is_empty();
            if ui.add_enabled(can, egui::Button::new("Search")).clicked() || (enter && can) {
                self.actions.push(Action::SearchStore);
            }
            if !matches!(self.store_hits, Fetch::NotLoaded)
                && ui.button(ic::label(ic::XMARK, "Clear")).clicked()
            {
                self.actions.push(Action::ClearStoreSearch);
            }
        });
        let hits = match &self.store_hits {
            Fetch::NotLoaded => return,
            Fetch::Loading => {
                ui.add_space(8.0);
                ui.add(egui::Spinner::new());
                return;
            }
            Fetch::Failed(e) => {
                ui.add_space(8.0);
                ui.colored_label(DANGER, format!("Couldn't search GOG: {e}"));
                return;
            }
            Fetch::Ready((q, hits)) if hits.is_empty() => {
                ui.add_space(8.0);
                ui.label(RichText::new(format!("Nothing on GOG matches “{q}”.")).color(TEXT_DIM));
                return;
            }
            Fetch::Ready((_, hits)) => hits.clone(),
        };
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(PANEL)
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (n, h) in hits.iter().enumerate() {
                    if n > 0 {
                        ui.separator();
                    }
                    self.store_row(ui, h);
                }
            });
    }

    fn store_row(&mut self, ui: &mut egui::Ui, h: &StoreItem) {
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            if ui
                .add(egui::Label::new(RichText::new(&h.title).size(15.0)).sense(Sense::click()))
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Show details")
                .clicked()
            {
                self.actions.push(Action::SelectStore(h.clone()));
            }
            for (glyph, name) in platforms_of(&h.platforms) {
                ui.label(ic::icon(glyph).color(TEXT_DIM))
                    .on_hover_text(name);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(url) = &h.url
                    && ui
                        .add(row_button(ic::trailing(
                            "Store page",
                            ic::EXTERNAL_LINK,
                            TEXT,
                        )))
                        .clicked()
                {
                    self.actions.push(Action::OpenStorePage(url.clone()));
                }
                if self.index.contains_key(&h.id) {
                    ui.label(ic::styled(
                        ic::CHECK_CIRCLE,
                        "In your library",
                        ic::BODY,
                        INSTALLED,
                    ));
                } else if self.wish_busy.contains(&h.id) {
                    ui.add(egui::Spinner::new());
                } else if self.wish_ids.contains(&h.id) {
                    if ui
                        .add(row_button(ic::styled(
                            ic::HEART,
                            "On wishlist",
                            ic::BODY,
                            WISH,
                        )))
                        .on_hover_text("Remove from wishlist")
                        .clicked()
                    {
                        self.actions.push(Action::Wishlist(h.id, false));
                    }
                } else if ui
                    .add(row_button(ic::styled(
                        ic::HEART,
                        "Add to wishlist",
                        ic::BODY,
                        TEXT,
                    )))
                    .clicked()
                {
                    self.actions.push(Action::Wishlist(h.id, true));
                }
                if let Some(p) = &h.price {
                    price_label(ui, p);
                }
            });
        });
    }

    fn wishlist_grid(&mut self, ui: &mut egui::Ui) {
        let items = match &self.wishlist {
            Fetch::NotLoaded | Fetch::Loading => {
                ui.label(section_title("Wishlist"));
                ui.add_space(8.0);
                ui.add(egui::Spinner::new());
                return;
            }
            Fetch::Failed(e) => {
                ui.label(section_title("Wishlist"));
                ui.add_space(8.0);
                ui.colored_label(DANGER, format!("Couldn't load your wishlist: {e}"));
                if ui.button(ic::label(ic::REFRESH, "Try again")).clicked() {
                    self.actions.push(Action::LoadWishlist);
                }
                return;
            }
            Fetch::Ready(items) => items,
        };
        let q = self.query.trim().to_lowercase();
        let visible: Vec<StoreItem> = items
            .iter()
            .filter(|i| q.is_empty() || i.title.to_lowercase().contains(&q))
            .cloned()
            .collect();
        let total = items.len();
        let on_sale = items
            .iter()
            .filter(|i| i.price.as_ref().is_some_and(|p| p.discount.is_some()))
            .count();
        ui.horizontal(|ui| {
            ui.label(section_title(&format!("Wishlist ({total})")));
            if on_sale > 0 {
                ui.label(RichText::new(format!("{on_sale} on sale")).color(SALE));
            }
        });
        ui.add_space(8.0);
        if total == 0 {
            ui.label(
                RichText::new("Your wishlist is empty. Find games above to add them.")
                    .color(TEXT_DIM),
            );
            return;
        }
        if visible.is_empty() {
            ui.label(RichText::new("No games match.").color(TEXT_DIM));
            return;
        }

        let avail = ui.available_width() - 4.0;
        let cols = (((avail + GAP) / (CARD_MIN_W + GAP)).floor() as usize).max(1);
        let card_w = ((avail - GAP * (cols as f32 - 1.0)) / cols as f32).floor();
        let mut want_covers = Vec::new();
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for row in visible.chunks(cols) {
            ui.horizontal(|ui| {
                for it in row {
                    let cover = match self.covers.get_mut(&it.id) {
                        Some(Cover::Ready(tex, used)) => {
                            *used = self.frame_no;
                            Some(&*tex)
                        }
                        _ => None,
                    };
                    let busy = self.wish_busy.contains(&it.id);
                    let selected = self.store_selected.as_ref().is_some_and(|s| s.id == it.id);
                    let (resp, heart, shown) = wish_card(ui, card_w, it, cover, busy, selected);
                    if shown && it.has_cover && !self.covers.contains_key(&it.id) {
                        want_covers.push(it.id);
                    }
                    if heart.clicked() && !busy {
                        self.actions.push(Action::Wishlist(it.id, false));
                    } else if resp.clicked() {
                        self.actions.push(Action::SelectStore(it.clone()));
                    }
                }
            });
        }
        for id in want_covers {
            self.load_cover(id);
        }
    }

    /// The side panel for a store game: what the library's shows, minus
    /// what needs the game installed, with "View on GOG" in place of Play.
    fn store_panel(&mut self, ui: &mut egui::Ui) {
        let Some(it) = self.store_selected.clone() else {
            return;
        };
        let id = it.id;
        if it.has_cover && !self.covers.contains_key(&id) {
            self.load_cover(id);
        }
        egui::Panel::right("store-details")
            .resizable(true)
            .default_size(400.0)
            .min_size(320.0)
            .max_size(620.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(PANEL_MARGIN))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // In line with the content below (see `panel_scroll`).
                        ui.add_space(12.0);
                        if ui
                            .button(ic::icon(ic::XMARK))
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            self.actions.push(Action::CloseStore);
                        }
                    });
                });
                panel_scroll(ui, id, |ui| {
                    let w = ui.available_width();
                    let hero = Rect::from_min_size(ui.cursor().min, vec2(w, w * COVER_ASPECT));
                    ui.allocate_rect(hero, Sense::hover());
                    match self.covers.get_mut(&id) {
                        Some(Cover::Ready(tex, used)) => {
                            *used = self.frame_no;
                            paint_texture(ui, tex, hero, 8);
                        }
                        _ => paint_placeholder(ui, hero, &it.title, 8),
                    }

                    ui.add_space(8.0);
                    ui.label(RichText::new(&it.title).size(20.0).strong());
                    let details = match self.store_details.get(&id) {
                        Some(Fetch::Ready(d)) => Some(d.clone()),
                        _ => None,
                    };
                    if let Some(d) = &details
                        && !d.genres.is_empty()
                    {
                        ui.label(
                            RichText::new(d.genres.join(" · "))
                                .color(TEXT_DIM)
                                .size(13.0),
                        );
                    }
                    let plats = platforms_of(&it.platforms);
                    if !plats.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 16.0;
                            for (glyph, name) in plats {
                                ui.label(ic::styled(glyph, name, 15.0, TEXT_DIM));
                            }
                        });
                    }
                    if let Some(p) = &it.price {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let now = if p.free {
                                "Free".to_string()
                            } else {
                                p.now.clone()
                            };
                            ui.label(RichText::new(now).size(18.0).strong());
                            if let Some(d) = p.discount {
                                sale_badge(ui, d);
                                ui.label(RichText::new(&p.base).strikethrough().color(TEXT_FAINT));
                            }
                        });
                    }
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        if let Some(url) = &it.url
                            && ui
                                .add(
                                    egui::Button::new(ic::trailing(
                                        "View on GOG",
                                        ic::EXTERNAL_LINK,
                                        Color32::WHITE,
                                    ))
                                    .fill(GOG_PURPLE)
                                    .min_size(vec2(0.0, 34.0)),
                                )
                                .on_hover_text("Open its store page in your browser")
                                .clicked()
                        {
                            self.actions.push(Action::OpenStorePage(url.clone()));
                        }
                        if self.index.contains_key(&id) {
                            ui.label(ic::styled(
                                ic::CHECK_CIRCLE,
                                "In your library",
                                ic::BODY,
                                INSTALLED,
                            ));
                        } else if self.wish_busy.contains(&id) {
                            ui.add(egui::Spinner::new());
                        } else if self.wish_ids.contains(&id) {
                            if ui
                                .add(
                                    egui::Button::new(ic::styled(
                                        ic::HEART,
                                        "On wishlist",
                                        ic::BODY,
                                        WISH,
                                    ))
                                    .min_size(vec2(0.0, 34.0)),
                                )
                                .on_hover_text("Remove from wishlist")
                                .clicked()
                            {
                                self.actions.push(Action::Wishlist(id, false));
                            }
                        } else if ui
                            .add(
                                egui::Button::new(ic::styled(
                                    ic::HEART,
                                    "Add to wishlist",
                                    ic::BODY,
                                    TEXT,
                                ))
                                .min_size(vec2(0.0, 34.0)),
                            )
                            .clicked()
                        {
                            self.actions.push(Action::Wishlist(id, true));
                        }
                    });

                    match self.store_details.get(&id) {
                        Some(Fetch::Loading) => {
                            ui.add_space(8.0);
                            ui.add(egui::Spinner::new());
                        }
                        Some(Fetch::Failed(e)) => {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("Couldn't load the details: {e}"))
                                    .color(TEXT_FAINT),
                            );
                        }
                        _ => {}
                    }
                    let Some(d) = details else { return };
                    let mut credits = Vec::new();
                    if let Some(dev) = &d.developer {
                        credits.push(("Developer", dev.clone()));
                    }
                    if let Some(publ) = d
                        .publisher
                        .as_ref()
                        .filter(|p| Some(*p) != d.developer.as_ref())
                    {
                        credits.push(("Publisher", publ.clone()));
                    }
                    if let Some(y) = &d.released {
                        credits.push(("Released", y.clone()));
                    }
                    if !credits.is_empty() {
                        ui.add_space(8.0);
                        egui::Grid::new("store-credits")
                            .num_columns(2)
                            .spacing(vec2(12.0, 2.0))
                            .show(ui, |ui| {
                                for (k, v) in credits {
                                    ui.label(RichText::new(k).color(TEXT_FAINT).size(13.0));
                                    ui.label(RichText::new(v).color(TEXT_DIM).size(13.0));
                                    ui.end_row();
                                }
                            });
                    }
                    if !d.description.is_empty() {
                        ui.add_space(8.0);
                        ui.separator();
                        ui.label(RichText::new(&d.description).color(TEXT_DIM));
                    }
                });
            });
    }

    fn details_panel(&mut self, ui: &mut egui::Ui) {
        let Some(id) = self.selected else { return };
        let Some(g) = self.game(id).cloned() else {
            self.selected = None;
            return;
        };
        egui::Panel::right("details")
            .resizable(true)
            .default_size(400.0)
            .min_size(320.0)
            .max_size(620.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(PANEL_MARGIN))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // In line with the content below (see `panel_scroll`).
                        ui.add_space(12.0);
                        if ui
                            .button(ic::icon(ic::XMARK))
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            self.actions.push(Action::CloseDetails);
                        }
                    });
                });
                panel_scroll(ui, id, |ui| {
                    let w = ui.available_width();
                    let hero = Rect::from_min_size(ui.cursor().min, vec2(w, w * COVER_ASPECT));
                    ui.allocate_rect(hero, Sense::hover());
                    match self.covers.get(&id) {
                        Some(Cover::Ready(tex, _)) => paint_texture(ui, tex, hero, 8),
                        _ => paint_placeholder(ui, hero, &g.title, 8),
                    }

                    ui.add_space(8.0);
                    ui.label(RichText::new(&g.title).size(20.0).strong());
                    // Genre on its own line, then platforms as icon + name.
                    if !g.category.is_empty() {
                        ui.label(RichText::new(&g.category).color(TEXT_DIM).size(13.0));
                    }
                    let plats = platforms(&g);
                    if !plats.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 16.0;
                            for (glyph, name) in plats {
                                ui.label(ic::styled(glyph, name, 15.0, TEXT_DIM));
                            }
                        });
                    }
                    self.protondb_badge(ui, &g);
                    if let Some(inst) = &g.installed {
                        let ver = inst
                            .version
                            .as_deref()
                            .map(|v| format!(" · {}", version_label(v)))
                            .unwrap_or_default();
                        ui.label(ic::styled(
                            ic::CHECK_CIRCLE,
                            &format!("Installed · {}{ver}", fmt_bytes(inst.size)),
                            13.0,
                            INSTALLED,
                        ));
                    }
                    ui.add_space(6.0);

                    self.detail_actions(ui, &g);
                    self.dlc_section(ui, id, g.installed.is_some());
                    self.extras_section(ui, id);

                    if let Some(DetailState::Ready(d)) = self.details.get(&id)
                        && !d.description.is_empty()
                    {
                        ui.add_space(8.0);
                        ui.separator();
                        ui.label(RichText::new(&d.description).color(TEXT_DIM));
                    }
                });
            });
    }

    /// ProtonDB's rating, for games with no Linux version (they run with
    /// Proton). Asked once per game when its page is opened.
    fn protondb_badge(&mut self, ui: &mut egui::Ui, g: &GameView) {
        let needs_proton = !g.platforms.linux && (g.platforms.windows || g.platforms.mac);
        if !needs_proton || !self.settings.protondb {
            return;
        }
        let id = g.id;
        let rating = match self.protondb.get(&id) {
            None => {
                self.protondb.insert(id, Fetch::Loading);
                self.spawn(move |core| async move {
                    Msg::ProtonDb(id, core.protondb(id).await.map_err(s))
                });
                return;
            }
            Some(Fetch::Ready(r)) => r.clone(),
            // Nothing while asking, and nothing if ProtonDB couldn't be
            // reached (logged): the rating is a nice extra, not news.
            Some(_) => return,
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("ProtonDB").color(TEXT_DIM).size(13.0));
            let Some(r) = rating else {
                ui.label(RichText::new("no rating").color(TEXT_FAINT).size(13.0))
                    .on_hover_text("Not on Steam, or not rated on ProtonDB yet");
                return;
            };
            let (fill, text) = tier_colors(&r.tier);
            let mut name = r.tier.clone();
            if let Some(c) = name.get_mut(..1) {
                c.make_ascii_uppercase();
            }
            let pill = egui::Button::new(RichText::new(name).color(text).strong().size(12.0))
                .fill(fill)
                .corner_radius(4)
                .min_size(vec2(0.0, 20.0));
            let reports = match r.total {
                1 => "1 report".to_string(),
                n => format!("{n} reports"),
            };
            let hover = format!(
                "How the Steam version runs with Proton ({} confidence, {reports}). GOG's build usually behaves the same. Click to open ProtonDB.",
                if r.confidence.is_empty() { "unknown" } else { &r.confidence }
            );
            if ui.add(pill).on_hover_text(&hover).clicked() {
                self.actions.push(Action::OpenLink(r.url()));
            }
            ui.label(RichText::new(reports).color(TEXT_FAINT).size(12.0));
        });
    }

    /// The game's DLC: what's owned and installed, and Install for owned
    /// DLC that fits the installed game.
    fn dlc_section(&mut self, ui: &mut egui::Ui, id: u64, installed: bool) {
        let Some(DetailState::Ready(d)) = self.details.get(&id) else {
            return;
        };
        if d.dlcs.is_empty() {
            return;
        }
        let busy = self.jobs.contains_key(&id);
        let os = self
            .game(id)
            .and_then(|g| g.installed.as_ref())
            .map(|i| match i.os.as_str() {
                "windows" => "Windows",
                "linux" => "Linux",
                o => o,
            })
            .unwrap_or("");
        let can_add: Vec<u64> = d
            .dlcs
            .iter()
            .filter(|x| x.owned && x.installed.is_none() && x.size.is_some())
            .map(|x| x.id)
            .collect();
        let owned = d.dlcs.iter().filter(|x| x.owned).count();
        ui.add_space(6.0);
        let title = format!("DLC ({owned} of {} owned)", d.dlcs.len());
        let mut actions = Vec::new();
        egui::CollapsingHeader::new(section_title(&title))
            .id_salt(("dlc", id))
            .default_open(!can_add.is_empty())
            .show(ui, |ui| {
                for x in &d.dlcs {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let faint = |ui: &mut egui::Ui, t: &str| {
                                ui.label(RichText::new(t).color(TEXT_FAINT).size(12.0));
                            };
                            match (&x.installed, x.owned, x.size) {
                                (Some(v), _, _) => {
                                    let r = ui.label(ic::styled(
                                        ic::CHECK_CIRCLE,
                                        "Installed",
                                        12.0,
                                        INSTALLED,
                                    ));
                                    if !v.is_empty() {
                                        r.on_hover_text(version_label(v));
                                    }
                                }
                                (None, false, _) => {
                                    if let Some(url) = &x.url
                                        && ui
                                            .add(row_button(ic::trailing(
                                                "Store page",
                                                ic::EXTERNAL_LINK,
                                                TEXT,
                                            )))
                                            .on_hover_text("Open its page on gog.com to buy it")
                                            .clicked()
                                    {
                                        actions.push(Action::OpenStorePage(url.clone()));
                                    }
                                    faint(ui, "Not owned");
                                }
                                (None, true, _) if !installed => {
                                    faint(ui, "Owned · install the game first")
                                }
                                (None, true, None) => {
                                    faint(ui, &format!("Owned · no {os} installer"))
                                }
                                (None, true, Some(size)) => {
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            row_button(ic::label(ic::DOWNLOAD, "Install")),
                                        )
                                        .on_hover_text("Added to the game folder; saves are kept")
                                        .on_disabled_hover_text("Wait for the current download")
                                        .clicked()
                                    {
                                        actions.push(Action::InstallDlc(id, vec![x.id]));
                                    }
                                    ui.label(
                                        RichText::new(fmt_bytes(size)).color(TEXT_FAINT).size(11.0),
                                    );
                                }
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(&x.title).color(TEXT))
                                        .truncate(),
                                );
                            });
                        });
                    });
                }
                if can_add.len() > 1
                    && ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(ic::label(
                                ic::DOWNLOAD,
                                &format!("Install all {}", can_add.len()),
                            )),
                        )
                        .clicked()
                {
                    actions.push(Action::InstallDlc(id, can_add.clone()));
                }
            });
        self.actions.extend(actions);
    }

    /// The game's extras (manuals, soundtracks, …): download each one, see
    /// its progress, open the folder they're saved in.
    /// Cloud saves of an installed Windows game, while signed in. Nothing
    /// at all for games GOG keeps no cloud saves for.
    fn cloud_section(&mut self, ui: &mut egui::Ui, id: u64, options: goggles_core::GameOptions) {
        if self.account.is_none() {
            return;
        }
        let running = self.game(id).is_some_and(|g| g.running);
        let c = self.cloud.entry(id).or_default();
        if c.info.is_none() && !c.asking {
            c.asking = true;
            self.spawn(move |core| async move {
                Msg::CloudInfo(id, core.cloud_info(id).await.map_err(s))
            });
        }
        let c = &self.cloud[&id];
        let info = match &c.info {
            None => return,
            Some(Ok(None)) => return,
            Some(Err(e)) => {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Couldn't check for cloud saves: {e}"))
                        .color(TEXT_FAINT)
                        .size(12.0),
                );
                return;
            }
            Some(Ok(Some(info))) => info.clone(),
        };
        let (syncing, problem) = (c.syncing, c.problem.clone());
        ui.add_space(6.0);
        egui::CollapsingHeader::new(section_title("Cloud saves"))
            .id_salt(("cloud", id))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if syncing {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(RichText::new("Syncing…").color(TEXT));
                    } else if let Some(p) = &problem {
                        ui.label(ic::icon(ic::WARNING).color(DANGER));
                        ui.label(RichText::new(p).color(TEXT));
                    } else {
                        ui.label(RichText::new(synced_ago(info.last_sync)).color(TEXT));
                    }
                });
                let mut o = options;
                ui.checkbox(&mut o.cloud_saves, "Sync automatically when playing")
                    .on_hover_text("Get newer saves from GOG before the game starts, and send this computer's saves after it quits.");
                if o != options {
                    self.actions.push(Action::SetGameOptions(id, o));
                }
                ui.add_space(2.0);
                let sync = ui
                    .add_enabled(!syncing && !running, row_button("Sync now"))
                    .on_disabled_hover_text(if running {
                        "Saves sync when the game quits"
                    } else {
                        "Syncing…"
                    });
                if sync.clicked() {
                    self.actions.push(Action::SyncSaves(id));
                }
                ui.add_space(2.0);
                for f in &info.folders {
                    ui.label(
                        RichText::new(f.display().to_string())
                            .color(TEXT_FAINT)
                            .size(11.0),
                    );
                }
                ui.label(
                    RichText::new("When a sync replaces saves, Goggles keeps a copy of the old ones.")
                        .color(TEXT_FAINT)
                        .size(11.0),
                );
            });
    }

    /// Ask which saves to keep after they changed in both places.
    fn conflict_modal(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.conflict else { return };
        let title = self
            .game(c.id)
            .map(|g| g.title.clone())
            .unwrap_or_else(|| "This game".into());
        let (id, launch) = (c.id, c.launch);
        let files: Vec<String> = c.files.iter().map(|f| save_name(f)).collect();
        let modal = egui::Modal::new(egui::Id::unique("cloud-conflict")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Which saves should Goggles keep?").size(17.0).strong().color(TEXT));
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "{title}'s saves changed on this computer and in GOG's cloud since they last synced:"
                ))
                .color(TEXT),
            );
            ui.add_space(4.0);
            for f in files.iter().take(8) {
                ui.label(RichText::new(format!("• {f}")).color(TEXT_DIM));
            }
            if files.len() > 8 {
                ui.label(RichText::new(format!("…and {} more", files.len() - 8)).color(TEXT_DIM));
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("The saves you don't keep are backed up first, so this can be undone.")
                    .color(TEXT_FAINT)
                    .size(12.0),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(row_button("Keep the cloud's saves")).clicked() {
                    self.actions.push(Action::KeepSaves(id, Side::Cloud, launch));
                }
                if ui.add(row_button("Keep this computer's saves")).clicked() {
                    self.actions.push(Action::KeepSaves(id, Side::Local, launch));
                }
                if ui.add(row_button("Cancel")).clicked() {
                    self.actions.push(Action::DismissConflict);
                }
            });
        });
        if modal.should_close() {
            self.actions.push(Action::DismissConflict);
        }
    }

    fn extras_section(&mut self, ui: &mut egui::Ui, id: u64) {
        let Some(DetailState::Ready(d)) = self.details.get(&id) else {
            return;
        };
        if d.extras.is_empty() {
            return;
        }
        ui.add_space(6.0);
        let title = format!("Extras ({})", d.extras.len());
        let mut any_saved = false;
        egui::CollapsingHeader::new(section_title(&title))
            .id_salt(("extras", id))
            .show(ui, |ui| {
                for x in &d.extras {
                    any_saved |= x.downloaded;
                    ui.horizontal(|ui| {
                        let job = self.extra_jobs.get(&(id, x.id));
                        // Button (or progress) on the right, name filling the rest.
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            match job {
                                Some(&(done, total)) => {
                                    if ui
                                        .add(row_button(ic::icon(ic::XMARK)))
                                        .on_hover_text("Cancel")
                                        .clicked()
                                    {
                                        self.actions.push(Action::CancelExtra(id, x.id));
                                    }
                                    let frac = if total > 0 {
                                        done as f32 / total as f32
                                    } else {
                                        0.0
                                    };
                                    ui.add(
                                        egui::ProgressBar::new(frac.min(1.0))
                                            .desired_width(70.0)
                                            .desired_height(6.0)
                                            .fill(BUSY),
                                    );
                                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                                }
                                None => {
                                    let (glyph, hint) = if x.downloaded {
                                        (ic::CHECK_CIRCLE, "Saved. Click to download it again")
                                    } else {
                                        (ic::DOWNLOAD, "Download")
                                    };
                                    let color = if x.downloaded { INSTALLED } else { TEXT };
                                    if ui
                                        .add(row_button(ic::icon(glyph).color(color)))
                                        .on_hover_text(hint)
                                        .clicked()
                                    {
                                        self.actions.push(Action::DownloadExtra(id, x.id));
                                    }
                                }
                            }
                            ui.label(
                                RichText::new(fmt_bytes(x.size))
                                    .color(TEXT_FAINT)
                                    .size(11.0),
                            );
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(extra_name(&x.name)).color(TEXT),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                }
                ui.label(
                    RichText::new("Saved as GOG ships them, in Extras under your install folder.")
                        .color(TEXT_FAINT)
                        .size(11.0),
                );
                if any_saved
                    && ui
                        .button(ic::label(ic::FOLDER_OPEN, "Open extras folder"))
                        .clicked()
                {
                    self.actions.push(Action::OpenExtras(id));
                }
            });
    }

    fn detail_actions(&mut self, ui: &mut egui::Ui, g: &GameView) {
        let id = g.id;
        if g.running {
            if ui.add(accent_button(ic::STOP, "Stop", DANGER)).clicked() {
                self.actions.push(Action::Stop(id));
            }
            if let Some(step) = self.setup_notes.get(&id) {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    let what = match step {
                        SetupStep::CloudSaves => "Syncing cloud saves…",
                        SetupStep::Proton(_) => "Setting up Proton",
                    };
                    ui.label(RichText::new(what).color(BUSY));
                });
                if let SetupStep::Proton(progress) = step {
                    ui.label(
                        RichText::new("Downloads up to 1 GB, the first time and when there's a new version.\nThis can take a few minutes; other launches start right away.")
                            .color(TEXT_DIM)
                            .size(12.0),
                    );
                    ui.label(RichText::new(progress).color(TEXT_FAINT).size(11.0));
                }
            }
            return;
        }
        if let Some(inst) = &g.installed {
            if !inst.available {
                ui.horizontal_wrapped(|ui| {
                    ui.label(ic::icon(ic::WARNING).color(BUSY));
                    ui.label(RichText::new("Game folder not found").color(TEXT).strong());
                });
                ui.label(
                    RichText::new(format!(
                        "{}\nIf it's on another drive, check that the drive is connected and mounted.",
                        inst.path
                    ))
                    .color(TEXT_DIM)
                    .size(12.0),
                );
                ui.add_space(6.0);
                let armed = self
                    .uninstall_armed
                    .is_some_and(|(a, until)| a == id && Instant::now() < until);
                if armed {
                    if ui
                        .add(accent_button(
                            ic::TRASH,
                            "Confirm: remove from library",
                            DANGER,
                        ))
                        .clicked()
                    {
                        self.actions.push(Action::Uninstall(id));
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                } else if ui
                    .button(ic::label(ic::TRASH, "Remove from library"))
                    .on_hover_text("Forget this install. Nothing is deleted.")
                    .clicked()
                {
                    self.actions.push(Action::ArmUninstall(id));
                }
                return;
            }
            if let Some(job) = self.jobs.get(&id) {
                let doing = if self.adding_dlc.contains(&id) {
                    "Adding DLC".to_string()
                } else {
                    let to = inst
                        .update
                        .as_ref()
                        .filter(|u| {
                            inst.version.as_deref().map(str::trim) != Some(u.version.trim())
                        })
                        .map(|u| format!(" to {}", version_label(&u.version)))
                        .unwrap_or_default();
                    format!("Updating{to}")
                };
                ui.label(RichText::new(doing).color(BUSY).strong());
                progress_bar(ui, job, 8.0);
                ui.horizontal(|ui| {
                    job_numbers(ui, job);
                });
                // Past the download the game folder is being changed; the
                // core finishes that part (or undoes it) by itself.
                if matches!(
                    job.phase,
                    Phase::Queued | Phase::Preparing | Phase::Downloading
                ) && ui.add(accent_button(ic::XMARK, "Cancel", DANGER)).clicked()
                {
                    self.actions.push(Action::Cancel(id));
                }
                return;
            }
            if let Some(u) = &inst.update {
                update_banner(
                    ui,
                    inst.version.as_deref(),
                    u,
                    self.account.is_some(),
                    || {
                        self.actions.push(Action::Update(id));
                    },
                );
                ui.add_space(6.0);
            }
            let core = &self.core;
            let tasks = self
                .play_tasks
                .entry(id)
                .or_insert_with(|| core.play_tasks(id));
            let mut picked_task = None;
            ui.horizontal(|ui| {
                if ui.add(accent_button(ic::PLAY, "Play", PLAY)).clicked() {
                    self.actions.push(Action::Launch(id));
                }
                if tasks.len() > 1 {
                    ui.menu_button(ic::icon(ic::CHEVRON_DOWN), |ui| {
                        ui.label(RichText::new("Start…").color(TEXT_FAINT).size(12.0));
                        for t in tasks.iter() {
                            let label = if t.is_default {
                                format!("{} (Play)", t.name)
                            } else {
                                t.name.clone()
                            };
                            if ui.button(label).clicked() {
                                picked_task = Some(t.index);
                                ui.close();
                            }
                        }
                    })
                    .response
                    .on_hover_text("Other ways to start this game");
                }
                if ui
                    .button(ic::label(ic::FOLDER_OPEN, "Folder"))
                    .on_hover_text("Open the game folder")
                    .clicked()
                {
                    self.actions.push(Action::OpenFolder(id));
                }
                let armed = self
                    .uninstall_armed
                    .is_some_and(|(a, until)| a == id && Instant::now() < until);
                if armed {
                    if ui
                        .add(accent_button(ic::TRASH, "Confirm uninstall", DANGER))
                        .clicked()
                    {
                        self.actions.push(Action::Uninstall(id));
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                } else if ui.button(ic::label(ic::TRASH, "Uninstall")).clicked() {
                    self.actions.push(Action::ArmUninstall(id));
                }
            });
            if let Some(task) = picked_task {
                self.actions.push(Action::LaunchTask(id, task));
            }
            if let Some(reason) = self.launch_failures.get(&id) {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(ic::icon(ic::WARNING).color(DANGER));
                    ui.label(
                        RichText::new(format!("It closed right after starting: {reason}."))
                            .color(TEXT),
                    );
                });
                if ui.button("Open log").clicked() {
                    self.actions.push(Action::OpenLog(id));
                }
            }
            let is_dos = self
                .play_tasks
                .get(&id)
                .is_some_and(|t| t.iter().any(|t| t.dosbox));
            if inst.os == "windows" || is_dos {
                ui.add_space(6.0);
                egui::CollapsingHeader::new(section_title("Compatibility"))
                    .id_salt(("compat", id))
                    .show(ui, |ui| {
                        let mut o = inst.options;
                        if inst.os == "windows" {
                            let core = &self.core;
                            let used = self
                                .last_ran
                                .entry(id)
                                .or_insert_with(|| core.last_ran_with(id))
                                .clone();
                            let umu = self.caps.umu && self.settings.runner != Runner::Wine;
                            if let Some(choice) = proton_picker(
                                ui,
                                id,
                                umu,
                                &used,
                                &inst.proton,
                                &self.proton_builds,
                            ) {
                                self.actions.push(Action::SetProton(id, choice));
                            }
                            if umu
                                && ui
                                    .add(row_button(ic::label(
                                        ic::DOWNLOAD,
                                        "Download other Proton versions",
                                    )))
                                    .clicked()
                            {
                                self.actions.push(Action::ToggleSettings);
                            }
                            if is_dos {
                                ui.label(
                                    RichText::new("Play uses DOSBox Staging; the Proton settings are for the \"via Wine\" choices in the menu next to it.")
                                        .color(TEXT_FAINT)
                                        .size(11.0),
                                );
                            }
                            ui.add_space(4.0);
                            ui.checkbox(&mut o.bundled_wrappers, "Use the game's bundled DirectX wrapper")
                                .on_hover_text("Prefer DLLs like ddraw.dll that GOG ships next to the game over Wine's own. Fixes white screens in many old games.");
                            ui.checkbox(&mut o.wined3d, "Use WineD3D instead of DXVK")
                                .on_hover_text("Wine's OpenGL-based Direct3D. Slower, but some old games draw correctly only with it.");
                        }
                        if is_dos && dos_options(ui, id, &mut o) {
                                self.actions.push(Action::EditDosKeys(id));
}
                        ui.label(RichText::new("Applies from the next launch.").color(TEXT_FAINT).size(11.0));
                        if o != inst.options {
                            self.actions.push(Action::SetGameOptions(id, o));
                        }
                    });
            }
            if inst.os == "windows" {
                self.cloud_section(ui, id, inst.options);
            }
            if inst.os == "windows" && !self.caps.umu && !self.caps.wine {
                ui.label(
                    RichText::new("Windows game: install umu-launcher or wine to play it.")
                        .color(BUSY)
                        .size(12.0),
                );
            }
            return;
        }
        if let Some(job) = self.jobs.get(&id) {
            progress_bar(ui, job, 8.0);
            ui.horizontal(|ui| {
                job_numbers(ui, job);
            });
            if ui.add(accent_button(ic::XMARK, "Cancel", DANGER)).clicked() {
                self.actions.push(Action::Cancel(id));
            }
            return;
        }
        if self.account.is_none() {
            if ui
                .add(accent_button(ic::SIGN_IN, "Sign in to install", ACCENT))
                .clicked()
            {
                self.actions.push(Action::Login);
            }
            return;
        }
        match self.details.get(&id) {
            None | Some(DetailState::Loading) => {
                ui.add(egui::Spinner::new());
            }
            Some(DetailState::Failed(e)) => {
                ui.label(
                    RichText::new(format!("Couldn't load details: {e}"))
                        .color(DANGER)
                        .size(12.0),
                );
                if ui.button(ic::label(ic::REFRESH, "Retry")).clicked() {
                    self.details.remove(&id);
                    self.actions.push(Action::Select(id));
                }
            }
            Some(DetailState::Ready(d)) => {
                let usable: Vec<_> = d.installers.iter().filter(|i| i.usable).collect();
                if usable.is_empty() {
                    let win_only = d.installers.iter().any(|i| i.os == "windows");
                    let msg = if win_only && !self.caps.innoextract {
                        "This game is Windows-only. Install innoextract to unpack Windows installers."
                    } else {
                        "No installer for this game can be used on this system."
                    };
                    ui.label(RichText::new(msg).color(BUSY).size(12.0));
                    return;
                }
                let pick = self
                    .installer_pick
                    .entry(id)
                    .or_insert_with(|| usable[0].id.clone());
                let label = |i: &goggles_core::InstallerView| {
                    let os = if i.os == "linux" { "Linux" } else { "Windows" };
                    let ver = i
                        .version
                        .as_deref()
                        .map(|v| format!(" · {v}"))
                        .unwrap_or_default();
                    format!("{os} · {}{ver} · {}", i.language, fmt_bytes(i.size))
                };
                let current = usable
                    .iter()
                    .find(|i| &i.id == pick)
                    .copied()
                    .unwrap_or(usable[0]);
                ui.label(RichText::new("INSTALLER").color(TEXT_FAINT).size(11.0));
                egui::ComboBox::from_id_salt(("installer", id))
                    .width(ui.available_width())
                    .selected_text(label(current))
                    .show_ui(ui, |ui| {
                        for i in &usable {
                            ui.selectable_value(pick, i.id.clone(), label(i));
                        }
                    });
                let chosen = pick.clone();
                if ui
                    .add(accent_button(ic::DOWNLOAD, "Install", ACCENT))
                    .clicked()
                {
                    self.actions.push(Action::Install(id, Some(chosen)));
                }
                if current.os == "windows" && !self.caps.umu && !self.caps.wine {
                    ui.label(
                        RichText::new("No Linux build. This installs the Windows version; you'll need umu-launcher or wine to play.")
                            .color(BUSY)
                            .size(12.0),
                    );
                }
            }
        }
    }

    fn downloads_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_downloads;
        egui::Window::new("Downloads")
            .open(&mut open)
            .anchor(
                Align2::RIGHT_TOP,
                vec2(-14.0, crate::titlebar::HEIGHT + 60.0),
            )
            .resizable(false)
            .collapsible(false)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.set_width(360.0);
                if self.jobs.is_empty() {
                    ui.label(RichText::new("Nothing downloading.").color(TEXT_DIM));
                    return;
                }
                let mut ids: Vec<u64> = self.jobs.keys().copied().collect();
                ids.sort_unstable();
                for id in ids {
                    let Some(job) = self.jobs.get(&id) else {
                        continue;
                    };
                    let title = self
                        .game(id)
                        .map(|g| g.title.clone())
                        .unwrap_or_else(|| format!("Game {id}"));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(row_button(ic::icon(ic::XMARK)))
                                .on_hover_text("Cancel")
                                .clicked()
                            {
                                self.actions.push(Action::Cancel(id));
                            }
                        });
                    });
                    progress_bar(ui, job, 6.0);
                    ui.horizontal(|ui| job_numbers(ui, job));
                    ui.add_space(6.0);
                }
            });
        if !open {
            self.show_downloads = false;
        }
    }

    fn settings_modal(&mut self, ctx: &egui::Context) {
        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.horizontal(|ui| {
                ui.label(ic::styled(ic::GEAR, "Settings", 18.0, TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button(ic::icon(ic::XMARK))
                        .on_hover_text("Close (Esc)")
                        .clicked()
                    {
                        self.actions.push(Action::ToggleSettings);
                    }
                });
            });
            ui.add_space(6.0);
            let st = self.settings.clone();

            ui.label(RichText::new("INSTALL FOLDER").color(TEXT_FAINT).size(11.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(st.install_root.display().to_string())
                        .monospace()
                        .color(TEXT_DIM),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Change…").clicked() {
                        self.actions.push(Action::ChooseRoot);
                    }
                });
            });
            ui.separator();

            egui::Grid::new("settings-grid")
                .num_columns(2)
                .spacing(vec2(24.0, 12.0))
                .show(ui, |ui| {
                    ui.label("Preferred language");
                    let mut lang = st.language.clone();
                    egui::ComboBox::from_id_salt("lang")
                        .selected_text(lang_name(&lang))
                        .show_ui(ui, |ui| {
                            for (code, name) in LANGS {
                                ui.selectable_value(&mut lang, (*code).to_owned(), *name);
                            }
                        });
                    if lang != st.language {
                        self.actions.push(Action::Patch(SettingsPatch {
                            language: Some(lang),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("Parallel file downloads");
                    let mut pf = st.parallel_files;
                    ui.add(egui::Slider::new(&mut pf, 1..=8));
                    if pf != st.parallel_files {
                        self.actions.push(Action::Patch(SettingsPatch {
                            parallel_files: Some(pf),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("Games at once")
                        .on_hover_text("How many games download and install at the same time");
                    let mut pg = st.parallel_games;
                    ui.add(egui::Slider::new(&mut pg, 1..=4));
                    if pg != st.parallel_games {
                        self.actions.push(Action::Patch(SettingsPatch {
                            parallel_games: Some(pg),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("Keep installers");
                    let mut keep = st.keep_installers;
                    if ui.checkbox(&mut keep, "Leave downloads on disk").changed() {
                        self.actions.push(Action::Patch(SettingsPatch {
                            keep_installers: Some(keep),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("ProtonDB ratings")
                        .on_hover_text("For games without a Linux version, Goggles asks protondb.com how well the Steam version runs with Proton. ProtonDB sees which of those games you open (one request a day per game, no cookies).");
                    let mut pdb = st.protondb;
                    if ui.checkbox(&mut pdb, "Show for Windows-only games").changed() {
                        if !pdb {
                            self.protondb.clear();
                        }
                        self.actions.push(Action::Patch(SettingsPatch {
                            protondb: Some(pdb),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("When closed").on_hover_text(
                        "Goggles stays in the system tray: downloads and cloud saves carry on, and a click on the icon opens it again. Quit from the account menu, the icon's menu or with Ctrl+Q. On desktops without a tray, closing always quits.",
                    );
                    let mut keep = st.close_to_tray;
                    if ui.checkbox(&mut keep, "Keep running in the tray").changed() {
                        self.actions.push(Action::Patch(SettingsPatch {
                            close_to_tray: Some(keep),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("Goggles updates").on_hover_text(
                        "Asks GitHub once a day whether there's a newer Goggles. Nothing is installed until you say so.",
                    );
                    ui.horizontal(|ui| {
                        let mut check = st.check_updates;
                        if ui.checkbox(&mut check, "Look for new versions").changed() {
                            self.actions.push(Action::Patch(SettingsPatch {
                                check_updates: Some(check),
                                ..Default::default()
                            }));
                        }
                        let now = ui.add_enabled(!self.updater.checking(), row_button("Check now"));
                        if now.clicked() {
                            self.actions.push(Action::Updater(updater::Choice::CheckNow));
                        }
                    });
                    ui.end_row();

                    ui.label("Require checksums");
                    let mut req = st.require_checksums;
                    if ui
                        .checkbox(&mut req, "Refuse files without a GOG MD5")
                        .changed()
                    {
                        self.actions.push(Action::Patch(SettingsPatch {
                            require_checksums: Some(req),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();

                    ui.label("Windows games run with");
                    let mut runner = st.runner;
                    egui::ComboBox::from_id_salt("runner")
                        .selected_text(runner_name(runner))
                        .show_ui(ui, |ui| {
                            for r in [Runner::Auto, Runner::Umu, Runner::Wine] {
                                ui.selectable_value(&mut runner, r, runner_name(r));
                            }
                        });
                    if runner != st.runner {
                        self.actions.push(Action::Patch(SettingsPatch {
                            runner: Some(runner),
                            ..Default::default()
                        }));
                    }
                    ui.end_row();
                });

            ui.horizontal(|ui| {
                for (name, found) in [
                    ("innoextract", self.caps.innoextract),
                    ("umu-run", self.caps.umu),
                    ("wine", self.caps.wine),
                ] {
                    let (icon, color) = if found {
                        (ic::CHECK_CIRCLE, INSTALLED)
                    } else {
                        (ic::XMARK, TEXT_FAINT)
                    };
                    ui.label(ic::icon(icon).color(color).size(12.0));
                    ui.label(RichText::new(name).color(TEXT_DIM).size(12.0));
                    ui.add_space(10.0);
                }
            });
            if self.caps.umu {
                ui.separator();
                self.proton_settings(ui);
            }
        });
        if modal.should_close() {
            self.show_settings = false;
        }
    }

    /// Settings: installed Proton builds, and GE-Proton releases to download.
    fn proton_settings(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("PROTON VERSIONS")
                .color(TEXT_FAINT)
                .size(11.0),
        );
        ui.label(
            RichText::new(
                "Pick one per game under Compatibility. umu keeps UMU-Proton up to date by itself.",
            )
            .color(TEXT_DIM)
            .size(12.0),
        );
        ui.add_space(4.0);
        if self.proton_builds.is_empty() {
            ui.label(
                RichText::new(
                    "None yet: umu downloads UMU-Proton the first time a Windows game starts.",
                )
                .color(TEXT_FAINT)
                .size(12.0),
            );
        }
        for b in &self.proton_builds {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&b.name).monospace().color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if b.downloaded_here {
                        if ui
                            .add(row_button(ic::label(ic::TRASH, "Remove")))
                            .on_hover_text("Delete this build. Games set to it go back to the default.")
                            .clicked()
                        {
                            self.actions.push(Action::RemoveProton(b.name.clone()));
                        }
                    } else {
                        ui.label(RichText::new("managed by umu").color(TEXT_FAINT).size(11.0))
                            .on_hover_text("Downloaded by umu-launcher (or another tool); Goggles leaves it alone.");
                    }
                });
            });
        }
        ui.add_space(6.0);
        match &self.ge_releases {
            GeList::NotLoaded => {
                if ui
                    .button(ic::label(ic::DOWNLOAD, "Get GE-Proton versions…"))
                    .on_hover_text("List recent GE-Proton releases from GitHub")
                    .clicked()
                {
                    self.actions.push(Action::LoadGeReleases);
                }
            }
            GeList::Loading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new("Asking GitHub…").color(TEXT_DIM));
                });
            }
            GeList::Failed(e) => {
                ui.label(
                    RichText::new(format!("Couldn't list GE-Proton releases: {e}"))
                        .color(DANGER)
                        .size(12.0),
                );
                if ui.button("Try again").clicked() {
                    self.actions.push(Action::LoadGeReleases);
                }
            }
            GeList::Ready(list) => {
                egui::ScrollArea::vertical()
                    .id_salt("ge-releases")
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for rel in list {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&rel.tag).monospace().color(TEXT));
                                ui.label(
                                    RichText::new(format!("{} · {}", rel.published, fmt_bytes(rel.size)))
                                        .color(TEXT_FAINT)
                                        .size(11.0),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let Some((done, total, _)) = self.proton_jobs.get(&rel.folder) {
                                        if ui.add(row_button(ic::icon(ic::XMARK))).on_hover_text("Cancel").clicked() {
                                            self.actions.push(Action::CancelProton(rel.folder.clone()));
                                        }
                                        let f = (*done as f64 / (*total).max(1) as f64) as f32;
                                        ui.add(
                                            egui::ProgressBar::new(f)
                                                .desired_width(110.0)
                                                .text(if *done >= *total { "Unpacking…".to_string() } else { format!("{:.0}%", f * 100.0) }),
                                        );
                                    } else if self.proton_builds.iter().any(|b| b.name == rel.folder) {
                                        ui.label(ic::styled(ic::CHECK_CIRCLE, "Installed", 12.0, INSTALLED));
                                    } else if ui
                                        .add(row_button(ic::label(ic::DOWNLOAD, "Download")))
                                        .on_hover_text("Checked against GE's SHA-512 and GitHub's SHA-256 before it's unpacked")
                                        .clicked()
                                    {
                                        self.actions.push(Action::DownloadProton(rel.clone()));
                                    }
                                });
                            });
                        }
                    });
            }
        }
    }

    fn login_modal(&mut self, ctx: &egui::Context) {
        let Login::Waiting { mode, paste, busy } = &mut self.login else {
            return;
        };
        let busy = *busy;
        let mut actions = Vec::new();
        egui::Modal::new(egui::Id::unique("login")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(ic::styled(ic::SIGN_IN, "Sign in to GOG", 18.0, TEXT));
            ui.add_space(6.0);
            if busy {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new("Signing in…").color(TEXT_DIM));
                });
                return;
            }
            match mode {
                LoginMode::Window { .. } => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.label(
                            RichText::new("Finish signing in in the GOG window…").color(TEXT_DIM),
                        );
                    });
                }
                LoginMode::WindowClosed => {
                    ui.label(RichText::new("The sign-in window was closed.").color(TEXT_DIM));
                    ui.add_space(6.0);
                    if ui
                        .add(accent_button(
                            ic::SIGN_IN,
                            "Open sign-in window again",
                            ACCENT,
                        ))
                        .clicked()
                    {
                        actions.push(Action::Login);
                    }
                }
                LoginMode::Browser { .. } => {
                    ui.label(
                        RichText::new("GOG's sign-in page is open in your browser.").color(TEXT),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "1. Sign in there.\n\
                             2. You'll land on a blank GOG page. Copy its address\n    \
                             (Ctrl+L, then Ctrl+C) and Goggles takes it from there.",
                        )
                        .color(TEXT_DIM),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(
                            RichText::new("Waiting for the copied address…")
                                .color(TEXT_FAINT)
                                .size(12.0),
                        );
                    });
                    ui.add_space(10.0);
                    // Fallback: paste by hand. Focused by default so Ctrl+V just
                    // works; a valid address submits itself, no button needed.
                    let edit = ui.add(
                        egui::TextEdit::singleline(paste)
                            .hint_text("…or paste the address here")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.memory(|m| m.focused().is_none()) {
                        edit.request_focus();
                    }
                    let submit = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if (edit.changed() && clipboard_watch::login_url(paste).is_some())
                        || (submit && !paste.trim().is_empty())
                    {
                        actions.push(Action::LoginPaste);
                    }
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let label = if matches!(mode, LoginMode::Browser { .. }) {
                    "Open sign-in page again"
                } else {
                    "Use my web browser instead"
                };
                if ui.button(label).clicked() {
                    actions.push(Action::LoginBrowser);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::LoginCancel);
                    }
                });
            });
        });
        self.actions.extend(actions);
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -18.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let fill = if t.error {
                        Color32::from_rgb(0x4a, 0x1f, 0x22)
                    } else {
                        CARD_HOVER
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .stroke(Stroke::new(1.0, Color32::from_white_alpha(18)))
                        .show(ui, |ui| {
                            ui.set_max_width(560.0);
                            ui.horizontal(|ui| {
                                let (icon, color) = if t.error {
                                    (ic::WARNING, DANGER)
                                } else {
                                    (ic::CHECK_CIRCLE, INSTALLED)
                                };
                                ui.label(ic::icon(icon).color(color));
                                ui.label(&t.text);
                            });
                        });
                }
            });
        if let Some(next) = self.toasts.iter().map(|t| t.until).min() {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        if self.dos_keys.is_some() {
            return; // Keys are what it's about there.
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::Q)) {
            self.close_window(ctx, AfterClose::Quit);
        }
        let (find, refresh, esc, slash) = ctx.input(|i| {
            let cmd = i.modifiers.command;
            (
                cmd && i.key_pressed(Key::F),
                cmd && i.key_pressed(Key::R),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::Slash),
            )
        });
        let search_id = egui::Id::unique("search");
        let typing = ctx.memory(|m| m.focused().is_some());
        if find || (slash && !typing) {
            ctx.memory_mut(|m| m.request_focus(search_id));
        }
        if refresh {
            self.actions.push(Action::Refresh);
        }
        if esc {
            if self.show_settings {
                self.show_settings = false;
            } else if self.show_downloads {
                self.show_downloads = false;
            } else if ctx.memory(|m| m.has_focus(search_id)) {
                self.query.clear();
                ctx.memory_mut(|m| m.surrender_focus(search_id));
            } else if self.filter == Filter::Wishlist {
                self.store_selected = None;
            } else if self.selected.is_some() {
                self.selected = None;
            }
        }
    }
}

/// One window onto the app, which outlives it.
pub struct Window<'a>(pub &'a mut GogglesApp);

impl eframe::App for Window<'_> {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        crate::titlebar::release_pointer(ctx, input);
    }
    /// Also runs while the window is minimized or covered.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.0.drain_messages();
        self.0.window_commands(ctx);
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.frame(ui);
    }
}

/// winit's own rule for which display server it uses.
fn on_wayland() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()))
}

impl GogglesApp {
    fn frame(&mut self, ui: &mut egui::Ui) {
        self.frame_no += 1;
        let ctx = ui.ctx().clone();
        self.remember_window(&ctx);
        self.check_purchases_on_focus(&ctx);
        self.keyboard(&ctx);

        crate::titlebar::reserve(ui);
        self.top_bar(ui);
        let wishlist = self.filter == Filter::Wishlist;
        if wishlist {
            self.store_panel(ui);
        } else {
            self.details_panel(ui);
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::same(18)),
            )
            .show(ui, |ui| {
                if wishlist {
                    self.wishlist_view(ui);
                } else {
                    self.grid(ui);
                }
            });

        if self.show_downloads {
            self.downloads_window(&ctx);
        }
        if self.show_settings {
            self.settings_modal(&ctx);
        }
        self.login_modal(&ctx);
        self.conflict_modal(&ctx);
        if let Some(editor) = &mut self.dos_keys
            && let Some(done) = editor.show(&ctx)
        {
            self.actions.push(Action::DosKeysDone(editor.id, done));
        }
        let blocker = self.restart_blocker();
        if let Some(c) = self.updater.dialog(&ctx, blocker) {
            self.actions.push(Action::Updater(c));
        }
        self.toasts(&ctx);
        crate::titlebar::show(&ctx, |ui| {
            if let Some(c) = self.updater.button(ui) {
                self.actions.push(Action::Updater(c));
            }
        });

        self.apply_actions();
        self.evict_covers();
        if !self.jobs.is_empty() {
            // Progress arrives as events; this only keeps ETA text fresh.
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

// ---- background helpers --------------------------------------------------

async fn core_session(core: &Goggles) -> Result<Option<Account>, String> {
    if core.is_signed_in().await || core.restore_session().await.map_err(s)? {
        return core.account().await.map(Some).map_err(s);
    }
    Ok(None)
}

/// `goggles-login`, looked up only next to our own binary (never on `PATH`),
/// so nothing else can pose as the sign-in window.
fn login_window_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join(if cfg!(windows) {
        "goggles-login.exe"
    } else {
        "goggles-login"
    });
    path.is_file().then_some(path)
}

/// Run the sign-in window and wait for the redirect URL it prints.
/// `Ok(None)` means the user closed the window; `Err` means it couldn't run.
async fn run_login_window(
    exe: std::path::PathBuf,
    kill: tokio::sync::oneshot::Receiver<()>,
) -> Result<Option<String>, String> {
    use tokio::io::AsyncBufReadExt;
    let mut child = tokio::process::Command::new(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(s)?;
    let stdout = child.stdout.take().ok_or("no stdout from sign-in window")?;
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    tokio::select! {
        line = lines.next_line() => {
            let line = line.map_err(s)?;
            let status = child.wait().await.map_err(s)?;
            match line {
                Some(l) if l.len() <= 8192 => Ok(Some(l)),
                Some(_) => Err("unexpected output from sign-in window".into()),
                None if status.code() == Some(2) => Ok(None),
                None => Err(format!("sign-in window exited with {status}")),
            }
        }
        // Dialog cancelled (sender dropped): `kill_on_drop` closes the window.
        _ = kill => Ok(None),
    }
}

async fn login_from_url(core: &Goggles, raw: &str) -> Result<Account, String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| "That isn't a valid address.".to_string())?;
    let code = auth::extract_code(&url)
        .ok_or_else(|| "That address doesn't contain a GOG sign-in code. Copy the full address of the page you land on after signing in.".to_string())?;
    core.login_with_code(&code).await.map_err(s)
}

/// GOG's purple, from the primary buttons of gog.com's dark theme.
/// Heading of a collapsible section in the details panel.
/// "Synced 5 minutes ago" and friends.
fn synced_ago(last: Option<u64>) -> String {
    let Some(last) = last else {
        return "Not synced yet".into();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let ago = now.saturating_sub(last);
    let (n, unit) = match ago {
        0..60 => return "Synced just now".into(),
        60..3600 => (ago / 60, "minute"),
        3600..86_400 => (ago / 3600, "hour"),
        _ => (ago / 86_400, "day"),
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("Synced {n} {unit}{plural} ago")
}

/// What a sync moved, for a toast; `None` when nothing moved.
fn saves_moved(uploaded: usize, downloaded: usize) -> Option<String> {
    let n = |k: usize| {
        if k == 1 {
            "1 save".to_owned()
        } else {
            format!("{k} saves")
        }
    };
    match (uploaded, downloaded) {
        (0, 0) => None,
        (u, 0) => Some(format!("{} sent to the cloud", n(u))),
        (0, d) => Some(format!("{} brought from the cloud", n(d))),
        (u, d) => Some(format!(
            "{} sent to the cloud, {} brought from it",
            n(u),
            n(d)
        )),
    }
}

/// A cloud file name without its folder: `saves/slot1.sav` → `slot1.sav`.
fn save_name(name: &str) -> String {
    name.split_once('/')
        .map_or(name, |(_, rest)| rest)
        .to_owned()
}

fn section_title(text: &str) -> RichText {
    RichText::new(text).color(TEXT).size(15.0).strong()
}

/// The side panels' margins: narrower on the right, where the scroll bar
/// goes; `panel_scroll` pads the content to match the left.
const PANEL_MARGIN: egui::Margin = egui::Margin {
    left: 16,
    right: 4,
    top: 16,
    bottom: 0,
};

/// Scrolls a side panel's content when it's taller than the window. Each
/// game (`id`) keeps its own position.
fn panel_scroll(ui: &mut egui::Ui, id: u64, add: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(("side-panel", id))
        .auto_shrink(false)
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin {
                    right: 12,
                    bottom: 16,
                    ..Default::default()
                })
                .show(ui, add);
        });
}

/// A compact button for list rows (extras, Proton builds, downloads):
/// smaller than the main actions but with room around its icon.
pub fn row_button<'a>(content: impl Into<egui::WidgetText>) -> egui::Button<'a> {
    egui::Button::new(content).min_size(vec2(30.0, 26.0))
}

/// GOG names extras in lower case ("comic book"); capitalize the first
/// letter for display.
fn extra_name(name: &str) -> String {
    let name = name.trim();
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => "Extra".into(),
    }
}

/// A GOG version string for display: "v1.2", but some versions already
/// start with a "v" ("v1.1.6.02"), and some are words or build tags.
fn version_label(v: &str) -> String {
    let v = v.trim();
    if v.starts_with(|c: char| c.is_ascii_digit()) {
        format!("v{v}")
    } else {
        v.to_owned()
    }
}

/// "Update available" box above Play: old → new version, size, button.
fn update_banner(
    ui: &mut egui::Ui,
    current: Option<&str>,
    update: &goggles_core::GameUpdate,
    signed_in: bool,
    on_update: impl FnOnce(),
) {
    egui::Frame::new()
        .fill(ACCENT.gamma_multiply(0.12))
        .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.5)))
        .corner_radius(6)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(ic::styled(ic::CIRCLE_UP, "Update available", 14.0, ACCENT));
            // The arrow is an icon-font glyph: the text font has no "→", and
            // the icon font only applies to text set in its own family.
            let text = |job: &mut LayoutJob, t: &str, gap: f32, family: egui::FontFamily| {
                job.append(
                    t,
                    gap,
                    egui::TextFormat {
                        font_id: FontId::new(12.0, family),
                        color: TEXT_DIM,
                        valign: Align::Center,
                        ..Default::default()
                    },
                );
            };
            let mut line = LayoutJob::default();
            if let Some(v) = current {
                text(
                    &mut line,
                    &version_label(v),
                    0.0,
                    egui::FontFamily::Proportional,
                );
                text(&mut line, ic::ARROW_RIGHT, 6.0, ic::family());
            }
            let game_changes = current.is_none_or(|v| v.trim() != update.version.trim());
            if game_changes {
                text(
                    &mut line,
                    &format!(
                        "{} · {} download",
                        version_label(&update.version),
                        fmt_bytes(update.size)
                    ),
                    if current.is_some() { 6.0 } else { 0.0 },
                    egui::FontFamily::Proportional,
                );
                ui.label(line);
            }
            if !update.dlcs.is_empty() {
                let what = format!("DLC: {}", update.dlcs.join(", "));
                let t = if game_changes {
                    what
                } else {
                    format!("{what} · {} download", fmt_bytes(update.size))
                };
                ui.label(RichText::new(t).color(TEXT_DIM).size(12.0));
            }
            ui.add_space(4.0);
            let button = ui.add_enabled(signed_in, accent_button(ic::DOWNLOAD, "Update", ACCENT));
            let button = if signed_in {
                button.on_hover_text("Saves and settings in the game folder are kept")
            } else {
                button.on_disabled_hover_text("Sign in to update")
            };
            if button.clicked() {
                on_update();
            }
        });
}

const GOG_PURPLE: Color32 = Color32::from_rgb(0xa5, 0x24, 0xab);
const GOG_PURPLE_HOVER: Color32 = Color32::from_rgb(0xb3, 0x60, 0xc4);

/// "Store" with an external-link mark, in GOG's purple.
fn store_button(ui: &mut egui::Ui) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = GOG_PURPLE;
        w.hovered.weak_bg_fill = GOG_PURPLE_HOVER;
        w.active.weak_bg_fill = GOG_PURPLE_HOVER;
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            v.bg_stroke = egui::Stroke::NONE;
        }
        ui.button(ic::trailing("Store", ic::EXTERNAL_LINK, Color32::WHITE))
    })
    .inner
}

/// A red counter on the top-right corner of `rect`, like a cart badge.
fn count_badge(ui: &egui::Ui, rect: egui::Rect, n: usize) {
    let text = if n > 99 {
        "99+".to_string()
    } else {
        n.to_string()
    };
    let font = FontId::proportional(10.5);
    let galley = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
    let h = 16.0;
    let w = (galley.size().x + 8.0).max(h);
    let badge =
        egui::Rect::from_center_size(rect.right_top() + egui::vec2(-3.0, 3.0), egui::vec2(w, h));
    let p = ui.painter();
    // A ring in the bar's colour keeps it apart from the button behind it.
    p.rect_filled(badge.expand(1.5), h, PANEL);
    p.rect_filled(badge, h, DANGER);
    p.galley(badge.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// GOG's store front. New purchases show up on the next library refresh.
const STORE_URL: &str = "https://www.gog.com/";
/// How long purchases are looked out for after a store page was opened.
const STORE_WATCH: Duration = Duration::from_secs(15 * 60);

/// Open a path or URL with the desktop's handler. No shell is involved.
fn open_external(target: &std::ffi::OsStr, toasts: &mut Vec<Toast>) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    let result = launch::which(opener)
        .ok_or_else(|| format!("{opener} not found"))
        .and_then(|p| {
            std::process::Command::new(p)
                .arg(target)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|mut child| {
                    // Reap it when it exits (xdg-open returns quickly), so no
                    // zombie process is left behind.
                    std::thread::spawn(move || child.wait());
                })
                .map_err(s)
        });
    if let Err(e) = result {
        toasts.push(Toast {
            text: format!("Couldn't open: {e}"),
            error: true,
            until: Instant::now() + Duration::from_secs(6),
        });
    }
}

/// Decode and downscale a cover off the UI thread.
fn decode_cover(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > 400 {
        img.thumbnail(400, 400)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        &rgba,
    ))
}

// ---- drawing helpers -----------------------------------------------------

fn card_size(w: f32) -> Vec2 {
    vec2(w, 12.0 + (w - 12.0) * COVER_ASPECT + 48.0)
}

fn game_card(
    ui: &mut egui::Ui,
    w: f32,
    g: &GameView,
    cover: Option<&TextureHandle>,
    job: Option<&JobProgress>,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(card_size(w), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hovered = resp.hovered();
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        10,
        if hovered || selected {
            CARD_HOVER
        } else {
            CARD
        },
    );
    if selected {
        painter.rect_stroke(rect, 10, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
    }

    let cover_rect = Rect::from_min_size(
        rect.min + vec2(6.0, 6.0),
        vec2(w - 12.0, (w - 12.0) * COVER_ASPECT),
    );
    match cover {
        Some(tex) => paint_texture(ui, tex, cover_rect, 7),
        None => paint_placeholder(ui, cover_rect, &g.title, 7),
    }
    let painter = ui.painter();
    if let Some(job) = job {
        let bar = Rect::from_min_max(
            cover_rect.left_bottom() - vec2(0.0, 5.0),
            cover_rect.right_bottom(),
        );
        painter.rect_filled(bar, 0, Color32::from_black_alpha(160));
        let frac = job_fraction(job, ui.input(|i| i.time));
        let (a, b) = frac;
        let fill = Rect::from_min_max(
            egui::pos2(bar.left() + bar.width() * a, bar.top()),
            egui::pos2(bar.left() + bar.width() * b, bar.bottom()),
        );
        painter.rect_filled(fill, 0, BUSY);
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }

    let row_y = cover_rect.bottom() + 24.0;
    let dot = if g.running {
        Some(RUNNING)
    } else if job.is_some() {
        Some(BUSY)
    } else {
        g.installed.as_ref().map(|inst| {
            if inst.available {
                INSTALLED
            } else {
                TEXT_FAINT
            }
        })
    };
    let mut x = rect.left() + 12.0;
    if let Some(c) = dot {
        painter.circle_filled(egui::pos2(x + 3.0, row_y), 4.5, c);
        x += 16.0;
    }
    // One section per glyph, spaced with layout gaps: the icon font has no
    // space character, so a literal " " would render as a missing-glyph box.
    let mut plat_job = LayoutJob::default();
    let has_update = job.is_none() && g.installed.as_ref().is_some_and(|i| i.update.is_some());
    if has_update {
        plat_job.append(
            ic::CIRCLE_UP,
            0.0,
            egui::TextFormat {
                font_id: FontId::new(16.0, ic::family()),
                color: ACCENT,
                valign: Align::Center,
                ..Default::default()
            },
        );
    }
    for (i, (glyph, _)) in platforms(g).into_iter().enumerate() {
        plat_job.append(
            glyph,
            if i == 0 && !has_update { 0.0 } else { 10.0 },
            egui::TextFormat {
                font_id: FontId::new(16.0, ic::family()),
                color: TEXT_DIM,
                valign: Align::Center,
                ..Default::default()
            },
        );
    }
    let plat = painter.layout_job(plat_job);
    let plat_x = rect.right() - 12.0 - plat.size().x;
    painter.galley(
        egui::pos2(plat_x, row_y - plat.size().y / 2.0),
        plat,
        TEXT_DIM,
    );

    let mut job_text =
        LayoutJob::simple_singleline(g.title.clone(), FontId::proportional(16.0), TEXT);
    job_text.wrap = TextWrapping::truncate_at_width((plat_x - 12.0 - x).max(10.0));
    let title = painter.layout_job(job_text);
    // The full title only when it didn't fit.
    let cut = title.elided;
    painter.galley(egui::pos2(x, row_y - title.size().y / 2.0), title, TEXT);

    let resp = if hovered {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    if cut {
        resp.on_hover_text_at_pointer(&g.title)
    } else {
        resp
    }
}

/// ProtonDB's own tier colours: (fill, text).
fn tier_colors(tier: &str) -> (Color32, Color32) {
    let dark = Color32::from_rgb(0x12, 0x14, 0x18);
    match tier {
        "platinum" => (Color32::from_rgb(0xb4, 0xc7, 0xdc), dark),
        "gold" => (Color32::from_rgb(0xcf, 0xb5, 0x3b), dark),
        "silver" => (Color32::from_rgb(0xa6, 0xa6, 0xa6), dark),
        "bronze" => (Color32::from_rgb(0xcd, 0x7f, 0x32), dark),
        "borked" => (Color32::from_rgb(0xd9, 0x3b, 0x3b), Color32::WHITE),
        _ => (CARD_HOVER, TEXT_DIM),
    }
}

/// A price, with its sale badge: "-50%  $7.49".
fn price_label(ui: &mut egui::Ui, p: &goggles_core::store::Price) {
    // Right-to-left layout: the price first, then the badge before it.
    let text = if p.free {
        "Free".to_string()
    } else {
        p.now.clone()
    };
    let r = ui.label(RichText::new(text).strong());
    if let Some(d) = p.discount {
        let r2 = sale_badge(ui, d);
        let was = format!("Was {}", p.base);
        r.on_hover_text(&was);
        r2.on_hover_text(was);
    }
}

fn sale_badge(ui: &mut egui::Ui, discount: u8) -> egui::Response {
    egui::Frame::new()
        .fill(SALE)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("-{discount}%"))
                    .color(Color32::WHITE)
                    .strong(),
            )
        })
        .response
}

fn wish_card_size(w: f32) -> Vec2 {
    vec2(w, 12.0 + (w - 12.0) * COVER_ASPECT + 70.0)
}

/// A wishlist game: cover, title, platforms and price. Returns the card,
/// its heart (remove) button, and whether it was on screen.
fn wish_card(
    ui: &mut egui::Ui,
    w: f32,
    it: &StoreItem,
    cover: Option<&TextureHandle>,
    busy: bool,
    selected: bool,
) -> (egui::Response, egui::Response, bool) {
    let (rect, resp) = ui.allocate_exact_size(wish_card_size(w), Sense::click());
    let cover_rect = Rect::from_min_size(
        rect.min + vec2(6.0, 6.0),
        vec2(w - 12.0, (w - 12.0) * COVER_ASPECT),
    );
    let heart_rect =
        Rect::from_center_size(cover_rect.right_top() + vec2(-20.0, 20.0), vec2(30.0, 30.0));
    let heart = ui.interact(
        heart_rect,
        egui::Id::unique(("wish-heart", it.id)),
        Sense::click(),
    );
    let shown = ui.is_rect_visible(rect);
    if !shown {
        return (resp, heart, false);
    }
    let hovered = resp.hovered() || heart.hovered();
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        10,
        if hovered || selected {
            CARD_HOVER
        } else {
            CARD
        },
    );
    if selected {
        painter.rect_stroke(rect, 10, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
    }
    match cover {
        Some(tex) => paint_texture(ui, tex, cover_rect, 7),
        None => paint_placeholder(ui, cover_rect, &it.title, 7),
    }
    let painter = ui.painter();

    // Heart: always shown, so the list reads as a wishlist at a glance.
    let bg = if heart.hovered() { 200 } else { 140 };
    painter.circle_filled(heart_rect.center(), 15.0, Color32::from_black_alpha(bg));
    let glyph = painter.layout_no_wrap(
        ic::HEART.into(),
        FontId::new(15.0, ic::family()),
        if busy { TEXT_FAINT } else { WISH },
    );
    painter.galley(heart_rect.center() - glyph.size() / 2.0, glyph, WISH);

    // Line 1: title.
    let x = rect.left() + 12.0;
    let line1 = cover_rect.bottom() + 20.0;
    let mut title =
        LayoutJob::simple_singleline(it.title.clone(), FontId::proportional(16.0), TEXT);
    title.wrap = TextWrapping::truncate_at_width(w - 24.0);
    let title = painter.layout_job(title);
    // The tooltip carries what the card can't: a cut-off title, the old price.
    let mut tip = Vec::new();
    if title.elided {
        tip.push(it.title.clone());
    }
    painter.galley(egui::pos2(x, line1 - title.size().y / 2.0), title, TEXT);

    // Line 2: platforms left, price right.
    let line2 = line1 + 28.0;
    let mut plat = LayoutJob::default();
    for (i, (glyph, _)) in platforms_of(&it.platforms).into_iter().enumerate() {
        plat.append(
            glyph,
            if i == 0 { 0.0 } else { 10.0 },
            egui::TextFormat {
                font_id: FontId::new(15.0, ic::family()),
                color: TEXT_DIM,
                valign: Align::Center,
                ..Default::default()
            },
        );
    }
    let plat = painter.layout_job(plat);
    painter.galley(egui::pos2(x, line2 - plat.size().y / 2.0), plat, TEXT_DIM);

    if let Some(p) = &it.price {
        let now = if p.free {
            "Free".to_string()
        } else {
            p.now.clone()
        };
        let price = painter.layout_no_wrap(now, FontId::proportional(15.0), TEXT);
        let mut right = rect.right() - 12.0 - price.size().x;
        painter.galley(egui::pos2(right, line2 - price.size().y / 2.0), price, TEXT);
        if let Some(d) = p.discount {
            let badge = painter.layout_no_wrap(
                format!("-{d}%"),
                FontId::proportional(13.0),
                Color32::WHITE,
            );
            let size = badge.size() + vec2(10.0, 4.0);
            right -= 8.0 + size.x;
            let r = Rect::from_min_size(egui::pos2(right, line2 - size.y / 2.0), size);
            painter.rect_filled(r, 4, SALE);
            painter.galley(r.center() - badge.size() / 2.0, badge, Color32::WHITE);
            tip.push(format!("{} (was {})", p.now, p.base));
        }
    }
    let heart = heart.on_hover_text("Remove from wishlist");
    let resp = if resp.hovered() {
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if tip.is_empty() {
            resp
        } else {
            resp.on_hover_text_at_pointer(tip.join("\n"))
        }
    } else {
        resp
    };
    (resp, heart, true)
}

/// The Goggles mark: two lit lenses joined by a bridge. Drawn, not a font
/// glyph, so it matches the app icon and stays crisp at any scale.
pub fn brand_mark(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(30.0, 16.0), Sense::hover());
    let p = ui.painter();
    for cx in [rect.left() + 7.5, rect.right() - 7.5] {
        let c = egui::pos2(cx, rect.center().y);
        p.circle(
            c,
            6.5,
            RUNNING.gamma_multiply(0.35),
            Stroke::new(1.5, RUNNING),
        );
    }
    p.line_segment(
        [
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::pos2(rect.right() - 14.0, rect.center().y),
        ],
        Stroke::new(1.5, RUNNING),
    );
}

fn paint_texture(ui: &egui::Ui, tex: &TextureHandle, rect: Rect, radius: u8) {
    egui::Image::from_texture(egui::load::SizedTexture::from_handle(tex))
        .corner_radius(CornerRadius::same(radius))
        .paint_at(ui, rect);
}

fn paint_placeholder(ui: &egui::Ui, rect: Rect, title: &str, radius: u8) {
    let p = ui.painter();
    p.rect_filled(rect, radius, SUNKEN);
    let initials: String = title
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials,
        FontId::proportional(28.0),
        Color32::from_white_alpha(28),
    );
}

/// Fill range of a progress bar: determinate while downloading, a sliding
/// segment while preparing/installing.
fn job_fraction(job: &JobProgress, time: f64) -> (f32, f32) {
    let determinate = job.phase == Phase::Downloading && job.total > 0;
    if determinate {
        (0.0, (job.done as f32 / job.total as f32).clamp(0.0, 1.0))
    } else {
        let t = (time * 0.8).fract() as f32;
        let start = t * 1.3 - 0.3;
        (start.max(0.0), (start + 0.3).min(1.0))
    }
}

fn progress_bar(ui: &mut egui::Ui, job: &JobProgress, height: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, height), Sense::hover());
    let p = ui.painter();
    let r = (height / 2.0) as u8;
    p.rect_filled(rect, r, SUNKEN);
    let (a, b) = job_fraction(job, ui.input(|i| i.time));
    if b > a {
        let fill = Rect::from_min_max(
            egui::pos2(rect.left() + w * a, rect.top()),
            egui::pos2(rect.left() + w * b, rect.bottom()),
        );
        p.rect_filled(fill, r, BUSY);
    }
    if job.phase != Phase::Downloading {
        // Animated bar: ~30 fps is smooth enough, and on high-refresh
        // monitors it's a fraction of the CPU/GPU of redrawing every frame.
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

fn job_numbers(ui: &mut egui::Ui, job: &JobProgress) {
    let dim = |t: String| RichText::new(t).color(TEXT_DIM).size(12.0);
    match job.phase {
        Phase::Downloading => {
            ui.label(dim(format!(
                "{} / {}",
                fmt_bytes(job.done),
                fmt_bytes(job.total)
            )));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(dim(format!(
                    "{}/s  {}",
                    fmt_bytes(job.speed),
                    fmt_eta(job.total.saturating_sub(job.done), job.speed)
                )));
            });
        }
        Phase::Queued => {
            ui.label(dim("Queued".into()));
        }
        Phase::Preparing => {
            ui.label(dim("Preparing…".into()));
        }
        Phase::Installing => {
            ui.label(dim("Installing…".into()));
        }
        _ => {}
    }
}

pub fn accent_button(glyph: &str, text: &str, color: Color32) -> egui::Button<'static> {
    egui::Button::new(ic::styled(glyph, text, ic::BODY, Color32::WHITE))
        .fill(color.gamma_multiply(0.85))
        .min_size(vec2(0.0, 34.0))
}

/// (icon, name) for each platform the game runs on.
fn platforms(g: &GameView) -> Vec<(&'static str, &'static str)> {
    platforms_of(&g.platforms)
}

fn platforms_of(w: &WorksOn) -> Vec<(&'static str, &'static str)> {
    let mut p = Vec::new();
    if w.linux {
        p.push((ic::LINUX, "Linux"));
    }
    if w.windows {
        p.push((ic::WINDOWS, "Windows"));
    }
    if w.mac {
        p.push((ic::APPLE, "macOS"));
    }
    p
}

pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n == 0 {
        return "0 B".into();
    }
    let i = ((n as f64).log(1024.0).floor() as usize).min(UNITS.len() - 1);
    let v = n as f64 / 1024f64.powi(i as i32);
    match i {
        0 => format!("{n} B"),
        1 | 2 => format!("{v:.1} {}", UNITS[i]),
        _ => format!("{v:.2} {}", UNITS[i]),
    }
}

fn fmt_eta(remaining: u64, speed: u64) -> String {
    if speed == 0 {
        return String::new();
    }
    let secs = remaining / speed;
    match secs {
        0..=59 => format!("{secs}s left"),
        60..=3599 => format!("{}m left", secs / 60),
        _ => format!("{}h {}m left", secs / 3600, (secs % 3600) / 60),
    }
}

const LANGS: &[(&str, &str)] = &[
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("pt", "Português"),
    ("br", "Português (Brasil)"),
    ("cn", "中文"),
    ("jp", "日本語"),
    ("ko", "한국어"),
];

fn lang_name(code: &str) -> &str {
    LANGS
        .iter()
        .find(|(c, _)| *c == code)
        .map_or(code, |(_, n)| n)
}

fn runner_name(r: Runner) -> &'static str {
    match r {
        Runner::Auto => "Automatic",
        Runner::Umu => "umu-launcher",
        Runner::Wine => "Wine",
    }
}

/// "Ran with" plus the Proton dropdown. Returns a new choice if one was made.
fn proton_picker(
    ui: &mut egui::Ui,
    id: u64,
    umu: bool,
    used: &LastRun,
    current: &ProtonChoice,
    builds: &[ProtonBuild],
) -> Option<ProtonChoice> {
    if !umu {
        ui.label(
            RichText::new("Runs with Wine (your system's). Proton versions need umu-launcher.")
                .color(TEXT_DIM)
                .size(12.0),
        );
        return None;
    }
    let mut picked = None;
    egui::Grid::new(("proton-grid", id))
        .num_columns(2)
        .spacing(vec2(12.0, 6.0))
        .show(ui, |ui| {
            ui.label("Ran with");
            ui.label(match used {
                LastRun::Proton(Some(name)) => {
                    RichText::new(format!("Proton · {name}")).color(TEXT)
                }
                LastRun::Proton(None) => RichText::new("Proton").color(TEXT),
                LastRun::DosboxStaging(Some(v)) => {
                    RichText::new(format!("DOSBox Staging {v}")).color(TEXT)
                }
                LastRun::DosboxStaging(None) => RichText::new("DOSBox Staging").color(TEXT),
                LastRun::Other => RichText::new("Without Proton").color(TEXT),
                LastRun::Never => RichText::new("Not started yet").color(TEXT_FAINT),
            })
            .on_hover_text("From the game's log of its last launch");
            ui.end_row();

            ui.label("Proton version");
            let missing = matches!(current, ProtonChoice::Build(n) if !builds.iter().any(|b| &b.name == n));
            let mut text = current.label();
            if missing {
                text.push_str(" (not installed)");
            }
            let mut choice = current.clone();
            egui::ComboBox::from_id_salt(("proton", id))
                .selected_text(text)
                .width(240.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut choice, ProtonChoice::Default, ProtonChoice::Default.label())
                        .on_hover_text("umu's own Proton build, updated automatically");
                    ui.selectable_value(&mut choice, ProtonChoice::GeLatest, ProtonChoice::GeLatest.label())
                        .on_hover_text("Community build with extra game fixes and media codecs; umu downloads and updates it");
                    if !builds.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("Stay on one version").color(TEXT_FAINT).size(11.0));
                    }
                    for b in builds {
                        let c = ProtonChoice::Build(b.name.clone());
                        let label = c.label();
                        ui.selectable_value(&mut choice, c, label);
                    }
                });
            if choice != *current {
                picked = Some(choice);
            }
            ui.end_row();
        });
    picked
}

/// DOSBox Staging choices for a DOS game: picture style, CPU speed and
/// controller. True if the controller's buttons should be changed.
fn dos_options(ui: &mut egui::Ui, id: u64, o: &mut goggles_core::GameOptions) -> bool {
    use goggles_core::dosbox::{CpuSpeed, Picture};
    use goggles_core::gamepad::Controller;
    let mut change = false;
    egui::Grid::new(("dos-opts", id)).num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        ui.label("Picture");
        let name = |p: Picture| match p {
            Picture::Sharp => "Sharp pixels",
            Picture::Crt => "CRT monitor look",
            Picture::Smooth => "Smooth",
        };
        egui::ComboBox::from_id_salt(("dos-picture", id))
            .selected_text(name(o.dos_picture))
            .show_ui(ui, |ui| {
                for p in [Picture::Sharp, Picture::Crt, Picture::Smooth] {
                    ui.selectable_value(&mut o.dos_picture, p, name(p));
                }
            })
            .response
            .on_hover_text("Sharp: crisp pixels at the right shape. CRT: scanlines and glow, like an old monitor. Smooth: softened pixels.");
        ui.end_row();

        ui.label("CPU speed");
        let name = |c: CpuSpeed| match c {
            CpuSpeed::Automatic => "Automatic",
            CpuSpeed::I386 => "386",
            CpuSpeed::I486 => "486",
            CpuSpeed::Pentium => "Pentium",
        };
        egui::ComboBox::from_id_salt(("dos-cpu", id))
            .selected_text(name(o.dos_cpu))
            .show_ui(ui, |ui| {
                for c in [CpuSpeed::Automatic, CpuSpeed::I386, CpuSpeed::I486, CpuSpeed::Pentium] {
                    ui.selectable_value(&mut o.dos_cpu, c, name(c));
                }
            })
            .response
            .on_hover_text("Automatic uses GOG's setting, but a fixed 486 or Pentium speed where GOG says \"as fast as possible\" (that makes DOSBox lag and some games run too fast). Pick another if the game runs too fast or too slow.");
        ui.end_row();

        ui.label("Controller");
        let name = |c: Controller| match c {
            Controller::Automatic => "Automatic",
            Controller::Keys => "Keyboard keys",
            Controller::Joystick => "Joystick",
        };
        egui::ComboBox::from_id_salt(("dos-controller", id))
            .selected_text(name(o.dos_controller))
            .show_ui(ui, |ui| {
                for c in [Controller::Automatic, Controller::Keys, Controller::Joystick] {
                    ui.selectable_value(&mut o.dos_controller, c, name(c));
                }
            })
            .response
            .on_hover_text("Connect the controller before starting the game.\n\nAutomatic: the buttons press the right keys in games there's a ready layout for; in others the controller is a joystick. Keyboard keys: in every game. D-pad or left stick for the arrows, A Ctrl, B Alt, X Space, Y Shift, Start Enter, Back Esc, unless the game has its own layout. Joystick: for games with a joystick setting of their own.");
        ui.end_row();
        ui.label("");
        change = ui
            .add(row_button(ic::label(ic::GAMEPAD, "Change buttons…")))
            .on_hover_text(if o.dos_controller == Controller::Joystick {
                "Choose the key each button presses, instead of a joystick."
            } else {
                "Choose the key each button presses."
            })
            .clicked();
        ui.end_row();
    });
    change
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_names() {
        assert_eq!(extra_name("comic book"), "Comic book");
        assert_eq!(extra_name("HD wallpapers"), "HD wallpapers");
        assert_eq!(extra_name("  "), "Extra");
    }

    #[test]
    fn cloud_texts() {
        assert_eq!(synced_ago(None), "Not synced yet");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(synced_ago(Some(now)), "Synced just now");
        assert_eq!(synced_ago(Some(now - 60)), "Synced 1 minute ago");
        assert_eq!(synced_ago(Some(now - 7200)), "Synced 2 hours ago");
        assert_eq!(saves_moved(0, 0), None);
        assert_eq!(saves_moved(1, 0).unwrap(), "1 save sent to the cloud");
        assert_eq!(saves_moved(0, 3).unwrap(), "3 saves brought from the cloud");
        assert_eq!(save_name("saves/slot1.sav"), "slot1.sav");
    }

    #[test]
    fn version_labels() {
        assert_eq!(version_label("1.0.3.7"), "v1.0.3.7");
        assert_eq!(version_label("v1.1.6.02"), "v1.1.6.02");
        assert_eq!(version_label(" gog-2 "), "gog-2");
        assert_eq!(version_label("(gog-1)"), "(gog-1)");
    }

    #[test]
    fn byte_formatting() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(1_029_701_632), "982.0 MB");
        assert_eq!(fmt_eta(120, 1), "2m left");
    }
}
