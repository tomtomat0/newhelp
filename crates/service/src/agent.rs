//! The session part (`helper.exe agent`): the small program the NewHelp
//! service starts in each logged-on user's session while permanent access is
//! on. Over the session's pipe ([`nh_core::link`]) it shows the client what the
//! service tells it (the tray icon, the connected banner, the activity list,
//! the summary of sessions they missed), answers the service's questions
//! (Allow, screen view), takes screenshots, reports how long the client has
//! been idle, and sends what the client does at the PC (End session, screen
//! view on or off, turn permanent access off).
//!
//! This is everything but the windows, which are behind [`Ui`].

use async_trait::async_trait;
use nh_core::{
    i18n::t,
    link::{
        self, typ, Activity, Answer, AskAllow, AskScreen, Conn, LinkError, PartHello, PartKind, Reply, Status, Summary,
        NO_BODY,
    },
    proto::{Envelope, Mode},
    textsafe,
    transport::DynConn,
    CancellationToken,
};
use nh_session::CaptureFn;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use tokio::time::{sleep, timeout};
use tokio_util::task::TaskTracker;

/// How often the part says how long the client has been idle.
pub const IDLE_EVERY: Duration = Duration::from_secs(30);
/// How long an Allow or screen view question stays open: no answer is no. The
/// service gives up on its side as long, but does not tell the part, so the
/// part closes the question itself.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(120);
/// Bounds End session and the screen view box.
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// Bounds a turn-off: the service answers once the PC's pairing is deleted.
const TURN_OFF_WAIT: Duration = Duration::from_secs(60);
/// How long [`turn_off`] waits for the service's status.
const STATUS_WAIT: Duration = Duration::from_secs(10);

/// The most characters of the supporter's name the client sees.
pub const MAX_NAME: usize = 80;

/// The supporter's name as the client sees it in `lang`: printable, cut to
/// [`MAX_NAME`] characters, "Your supporter" if nothing is left.
pub fn display_name(lang: &str, supporter: &str) -> String {
    let name = textsafe::cut(supporter, MAX_NAME);
    if name.is_empty() {
        return t(lang, "your_supporter").into();
    }
    name
}

/// What the client does at the PC. The methods may be called from any thread
/// and return at once; the request runs in the background.
pub trait Actions: Send + Sync {
    /// Ends the running session, turning permanent access off too if `turn_off`
    /// (the result then goes to [`Ui::turned_off`]).
    fn end_session(&self, turn_off: bool);
    /// Turns permanent access off (the result goes to [`Ui::turned_off`]).
    fn turn_off(&self);
    /// Switches screen view for the running session on or off.
    fn screen_view(&self, on: bool);
}

/// What the client sees. The methods that are not async must not wait for the
/// client. Dropping the future of a question or summary closes it.
#[async_trait]
pub trait Ui: Send + Sync {
    /// Shows who may connect and whether a session runs.
    fn set_status(&self, status: Status);
    /// Adds a line (localized, with the time) to the activity list.
    fn add_activity(&self, line: &str);
    /// Asks whether `supporter` may connect in `mode`.
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool;
    /// Asks whether `supporter` may see the screen, `note` saying why.
    async fn ask_screen(&self, supporter: &str, note: &str) -> bool;
    /// Shows a session the client missed until they click OK (false) or turn
    /// permanent access off (true).
    async fn show_summary(&self, summary: &Summary) -> bool;
    /// How this part's turn-off went: Ok once permanent access is off,
    /// [`LinkError::Remote`] if the service could not turn it off, another error
    /// if it did not answer.
    fn turned_off(&self, result: Result<(), LinkError>);
    /// The client's End session (`what` is [`typ::END_SESSION`]) or screen view
    /// switch ([`typ::SCREEN_TOGGLE`]) failed: the service answered with an
    /// error or not at all, and the link is still open (a closed link ends the
    /// session and the part anyway).
    fn request_failed(&self, what: &'static str, error: LinkError);
    /// Closes everything: permanent access is off.
    fn off(&self);
}

/// How long the client has not touched the PC, `None` if that is not known. It
/// may block for a moment.
pub type IdleFn = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

/// The session part's end of the link: [`Link::run`] serves the service's
/// messages, and its [`Actions`] send the client's.
pub struct Link {
    conn: Arc<Conn>,
    rt: tokio::runtime::Handle,
    /// Cancelled when `run` returns.
    stop: CancellationToken,
    /// Set while `run` runs: nothing new is started before or after.
    ui: Mutex<Option<Arc<dyn Ui>>>,
    tasks: TaskTracker,
    /// The service said off.
    off: AtomicBool,
}

/// The body of a message that must have one.
fn required<T: DeserializeOwned>(env: &Envelope) -> Option<T> {
    env.body.as_ref().and_then(|b| serde_json::from_str(b.get()).ok())
}

impl Link {
    /// The part's end of the link on the session's pipe. Call it in the tokio
    /// runtime that will do its work.
    pub fn new(conn: DynConn) -> Arc<Link> {
        Arc::new(Link {
            conn: Conn::new(conn),
            rt: tokio::runtime::Handle::current(),
            stop: CancellationToken::new(),
            ui: Mutex::default(),
            tasks: TaskTracker::new(),
            off: AtomicBool::new(false),
        })
    }

    /// Says part_hello, then serves the service until `cancel` ends, the link
    /// closes (an error: the service stopped) or the service says off (Ok, after
    /// [`Ui::off`]). Either way the caller then closes the UI and exits, so that
    /// an uninstall can delete the program. `capture` takes a screenshot (`None`:
    /// none can be taken); `idle` is reported at once and every [`IDLE_EVERY`].
    /// Questions still open are closed, and the last call to `ui` is made,
    /// before this returns. Call it once.
    pub async fn run(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        ui: Arc<dyn Ui>,
        capture: Option<CaptureFn>,
        idle: Option<IdleFn>,
    ) -> Result<(), LinkError> {
        if let Err(e) = self.conn.notify(typ::PART_HELLO, Some(&PartHello { kind: PartKind::Part })).await {
            self.conn.close();
            return Err(e);
        }
        *self.ui() = Some(ui.clone());
        if let Some(idle) = idle {
            let l = self.clone();
            self.spawn(|_| async move { l.report_idle(idle).await });
        }
        let handle = |env: Envelope| {
            let reply = self.handle(&ui, &capture, env);
            async { reply }
        };
        let ended = cancel.run_until_cancelled(self.conn.run(handle)).await.unwrap_or(LinkError::Closed);
        *self.ui() = None;
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        match self.off.load(Ordering::SeqCst) {
            true => Ok(()),
            false => Err(ended),
        }
    }

    fn ui(&self) -> MutexGuard<'_, Option<Arc<dyn Ui>>> {
        self.ui.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs what `f` makes in the background; `run` waits for it. It does
    /// nothing unless `run` is running.
    fn spawn<F: Future<Output = ()> + Send + 'static>(&self, f: impl FnOnce(Arc<dyn Ui>) -> F) {
        let ui = self.ui(); // locked until the task counts
        if let Some(ui) = &*ui {
            self.tasks.spawn_on(f(ui.clone()), &self.rt);
        }
    }

    async fn report_idle(&self, idle: IdleFn) {
        loop {
            let ask = idle.clone();
            let asked = tokio::task::spawn_blocking(move || ask());
            let Some(idle_for) = self.stop.run_until_cancelled(asked).await else { return };
            if let Some(idle_for) = idle_for.unwrap_or_default() {
                let sec = idle_for.as_secs().try_into().unwrap_or(i64::MAX);
                if self.conn.notify(typ::IDLE, Some(&link::Idle { sec })).await.is_err() {
                    return;
                }
            }
            if self.stop.run_until_cancelled(sleep(IDLE_EVERY)).await.is_none() {
                return;
            }
        }
    }

    /// Handles one message from the service.
    fn handle(self: &Arc<Self>, ui: &Arc<dyn Ui>, capture: &Option<CaptureFn>, env: Envelope) -> Option<Reply> {
        match env.typ.as_str() {
            typ::STATUS => {
                if let Some(status) = required(&env) {
                    ui.set_status(status);
                }
                return None;
            }
            typ::ACTIVITY => {
                if let Some(a) = required::<Activity>(&env) {
                    ui.add_activity(&a.line);
                }
                return None;
            }
            typ::OFF => {
                self.off.store(true, Ordering::SeqCst);
                ui.off();
                self.conn.close();
                return None;
            }
            _ if env.id.is_empty() => return None, // an unknown notification
            _ => {}
        }
        let (l, id) = (self.clone(), env.id.clone());
        match env.typ.as_str() {
            typ::ASK_ALLOW => {
                let Some(q) = required::<AskAllow>(&env) else { return Some(Reply::error("bad ask_allow")) };
                self.spawn(|ui| async move { l.answer(&id, ui.ask_allow(&q.supporter, q.mode)).await });
            }
            typ::ASK_SCREEN => {
                let Some(q) = required::<AskScreen>(&env) else { return Some(Reply::error("bad ask_screen")) };
                self.spawn(|ui| async move { l.answer(&id, ui.ask_screen(&q.supporter, &q.note)).await });
            }
            typ::CAPTURE => {
                let Some(capture) = capture.clone() else {
                    return Some(Reply::error("this session can't take screenshots"));
                };
                self.spawn(|_| async move {
                    let reply = match l.stop.run_until_cancelled(capture()).await {
                        None => return,
                        Some(Ok(img)) => Reply::new(typ::IMAGE, &img),
                        Some(Err(e)) => Reply::error(format!("{e:#}")),
                    };
                    let _ = l.conn.reply(&id, reply).await;
                });
            }
            typ::SUMMARY => {
                let Some(summary) = required::<Summary>(&env) else { return Some(Reply::error("bad summary")) };
                self.spawn(|ui| async move {
                    let Some(turn_off) = l.stop.run_until_cancelled(ui.show_summary(&summary)).await else {
                        return; // not read: the service offers it again
                    };
                    let _ = l.conn.reply(&id, Reply::ack()).await;
                    if turn_off {
                        l.request_turn_off(&*ui, typ::TURN_OFF, NO_BODY).await;
                    }
                });
            }
            _ => return Some(Reply::error("unknown message type")),
        }
        None
    }

    /// Answers request `id` with the client's answer to `question`, no after
    /// [`ASK_TIMEOUT`]. The question is closed then, and when `run` ends.
    async fn answer(&self, id: &str, question: impl Future<Output = bool>) {
        let answer = self.stop.run_until_cancelled(timeout(ASK_TIMEOUT, question)).await;
        if let Some(yes) = answer {
            let _ = self.conn.reply(id, Reply::new(typ::ANSWER, &Answer { yes: yes.unwrap_or(false) })).await;
        }
    }

    /// Sends a request and waits up to `limit` for the reply.
    async fn request<T: Serialize>(&self, limit: Duration, typ: &str, body: Option<&T>) -> Result<(), LinkError> {
        match self.stop.run_until_cancelled(timeout(limit, self.conn.request(typ, body))).await {
            None => Err(LinkError::Closed),
            Some(Err(_)) => Err(LinkError::Failed(format!("{typ}: timed out"))),
            Some(Ok(r)) => r.map(drop),
        }
    }

    /// Sends a turn-off request (turn_off, or end_session with turn_off) and
    /// tells `ui` how it went. If the link closed because the service said off,
    /// it went well.
    async fn request_turn_off<T: Serialize>(&self, ui: &dyn Ui, typ: &str, body: Option<&T>) {
        let r = self.request(TURN_OFF_WAIT, typ, body).await;
        ui.turned_off(r.or_else(|e| if self.off.load(Ordering::SeqCst) { Ok(()) } else { Err(e) }));
    }

    /// Sends a request whose failure `ui` is told, unless the link is closed
    /// (the service stopped or turned off: the session is over and the part
    /// exits).
    async fn request_or_report<T: Serialize>(&self, ui: &dyn Ui, typ: &'static str, body: &T) {
        if let Err(e) = self.request(REQUEST_WAIT, typ, Some(body)).await {
            if !self.off.load(Ordering::SeqCst) && !self.stop.is_cancelled() && !self.conn.done().is_cancelled() {
                ui.request_failed(typ, e);
            }
        }
    }
}

/// They do nothing unless [`Link::run`] is running.
impl Actions for Arc<Link> {
    fn end_session(&self, turn_off: bool) {
        let l = self.clone();
        let body = link::EndSession { turn_off };
        self.spawn(|ui| async move {
            match turn_off {
                true => l.request_turn_off(&*ui, typ::END_SESSION, Some(&body)).await,
                false => l.request_or_report(&*ui, typ::END_SESSION, &body).await,
            }
        });
    }

    fn turn_off(&self) {
        let l = self.clone();
        self.spawn(|ui| async move { l.request_turn_off(&*ui, typ::TURN_OFF, NO_BODY).await });
    }

    /// The service only lets the unlocked console's part switch it on; the
    /// status it sends then shows whether it is.
    fn screen_view(&self, on: bool) {
        let l = self.clone();
        self.spawn(|ui| async move { l.request_or_report(&*ui, typ::SCREEN_TOGGLE, &link::ScreenToggle { on }).await });
    }
}

/// `helper.exe agent --turn-off` on the session's pipe: says
/// part_hello{turn_off}, waits for the service's status, asks `confirm` with
/// the supporter's name from it, and if confirmed sends turn_off and waits for
/// the ack (the service sends it once the PC's pairing is deleted). Returns
/// whether permanent access was turned off; [`LinkError::Remote`] if the
/// service could not, another error if the link failed.
pub async fn turn_off<F: Future<Output = bool>>(
    conn: DynConn,
    confirm: impl FnOnce(String) -> F,
) -> Result<bool, LinkError> {
    let conn = Conn::new(conn);
    let (tx, mut statuses) = tokio::sync::mpsc::unbounded_channel();
    let reading = conn.run(|env| {
        if env.typ == typ::STATUS {
            if let Some(status) = required::<Status>(&env) {
                let _ = tx.send(status);
            }
        }
        async { None }
    });
    let asking = async {
        conn.notify(typ::PART_HELLO, Some(&PartHello { kind: PartKind::TurnOff })).await?;
        let status = tokio::select! {
            s = timeout(STATUS_WAIT, statuses.recv()) => s.ok().flatten().ok_or_else(|| LinkError::Failed("the service sent no status".into()))?,
            _ = conn.done().cancelled() => return Err(LinkError::Closed),
        };
        if !confirm(status.supporter).await {
            return Ok(false);
        }
        match timeout(TURN_OFF_WAIT, conn.request(typ::TURN_OFF, NO_BODY)).await {
            Err(_) => Err(LinkError::Failed("the service did not answer in time".into())),
            Ok(r) => r.map(|_| true),
        }
    };
    // The reader ends first only if the link fails; that ends the rest too.
    let (reading, asking) = (std::pin::pin!(reading), std::pin::pin!(asking));
    match futures_util::future::select(asking, reading).await {
        futures_util::future::Either::Left((r, _)) => r, // dropping the reader closes the link
        futures_util::future::Either::Right((_, asking)) => asking.await,
    }
}

#[cfg(not(windows))]
pub use crate::linux::idle;

/// How long the client has not touched this session's keyboard or mouse; 0 if
/// Windows can't say.
#[cfg(windows)]
pub fn idle() -> Option<Duration> {
    use windows_sys::Win32::{
        System::SystemInformation::GetTickCount,
        UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    };
    let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: last is a LASTINPUTINFO of the size it says.
    let (ok, now) = unsafe { (GetLastInputInfo(&mut last), GetTickCount()) };
    if ok == 0 {
        return Some(Duration::ZERO);
    }
    // The ticks wrap every 49.7 days.
    Some(Duration::from_millis(now.wrapping_sub(last.dwTime).into()))
}

#[cfg(test)]
mod tests;
