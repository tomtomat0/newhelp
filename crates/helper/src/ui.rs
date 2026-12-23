//! What the windows share.

use nh_winui::{Control, DialogIcon};

pub const TITLE: &str = "NewHelp";

// The layout, in DIPs.
pub const MARGIN: i32 = 28;
/// How much a button's control is bigger than its shape on each side, for the
/// focus ring.
pub const RING: i32 = 3;
/// A button's control.
pub const BUTTON_H: i32 = 40;
pub const MIN_BUTTON: i32 = 100;
pub const BUTTON_GAP: i32 = 8;

/// Gives a label the height its wrapped text needs at `x`, `y` with width `cx`
/// and returns it (at least one line).
pub fn fit(c: &Control, x: i32, y: i32, cx: i32) -> i32 {
    c.move_to(x, y, cx, 20);
    let h = c.text_height().max(16);
    c.move_to(x, y, cx, h);
    h
}

/// Shows a message in a dialog of its own.
pub fn message(text: &str, icon: DialogIcon) {
    nh_winui::message(None, TITLE, text, icon, false);
}

/// Shows how to call this program: in the terminal, on Linux, if it was started
/// there.
pub fn usage(text: &str) {
    #[cfg(not(windows))]
    if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        return eprintln!("{}", text.trim_end());
    }
    message(text, DialogIcon::Error);
}

#[cfg(test)]
pub mod testing {
    use nh_winui::Window;
    use std::{
        io,
        ops::Deref,
        sync::{mpsc, Mutex, MutexGuard},
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    pub const SOON: Duration = Duration::from_secs(10);

    /// A window that runs on a thread of its own. One at a time, because the
    /// scaling the tests set is the process's.
    pub struct Running<T> {
        ui: T,
        destroy: fn(&T),
        thread: Option<JoinHandle<()>>,
        _one: MutexGuard<'static, ()>,
    }

    impl<T: Clone + Send + 'static> Running<T> {
        pub fn start(destroy: fn(&T), open: impl FnOnce() -> io::Result<(T, Window)> + Send + 'static) -> Running<T> {
            static ONE: Mutex<()> = Mutex::new(());
            let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let (tx, rx) = mpsc::channel();
            let thread = thread::spawn(move || {
                let (ui, w) = open().unwrap();
                tx.send(ui).unwrap();
                w.run();
            });
            Running { ui: rx.recv_timeout(SOON).expect("no window"), destroy, thread: Some(thread), _one: one }
        }
    }

    impl<T> Deref for Running<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.ui
        }
    }

    impl<T> Drop for Running<T> {
        fn drop(&mut self) {
            (self.destroy)(&self.ui);
            let _ = self.thread.take().map(JoinHandle::join);
        }
    }

    /// Waits until `f` is true.
    #[track_caller]
    pub fn wait_for(what: &str, f: impl Fn() -> bool) {
        let started = Instant::now();
        while !f() {
            assert!(started.elapsed() < SOON, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}
