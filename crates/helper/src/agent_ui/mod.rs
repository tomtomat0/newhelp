//! What the client sees of permanent access: the tray icon and its menu, the
//! connected banner at the top of the screen, the activity window (with the
//! Allow and screen view questions), the End session confirmation and the
//! summary of a session they missed, in German or English.
//!
//! Every window runs on a thread of its own. [`PartUi`] reaches them from any
//! thread; [`FallbackUi`] is the tray icon of a session part without a service
//! to talk to.

mod activity;
mod banner;
mod fallback;
mod summary;
mod tray;

pub use fallback::FallbackUi;

use crate::ui::{MIN_BUTTON, RING, TITLE};
use activity::{Activity, Question};
use banner::Banner;
use nh_core::{
    i18n::{t, tf},
    link::{typ, LinkError, Status, Summary},
    proto::Mode,
    textsafe, CancellationToken,
};
use nh_service::agent::{display_name, Actions, Ui as SessionUi, MAX_NAME};
use nh_session::text::mode_text;
use nh_winui::{ButtonKind, Control, DialogButton, DialogIcon, DialogSpec, Options, Ui, Window, WindowHandle};
use std::{
    collections::HashMap,
    fmt::Display,
    io,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    thread::JoinHandle,
    time::Duration,
};
use summary::SummaryWindow;
use tray::Tray;

// The layout the windows share, in DIPs.
const MARGIN: i32 = 24;
/// Under the bottom row of buttons.
const BELOW: i32 = 24 - RING;
/// Above an activity or summary window's first control.
const TOP: i32 = 20;
/// The least height a list gets.
const MIN_LIST: i32 = 56;

/// The most characters of an activity or summary line shown.
const MAX_LINE: usize = 300;
/// How long after a click on the screen view box the box shows the service's
/// state again (it says nothing if it refuses to switch on).
const RESYNC: Duration = Duration::from_secs(2);

/// What the End confirmation's buttons return.
const END_CANCEL: i32 = 1;
const END_ONLY: i32 = 2;
const END_TURN_OFF: i32 = 3;

/// The session part's windows. Clones are the same windows. Nothing shows
/// until the first status.
#[derive(Clone)]
pub struct PartUi(Arc<Shared>);

struct Shared {
    lang: String,
    actions: Arc<dyn Actions>,
    /// For tests: no window is ever shown.
    hidden: bool,
    /// How long a question's Allow stays disabled.
    allow_delay: Duration,
    windows: OnceLock<Windows>,
    state: Mutex<State>,
    notices: Notices,
}

struct Windows {
    tray: Ui<Tray>,
    banner: Ui<Banner>,
    activity: Ui<Activity>,
}

#[derive(Default)]
struct State {
    status: Status,
    /// Everything is closed for good.
    off: bool,
    /// Closes the open End confirmation.
    end: Option<(u64, CancellationToken)>,
    summaries: HashMap<u64, Ui<SummaryWindow>>,
    last_id: u64,
}

impl PartUi {
    /// Makes the windows in `lang` ("de" or "en"); `actions` gets what the
    /// client does.
    pub fn start(lang: &str, actions: Arc<dyn Actions>) -> io::Result<PartUi> {
        PartUi::start_with(lang, actions, false, nh_winui::ALLOW_DELAY)
    }

    fn start_with(lang: &str, actions: Arc<dyn Actions>, hidden: bool, allow_delay: Duration) -> io::Result<PartUi> {
        let shared = Arc::new(Shared {
            lang: lang.into(),
            actions,
            hidden,
            allow_delay,
            windows: OnceLock::new(),
            state: Mutex::default(),
            notices: Notices::default(),
        });
        let tray = tray::start()?;
        // A window made before the one that failed must not stay.
        let made = Banner::start(&shared).inspect_err(|_| tray.destroy());
        let banner = made?;
        let made = Activity::start(&shared).inspect_err(|_| {
            tray.destroy();
            banner.destroy();
        });
        let _ = shared.windows.set(Windows { tray, banner, activity: made? });
        Ok(PartUi(shared))
    }

    /// Waits until the client has closed the messages about what went wrong or
    /// was turned off. Call it after `off`, before the program exits. It
    /// blocks.
    pub fn wait(&self) {
        self.0.notices.wait();
    }
}

#[async_trait::async_trait]
impl SessionUi for PartUi {
    /// Shows the status: the tray icon always, with End session while
    /// connected, and the banner while connected.
    fn set_status(&self, status: Status) {
        let s = &self.0;
        let was_connected = {
            let mut st = s.state();
            if st.off {
                return;
            }
            std::mem::replace(&mut st.status, status.clone()).connected
        };
        let Some(w) = s.windows.get() else { return };
        let connected = status.connected;
        let (shared, st) = (s.clone(), status.clone());
        w.tray.post(move |tray| shared.update_tray(tray, &st));
        w.banner.post(move |b| b.update(&status));
        if !connected {
            s.close_end();
            if was_connected {
                w.activity.post(|a| a.close_screen_question());
            }
        }
    }

    fn add_activity(&self, line: &str) {
        let line = cut_line(line);
        if let Some(w) = self.0.windows.get() {
            w.activity.post(move |a| a.list.add_line(&line));
        }
    }

    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool {
        let s = &self.0;
        let text = s.tf("allow_prompt", &[&s.name(supporter), &mode_text(&s.lang, mode)]);
        s.ask(Question { text, screen: false }).await
    }

    async fn ask_screen(&self, supporter: &str, note: &str) -> bool {
        let s = &self.0;
        let (name, note) = (s.name(supporter), textsafe::cut(note, MAX_NAME));
        let text = match note.is_empty() {
            true => s.tf("screen_prompt", &[&name]),
            false => s.tf("screen_prompt_note", &[&name, &note]),
        };
        s.ask(Question { text, screen: true }).await
    }

    async fn show_summary(&self, summary: &Summary) -> bool {
        summary::show(&self.0, summary).await
    }

    fn turned_off(&self, result: Result<(), LinkError>) {
        let (key, icon) = match result {
            Ok(()) => ("turn_off_done", DialogIcon::Info),
            Err(LinkError::Remote(_)) => ("turn_off_error", DialogIcon::Error),
            Err(_) => ("turn_off_failed", DialogIcon::Error),
        };
        self.0.notices.show(self.0.t(key), icon);
    }

    fn request_failed(&self, what: &'static str, _error: LinkError) {
        let key = if what == typ::END_SESSION { "end_failed" } else { "screen_failed" };
        self.0.notices.show(self.0.t(key), DialogIcon::Error);
    }

    /// Closes every window for good.
    fn off(&self) {
        let s = &self.0;
        let summaries = {
            let mut st = s.state();
            st.off = true;
            std::mem::take(&mut st.summaries)
        };
        s.close_end();
        summaries.values().for_each(|w| w.destroy());
        if let Some(w) = s.windows.get() {
            w.activity.destroy();
            w.banner.destroy();
            w.tray.destroy();
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn t(&self, key: &'static str) -> &'static str {
        t(&self.lang, key)
    }

    fn tf(&self, key: &str, args: &[&dyn Display]) -> String {
        tf(&self.lang, key, args)
    }

    /// The supporter's name fit to show, "Your supporter" if nothing is left.
    fn name(&self, supporter: &str) -> String {
        display_name(&self.lang, supporter)
    }

    /// Asks in the activity window. Dropping the future closes the question.
    async fn ask(&self, q: Question) -> bool {
        let Some(w) = self.windows.get() else { return false };
        let asker = w.activity.call_async(|a| a.asker.handle().clone()).await;
        match asker {
            Some(asker) => asker.ask(q, self.allow_delay).await,
            None => false,
        }
    }

    /// Opens the activity window.
    fn show_activity(&self) {
        if let Some(w) = self.windows.get() {
            w.activity.post(|a| {
                a.show();
                a.w.flash();
            });
        }
    }

    /// Switches screen view on or off, from the banner's box or the menu.
    /// Ticking it while the supporter asks answers Allow.
    fn screen_clicked(self: &Arc<Self>, on: bool) {
        let Some(w) = self.windows.get() else { return };
        let s = self.clone();
        w.activity.post(move |a| {
            if on && a.asker.current().is_some_and(|q| q.screen) {
                a.asker.answer(true);
                return;
            }
            s.actions.screen_view(on);
            a.w.after(RESYNC, move || {
                let on = {
                    let st = s.state();
                    st.status.connected && st.status.screen_on
                };
                if let Some(w) = s.windows.get() {
                    w.banner.post(move |b| b.screen.set_checked(on));
                }
            });
        });
    }

    /// Asks whether to turn permanent access off for `name`.
    fn confirm_turn_off(&self, owner: Option<&WindowHandle>, name: &str) -> bool {
        // Without an owner to stay above, it stays above everything.
        nh_winui::ask_yes_no(
            owner,
            TITLE,
            &self.tf("turn_off_q", &[&name, &name]),
            DialogIcon::Warning,
            owner.is_none(),
        )
    }

    /// Closes the End confirmation if it is open.
    fn close_end(&self) {
        let end = self.state().end.take();
        if let Some((_, close)) = end {
            close.cancel();
        }
    }

    /// Asks whether to end the session: End session, End and turn off permanent
    /// access, or Cancel (Esc too). The question is a dialog on a thread of its
    /// own, one at a time and only while connected; it closes, doing nothing, if
    /// the session ends or the client turns off meanwhile.
    fn open_end(self: &Arc<Self>) {
        let close = CancellationToken::new();
        let (id, name) = {
            let mut st = self.state();
            if st.off || !st.status.connected || st.end.is_some() {
                return;
            }
            st.last_id += 1;
            st.end = Some((st.last_id, close.clone()));
            (st.last_id, self.name(&st.status.supporter))
        };
        let s = self.clone();
        std::thread::spawn(move || {
            let result = nh_winui::dialog(
                None,
                DialogSpec {
                    title: TITLE.into(),
                    heading: s.tf("end_confirm", &[&name]),
                    icon: DialogIcon::Question,
                    buttons: vec![
                        DialogButton::new(s.t("btn_cancel"), ButtonKind::Secondary, END_CANCEL),
                        DialogButton::new(s.t("btn_end_turn_off"), ButtonKind::Danger, END_TURN_OFF),
                        DialogButton::new(s.t("btn_end"), ButtonKind::Primary, END_ONLY),
                    ],
                    cancel_result: END_CANCEL,
                    top_most: true, // the banner is, too
                    close: Some(close.clone()),
                    ..DialogSpec::default()
                },
            );
            {
                let mut st = s.state();
                if st.end.as_ref().is_some_and(|(open, _)| *open == id) {
                    st.end = None;
                }
            }
            match result {
                _ if close.is_cancelled() => {} // the session ended meanwhile
                END_ONLY => s.actions.end_session(false),
                END_TURN_OFF => s.actions.end_session(true),
                _ => {}
            }
        });
    }
}

/// Messages in windows of their own, so no other window waits for them.
#[derive(Default)]
struct Notices(Mutex<Vec<JoinHandle<()>>>);

impl Notices {
    fn show(&self, text: impl Into<String>, icon: DialogIcon) {
        let text = text.into();
        let shown = std::thread::spawn(move || nh_winui::message(None, TITLE, &text, icon, true));
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|t| !t.is_finished());
        open.push(shown);
    }

    /// Waits until all of them are closed.
    fn wait(&self) {
        loop {
            let next = self.0.lock().unwrap_or_else(|e| e.into_inner()).pop();
            match next {
                Some(shown) => drop(shown.join()),
                None => return,
            }
        }
    }
}

/// Makes a line from the service fit to show.
fn cut_line(line: &str) -> String {
    let line = textsafe::printable(line);
    match line.char_indices().nth(MAX_LINE) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

/// The width a button's control needs for its text.
fn button_width(b: &Control) -> i32 {
    (b.text_width(&b.text()) + 2 * 20 + 2 * RING).max(MIN_BUTTON)
}

fn options(width: i32, height: i32) -> Options {
    Options { hidden: true, ..Options::new(TITLE, width, height) }
}

fn client_height(w: &Window) -> i32 {
    w.client_size().1
}

#[cfg(test)]
mod tests;
