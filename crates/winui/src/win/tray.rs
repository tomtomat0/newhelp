//! The window's icon in the notification area and its menu.

use super::sys::{copy_wide, size_of, wide};
use super::system::{app_icon, small_icon_size, AppIcon};
use super::window::{last_error, Window, WM_TRAY};
use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    NOTIFY_ICON_DATA_FLAGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TRAY_ID: u32 = 1;
/// The command ID of the menu's first item; control IDs count up from 100, far
/// below.
const MENU_FIRST_ID: u16 = 0xE000;
const MAX_MENU_ITEMS: usize = 64;

/// Which icon the tray shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrayIcon {
    /// The plain program icon: permanent access is on, nobody is connected.
    Idle,
    /// Someone is connected. A new window's tray uses it until
    /// [`Window::set_tray_icon`].
    #[default]
    Connected,
}

/// One entry of the tray icon's menu.
#[derive(Clone)]
pub struct MenuItem {
    pub text: String,
    on_click: Rc<dyn Fn()>,
    /// Greys the item out; choosing it does nothing.
    pub disabled: bool,
    /// Ticks the item.
    pub checked: bool,
}

impl MenuItem {
    /// An item that runs `on_click` on the window's thread when it is chosen.
    pub fn new(text: impl Into<String>, on_click: impl Fn() + 'static) -> MenuItem {
        MenuItem { text: text.into(), on_click: Rc::new(on_click), disabled: false, checked: false }
    }

    pub fn checked(self, checked: bool) -> MenuItem {
        MenuItem { checked, ..self }
    }

    pub fn disabled(self, disabled: bool) -> MenuItem {
        MenuItem { disabled, ..self }
    }

    /// Does what choosing the item does. For tests.
    pub fn click(&self) {
        if !self.disabled {
            (self.on_click)();
        }
    }
}

/// A window's tray icon.
#[derive(Default)]
pub(crate) struct Tray {
    on: Cell<bool>,
    /// The icon was added and not removed since, so it is added again (or at last)
    /// when Explorer's taskbar starts.
    wanted: Cell<bool>,
    tip: RefCell<String>,
    icon: Cell<TrayIcon>,
    menu: RefCell<Vec<MenuItem>>,
}

impl Tray {
    /// Drops the menu's callbacks; the window is gone.
    pub fn release(&self) {
        let old = self.menu.take();
        drop(old);
    }
}

impl Window {
    pub(crate) fn tray_data(&self, flags: NOTIFY_ICON_DATA_FLAGS, tip: &str) -> NOTIFYICONDATAW {
        // SAFETY: plain data.
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>();
        d.hWnd = self.hwnd();
        d.uID = TRAY_ID;
        d.uFlags = flags;
        d.uCallbackMessage = WM_TRAY;
        if flags & NIF_ICON != 0 {
            let icon = match self.tray_icon() {
                TrayIcon::Idle => AppIcon::App,
                TrayIcon::Connected => AppIcon::Connected,
            };
            d.hIcon = app_icon(icon, small_icon_size(self.0.dpi.get()));
        }
        copy_wide(&mut d.szTip, tip);
        d
    }

    fn notify_icon(&self, message: u32, flags: NOTIFY_ICON_DATA_FLAGS, tip: &str) -> bool {
        // SAFETY: a structure of the size it says.
        unsafe { Shell_NotifyIconW(message, &self.tray_data(flags, tip)) != 0 }
    }

    /// Shows the window's icon in the notification area with `tip` as its tooltip (cut
    /// to 127 characters). Clicking the icon opens the tray menu if there is one
    /// ([`Window::set_tray_menu`]), else brings the window to the front. If the icon is
    /// already shown, only the tooltip changes. If it can't be shown (no taskbar yet,
    /// as at logon), the error is returned and the icon is added when Explorer's taskbar
    /// starts.
    pub fn add_tray(&self, tip: &str) -> io::Result<()> {
        let t = &self.0.tray;
        if t.on.get() {
            self.set_tray_tip(tip);
            return Ok(());
        }
        t.tip.replace(tip.into());
        t.wanted.set(true);
        if !self.notify_icon(NIM_ADD, NIF_MESSAGE | NIF_ICON | NIF_TIP, tip) {
            return Err(last_error("Shell_NotifyIcon"));
        }
        t.on.set(true);
        Ok(())
    }

    /// Whether the tray icon is shown.
    pub fn tray_on(&self) -> bool {
        self.0.tray.on.get()
    }

    /// The tray icon's tooltip (the last one set).
    pub fn tray_tip(&self) -> String {
        self.0.tray.tip.borrow().clone()
    }

    /// Changes the tray icon's tooltip; it does nothing if there is no tray icon.
    pub fn set_tray_tip(&self, tip: &str) {
        let t = &self.0.tray;
        if !t.on.get() && !t.wanted.get() {
            return;
        }
        t.tip.replace(tip.into());
        if t.on.get() {
            self.notify_icon(NIM_MODIFY, NIF_TIP, tip);
        }
    }

    /// Picks the tray icon, shown or not yet.
    pub fn set_tray_icon(&self, icon: TrayIcon) {
        self.0.tray.icon.set(icon);
        if self.tray_on() {
            self.notify_icon(NIM_MODIFY, NIF_ICON, "");
        }
    }

    /// The tray icon picked last.
    pub fn tray_icon(&self) -> TrayIcon {
        self.0.tray.icon.get()
    }

    /// Removes the tray icon, if any. Destroying the window removes it too.
    pub fn remove_tray(&self) {
        self.0.tray.wanted.set(false);
        if self.0.tray.on.replace(false) {
            self.notify_icon(NIM_DELETE, 0, "");
        }
    }

    /// Sets the menu a left or right click on the tray icon opens (none: a click brings
    /// the window to the front). At most 64 items.
    pub fn set_tray_menu(&self, mut items: Vec<MenuItem>) {
        items.truncate(MAX_MENU_ITEMS);
        let old = self.0.tray.menu.replace(items);
        drop(old); // not while borrowed
    }

    /// The tray menu's items.
    pub fn tray_menu(&self) -> Vec<MenuItem> {
        self.0.tray.menu.borrow().clone()
    }

    /// Runs the item of the current menu with command `id`; false if there is none.
    pub(crate) fn run_tray_item(&self, id: u16) -> bool {
        run_item(&self.tray_menu(), id)
    }

    /// Handles a mouse event on the tray icon.
    pub(crate) fn tray_event(&self, event: u32) {
        let has_menu = !self.0.tray.menu.borrow().is_empty();
        match event {
            WM_LBUTTONUP | WM_RBUTTONUP if has_menu => self.show_tray_menu(),
            WM_LBUTTONUP | WM_LBUTTONDBLCLK if !has_menu => self.restore(),
            _ => {}
        }
    }

    /// Adds the icon again when Explorer has started its taskbar anew.
    pub(crate) fn taskbar_created(&self) {
        let t = &self.0.tray;
        if t.on.replace(false) || t.wanted.get() {
            let _ = self.add_tray(&self.tray_tip()); // it stays wanted
        }
    }

    /// Opens the tray menu at the mouse pointer and runs the item chosen. The items are
    /// the ones at the moment it opened, even if they are changed meanwhile.
    fn show_tray_menu(&self) {
        let items = self.tray_menu();
        let Some(menu) = Menu::new(&items) else { return };
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: valid handles and out pointer.
        let id = unsafe {
            GetCursorPos(&mut at);
            // The menu closes on a click elsewhere only if the window is in front.
            SetForegroundWindow(self.hwnd());
            let flags = TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_NONOTIFY | TPM_RETURNCMD;
            let id = TrackPopupMenu(menu.0, flags, at.x, at.y, 0, self.hwnd(), std::ptr::null());
            PostMessageW(self.hwnd(), WM_NULL, 0, 0);
            id
        };
        if id != 0 && !self.is_destroyed() {
            run_item(&items, id as u16);
        }
    }
}

/// Runs the item with command `id`; false if there is none.
fn run_item(items: &[MenuItem], id: u16) -> bool {
    let item = id.checked_sub(MENU_FIRST_ID).and_then(|i| items.get(usize::from(i)));
    if let Some(item) = item {
        item.click();
    }
    item.is_some()
}

/// The command ID of item `i`.
pub(crate) fn menu_id(i: usize) -> u16 {
    MENU_FIRST_ID + i as u16
}

/// A popup menu, destroyed on drop.
pub(crate) struct Menu(pub HMENU);

impl Menu {
    pub fn new(items: &[MenuItem]) -> Option<Menu> {
        // SAFETY: NUL-terminated texts, which Windows copies.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            for (i, item) in items.iter().enumerate() {
                let flags =
                    MF_STRING | if item.disabled { MF_GRAYED } else { 0 } | if item.checked { MF_CHECKED } else { 0 };
                AppendMenuW(menu, flags, menu_id(i).into(), wide(&item.text).as_ptr());
            }
            Some(Menu(menu))
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { DestroyMenu(self.0) };
    }
}
