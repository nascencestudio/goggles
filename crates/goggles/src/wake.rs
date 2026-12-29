//! Waking the UI from background work, whether or not there is a window.
//!
//! With a window open, waking means asking egui for a repaint. While
//! Goggles sits in the tray there is no window (Wayland can't hide one, so
//! it's closed), and the main thread sleeps in [`Waker::wait`] instead.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct State {
    /// The open window's context.
    ctx: Option<egui::Context>,
    /// Something happened since the last `wait`, with no window to tell.
    pending: bool,
}

#[derive(Clone, Default)]
pub struct Waker(Arc<(Mutex<State>, Condvar)>);

impl Waker {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn wake(&self) {
        let ctx = {
            let mut st = self.state();
            if st.ctx.is_none() {
                st.pending = true;
                self.0.1.notify_one();
            }
            st.ctx.clone()
        };
        // Outside the lock: egui calls into the window's event loop.
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }

    pub fn window_opened(&self, ctx: egui::Context) {
        self.state().ctx = Some(ctx);
    }

    /// The next `wait` returns at once: something may have arrived between
    /// the window's last frame and now.
    pub fn window_closed(&self) {
        let mut st = self.state();
        st.ctx = None;
        st.pending = true;
    }

    /// Sleep until something wakes us (no polling).
    pub fn wait(&self) {
        let mut st = self.state();
        while !st.pending {
            st = self.0.1.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        st.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wakes_without_a_window() {
        let w = Waker::default();
        // A wake before the wait isn't lost.
        w.wake();
        w.wait();
        let (w2, t) = (w.clone(), std::time::Instant::now());
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            w2.wake();
        });
        w.wait();
        assert!(t.elapsed() >= Duration::from_millis(25));
        h.join().unwrap();
    }

    #[test]
    fn closing_the_window_checks_once_for_late_messages() {
        let w = Waker::default();
        w.window_opened(egui::Context::default());
        w.wake(); // goes to the window
        w.window_closed();
        w.wait(); // returns at once
        assert!(!w.state().pending);
    }
}
