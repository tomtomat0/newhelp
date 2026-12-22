//! The tray icon and its menu.

use super::{options, Shared};
use nh_core::link::Status;
use nh_winui::{MenuItem, TrayIcon, Ui, Window};
use std::{cell::Cell, io, rc::Rc, sync::Arc, time::Duration};

/// How often the icon is tried again while Windows has no taskbar for it (at
/// logon).
const RETRY: Duration = Duration::from_secs(5);

/// A window that is never shown and owns the tray icon.
pub(super) struct Tray {
    pub w: Window,
    retrying: Cell<bool>,
    /// The turn-off question is open.
    asking: Cell<bool>,
}

pub(super) fn start() -> io::Result<Ui<Tray>> {
    let (ui, _thread) = Window::start(options(200, 100), |w| {
        w.set_on_close(|| {}); // only the program closes it
        Rc::new(Tray { w: w.clone(), retrying: Cell::new(false), asking: Cell::new(false) })
    })?;
    Ok(ui)
}

impl Tray {
    pub fn show(self: &Rc<Self>, icon: TrayIcon, tip: &str, menu: Vec<MenuItem>) {
        self.w.set_tray_icon(icon);
        self.w.set_tray_menu(menu);
        if self.w.add_tray(tip).is_err() {
            self.retry();
        }
    }

    /// Tries the icon again every [`RETRY`] until it shows. Windows adds it, too,
    /// once the taskbar starts.
    fn retry(self: &Rc<Self>) {
        if self.retrying.replace(true) {
            return;
        }
        let tray = self.clone();
        self.w.after(RETRY, move || {
            tray.retrying.set(false);
            if !tray.w.tray_on() && tray.w.add_tray(&tray.w.tray_tip()).is_err() {
                tray.retry();
            }
        });
    }
}

impl Shared {
    /// A menu item that runs `f` on the tray's thread.
    fn item(self: &Arc<Self>, key: &'static str, f: impl Fn(&Arc<Shared>) + 'static) -> MenuItem {
        let s = self.clone();
        MenuItem::new(self.t(key), move || f(&s))
    }

    /// Shows `st` in the tray (on its thread).
    pub(super) fn update_tray(self: &Arc<Self>, tray: &Rc<Tray>, st: &Status) {
        let mut menu = vec![self.item("menu_activity", |s| s.show_activity())];
        if st.connected {
            let on = st.screen_on;
            menu.push(self.item("screen_toggle", move |s| s.screen_clicked(!on)).checked(on));
        }
        let owner = tray.clone();
        menu.push(self.item("menu_turn_off", move |s| s.ask_turn_off(&owner)));
        if st.connected {
            menu.push(self.item("menu_end", |s| s.open_end()));
        }
        let (icon, tip) = match st.connected {
            true => (TrayIcon::Connected, "tray_connected_perm"),
            false => (TrayIcon::Idle, "tray_permanent"),
        };
        tray.show(icon, &self.tf(tip, &[&self.name(&st.supporter)]), menu);
    }

    /// Asks whether to turn permanent access off, and does (on the tray's
    /// thread).
    fn ask_turn_off(&self, tray: &Tray) {
        if tray.asking.replace(true) {
            return;
        }
        let supporter = self.state().status.supporter.clone();
        let yes = self.confirm_turn_off(None, &self.name(&supporter));
        tray.asking.set(false);
        if yes {
            self.actions.turn_off();
        }
    }
}
