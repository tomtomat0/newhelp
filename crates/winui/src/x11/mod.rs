//! The windows, on X11 (or XWayland), drawn by ourselves: a Linux PC has no toolkit
//! that is always there.

mod capture;
mod control;
mod desktop;
mod display;
mod icon;
mod keyboard;
mod menu;
mod paint;
mod raster;
mod surfaces;
mod text;
mod textbox;
mod tray;
mod window;

#[cfg(test)]
pub(crate) mod tests;

pub use capture::capture;
pub use control::Control;
pub use desktop::current_palette;
pub use display::{has_display, set_display_user};
pub use surfaces::Card;
pub use window::{has_font, init_dpi, Window};

pub(crate) use raster::{size, EMPTY};
pub(crate) use window::{primary_work_area, Native};

use crate::dialog::{IDNO, IDOK};
use crate::{DialogIcon, WindowHandle};

/// Stands in for a message or question no window can be made for (no screen, no font):
/// the text goes to the terminal, if there is one, and the answer is No.
pub(crate) fn message_box(
    _owner: Option<&WindowHandle>,
    title: &str,
    text: &str,
    _icon: DialogIcon,
    _top_most: bool,
    question: bool,
) -> i32 {
    eprintln!("{title}: {text}");
    if question {
        IDNO
    } else {
        IDOK
    }
}

/// Hooks for the tests and screenshots of programs that use this crate. They
/// apply to the whole process, so tests that use them must not run at the same
/// time.
pub mod testing {
    pub use super::desktop::set_palette;
    pub use super::text::set_no_fonts;
    use super::keyboard::{Code, Key};
    pub use super::window::set_dpi;
    pub use crate::dialog::{set_dialog_shot_hook, set_dialog_test_hook, PressDialog};
    pub use crate::handle::User;
    use crate::WindowHandle;
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::OnceLock,
    };
    use x11rb::rust_connection::RustConnection;

    /// Whether there is a screen for the tests: one of their own if Xvfb is
    /// installed, which goes when they end. Without one, tests that need it
    /// return at once. They reach no session bus.
    pub fn screen() -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        let ready = *READY.get_or_init(|| {
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus");
            if let Some(display) = xvfb() {
                std::env::set_var("DISPLAY", display);
                // The server ends with the last connection: this one ends with the tests.
                std::mem::forget(RustConnection::connect(None));
            }
            crate::has_display()
        });
        if !ready {
            println!("skipped: this test needs Xvfb (or a screen)");
        }
        ready
    }

    fn xvfb() -> Option<String> {
        let args = ["-displayfd", "1", "-screen", "0", "1600x1200x24", "-nolisten", "tcp", "-terminate"];
        let mut server = Command::new("Xvfb").args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let mut number = String::new();
        BufReader::new(server.stdout.take()?).read_line(&mut number).ok()?;
        (!number.trim().is_empty()).then(|| format!(":{}", number.trim()))
    }

    /// Does it, after what was posted to the window before.
    pub fn act(w: &WindowHandle, user: User) {
        w.post(move |w| {
            let code = match user {
                User::Enter => Code::Enter,
                User::Esc => Code::Escape,
                User::Close => return w.close_requested(),
            };
            w.key(Key { code, raw: 0, shift: false, ctrl: false, alt: false, held: false });
        });
    }

    /// The window's title.
    pub fn title(w: &WindowHandle) -> String {
        w.call(|w| w.title()).unwrap_or_default()
    }
}
