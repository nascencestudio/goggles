#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! Goggles: a fast, security-first native GOG client.

mod app;
mod clipboard_watch;
mod icons;
mod keymap;
mod theme;
mod titlebar;
mod tray;
mod updater;
mod wake;

use std::sync::Arc;

use app::AfterClose;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "goggles=info,goggles_core=info".into()),
        )
        .init();

    if let Err(e) = run() {
        tracing::error!("goggles failed: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("goggles-worker")
        .build()?;
    // The UI thread stays inside the runtime context so the core can spawn
    // tasks and child processes from it.
    let _guard = runtime.enter();
    let paths = goggles_core::Paths::discover()?;

    let waker = wake::Waker::default();
    let (tx, commands) = std::sync::mpsc::channel();
    let to_ui = tray::Commands {
        tx,
        waker: waker.clone(),
    };
    let tray = tray::Tray::default();
    if std::env::args_os().any(|a| a == goggles_core::selfupdate::RESTARTED_ARG) {
        runtime.block_on(tray::wait_for_exit());
    }
    match runtime.block_on(tray::claim(to_ui.clone())) {
        Ok(tray::Claim::Ours(conn)) => {
            tokio::spawn(tray::run(conn, to_ui, tray.clone()));
        }
        Ok(tray::Claim::AlreadyRunning) => {
            tracing::info!("Goggles is already running; showing its window");
            return Ok(());
        }
        Err(e) => tracing::warn!("no session bus, so no tray icon: {e}"),
    }

    let mut app = app::GogglesApp::new(paths, waker, tray, commands)
        .map_err(|e| -> Box<dyn std::error::Error> { e })?;
    loop {
        open_window(&mut app)?;
        match app.window_closed() {
            AfterClose::Reopen => {}
            AfterClose::Tray if app.wait_in_tray() => {}
            AfterClose::Tray | AfterClose::Quit => return Ok(()),
        }
    }
}

/// Show the window until it's closed.
fn open_window(app: &mut app::GogglesApp) -> eframe::Result {
    let (size, maximized) = app.window_shape();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Goggles")
            // See titlebar.rs.
            .with_decorations(false)
            .with_app_id(goggles_core::APP_ID)
            .with_inner_size(size.unwrap_or(egui::vec2(1280.0, 820.0)))
            .with_maximized(maximized)
            .with_min_inner_size([880.0, 560.0])
            .with_icon(Arc::new(theme::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "Goggles",
        options,
        Box::new(move |cc| {
            app.window_opened(&cc.egui_ctx);
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(app::Window(app)))
        }),
    )
}
