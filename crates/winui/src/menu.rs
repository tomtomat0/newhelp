//! The tray icon's kinds and the entries of its menu.

use std::rc::Rc;

/// How many items a tray menu has at most.
pub(crate) const MAX_MENU_ITEMS: usize = 64;

/// Which icon the tray shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrayIcon {
    /// The plain program icon: permanent access is on, nobody is connected.
    Idle,
    /// Someone is connected. A new window's tray uses it until
    /// [`crate::Window::set_tray_icon`].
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
