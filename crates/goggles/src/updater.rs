//! Updating Goggles itself: the button in the title bar, what's new, progress
//! and the restart. The work is in [`goggles_core::selfupdate`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use egui::text::LayoutJob;
use egui::{Align, FontId, RichText, Sense, vec2};
use goggles_core::Goggles;
use goggles_core::proton::CancellationToken;
use goggles_core::selfupdate::{Method, Update};

use crate::app::{accent_button, fmt_bytes, row_button};
use crate::icons as ic;
use crate::theme::*;

const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a check that failed (offline, usually).
const RETRY: Duration = Duration::from_secs(60 * 60);

/// From the background work.
pub enum Event {
    /// The outcome of a check, and whether the user asked for it.
    Checked(Result<Option<Update>, String>, bool),
    Progress(u64, u64),
    Installed(Result<(), String>),
    /// The new copy was started (and waits for this one to quit).
    Restarted(Result<(), String>),
}

/// What the user chose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    CheckNow,
    Show,
    Hide,
    Install,
    Cancel,
    Restart,
    OpenPage,
}

/// What the app has to do that the updater can't.
pub enum Effect {
    None,
    Toast(String, bool),
    OpenPage(String),
    Quit,
}

enum State {
    /// Nothing newer, as far as is known.
    Idle,
    Available,
    Installing {
        done: u64,
        total: u64,
        cancel: CancellationToken,
    },
    /// Installed; runs from the next start.
    Ready,
    Restarting,
    Failed(String),
}

/// Runs `f`'s future in the background, with a way to report from it.
pub type Report = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Updater {
    core: Arc<Goggles>,
    report: Report,
    update: Option<Update>,
    state: State,
    open: bool,
    checking: bool,
}

impl Updater {
    /// Also starts the daily check.
    pub fn new(core: Arc<Goggles>, report: Report) -> Self {
        let (c, r) = (Arc::clone(&core), Arc::clone(&report));
        tokio::spawn(async move {
            loop {
                let mut wait = EVERY;
                if c.settings().check_updates {
                    let found = c.check_self_update().await.map_err(|e| e.to_string());
                    if let Err(e) = &found {
                        tracing::info!("couldn't check for a newer Goggles: {e}");
                        wait = RETRY;
                    }
                    r(Event::Checked(found, false));
                }
                tokio::time::sleep(wait).await;
            }
        });
        Updater {
            core,
            report,
            update: None,
            state: State::Idle,
            open: false,
            checking: false,
        }
    }

    pub fn checking(&self) -> bool {
        self.checking
    }

    pub fn event(&mut self, e: Event) -> Effect {
        match e {
            Event::Checked(found, asked) => {
                if asked {
                    self.checking = false;
                }
                // Not under an update that's being installed, or waits for
                // the restart.
                if !matches!(
                    self.state,
                    State::Idle | State::Available | State::Failed(_)
                ) {
                    return Effect::None;
                }
                match found {
                    Ok(Some(u)) => {
                        // Keep showing why it failed until there's another.
                        let same = self.update.as_ref().is_some_and(|o| o.version == u.version);
                        if !(same && matches!(self.state, State::Failed(_))) {
                            self.state = State::Available;
                        }
                        self.update = Some(u);
                        self.open |= asked;
                    }
                    Ok(None) => {
                        self.state = State::Idle;
                        self.update = None;
                        self.open = false;
                        if asked {
                            return Effect::Toast("Goggles is up to date".into(), false);
                        }
                    }
                    Err(e) if asked => {
                        return Effect::Toast(format!("Couldn't check for updates: {e}"), true);
                    }
                    Err(_) => {}
                }
            }
            Event::Progress(d, t) => {
                if let State::Installing { done, total, .. } = &mut self.state {
                    (*done, *total) = (d, t);
                }
            }
            Event::Installed(r) => {
                let State::Installing { cancel, .. } = &self.state else {
                    return Effect::None;
                };
                self.state = match r {
                    Ok(()) => State::Ready,
                    Err(_) if cancel.is_cancelled() => State::Available,
                    Err(e) => {
                        tracing::warn!("updating Goggles failed: {e}");
                        State::Failed(e)
                    }
                };
                // Done (or not) while the user was elsewhere: say so.
                if !matches!(self.state, State::Available) {
                    self.open = true;
                }
            }
            Event::Restarted(Ok(())) => return Effect::Quit,
            Event::Restarted(Err(e)) => {
                self.state = State::Ready;
                return Effect::Toast(
                    format!("Couldn't start the new version, please restart Goggles: {e}"),
                    true,
                );
            }
        }
        Effect::None
    }

    pub fn choose(&mut self, c: Choice) -> Effect {
        match c {
            Choice::CheckNow => {
                if !std::mem::replace(&mut self.checking, true) {
                    let (core, report) = (Arc::clone(&self.core), Arc::clone(&self.report));
                    tokio::spawn(async move {
                        let r = core.check_self_update().await.map_err(|e| e.to_string());
                        report(Event::Checked(r, true));
                    });
                }
            }
            Choice::Show => self.open = true,
            Choice::Hide => self.open = false,
            Choice::Install => self.install(),
            Choice::Cancel => {
                if let State::Installing { cancel, .. } = &self.state {
                    cancel.cancel();
                }
            }
            Choice::Restart => {
                if let (State::Ready, Some(u)) = (&self.state, &self.update) {
                    let (method, report) = (u.method.clone(), Arc::clone(&self.report));
                    self.state = State::Restarting;
                    tokio::spawn(async move {
                        let r = goggles_core::selfupdate::start_new(&method).await;
                        report(Event::Restarted(r.map_err(|e| e.to_string())));
                    });
                }
            }
            Choice::OpenPage => {
                if let Some(u) = &self.update {
                    return Effect::OpenPage(u.page());
                }
            }
        }
        Effect::None
    }

    fn install(&mut self) {
        let Some(update) = self.update.clone() else {
            return;
        };
        if !matches!(self.state, State::Available | State::Failed(_)) {
            return;
        }
        let cancel = CancellationToken::new();
        self.state = State::Installing {
            done: 0,
            total: 0,
            cancel: cancel.clone(),
        };
        let (core, report) = (Arc::clone(&self.core), Arc::clone(&self.report));
        tokio::spawn(async move {
            // A message per whole percent, not per network chunk.
            let last = AtomicU64::new(u64::MAX);
            let progress = |done: u64, total: u64| {
                let pct = done * 100 / total.max(1);
                if last.swap(pct, Ordering::Relaxed) != pct {
                    report(Event::Progress(done, total));
                }
            };
            let r = core.self_update(&update, progress, &cancel).await;
            report(Event::Installed(r.map_err(|e| e.to_string())));
        });
    }

    /// The title bar's button, when there's something to say.
    pub fn button(&self, ui: &mut egui::Ui) -> Option<Choice> {
        let update = self.update.as_ref()?;
        let (text, hint) = match &self.state {
            State::Idle => return None,
            State::Available | State::Failed(_) => (
                "Update".to_owned(),
                format!("Goggles {} is available", update.version),
            ),
            State::Installing { done, total, .. } => (
                format!("Updating {}%", percent(*done, *total)),
                format!("Installing Goggles {}", update.version),
            ),
            State::Ready | State::Restarting => (
                "Restart".to_owned(),
                format!("Goggles {} is installed; restart to use it", update.version),
            ),
        };
        let label = ic::styled(ic::CIRCLE_UP, &text, 12.5, egui::Color32::WHITE);
        // The title bar is lower than a normal button.
        ui.spacing_mut().interact_size.y = 0.0;
        ui.spacing_mut().button_padding = vec2(10.0, 4.0);
        ui.add(egui::Button::new(label).fill(ACCENT.gamma_multiply(0.85)))
            .on_hover_text(hint)
            .clicked()
            .then_some(Choice::Show)
    }

    /// The dialog. `busy`: why Goggles can't be restarted right now.
    pub fn dialog(&self, ctx: &egui::Context, busy: Option<&str>) -> Option<Choice> {
        let update = self.update.as_ref().filter(|_| self.open)?;
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("self-update")).show(ctx, |ui| {
            ui.set_width(480.0);
            let title = match &self.state {
                State::Ready | State::Restarting => {
                    format!("Goggles {} is installed", update.version)
                }
                State::Installing { .. } => format!("Installing Goggles {}", update.version),
                _ => format!("Goggles {} is available", update.version),
            };
            ui.label(ic::styled(ic::CIRCLE_UP, &title, 17.0, TEXT));
            ui.label(
                RichText::new(format!(
                    "You have {}",
                    goggles_core::selfupdate::Version::current()
                ))
                .color(TEXT_FAINT)
                .size(12.0),
            );
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(SUNKEN)
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    let height = (ctx.content_rect().height() * 0.5).clamp(120.0, 420.0);
                    // Always visible: how else to tell there's more?
                    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                    egui::ScrollArea::vertical()
                        .max_height(height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| show_notes(ui, update));
                });
            ui.add_space(10.0);
            choice = self.controls(ui, update, busy);
        });
        if choice.is_none() && modal.should_close() {
            choice = Some(Choice::Hide);
        }
        choice
    }

    fn controls(&self, ui: &mut egui::Ui, update: &Update, busy: Option<&str>) -> Option<Choice> {
        let dim = |t: &str| RichText::new(t).color(TEXT_DIM).size(12.5);
        let manual = update.method == Method::Manual;
        match &self.state {
            State::Failed(why) => {
                ui.label(RichText::new(why).color(DANGER).size(12.5));
                ui.add_space(6.0);
            }
            State::Available if manual => {
                ui.label(dim(
                    "This copy can't update itself: update it the way you installed it, or download the new version.",
                ));
                ui.add_space(6.0);
            }
            State::Installing { done, total, .. } => {
                bar(ui, *done, *total);
                // Flatpak reports percent, not bytes.
                if matches!(update.method, Method::AppImage(_)) && *total > 0 {
                    ui.label(dim(&format!(
                        "{} / {}",
                        fmt_bytes(*done),
                        fmt_bytes(*total)
                    )));
                }
                ui.add_space(6.0);
            }
            State::Ready => {
                ui.label(dim(
                    busy.unwrap_or("Restart Goggles to use the new version.")
                ));
                ui.add_space(6.0);
            }
            _ => {}
        }
        let mut choice = None;
        let page = |ui: &mut egui::Ui| {
            ui.add(
                row_button(ic::trailing("Open download page", ic::EXTERNAL_LINK, TEXT))
                    .min_size(vec2(0.0, 34.0)),
            )
            .clicked()
            .then_some(Choice::OpenPage)
        };
        ui.horizontal(|ui| match &self.state {
            State::Idle => {}
            State::Available | State::Failed(_) => {
                if !manual {
                    let text = if matches!(self.state, State::Failed(_)) {
                        "Try again"
                    } else {
                        "Update"
                    };
                    if ui.add(accent_button(ic::DOWNLOAD, text, ACCENT)).clicked() {
                        choice = Some(Choice::Install);
                    }
                }
                if manual || matches!(self.state, State::Failed(_)) {
                    choice = choice.or(page(ui));
                }
                if ui
                    .add(row_button("Not now").min_size(vec2(0.0, 34.0)))
                    .clicked()
                {
                    choice = Some(Choice::Hide);
                }
            }
            State::Installing { cancel, .. } => {
                let b = ui.add_enabled(!cancel.is_cancelled(), row_button("Cancel"));
                if b.clicked() {
                    choice = Some(Choice::Cancel);
                }
                if ui.add(row_button("Hide")).clicked() {
                    choice = Some(Choice::Hide);
                }
            }
            State::Ready | State::Restarting => {
                let ready = matches!(self.state, State::Ready) && busy.is_none();
                let b =
                    ui.add_enabled(ready, accent_button(ic::REFRESH, "Restart Goggles", ACCENT));
                if b.clicked() {
                    choice = Some(Choice::Restart);
                }
                if ui
                    .add(row_button("Later").min_size(vec2(0.0, 34.0)))
                    .clicked()
                {
                    choice = Some(Choice::Hide);
                }
            }
        });
        choice
    }
}

fn percent(done: u64, total: u64) -> u64 {
    (done * 100).checked_div(total).unwrap_or(0).min(100)
}

fn bar(ui: &mut egui::Ui, done: u64, total: u64) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 3, SUNKEN);
    #[allow(clippy::cast_precision_loss)]
    let part = percent(done, total) as f32 / 100.0;
    let fill = egui::Rect::from_min_size(rect.min, vec2(rect.width() * part, rect.height()));
    ui.painter().rect_filled(fill, 3, ACCENT);
}

// ---- release notes ---------------------------------------------------------

/// The bit of Markdown Goggles' release notes use. Everything else is shown
/// as plain text; nothing in it is ever a link or an image.
#[derive(Debug, PartialEq, Eq)]
enum Block {
    Heading(String),
    Bullet(String),
    Text(String),
}

fn blocks(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    // Whether the next line carries on the last block.
    let mut open = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            open = false;
        } else if line.starts_with('#') {
            out.push(Block::Heading(line.trim_start_matches('#').trim().into()));
            open = false;
        } else if let Some(t) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
            out.push(Block::Bullet(t.trim().into()));
            open = true;
        } else {
            match out.last_mut() {
                Some(Block::Bullet(t) | Block::Text(t)) if open => {
                    t.push(' ');
                    t.push_str(line);
                }
                _ => out.push(Block::Text(line.into())),
            }
            open = true;
        }
    }
    out
}

/// `**bold**` as (text, bold) runs, without code marks and link targets.
fn runs(text: &str) -> Vec<(String, bool)> {
    let mut plain = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let (before, link) = rest.split_at(start);
        plain.push_str(before);
        let target = link.find("](").and_then(|mid| {
            let end = link[mid..].find(')')? + mid;
            Some((&link[1..mid], &link[end + 1..]))
        });
        match target {
            Some((label, after)) => {
                plain.push_str(label);
                rest = after;
            }
            None => {
                plain.push('[');
                rest = &link[1..];
            }
        }
    }
    plain.push_str(rest);
    plain
        .replace('`', "")
        .split("**")
        .enumerate()
        .filter(|(_, t)| !t.is_empty())
        .map(|(i, t)| (t.to_owned(), i % 2 == 1))
        .collect()
}

fn show_notes(ui: &mut egui::Ui, update: &Update) {
    ui.set_width(ui.available_width());
    let rich = |text: &str| {
        let mut job = LayoutJob::default();
        for (t, bold) in runs(text) {
            job.append(
                &t,
                0.0,
                egui::TextFormat {
                    font_id: FontId::proportional(13.0),
                    color: if bold { TEXT } else { TEXT_DIM },
                    ..Default::default()
                },
            );
        }
        job
    };
    if update.notes.is_empty() {
        ui.label(RichText::new("No notes for this version.").color(TEXT_DIM));
    }
    for (i, (version, text)) in update.notes.iter().enumerate() {
        // The versions in between, too, if some were skipped.
        if update.notes.len() > 1 {
            if i > 0 {
                ui.add_space(10.0);
                ui.separator();
            }
            ui.label(RichText::new(version.to_string()).color(ACCENT).strong());
        }
        for (n, b) in blocks(text).iter().enumerate() {
            match b {
                Block::Heading(t) => {
                    if n > 0 {
                        ui.add_space(6.0);
                    }
                    ui.label(RichText::new(t).color(TEXT).strong().size(14.0));
                }
                Block::Bullet(t) => {
                    ui.with_layout(egui::Layout::left_to_right(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new("•").color(TEXT_FAINT).size(13.0));
                        ui.add(egui::Label::new(rich(t)).wrap());
                    });
                }
                Block::Text(t) => {
                    ui.add(egui::Label::new(rich(t)).wrap());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_to_blocks() {
        let text = "- **A**: one\n  more\n- B\n\n### Fixed\n\nPlain\ntext\n\nNew";
        assert_eq!(
            blocks(text),
            [
                Block::Bullet("**A**: one more".into()),
                Block::Bullet("B".into()),
                Block::Heading("Fixed".into()),
                Block::Text("Plain text".into()),
                Block::Text("New".into()),
            ]
        );
    }

    #[test]
    fn notes_inline() {
        let r = |s| {
            runs(s)
                .into_iter()
                .map(|(t, b)| if b { format!("<{t}>") } else { t })
                .collect::<String>()
        };
        assert_eq!(r("**A**: `b` c"), "<A>: b c");
        assert_eq!(
            r("see [the docs](https://x.y) and [this"),
            "see the docs and [this"
        );
        assert_eq!(r("é[ü](x) [a] (b)"), "éü [a] (b)");
    }

    #[test]
    fn percentages() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(9, 3), 100);
    }
}
