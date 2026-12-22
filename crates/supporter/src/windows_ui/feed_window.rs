//! The live feed: one line per event, with Stop current command, Require
//! approval (Supervised) and End session. The buttons act on the session of
//! the selected line, or with no line selected on the only open session.

use super::RING;
use crate::{
    error::Error,
    feed::{self, feed_text, Feed, FeedEvent, BACKLOG, MAX_OUTCOME},
    manager::Manager,
};
use nh_core::CancellationToken;
use nh_winui::{Control, DialogIcon, Options, TextStyle, Ui, Window};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    future::Future,
    io,
    pin::Pin,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

// The layout, in DIPs.
pub(super) const WIDTH: i32 = 720;
pub(super) const HEIGHT: i32 = 440;
const MARGIN: i32 = 20;
const HINT_H: i32 = 34;
const BUTTON_H: i32 = 36;
const STOP_W: i32 = 190;
const SUPERVISE_W: i32 = 250;
const END_W: i32 = 130;
const MIN_LIST: i32 = 60;

/// The window's title, also of its messages.
const TITLE: &str = "NewHelp – activity";
/// How long what a button does may take, and then how long it has to end and
/// record that it failed.
const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
const ACTION_END: Duration = Duration::from_secs(5);

/// What the buttons do. None of it is a tool of the agent: only the human
/// supporter does this from here.
#[derive(Clone, Copy, Debug)]
pub(super) enum Action {
    Stop,
    Supervise,
    End,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Stop => "Stop current command",
            Action::Supervise => "Require approval",
            Action::End => "End session",
        }
    }
}

/// The sessions the buttons act on.
pub(super) trait Controls: Send + Sync {
    /// The open sessions' IDs.
    fn open(&self) -> Vec<String>;
    /// Gives up soon after `cancel`.
    fn act(self: Arc<Self>, cancel: CancellationToken, action: Action, id: String) -> Work;
}

pub(super) type Work = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

impl Controls for Manager {
    fn open(&self) -> Vec<String> {
        self.list().into_iter().map(|s| s.id).collect()
    }

    fn act(self: Arc<Self>, cancel: CancellationToken, action: Action, id: String) -> Work {
        Box::pin(async move {
            match action {
                Action::Stop => self.stop_current(&id).await?,
                Action::Supervise => self.set_supervised(&cancel, &id).await?,
                Action::End => self.end(&id).await?,
            }
            Ok(())
        })
    }
}

/// Does `action` to session `id`. After [`ACTION_TIMEOUT`] it is cancelled, not
/// dropped: the audit log has to say that it was tried and failed.
pub(super) async fn act(controls: Arc<dyn Controls>, action: Action, id: String) -> anyhow::Result<()> {
    let cancel = CancellationToken::new();
    let mut work = controls.act(cancel.clone(), action, id);
    if let Ok(r) = tokio::time::timeout(ACTION_TIMEOUT, &mut work).await {
        return r;
    }
    cancel.cancel();
    match tokio::time::timeout(ACTION_END, work).await {
        Ok(Err(e)) if !matches!(e.downcast_ref(), Some(Error::Canceled)) => Err(e),
        Ok(Ok(())) => Ok(()),
        _ => anyhow::bail!("timed out"),
    }
}

pub(super) type Hook<T> = Arc<dyn Fn(T) + Send + Sync>;

/// For tests: `hidden` never shows the window, `notice` replaces the message,
/// `opened` gets the window once it is made.
#[derive(Clone, Default)]
pub(super) struct TestOptions {
    pub hidden: bool,
    pub notice: Option<Hook<String>>,
    pub opened: Option<Hook<Ui<FeedWindow>>>,
}

/// The window, on its thread.
pub(super) struct FeedWindow {
    pub w: Window,
    controls: Arc<dyn Controls>,
    test: TestOptions,
    /// Where the buttons' work runs.
    runtime: tokio::runtime::Handle,
    ui: RefCell<Option<Ui<FeedWindow>>>,
    hint: Control,
    pub list: Control,
    pub stop: Control,
    pub supervise: Control,
    pub end: Control,
    /// The session of each line in the list.
    pub sessions: RefCell<VecDeque<String>>,
    /// How many times the window was shown, and minimised by closing it.
    pub shown: Cell<u32>,
    pub minimized: Cell<u32>,
}

/// Shows the live feed of `m`'s sessions. The window opens when the first
/// session connects; closing it only minimises it, so its buttons stay one
/// click away, and the next connect shows it again. Returns once `stop` is
/// cancelled and the window is gone; an error means the window cannot be made.
pub async fn run_feed_window(m: Arc<Manager>, stop: CancellationToken) -> anyhow::Result<()> {
    let feed = m.feed().clone();
    run(feed, m, stop, TestOptions::default()).await
}

pub(super) async fn run(
    feed: Arc<Feed>,
    controls: Arc<dyn Controls>,
    stop: CancellationToken,
    test: TestOptions,
) -> anyhow::Result<()> {
    /// Closes the window also if this future is dropped.
    struct Close(Ui<FeedWindow>);
    impl Drop for Close {
        fn drop(&mut self) {
            self.0.destroy();
        }
    }
    let mut events = feed.subscribe();
    drop(feed); // its end ends the subscription
    let mut window: Option<Close> = None;
    // The events before the first connect.
    let mut pending = VecDeque::new();
    loop {
        let e = tokio::select! {
            _ = stop.cancelled() => break,
            e = events.next() => match e {
                Some(e) => e,
                None => break,
            },
        };
        if let Some(w) = &window {
            w.0.post(move |f| f.show(&e));
            continue;
        }
        let connect = e.op == feed::op::CONNECT;
        if pending.len() == BACKLOG {
            pending.pop_front();
        }
        pending.push_back(e);
        if !connect {
            continue;
        }
        let (c, t) = (controls.clone(), test.clone());
        let ui = tokio::task::spawn_blocking(move || open(c, t).map(Close)).await??;
        for e in std::mem::take(&mut pending) {
            ui.0.post(move |f| f.show(&e));
        }
        if let Some(opened) = &test.opened {
            opened(ui.0.clone());
        }
        window = Some(ui);
    }
    if let Some(w) = window {
        w.0.destroy();
        w.0.destroyed().cancelled().await;
    }
    Ok(())
}

/// Makes the window, hidden. It needs an async runtime for the buttons.
pub(super) fn open(controls: Arc<dyn Controls>, test: TestOptions) -> io::Result<Ui<FeedWindow>> {
    let runtime = tokio::runtime::Handle::current();
    // `show` shows it, without taking the focus.
    let options = Options { hidden: true, ..Options::new(TITLE, WIDTH, HEIGHT) };
    let (ui, _thread) = Window::start(options, move |w| FeedWindow::new(w, controls, test, runtime))?;
    Ok(ui)
}

impl FeedWindow {
    fn new(
        w: &Window,
        controls: Arc<dyn Controls>,
        test: TestOptions,
        runtime: tokio::runtime::Handle,
    ) -> Rc<FeedWindow> {
        let hint = w.label(
            0,
            0,
            0,
            0,
            "What the AI agent does, as it happens. The buttons act on the session of the selected line, or the only open one.",
        );
        // The hint is small and wraps: it is two lines in a narrow window.
        hint.set_style(TextStyle::Small);
        hint.set_muted(true);
        let list = w.list_box(0, 0, 0, 0);
        list.set_style(TextStyle::Mono);
        let f = Rc::new(FeedWindow {
            w: w.clone(),
            controls,
            test,
            runtime,
            ui: RefCell::default(),
            hint,
            list,
            stop: w.button(0, 0, 0, 0, "Stop current command"),
            supervise: w.button(0, 0, 0, 0, "Require approval (Supervised)"),
            end: w.button(0, 0, 0, 0, "End session"),
            sessions: RefCell::default(),
            shown: Cell::new(0),
            minimized: Cell::new(0),
        });
        f.ui.replace(Some(w.bind(f.clone())));
        for (button, action) in [(&f.stop, Action::Stop), (&f.supervise, Action::Supervise), (&f.end, Action::End)] {
            let f = f.clone();
            button.set_on_click(move || f.act(action));
        }
        // Closing only minimises it: hidden, it would take the human's Stop,
        // Require approval and End away while a session is open.
        w.set_on_close({
            let f = f.clone();
            move || {
                f.minimized.set(f.minimized.get() + 1);
                if !f.test.hidden {
                    f.w.minimize();
                }
            }
        });
        w.set_on_resize({
            let f = f.clone();
            move |_, _| f.layout()
        });
        f.layout();
        f
    }

    /// Places the hint at the top, the buttons at the bottom and the list
    /// between them.
    fn layout(&self) {
        let (cx, cy) = self.w.client_size();
        let inner = cx - 2 * MARGIN;
        let buttons_y = cy - MARGIN - BUTTON_H;
        self.hint.move_to(MARGIN, MARGIN, inner, HINT_H);
        let list_y = MARGIN + HINT_H + 8;
        self.list.move_to(MARGIN, list_y, inner, (buttons_y - 16 - list_y).max(MIN_LIST));
        let button = |c: &Control, x, cx| c.move_to(x - RING, buttons_y - RING, cx + 2 * RING, BUTTON_H + 2 * RING);
        button(&self.stop, MARGIN, STOP_W);
        button(&self.supervise, MARGIN + STOP_W + 8, SUPERVISE_W);
        button(&self.end, cx - MARGIN - END_W, END_W);
    }

    /// Adds the event's line; a connect also shows the window, restoring it if
    /// it is minimised.
    pub fn show(&self, e: &FeedEvent) {
        self.add(&e.session_id, &e.line());
        if e.op == feed::op::CONNECT {
            self.shown.set(self.shown.get() + 1);
            if !self.test.hidden {
                self.w.show();
            }
        }
    }

    /// Adds a line about session `id` to the list, which keeps the last
    /// [`BACKLOG`].
    fn add(&self, id: &str, line: &str) {
        self.list.add_line(line);
        let mut sessions = self.sessions.borrow_mut();
        if sessions.len() == BACKLOG {
            sessions.pop_front();
        }
        sessions.push_back(id.into());
    }

    /// The session the buttons act on: the selected line's, or with no line
    /// selected the only open one. If the selected line's session has ended,
    /// nothing is done to another one (the supporter meant that one): they are
    /// told, as they are when no session is open, or several are and no line
    /// is selected.
    fn target(&self) -> Option<String> {
        let mut open = self.controls.open();
        let selected = self.list.selected().and_then(|i| self.sessions.borrow().get(i).cloned());
        let problem = match selected {
            Some(id) if open.contains(&id) => return Some(id),
            Some(id) => format!("Session {id} has ended. Select a line of an open session."),
            None if open.len() == 1 => return open.pop(),
            None if open.is_empty() => "No session is open.".into(),
            None => "Several sessions are open. Select a line of the session first.".into(),
        };
        match &self.test.notice {
            Some(notice) => notice(problem),
            None => nh_winui::message(Some(self.w.handle()), TITLE, &problem, DialogIcon::Info, false),
        }
        None
    }

    /// Does `action` to the target session, in the background; if it fails, a
    /// line says so.
    fn act(&self, action: Action) {
        let Some(id) = self.target() else { return };
        let Some(ui) = self.ui.borrow().clone() else { return };
        let work = act(self.controls.clone(), action, id.clone());
        self.runtime.spawn(async move {
            if let Err(e) = work.await {
                let now = chrono::Local::now().format("%H:%M:%S");
                let line =
                    format!("{now}  {id}  {} failed: {}", action.name(), feed_text(&format!("{e:#}"), MAX_OUTCOME));
                ui.post(move |f| f.add(&id, &line));
            }
        });
    }
}
