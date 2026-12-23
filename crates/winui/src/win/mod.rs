//! The windows, on Win32.

mod buttons;
mod capture;
mod control;
mod draw;
mod marker;
mod message_box;
mod surfaces;
mod sys;
mod system;
mod tray;
mod window;

#[cfg(test)]
pub(crate) mod tests;

pub use capture::capture;
pub use control::Control;
pub use surfaces::Card;
pub use system::current_palette;
pub use window::{init_dpi, Window};

pub(crate) use message_box::message_box;
pub(crate) use sys::{size, EMPTY};
pub(crate) use window::{primary_work_area, Native};

/// Hooks for the tests and screenshots of programs that use this crate. They
/// apply to the whole process, so tests that use them must not run at the same
/// time.
pub mod testing {
    pub use super::system::set_palette;
    pub use super::window::set_dpi;
    pub use crate::dialog::{set_dialog_shot_hook, set_dialog_test_hook, PressDialog};
    pub use crate::handle::User;
    use crate::WindowHandle;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowTextW, PostMessageW, IDCANCEL, IDOK, WM_CLOSE, WM_COMMAND,
    };

    /// Whether there is a screen for the tests. There always is.
    pub fn screen() -> bool {
        true
    }

    /// Does it, after what was posted to the window before.
    pub fn act(w: &WindowHandle, user: User) {
        let (message, id) = match user {
            User::Enter => (WM_COMMAND, IDOK),
            User::Esc => (WM_COMMAND, IDCANCEL),
            User::Close => (WM_CLOSE, 0),
        };
        // SAFETY: these messages carry no pointers.
        unsafe { PostMessageW(w.hwnd(), message, id as usize, 0) };
    }

    /// The window's title.
    pub fn title(w: &WindowHandle) -> String {
        w.call(|w| {
            let mut buf = [0; 200];
            // SAFETY: the buffer has the size passed.
            let n = unsafe { GetWindowTextW(w.handle().hwnd(), buf.as_mut_ptr(), buf.len() as i32) };
            String::from_utf16_lossy(&buf[..n as usize])
        })
        .unwrap_or_default()
    }
}
