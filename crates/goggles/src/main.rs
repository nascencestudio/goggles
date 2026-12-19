#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! Goggles: a fast, security-first native GOG client.

mod app;
mod clipboard_watch;
mod icons;
mod theme;

use std::sync::Arc;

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

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Goggles")
            .with_app_id(goggles_core::APP_ID)
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([880.0, 560.0])
            .with_icon(Arc::new(theme::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "Goggles",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(app::GogglesApp::new(cc.egui_ctx.clone(), paths)?))
        }),
    )?;
    Ok(())
}
