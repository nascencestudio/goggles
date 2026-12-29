//! The tray icon, and keeping Goggles to one running copy.
//!
//! Both are small D-Bus services on the session bus, using the zbus Goggles
//! already ships: a StatusNotifierItem with its `com.canonical.dbusmenu`
//! menu (KDE, and most other desktops' trays), and a name only one Goggles
//! can hold. Neither passes anything but "show the window" or "quit" on.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, interface};

use crate::wake::Waker;

const INSTANCE_PATH: &str = "/io/github/nascencestudio/Goggles/Instance";
const INSTANCE_IFACE: &str = "io.github.nascencestudio.Goggles.Instance";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// How long D-Bus may hold up starting.
const TIMEOUT: Duration = Duration::from_secs(3);
/// How long a restarted Goggles waits for the old one.
const EXIT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Show,
    Quit,
}

/// Hands commands to the UI thread and wakes it.
#[derive(Clone)]
pub struct Commands {
    pub tx: Sender<Command>,
    pub waker: Waker,
}

impl Commands {
    fn send(&self, c: Command) {
        let _ = self.tx.send(c);
        self.waker.wake();
    }
}

// ---- one running copy ------------------------------------------------------

struct Instance(Commands);

#[interface(name = "io.github.nascencestudio.Goggles.Instance")]
impl Instance {
    fn show(&self) {
        self.0.send(Command::Show);
    }
}

pub enum Claim {
    /// This is the only Goggles. The connection holds the name.
    Ours(Connection),
    /// Goggles already runs, and was asked to show its window.
    AlreadyRunning,
}

/// After an update: give the old copy time to quit, so the new one takes
/// its place instead of handing over to it.
pub async fn wait_for_exit() {
    let gone = async {
        let conn = Connection::session().await?;
        let bus = zbus::fdo::DBusProxy::new(&conn).await?;
        while bus.name_has_owner(INSTANCE_IFACE.try_into()?).await? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, zbus::Error>(())
    };
    match tokio::time::timeout(EXIT_TIMEOUT, gone).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("can't tell whether the old Goggles quit: {e}"),
        Err(_) => tracing::warn!("the old Goggles is still running"),
    }
}

/// Become the one running Goggles, or hand over to the one that is. An
/// error means D-Bus can't say; Goggles then starts without a tray icon.
pub async fn claim(commands: Commands) -> zbus::Result<Claim> {
    let timeout = |_| zbus::Error::Failure("the session bus didn't answer".into());
    tokio::time::timeout(TIMEOUT, claim_inner(commands))
        .await
        .map_err(timeout)?
}

async fn claim_inner(commands: Commands) -> zbus::Result<Claim> {
    let conn = Connection::session().await?;
    // Served before the name is taken, so whoever finds the name finds this.
    conn.object_server()
        .at(INSTANCE_PATH, Instance(commands))
        .await?;
    let got = conn
        .request_name_with_flags(INSTANCE_IFACE, RequestNameFlags::DoNotQueue.into())
        .await;
    match got {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            Ok(Claim::Ours(conn))
        }
        Ok(_) | Err(zbus::Error::NameTaken) => {
            conn.call_method(
                Some(INSTANCE_IFACE),
                INSTANCE_PATH,
                Some(INSTANCE_IFACE),
                "Show",
                &(),
            )
            .await?;
            Ok(Claim::AlreadyRunning)
        }
        Err(e) => Err(e),
    }
}

// ---- tray icon ---------------------------------------------------------------

/// ARGB32 in network byte order, as the specification wants it.
type Pixmap = (i32, i32, Vec<u8>);

struct Item {
    commands: Commands,
    icons: Vec<Pixmap>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        self.commands.send(Command::Show);
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.commands.send(Command::Show);
    }
    // The desktop shows the menu itself, from `Menu`.
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        goggles_core::APP_ID
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Goggles"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    /// Empty: the picture itself is sent, so it also works where no icon
    /// is installed (AppImage).
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.icons.clone()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (String::new(), Vec::new(), "Goggles".into(), String::new())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        zbus::zvariant::ObjectPath::from_static_str_unchecked(MENU_PATH).into()
    }
}

/// The tray's sizes, from the app icon.
fn icons() -> Vec<Pixmap> {
    let icon = crate::theme::app_icon();
    let Some(img) = image::RgbaImage::from_raw(icon.width, icon.height, icon.rgba) else {
        return Vec::new();
    };
    [22u32, 32, 44, 64]
        .into_iter()
        .map(|n| {
            let small = image::imageops::resize(&img, n, n, image::imageops::FilterType::Lanczos3);
            let argb = small
                .pixels()
                .flat_map(|p| [p.0[3], p.0[0], p.0[1], p.0[2]])
                .collect();
            (n.cast_signed(), n.cast_signed(), argb)
        })
        .collect()
}

// ---- its menu ------------------------------------------------------------------

const ROOT: i32 = 0;
/// The menu's entries: ID, label, what it does (`None`: a separator).
const ENTRIES: [(i32, &str, Option<Command>); 3] = [
    (1, "Open Goggles", Some(Command::Show)),
    (2, "", None),
    (3, "Quit", Some(Command::Quit)),
];

type Props = HashMap<String, OwnedValue>;
type LayoutNode = (i32, Props, Vec<OwnedValue>);

struct Menu(Commands);

fn owned(v: impl Into<Value<'static>>) -> zbus::fdo::Result<OwnedValue> {
    v.into()
        .try_into()
        .map_err(|e: zbus::zvariant::Error| zbus::fdo::Error::Failed(e.to_string()))
}

fn entry_props(id: i32) -> zbus::fdo::Result<Option<Props>> {
    if id == ROOT {
        return Ok(Some(HashMap::from([(
            "children-display".into(),
            owned("submenu")?,
        )])));
    }
    let Some((_, label, command)) = ENTRIES.iter().find(|e| e.0 == id) else {
        return Ok(None);
    };
    Ok(Some(match command {
        Some(_) => HashMap::from([("label".into(), owned(*label)?)]),
        None => HashMap::from([("type".into(), owned("separator")?)]),
    }))
}

impl Menu {
    fn clicked(&self, id: i32, event: &str) {
        if event != "clicked" {
            return;
        }
        if let Some(c) = ENTRIES.iter().find(|e| e.0 == id).and_then(|e| e.2) {
            self.0.send(c);
        }
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, LayoutNode)> {
        let props = entry_props(parent_id)?
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such menu entry".into()))?;
        let mut children = Vec::new();
        if parent_id == ROOT && recursion_depth != 0 {
            for (id, ..) in ENTRIES {
                let node: LayoutNode = (id, entry_props(id)?.unwrap_or_default(), Vec::new());
                children.push(owned(node)?);
            }
        }
        Ok((1, (parent_id, props, children)))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<Vec<(i32, Props)>> {
        let ids = if ids.is_empty() {
            std::iter::once(ROOT).chain(ENTRIES.map(|e| e.0)).collect()
        } else {
            ids
        };
        let mut out = Vec::new();
        // Only our few IDs can match, but a caller may repeat them.
        for id in ids.into_iter().take(64) {
            if let Some(p) = entry_props(id)? {
                out.push((id, p));
            }
        }
        Ok(out)
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        entry_props(id)?
            .and_then(|mut p| p.remove(name))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such property".into()))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        self.clicked(id, event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event, ..) in &events {
            self.clicked(*id, event);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }
    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }
}

// ---- registration ------------------------------------------------------------

/// Whether a tray shows our icon right now. Only then may closing the
/// window leave Goggles running.
#[derive(Clone, Default)]
pub struct Tray(Arc<AtomicBool>);

impl Tray {
    pub fn visible(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Put the icon in the tray and keep it there: the desktop's tray may start
/// after Goggles, or restart. Runs until the connection closes.
pub async fn run(conn: Connection, commands: Commands, tray: Tray) {
    if let Err(e) = keep_registered(&conn, commands, &tray).await {
        tracing::info!("no tray icon: {e}");
    }
    tray.0.store(false, Ordering::Relaxed);
}

async fn keep_registered(conn: &Connection, commands: Commands, tray: &Tray) -> zbus::Result<()> {
    use futures_util::StreamExt;
    let item = Item {
        commands: commands.clone(),
        icons: icons(),
    };
    conn.object_server().at(ITEM_PATH, item).await?;
    conn.object_server().at(MENU_PATH, Menu(commands)).await?;

    let bus = zbus::fdo::DBusProxy::new(conn).await?;
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, WATCHER)])
        .await?;
    tray.0.store(register(conn).await, Ordering::Relaxed);
    while let Some(change) = owners.next().await {
        let here = change.args().is_ok_and(|a| a.new_owner().is_some());
        let shown = here && register(conn).await;
        tray.0.store(shown, Ordering::Relaxed);
    }
    Ok(())
}

/// Register with the desktop's tray; false if there is none.
async fn register(conn: &Connection) -> bool {
    let attempt = async {
        let watcher = zbus::Proxy::new(conn, WATCHER, WATCHER_PATH, WATCHER).await?;
        // A path, not a bus name: the tray then uses our connection, and the
        // sandbox needn't let us own a name per process.
        watcher
            .call::<_, _, ()>("RegisterStatusNotifierItem", &(ITEM_PATH,))
            .await?;
        watcher
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .await
    };
    match tokio::time::timeout(TIMEOUT, attempt).await {
        Ok(Ok(shown)) => shown,
        Ok(Err(e)) => {
            tracing::info!("no tray to show an icon in: {e}");
            false
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> (Menu, std::sync::mpsc::Receiver<Command>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = Waker::default();
        (Menu(Commands { tx, waker }), rx)
    }

    #[test]
    fn menu_layout_and_clicks() {
        let (m, rx) = menu();
        let (_, (id, _, children)) = m.get_layout(ROOT, -1, vec![]).unwrap();
        assert_eq!((id, children.len()), (ROOT, ENTRIES.len()));
        assert!(m.get_layout(99, -1, vec![]).is_err());
        m.clicked(1, "clicked");
        m.clicked(3, "hovered");
        m.clicked(2, "clicked");
        m.clicked(99, "clicked");
        m.clicked(3, "clicked");
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [Command::Show, Command::Quit]
        );
    }

    #[test]
    fn icons_are_argb() {
        let icons = icons();
        assert_eq!(icons.len(), 4);
        for (w, h, data) in icons {
            assert_eq!(data.len(), usize::try_from(w * h * 4).unwrap());
        }
    }
}
