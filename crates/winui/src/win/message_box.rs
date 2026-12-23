//! The message box of Windows itself.

use super::sys::wide;
use super::system::enable_visual_styles;
use crate::{DialogIcon, WindowHandle};
use std::ptr::null_mut;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The Windows message box, the fallback if a dialog window cannot be made: with OK,
/// or as a question with Yes and No (the default). Returns the button's ID.
pub(crate) fn message_box(
    owner: Option<&WindowHandle>,
    title: &str,
    text: &str,
    icon: DialogIcon,
    top_most: bool,
    question: bool,
) -> i32 {
    enable_visual_styles();
    let icon = match icon {
        DialogIcon::None => 0,
        DialogIcon::Info => MB_ICONINFORMATION,
        DialogIcon::Warning => MB_ICONWARNING,
        DialogIcon::Error => MB_ICONERROR,
        DialogIcon::Question => MB_ICONQUESTION,
    };
    let buttons = if question { MB_YESNO | MB_DEFBUTTON2 } else { MB_OK };
    let flags = buttons | icon | MB_SETFOREGROUND | if top_most { MB_TOPMOST } else { 0 };
    let owner = owner.filter(|o| !o.is_destroyed()).map_or(null_mut(), WindowHandle::hwnd);
    // SAFETY: NUL-terminated strings.
    unsafe { MessageBoxW(owner, wide(text).as_ptr(), wide(title).as_ptr(), flags) }
}
