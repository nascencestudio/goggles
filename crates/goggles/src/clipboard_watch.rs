//! Watches the clipboard for GOG's sign-in redirect while the sign-in dialog
//! is open, so copying the address in the browser is the whole job.
//!
//! * Runs only while a [`Watch`] is alive (the dialog is open), and gives up
//!   after [`MAX_LIFETIME`] regardless.
//! * Clipboard text is checked and dropped immediately. Between polls only a
//!   hash of it is kept, so nothing copied (say, a password from a password
//!   manager) stays in memory, and nothing is ever logged.
//! * Only an exact `https://embed.gog.com/on_login_success?…code=…` address
//!   (see [`auth::extract_code`]) is acted on.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use goggles_core::auth;

const POLL: Duration = Duration::from_millis(300);
const MAX_LIFETIME: Duration = Duration::from_secs(20 * 60);
const MAX_LEN: usize = 8192;

/// Stops the watcher when dropped.
pub struct Watch {
    stop: Arc<AtomicBool>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// If `text` is a GOG sign-in redirect, return it trimmed.
pub fn login_url(text: &str) -> Option<String> {
    let text = text.trim();
    if text.len() > MAX_LEN {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    auth::extract_code(&url).map(|_| text.to_owned())
}

/// Start watching. `on_found` runs at most once, on the watcher thread.
/// Returns `None` if no clipboard is reachable; the paste box still works.
pub fn start(on_found: impl FnOnce(String) + Send + 'static) -> Option<Watch> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::Builder::new()
        .name("goggles-clipboard".into())
        .spawn(move || {
            let Ok(mut clipboard) = arboard::Clipboard::new() else {
                return;
            };
            // Whatever is on the clipboard already predates this sign-in.
            let mut last = fingerprint(clipboard.get_text().ok().as_deref());
            let started = Instant::now();
            while !flag.load(Ordering::Relaxed) && started.elapsed() < MAX_LIFETIME {
                std::thread::sleep(POLL);
                let text = clipboard.get_text().ok();
                let fp = fingerprint(text.as_deref());
                if fp == last {
                    continue;
                }
                last = fp;
                if let Some(url) = text.as_deref().and_then(login_url) {
                    if !flag.load(Ordering::Relaxed) {
                        on_found(url);
                    }
                    return;
                }
            }
        })
        .ok()?;
    Some(Watch { stop })
}

fn fingerprint(text: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_only_the_redirect() {
        assert!(
            login_url("  https://embed.gog.com/on_login_success?origin=client&code=abc\n")
                .is_some()
        );
        assert!(login_url("hunter2").is_none());
        assert!(login_url("https://embed.gog.com.evil.io/on_login_success?code=abc").is_none());
        assert!(login_url("https://embed.gog.com/on_login_success?origin=client").is_none());
        assert!(
            login_url(&format!(
                "https://embed.gog.com/on_login_success?code={}",
                "a".repeat(MAX_LEN)
            ))
            .is_none()
        );
    }
}
