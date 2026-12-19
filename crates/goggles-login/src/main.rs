#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! `goggles-login`: the Goggles sign-in window.
//!
//! GOG's redirect for third-party clients is fixed to its own page, so the
//! only way to catch it without the user copying an address is to show the
//! login page ourselves. That needs a web engine, which lives here and only
//! here: the main app never links one. Goggles starts this program from its
//! own folder; it opens one window with GOG's page, prints the post-login
//! redirect URL to stdout and exits. If it is missing, or the system has no
//! WebKitGTK, Goggles falls back to sign-in in the user's own browser.
//!
//! * A separate process with no access to the app's memory (tokens, library)
//!   and no IPC bridge of any kind: one line on stdout is the whole interface.
//! * The webview is incognito: GOG's cookies never touch the disk.
//! * New windows, downloads, devtools and non-web URL schemes are refused.
//!
//! Exit codes: 0 = URL printed, 2 = user closed the window, 1 = error.

use goggles_core::auth;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebViewBuilder};

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("goggles-login: {e}");
            1
        }
    };
    std::process::exit(code);
}

#[derive(Debug)]
enum Done {
    Success,
}

/// Navigation inside the login window. WebKitGTK asks this for sub-frames as
/// well, and GOG's reCAPTCHA builds frames from about:/blob:/data: URLs.
/// Those are in-page only; file:, plain http: and custom schemes stay blocked.
fn allowed(url: &url::Url) -> bool {
    matches!(url.scheme(), "https" | "about" | "blob" | "data")
}

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let mut builder = EventLoopBuilder::<Done>::with_user_event();
    // Same app id as the main window, so the sign-in window gets Goggles'
    // icon and groups with it in the taskbar.
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        use tao::platform::unix::EventLoopBuilderExtUnix;
        builder.with_app_id(goggles_core::APP_ID);
    }
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title("Sign in to GOG")
        .with_inner_size(tao::dpi::LogicalSize::new(460.0, 720.0))
        .build(&event_loop)?;

    let builder = WebViewBuilder::new()
        .with_url(auth::login_url().as_str())
        .with_incognito(true)
        .with_devtools(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_navigation_handler(move |raw: String| {
            let Ok(url) = url::Url::parse(&raw) else {
                return false;
            };
            if auth::is_login_redirect(&url) {
                // Hand the URL to the parent and never load the page itself.
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{url}");
                let _ = out.flush();
                let _ = proxy.send_event(Done::Success);
                return false;
            }
            allowed(&url)
        });

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or("no GTK container for the webview")?;
        builder.build_gtk(vbox)?
    };
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let _webview = builder.build(&window)?;

    let mut exit_code = 2;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Done::Success) => {
                exit_code = 0;
                *control_flow = ControlFlow::ExitWithCode(exit_code);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::ExitWithCode(exit_code);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_filter() {
        let ok = |s: &str| allowed(&url::Url::parse(s).unwrap());
        assert!(ok("https://login.gog.com/"));
        assert!(ok("about:blank"));
        assert!(ok("about:srcdoc"));
        assert!(!ok("http://login.gog.com/"));
        assert!(!ok("file:///etc/passwd"));
        assert!(!ok("javascript:alert(1)"));
    }
}
