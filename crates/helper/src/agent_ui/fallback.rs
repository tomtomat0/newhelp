//! What the session part shows when it cannot reach a verified NewHelp service
//! although it is installed (another program holds the pipe, or there is none):
//! permanent access may be on, so the client must still see a tray icon, saying
//! so honestly, with a way to read what it means and to try turning permanent
//! access off.

use super::{
    tray::{self, Tray},
    Notices,
};
use nh_core::i18n::{t, tf};
use nh_winui::{DialogIcon, MenuItem, TrayIcon, Ui};
use std::{io, sync::Arc};

pub struct FallbackUi {
    tray: Ui<Tray>,
    notices: Arc<Notices>,
}

impl FallbackUi {
    /// Shows the tray icon in `lang`. `reason` says in that language what
    /// failed, for the details; `turn_off` runs the turn-off flow, on a thread
    /// of its own.
    pub fn start(lang: &str, reason: &str, turn_off: impl Fn() + Send + Sync + 'static) -> io::Result<FallbackUi> {
        let tray = tray::start()?;
        let notices = Arc::new(Notices::default());
        let (details, tip) = (tf(lang, "service_failed_info", &[&reason]), t(lang, "tray_service_failed").to_string());
        let (menu_details, menu_turn_off) = (t(lang, "menu_details").to_string(), t(lang, "menu_turn_off").to_string());
        let (boxes, turn_off) = (notices.clone(), Arc::new(turn_off));
        tray.post(move |tray| {
            let menu = vec![
                MenuItem::new(menu_details, move || boxes.show(details.as_str(), DialogIcon::Warning)),
                MenuItem::new(menu_turn_off, move || {
                    let turn_off = turn_off.clone();
                    std::thread::spawn(move || turn_off());
                }),
            ];
            tray.show(TrayIcon::Idle, &tip, menu);
        });
        Ok(FallbackUi { tray, notices })
    }

    /// Removes the icon.
    pub fn close(&self) {
        self.tray.destroy();
    }

    /// Waits until the client has closed the details. It blocks.
    pub fn wait(&self) {
        self.notices.wait();
    }

    #[cfg(test)]
    pub(super) fn tray(&self) -> &Ui<Tray> {
        &self.tray
    }
}
