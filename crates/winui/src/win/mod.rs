//! The windows, on Win32.

mod buttons;
mod capture;
mod control;
mod dialog;
mod draw;
mod question;
mod steps;
mod surfaces;
mod sys;
mod system;
mod tray;
mod window;

#[cfg(test)]
mod tests;

pub use capture::{capture, overlaps};
pub use control::Control;
pub use dialog::{ask_yes_no, dialog, message, set_language, DialogButton, DialogIcon, DialogSpec};
pub use question::{Answer, Asker, AskerHandle, AskerHooks, ALLOW_DELAY};
pub use steps::Steps;
pub use surfaces::Card;
pub use system::current_palette;
pub use tray::{MenuItem, TrayIcon};
pub use window::{init_dpi, Options, Ui, Window, WindowHandle};

/// Hooks for the tests and screenshots of programs that use this crate. They
/// apply to the whole process, so tests that use them must not run at the same
/// time.
pub mod testing {
    pub use super::dialog::{set_dialog_shot_hook, set_dialog_test_hook, PressDialog};
    pub use super::system::set_palette;
    pub use super::window::set_dpi;
}
