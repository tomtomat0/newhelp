//! One session: [`serve`] asks the helpee to allow the supporter, then
//! executes requests while enforcing the session mode and time limits.

use crate::{
    classify::{Classifier, Verdict},
    exec::Executor,
    files,
    text::{activity_line, note_or, path_detail},
};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use nh_core::{
    proto::{self, typ, Envelope, Hello, Image, Mode, PairRequest, PairResult, RunResult, Shell},
    secure::{Channel, SecureError, MAX_PLAINTEXT},
    CancellationToken,
};
use nh_platform::device::Release;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, sleep_until, timeout, Instant},
};

/// The timeout of a run that does not ask for one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// The longest timeout a run may ask for.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(3600);
/// The longest a session may last.
pub const MAX_SESSION: Duration = Duration::from_secs(8 * 3600);
/// Ends a session when no request has been received for this long.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Closes a screen view question the helpee has not answered, which then
/// counts as no: the supporter's session must not wait for hours.
pub const ASK_SCREEN_VIEW_TIMEOUT: Duration = Duration::from_secs(120);

/// Bounds the work with files that one request asks for. What a network drive
/// whose server is gone was asked never returns.
const FILE_LIMIT: Duration = Duration::from_secs(60);
/// How long such work may go on once it is to stop, before nobody waits for it
/// any more.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// Bounds every message the helper sends.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest encoded reply the helper sends: the channel's limit less some
/// headroom.
const MAX_REPLY: usize = MAX_PLAINTEXT - 4096;
/// The length of the supporter's Ed25519 public key.
const SUPPORTER_KEY_SIZE: usize = 32;

/// `End.reason` when the helper closes the session without a reason of its own.
pub const REASON_CLOSED: &str = "helper closed";
const REASON_IDLE: &str = "idle";
const REASON_TIME_LIMIT: &str = "time limit";

/// Why [`serve`] did not run a session to its normal end.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The helpee did not allow the session.
    #[error("session denied by the helpee")]
    Denied,
    /// Another session holds the PC; the supporter was told so. `supporter`
    /// is whose it most likely is, "" if not known.
    #[error("{}", proto::ERR_PC_BUSY)]
    PcBusy { supporter: String },
    /// Nobody else holds the PC, but its session lock could not be taken (the
    /// data folder is not safe to use, for example): the session is refused
    /// all the same, and the supporter was told why.
    #[error("the session lock could not be taken: {0}")]
    SessionLock(anyhow::Error),
    /// Cancelled before the helpee had allowed the session.
    #[error("cancelled")]
    Cancelled,
    /// The supporter broke the protocol.
    #[error("{0}")]
    Protocol(String),
    /// The channel failed.
    #[error("connection lost: {0}")]
    Connection(SecureError),
    #[error("send {0}: timed out")]
    SendTimeout(&'static str),
}

/// Ends a session from outside, with the reason the supporter is told.
/// Clones share their state.
#[derive(Clone, Debug, Default)]
pub struct CancelReason {
    token: CancellationToken,
    reason: Arc<OnceLock<Option<String>>>,
}

impl CancelReason {
    pub fn new() -> CancelReason {
        CancelReason::default()
    }

    /// Cancels without a reason of its own: "helper closed". Only the first
    /// cancel counts.
    pub fn cancel(&self) {
        let _ = self.reason.set(None);
        self.token.cancel();
    }

    /// Cancels, giving `reason` (such as [`proto::REASON_ENDED_AT_PC`]).
    pub fn cancel_with(&self, reason: impl Into<String>) {
        let _ = self.reason.set(Some(reason.into()));
        self.token.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.token.cancelled().await;
    }

    /// What `end` says when the session ends because of this.
    pub fn reason(&self) -> &str {
        self.reason.get().and_then(Option::as_deref).unwrap_or(REASON_CLOSED)
    }
}

/// Who asks for a session. `verified`: the relay or a pinned key vouches for
/// the name; in the local network it is only what they call themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supporter {
    pub name: String,
    pub verified: bool,
}

/// Whether someone is at the PC's screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Someone is logged in and the screen is unlocked.
    User,
    /// Someone is logged in, but the screen is locked.
    Locked,
    /// Nobody is logged in.
    Nobody,
}

/// What happened, for the helpee's activity log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityKind {
    /// Detail: the supporter's label.
    Connected,
    /// Detail: note, or first line of the script; also for the next two.
    RanReadOnly,
    RanChange,
    ApprovalAsked,
    /// Detail: reason.
    Ended,
    /// Detail: note, or the path; also for the next two.
    ReadFile,
    ListDir,
    WroteFile,
    /// Detail: note, if any; also for the next two.
    Screenshot,
    SystemInfo,
    ScreenViewAsked,
    /// The supporter stopped the running request; no detail.
    Stopped,
    /// The supporter switched to Supervised; no detail.
    ModeSupervised,
    /// Detail: the supporter's name, then "\n" and the note if there is one.
    PermanentOn,
}

/// The helpee-facing user interface. `activity`, `ended` and `mode_changed`
/// are never called at the same time as each other, but `activity` and
/// `mode_changed` may be called while `ask_screen_view` waits;
/// `screen_view_on` may be called at any time.
#[async_trait]
pub trait Ui: Send + Sync {
    /// Asks the helpee whether `supporter` (a label, fit to show) may connect
    /// in `mode`. Dropping the future closes the question.
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool;
    fn activity(&self, kind: ActivityKind, detail: &str);
    fn ended(&self, reason: &str);
    /// Whether the helpee has switched screen view on.
    fn screen_view_on(&self) -> bool;
    /// Asks the helpee to switch screen view on for `supporter` (a label),
    /// showing `note` (the supporter's reason, already made printable and cut;
    /// "" if none), and returns whether it is on afterwards. Dropping the
    /// future closes the question.
    async fn ask_screen_view(&self, supporter: &str, note: &str) -> bool;
    /// The session's mode is now `mode` (only ever Auto → Supervised).
    fn mode_changed(&self, mode: Mode);
}

/// Why [`LockFn`] refused the session.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another session holds the PC. `supporter` is whose it most likely is
    /// (the one the PC is paired with; "" if not known), for the helpee.
    #[error("another session holds this PC")]
    Busy { supporter: String },
    /// The data folder or the lock in it is not safe to use.
    #[error("{0}")]
    Unsafe(anyhow::Error),
    #[error("{0}")]
    Failed(anyhow::Error),
}

impl From<nh_platform::device::Error> for LockError {
    fn from(e: nh_platform::device::Error) -> LockError {
        match e {
            nh_platform::device::Error::Unsafe(_) => LockError::Unsafe(e.into()),
            e => LockError::Failed(e.into()),
        }
    }
}

pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;
pub type CaptureFn = Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<Image>> + Send + Sync>;
/// The token is cancelled when the supporter stops the request or the session ends.
pub type SystemInfoFn =
    Arc<dyn Fn(CancellationToken) -> BoxFuture<'static, anyhow::Result<Box<RawValue>>> + Send + Sync>;
pub type WaitRetryFn = Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;
/// The token is cancelled when the supporter stops the request or the session ends.
pub type PairFn = Arc<
    dyn Fn(CancellationToken, Supporter, PairRequest) -> BoxFuture<'static, anyhow::Result<PairResult>> + Send + Sync,
>;
pub type PresenceFn = Arc<dyn Fn() -> Presence + Send + Sync>;
pub type LockFn = Arc<dyn Fn() -> Result<Release, LockError> + Send + Sync>;

/// [`serve`]'s collaborators.
#[derive(Clone)]
pub struct Deps {
    pub ui: Arc<dyn Ui>,
    pub exec: Arc<dyn Executor>,
    pub classify: Arc<dyn Classifier>,
    /// Describes this PC; `serve` fills in mode, version and caps before
    /// sending it as hello.
    pub info: Hello,
    /// Takes a picture of the helpee's screen. It is dropped when the
    /// supporter stops the request or the session ends.
    pub capture: Option<CaptureFn>,
    /// Describes this PC for a system_info request.
    pub system_info: Option<SystemInfoFn>,
    /// Gets each line of the helpee's activity log: the session's start and
    /// end with the supporter's name and every activity, in the helpee's
    /// language (`info.lang`), without the time. It must not block;
    /// [`crate::ActivityLog::add`] is one.
    pub log: Option<LogFn>,
    /// Called by [`crate::run_client`] after several failed handshakes in a
    /// row, so that nobody can keep guessing codes: it asks the helpee and
    /// returns once they want a new code, or an error to give up. `None`
    /// gives up. Dropping the future closes the question.
    pub wait_retry: Option<WaitRetryFn>,
    /// Sets up permanent access for a pair_request: it asks the helpee and, if
    /// they allow it, sets the PC up. It is never dropped half way; when its
    /// token is cancelled it closes its question. `None`: this helper can't
    /// set up permanent access, and pair_request is refused.
    pub pair: Option<PairFn>,
    /// Whether someone is at the PC's screen, for screenshot and
    /// ask_screen_view. `None`: always [`Presence::User`].
    pub presence: Option<PresenceFn>,
    /// Called after start and before the helpee is asked; an error refuses the
    /// session. The guard is dropped once the session has ended.
    pub lock: Option<LockFn>,
}

impl Deps {
    /// Deps with only what every session needs.
    pub fn new(ui: Arc<dyn Ui>, exec: Arc<dyn Executor>, classify: Arc<dyn Classifier>, info: Hello) -> Deps {
        Deps {
            ui,
            exec,
            classify,
            info,
            capture: None,
            system_info: None,
            log: None,
            wait_retry: None,
            pair: None,
            presence: None,
            lock: None,
        }
    }
}

/// Runs one session over `ch` with `supporter`. The first message must be
/// start; the helpee is asked to allow it. Returns `Ok` when the session ends
/// normally (end from the supporter, cancelled, idle or time limit), and an
/// error if it was refused, cancelled before the helpee allowed it, if the
/// channel fails or the supporter breaks the protocol. The caller closes `ch`.
pub async fn serve(cancel: &CancelReason, ch: Arc<Channel>, supporter: &Supporter, d: Deps) -> Result<(), ServeError> {
    let lang = d.info.lang.clone();
    let s = Arc::new(Session {
        ui: LockedUi {
            ui: d.ui.clone(),
            log: d.log.clone(),
            supporter: supporter.name(&lang),
            lang: lang.clone(),
            mode: Mode::Supervised.into(),
        },
        label: supporter.label(&lang),
        supporter: supporter.clone(),
        lang,
        ch: ch.clone(),
        d,
    });

    // One long-lived reader, so that the connection's pings are answered even
    // while a reply is being sent.
    let (tx, mut msgs) = mpsc::channel(1);
    let _reader = AbortOnDrop(tokio::spawn(async move {
        loop {
            let m = ch.recv().await;
            let failed = m.is_err();
            if tx.send(m).await.is_err() || failed {
                return;
            }
        }
    }));

    let (mode, start_id) = s.await_start(cancel, &mut msgs).await?;
    // The PC's session lock is taken once a supporter has asked for a session,
    // and held until this returns.
    let _lock = s.take_lock(&start_id).await?;
    match s.ask_allow(cancel, &mut msgs, mode).await? {
        Answer::Yes => {}
        Answer::EndedEarly => return Ok(()),
        Answer::No => {
            s.send(typ::DENIED, "", &proto::Denied {}).await?;
            return Err(ServeError::Denied);
        }
    }
    // The clock starts before hello, so that the peer can't see the session
    // before its deadlines are set.
    let start = Instant::now();
    let hello = Hello {
        mode,
        version: nh_core::version::VERSION.into(),
        caps: Some(caps(&s.d)),
        shell: Shell::HERE,
        ..s.d.info.clone()
    };
    s.send(typ::HELLO, "", &hello).await?;
    s.ui.set_mode(mode);
    s.ui.activity(ActivityKind::Connected, &s.label);
    s.run(cancel, &mut msgs, mode, start).await
}

/// The capabilities hello lists.
fn caps(d: &Deps) -> Vec<String> {
    let mut c = proto::LEGACY_CAPS.to_vec();
    if d.pair.is_some() {
        c.push(proto::cap::PERMANENT_SETUP);
    }
    if d.info.permanent {
        c.push(proto::cap::PERMANENT);
    }
    c.into_iter().map(String::from).collect()
}

/// The UI calls that must not happen at the same time: the session loop makes
/// some while a request's worker makes others. Also writes each activity to
/// [`Deps::log`], so that every UI gets the helpee's activity log.
struct LockedUi {
    ui: Arc<dyn Ui>,
    log: Option<LogFn>,
    lang: String,
    supporter: String,
    /// The session's mode, for the log.
    mode: Mutex<Mode>,
}

impl LockedUi {
    fn activity(&self, kind: ActivityKind, detail: &str) {
        let mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        self.ui.activity(kind, detail);
        if let Some(log) = &self.log {
            log(&activity_line(&self.lang, *mode, &self.supporter, kind, detail));
        }
    }

    fn ended(&self, reason: &str) {
        let _mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        self.ui.ended(reason);
    }

    fn mode_changed(&self, new: Mode) {
        let mut mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        *mode = new;
        self.ui.mode_changed(new);
    }

    fn set_mode(&self, new: Mode) {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = new;
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type Inbound = Result<Vec<u8>, SecureError>;
type Inbox = mpsc::Receiver<Inbound>;

/// The next message; the reader's end is a closed channel.
async fn next(msgs: &mut Inbox) -> Inbound {
    msgs.recv().await.unwrap_or(Err(SecureError::Dead))
}

/// The helpee's answer to the Allow question.
enum Answer {
    Yes,
    No,
    /// The supporter ended the session before there was one.
    EndedEarly,
}

/// A request's reply, encoded.
struct Outcome {
    typ: &'static str,
    id: String,
    msg: Vec<u8>,
    /// What a request that is cut short gives: an error (such as the stopped
    /// command's), or a question closed unanswered. Work that finished all the
    /// same, with a result, a written file or a yes from the helpee, is
    /// answered as it is even if the supporter asked to stop it.
    interrupted: bool,
    /// It may still do what it was asked for. Its error says so, and is sent
    /// even if the supporter stopped it.
    unsettled: bool,
}

impl Outcome {
    /// The answer if the supporter stopped the request and that cut it short.
    fn stopped(self) -> Outcome {
        match self.unsettled {
            true => self,
            false => error_outcome(&self.id, proto::ERR_STOPPED),
        }
    }
}

fn outcome<T: Serialize>(typ: &'static str, id: &str, body: &T) -> Outcome {
    match proto::encode(typ, id, body) {
        Ok(msg) => Outcome { typ, id: id.into(), msg, interrupted: false, unsettled: false },
        Err(e) => error_outcome(id, format!("could not encode the reply: {e}")),
    }
}

fn error_outcome(id: &str, message: impl Into<String>) -> Outcome {
    let message = message.into();
    let msg = proto::encode(typ::ERROR, id, &proto::ErrorMsg { message }).unwrap_or_default();
    Outcome { typ: typ::ERROR, id: id.into(), msg, interrupted: true, unsettled: false }
}

/// A mode as sent, which may be missing or unknown.
#[derive(Deserialize)]
struct RawMode {
    #[serde(default)]
    mode: String,
}

/// The body of a message that must have one.
fn required<T: DeserializeOwned>(env: &Envelope) -> Option<T> {
    env.body.as_ref().and_then(|b| serde_json::from_str(b.get()).ok())
}

/// The request being handled.
struct Work {
    id: String,
    cancel: CancellationToken,
    task: AbortOnDrop<Outcome>,
    /// The supporter stopped it.
    stopped: bool,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Work {
    async fn outcome(&mut self) -> Outcome {
        (&mut self.task.0).await.unwrap_or_else(|_| error_outcome(&self.id, "internal error"))
    }
}

struct Session {
    ch: Arc<Channel>,
    d: Deps,
    ui: LockedUi,
    lang: String,
    supporter: Supporter,
    label: String,
}

impl Session {
    async fn send<T: Serialize>(&self, typ: &'static str, id: &str, body: &T) -> Result<(), ServeError> {
        let b = proto::encode(typ, id, body).map_err(|e| ServeError::Protocol(format!("encode {typ}: {e}")))?;
        self.send_raw(typ, &b).await
    }

    async fn send_raw(&self, typ: &'static str, b: &[u8]) -> Result<(), ServeError> {
        match timeout(SEND_TIMEOUT, self.ch.send(b)).await {
            Ok(r) => r.map_err(ServeError::Connection),
            Err(_) => Err(ServeError::SendTimeout(typ)),
        }
    }

    async fn send_error(&self, id: &str, message: &str) -> Result<(), ServeError> {
        self.reply(error_outcome(id, message)).await
    }

    async fn send_end(&self, reason: &str) -> Result<(), ServeError> {
        self.send(typ::END, "", &proto::End { reason: reason.into() }).await
    }

    /// Sends a reply. One too large for the channel is not a broken
    /// connection: it is replaced by an error saying so (without the ID if
    /// even that is too large), and the session goes on.
    async fn reply(&self, mut o: Outcome) -> Result<(), ServeError> {
        for id in [o.id.clone(), String::new()] {
            if o.msg.len() > MAX_PLAINTEXT {
                o = error_outcome(&id, "result too large");
            }
        }
        self.send_raw(o.typ, &o.msg).await
    }

    /// Waits for the first message, which must be a valid start, and returns
    /// its mode and ID.
    async fn await_start(&self, cancel: &CancelReason, msgs: &mut Inbox) -> Result<(Mode, String), ServeError> {
        let b = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = self.send_end(cancel.reason()).await;
                return Err(ServeError::Cancelled);
            }
            m = next(msgs) => m.map_err(ServeError::Connection)?,
        };
        let refuse = |id: String, message: &'static str, err: String| async move {
            let _ = self.send_error(&id, message).await;
            Err(ServeError::Protocol(err))
        };
        let env = match proto::decode(&b) {
            Ok(env) if env.typ == typ::START => env,
            other => {
                return refuse(
                    other.map(|e| e.id).unwrap_or_default(),
                    "expected start",
                    "first message was not start".into(),
                )
                .await
            }
        };
        let Some(RawMode { mode }) = required(&env) else {
            return refuse(env.id, "invalid start", "invalid start".into()).await;
        };
        match mode.as_str() {
            "supervised" | "" => Ok((Mode::Supervised, env.id)),
            "auto" => Ok((Mode::Auto, env.id)),
            m => refuse(env.id, "invalid mode", format!("invalid mode {m:?}")).await,
        }
    }

    /// Takes the PC's session lock. Without it the session is refused either
    /// way (fail closed), but only a taken lock is "someone else is connected".
    async fn take_lock(&self, start_id: &str) -> Result<Option<Release>, ServeError> {
        let Some(lock) = self.d.lock.clone() else { return Ok(None) };
        let r = tokio::task::spawn_blocking(move || lock()).await.unwrap_or_else(|e| Err(LockError::Failed(e.into())));
        let (message, err) = match r {
            Ok(guard) => return Ok(Some(guard)),
            Err(LockError::Busy { supporter }) => (proto::ERR_PC_BUSY, ServeError::PcBusy { supporter }),
            Err(LockError::Unsafe(e)) => (proto::ERR_DATA_FOLDER_UNSAFE, ServeError::SessionLock(e)),
            Err(LockError::Failed(e)) => (proto::ERR_SESSION_LOCK, ServeError::SessionLock(e)),
        };
        let _ = self.send_error(start_id, message).await;
        Err(err)
    }

    /// Asks the helpee to allow the session while it keeps reading from the
    /// supporter, whose requests are refused with "not allowed yet". The
    /// question is closed if the supporter sends end, the channel fails, or
    /// the session is cancelled (which is no refusal).
    async fn ask_allow(&self, cancel: &CancelReason, msgs: &mut Inbox, mode: Mode) -> Result<Answer, ServeError> {
        let mut question = Some(self.d.ui.ask_allow(&self.label, mode));
        loop {
            let ask = async { question.as_mut().expect("still asking").await };
            let m = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                yes = ask => {
                    if !cancel.is_cancelled() {
                        return Ok(if yes { Answer::Yes } else { Answer::No });
                    }
                    None // it closed because the helper does
                }
                m = next(msgs) => Some(m),
            };
            let Some(m) = m else {
                question = None; // first, so that a slow send can't keep it open
                drop(question);
                let _ = self.send_end(cancel.reason()).await;
                return Err(ServeError::Cancelled);
            };
            let id = match proto::decode(&m.map_err(ServeError::Connection)?) {
                Ok(env) if env.typ == typ::END => return Ok(Answer::EndedEarly),
                Ok(env) => env.id,
                Err(_) => String::new(),
            };
            self.send_error(&id, "not allowed yet").await?;
        }
    }

    /// Handles requests, cancel, set_mode and end until the session ends.
    /// Requests are handled one at a time by a worker task; one that arrives
    /// while another runs is answered "busy". cancel and set_mode are handled
    /// at once, even while a request runs: cancel with the running request's
    /// ID stops it, and set_mode switches the mode for the requests after it
    /// (each request keeps the mode it was started in).
    async fn run(
        self: &Arc<Self>,
        cancel: &CancelReason,
        msgs: &mut Inbox,
        mut mode: Mode,
        start: Instant,
    ) -> Result<(), ServeError> {
        let session_end = start + MAX_SESSION;
        let mut idle_end = start + IDLE_TIMEOUT;
        let mut work: Option<Work> = None;
        loop {
            // While a request runs, only the session limit applies.
            let deadline = if work.is_some() { session_end } else { session_end.min(idle_end) };
            let m = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = self.finish(work, cancel.reason(), true).await;
                    return Ok(());
                }
                _ = sleep_until(deadline) => {
                    let reason = if Instant::now() >= session_end { REASON_TIME_LIMIT } else { REASON_IDLE };
                    return self.finish(work, reason, true).await;
                }
                o = async { work.as_mut().expect("checked").outcome().await }, if work.is_some() => {
                    if let Err(e) = self.done(&mut work, o, &mut idle_end).await {
                        return self.lost(work, e).await;
                    }
                    continue;
                }
                m = next(msgs) => m,
            };
            let b = match m {
                Ok(b) => b,
                Err(e) => return self.lost(work, ServeError::Connection(e)).await,
            };
            let env = proto::decode(&b).unwrap_or(Envelope { typ: "malformed".into(), id: String::new(), body: None });
            let replied = match env.typ.as_str() {
                typ::CANCEL => match &mut work {
                    Some(w) if !env.id.is_empty() && env.id == w.id => {
                        if w.task.0.is_finished() {
                            // Just finished: answered as it is, not stopped.
                            let o = w.outcome().await;
                            self.done(&mut work, o, &mut idle_end).await
                        } else {
                            w.stopped = true;
                            w.cancel.cancel();
                            Ok(())
                        }
                    }
                    _ => Ok(()), // not the running request: ignored
                },
                typ::SET_MODE => {
                    idle_end = Instant::now() + IDLE_TIMEOUT;
                    match required::<RawMode>(&env) {
                        None => self.send_error(&env.id, "invalid set_mode").await,
                        Some(m) if m.mode != Mode::Supervised.as_str() => {
                            self.send_error(&env.id, proto::ERR_ONLY_SUPERVISED).await
                        }
                        Some(_) => {
                            if mode != Mode::Supervised {
                                mode = Mode::Supervised;
                                self.ui.activity(ActivityKind::ModeSupervised, "");
                                self.ui.mode_changed(mode);
                            }
                            self.reply(outcome(typ::MODE_SET, &env.id, &proto::ModeSet { mode })).await
                        }
                    }
                }
                typ::END => {
                    let reason = env.parse::<proto::End>().unwrap_or_default().reason;
                    let reason = if reason.is_empty() { "ended by supporter" } else { &reason };
                    return self.finish(work, reason, false).await;
                }
                t if is_request(t) => {
                    idle_end = Instant::now() + IDLE_TIMEOUT;
                    if work.is_some() {
                        self.send_error(&env.id, "busy").await
                    } else {
                        let (id, cancel) = (env.id.clone(), CancellationToken::new());
                        // The worker gets the mode as it is now; a later
                        // set_mode does not change it.
                        let task = AbortOnDrop(tokio::spawn(self.clone().handle(cancel.clone(), mode, env)));
                        work = Some(Work { id, cancel, task, stopped: false });
                        Ok(())
                    }
                }
                _ => self.send_error(&env.id, "unknown message type").await,
            };
            if let Err(e) = replied {
                return self.lost(work, e).await;
            }
        }
    }

    /// Answers the finished request with `o`, or with "stopped by the
    /// supporter" if the supporter stopped it and that cut the work short.
    async fn done(&self, work: &mut Option<Work>, mut o: Outcome, idle_end: &mut Instant) -> Result<(), ServeError> {
        let stopped = work.take().is_some_and(|w| w.stopped);
        *idle_end = Instant::now() + IDLE_TIMEOUT;
        if stopped && o.interrupted {
            self.ui.activity(ActivityKind::Stopped, "");
            o = o.stopped();
        }
        self.reply(o).await
    }

    /// Stops the running request, then tells the supporter (if `send_end`)
    /// and the helpee.
    async fn finish(&self, work: Option<Work>, reason: &str, send_end: bool) -> Result<(), ServeError> {
        if let Some(w) = &work {
            w.cancel.cancel();
        }
        let sent = if send_end { self.send_end(reason).await } else { Ok(()) };
        if let Some(mut w) = work {
            w.outcome().await;
        }
        self.ui.activity(ActivityKind::Ended, reason);
        self.ui.ended(reason);
        sent
    }

    /// Ends the session after the channel failed.
    async fn lost(&self, work: Option<Work>, err: ServeError) -> Result<(), ServeError> {
        let _ = self.finish(work, "connection lost", false).await;
        Err(err)
    }

    /// Handles one request, on the session's single worker task.
    async fn handle(self: Arc<Self>, cancel: CancellationToken, mode: Mode, env: Envelope) -> Outcome {
        let id = &env.id;
        /// The request's body; a missing one counts as `{}`, so a request with
        /// only optional fields needs none.
        macro_rules! body {
            () => {
                match env.parse() {
                    Ok(b) => b,
                    Err(_) => return error_outcome(id, format!("invalid {}", env.typ)),
                }
            };
        }
        match env.typ.as_str() {
            typ::RUN => self.handle_run(&cancel, mode, id, body!()).await,
            typ::READ_FILE => self.handle_read_file(&cancel, id, body!()).await,
            typ::LIST_DIR => self.handle_list_dir(&cancel, id, body!()).await,
            typ::WRITE_FILE => self.handle_write_file(&cancel, mode, id, body!()).await,
            typ::SCREENSHOT => self.handle_screenshot(&cancel, id, body!()).await,
            typ::SYSTEM_INFO => self.handle_system_info(&cancel, id, body!()).await,
            typ::ASK_SCREEN_VIEW => self.handle_ask_screen_view(&cancel, id, body!()).await,
            typ::PAIR_REQUEST => self.handle_pair_request(&cancel, id, body!()).await,
            _ => error_outcome(id, "unknown message type"),
        }
    }

    /// Reading needs no approval in either mode.
    async fn handle_read_file(&self, cancel: &CancellationToken, id: &str, mut r: proto::ReadFile) -> Outcome {
        r.path = match files::check_path(&r.path) {
            Ok(p) => p,
            Err(e) => return error_outcome(id, e),
        };
        self.ui.activity(ActivityKind::ReadFile, &note_or(&r.note, &path_detail(&r.path)));
        file_work(cancel, typ::FILE_DATA, id, move || files::read_file(&r)).await
    }

    /// Listing needs no approval in either mode.
    async fn handle_list_dir(&self, cancel: &CancellationToken, id: &str, l: proto::ListDir) -> Outcome {
        let p = match files::check_path(&l.path) {
            Ok(p) => p,
            Err(e) => return error_outcome(id, e),
        };
        self.ui.activity(ActivityKind::ListDir, &note_or(&l.note, &path_detail(&p)));
        file_work(cancel, typ::DIR_LIST, id, move || files::list_dir(&p)).await
    }

    /// In Supervised mode every write needs the human's approval, bound to the
    /// path and data as received.
    async fn handle_write_file(
        &self,
        cancel: &CancellationToken,
        mode: Mode,
        id: &str,
        w: proto::WriteFile,
    ) -> Outcome {
        let p = match files::check_write(&w) {
            Ok(p) => p,
            Err(e) => return error_outcome(id, e),
        };
        let detail = note_or(&w.note, &path_detail(&p));
        if mode != Mode::Auto && w.approved_sha256 != proto::write_hash(&w.path, &w.data) {
            self.ui.activity(ActivityKind::ApprovalAsked, &detail);
            return outcome(typ::APPROVAL_REQUIRED, id, &proto::ApprovalRequired { reason: "writes a file".into() });
        }
        self.ui.activity(ActivityKind::WroteFile, &detail);
        let stop = cancel.clone();
        file_work(cancel, typ::WRITTEN, id, move || files::write_file(&p, &w.data, &stop)).await
    }

    /// A screenshot needs no approval in either mode, only screen view, which
    /// the helpee alone switches on. Screen view is checked again once the
    /// picture is taken, so one the helpee switched off meanwhile is dropped;
    /// the activity is logged only when a picture is sent.
    async fn handle_screenshot(&self, cancel: &CancellationToken, id: &str, r: proto::Screenshot) -> Outcome {
        if let Some(e) = self.no_screenshot() {
            return error_outcome(id, e);
        }
        let Some(capture) = &self.d.capture else {
            return error_outcome(id, "screen capture is not available");
        };
        let img = tokio::select! {
            biased;
            img = capture() => img,
            _ = cancel.cancelled() => Err(anyhow::anyhow!("stopped")),
        };
        let img = match img {
            Ok(img) => img,
            Err(e) => return error_outcome(id, format!("screen could not be captured: {e:#}")),
        };
        if let Some(e) = self.no_screenshot() {
            return error_outcome(id, e);
        }
        self.ui.activity(ActivityKind::Screenshot, &note_or(&r.note, ""));
        outcome(typ::IMAGE, id, &img)
    }

    fn presence(&self) -> Presence {
        self.d.presence.as_ref().map_or(Presence::User, |p| p())
    }

    /// Why no screenshot may be taken now: nobody is logged in, the screen is
    /// locked, or screen view is off.
    fn no_screenshot(&self) -> Option<&'static str> {
        match self.presence() {
            Presence::Nobody => Some(proto::ERR_NOBODY_LOGGED_IN),
            Presence::Locked => Some(proto::ERR_SCREEN_LOCKED),
            Presence::User => (!self.ui.ui.screen_view_on()).then_some(proto::ERR_SCREEN_VIEW_OFF),
        }
    }

    async fn handle_system_info(&self, cancel: &CancellationToken, id: &str, r: proto::SystemInfo) -> Outcome {
        let Some(system_info) = &self.d.system_info else {
            return error_outcome(id, "system information is not available");
        };
        match system_info(cancel.clone()).await {
            Ok(info) => {
                self.ui.activity(ActivityKind::SystemInfo, &note_or(&r.note, ""));
                outcome(typ::SYS_INFO, id, &proto::SysInfo { info })
            }
            Err(e) => error_outcome(id, format!("could not read system information: {e:#}")),
        }
    }

    /// Answers whether screen view is on. It needs no approval in either mode:
    /// the helpee is asked, with the note, unless it is already on, in which
    /// case nothing is logged. A question left unanswered is closed and
    /// answered off. With nobody logged in or the screen locked there is
    /// nobody to ask.
    async fn handle_ask_screen_view(&self, cancel: &CancellationToken, id: &str, r: proto::AskScreenView) -> Outcome {
        if self.presence() != Presence::User {
            return error_outcome(id, proto::ERR_NOBODY_AT_PC);
        }
        if self.ui.ui.screen_view_on() {
            return outcome(typ::SCREEN_VIEW, id, &proto::ScreenView { on: true });
        }
        let note = note_or(&r.note, "");
        self.ui.activity(ActivityKind::ScreenViewAsked, &note);
        let on = tokio::select! {
            biased;
            on = self.ui.ui.ask_screen_view(&self.label, &note) => on,
            _ = cancel.cancelled() => false,
            _ = sleep(ASK_SCREEN_VIEW_TIMEOUT) => false,
        };
        Outcome { interrupted: !on, ..outcome(typ::SCREEN_VIEW, id, &proto::ScreenView { on }) }
    }

    /// [`Deps::pair`] asks the helpee and sets permanent access up. It needs
    /// no approval in either mode, as the helpee is asked.
    async fn handle_pair_request(&self, cancel: &CancellationToken, id: &str, r: PairRequest) -> Outcome {
        let Some(pair) = &self.d.pair else {
            return error_outcome(id, "permanent access cannot be set up from this helper");
        };
        if r.supporter_key.len() != SUPPORTER_KEY_SIZE {
            return error_outcome(id, "invalid supporter key");
        }
        let note = note_or(&r.note, "");
        match pair(cancel.clone(), self.supporter.clone(), r).await {
            Ok(res) => {
                if res.allowed {
                    let name = self.supporter.name(&self.lang);
                    let detail = if note.is_empty() { name } else { format!("{name}\n{note}") };
                    self.ui.activity(ActivityKind::PermanentOn, &detail);
                }
                Outcome { interrupted: !res.allowed, ..outcome(typ::PAIR_RESULT, id, &res) }
            }
            Err(e) => error_outcome(id, format!("setup failed: {e:#}")),
        }
    }

    /// Enforces the mode and executes the script if allowed.
    async fn handle_run(&self, cancel: &CancellationToken, mode: Mode, id: &str, r: proto::Run) -> Outcome {
        // Before anything is asked: in another language it means something else.
        if r.shell != Shell::HERE {
            return error_outcome(id, wrong_shell());
        }
        let timeout = match u64::try_from(r.timeout_sec) {
            Err(_) | Ok(0) => DEFAULT_TIMEOUT,
            Ok(s) => Duration::from_secs(s).min(MAX_TIMEOUT),
        };
        let detail = note_or(&r.note, &first_line(&r.script));
        let mut kind = ActivityKind::RanChange;
        if mode != Mode::Auto && r.approved_sha256 != proto::script_hash(&r.script) {
            // It may look at the files that the script names.
            let reason = match patiently(cancel, self.d.classify.read_only(cancel, &r.script)).await {
                Ok(Ok(Verdict::ReadOnly)) => None,
                Ok(Ok(Verdict::Changes(reason))) if reason.is_empty() => {
                    Some("the script may change the computer".into())
                }
                Ok(Ok(Verdict::Changes(reason))) => Some(reason),
                Ok(Err(e)) => Some(format!("could not check the script: {e:#}")),
                Err(Abandoned::Stopped) => return error_outcome(id, "stopped"),
                Err(e) => Some(format!("could not check the script: {e}")),
            };
            if let Some(reason) = reason {
                self.ui.activity(ActivityKind::ApprovalAsked, &detail);
                return outcome(typ::APPROVAL_REQUIRED, id, &proto::ApprovalRequired { reason });
            }
            kind = ActivityKind::RanReadOnly;
        }
        self.ui.activity(kind, &detail);
        let run = match kind {
            ActivityKind::RanReadOnly => self.d.exec.run_read_only(cancel, &r.script, timeout),
            _ => self.d.exec.run(cancel, &r.script, timeout),
        };
        let res = match run.await {
            Ok(res) => res,
            Err(e) => return error_outcome(id, e.to_string()),
        };
        let res = RunResult {
            stdout: res.stdout,
            stderr: res.stderr,
            exit_code: res.exit_code,
            truncated: res.truncated,
            timed_out: res.timed_out,
            duration_ms: res.duration.as_millis() as i64,
        };
        outcome(typ::RESULT, id, &fit_result(id, res))
    }
}

/// The answer to a script for another system's shell.
fn wrong_shell() -> String {
    let (here, tool) = match Shell::HERE {
        Shell::PowerShell => ("Windows", "run_powershell"),
        _ => ("Linux", "run_shell"),
    };
    format!("{}: it is a {here} PC and runs {}; use {tool}", proto::ERR_WRONG_SHELL, Shell::HERE.name())
}

/// The message types handled as requests.
fn is_request(t: &str) -> bool {
    [
        typ::RUN,
        typ::READ_FILE,
        typ::LIST_DIR,
        typ::WRITE_FILE,
        typ::SCREENSHOT,
        typ::SYSTEM_INFO,
        typ::ASK_SCREEN_VIEW,
        typ::PAIR_REQUEST,
    ]
    .contains(&t)
}

/// Why nobody waits for some work any more, which may go on.
#[derive(Debug, thiserror::Error)]
enum Abandoned {
    #[error("stopped")]
    Stopped,
    #[error("no answer within {} s; if it is on a network drive, its server may be gone", FILE_LIMIT.as_secs())]
    TimeUp,
}

/// The result of `work` with files, which nothing can stop while the system
/// waits for a drive: this waits only for [`FILE_LIMIT`], and for
/// [`STOP_GRACE`] once `cancel` is cancelled.
async fn patiently<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T, Abandoned> {
    let stopped = async {
        cancel.cancelled().await;
        sleep(STOP_GRACE).await;
    };
    tokio::select! {
        biased;
        r = work => Ok(r),
        _ = stopped => Err(Abandoned::Stopped),
        _ = sleep(FILE_LIMIT) => Err(Abandoned::TimeUp),
    }
}

/// Runs file work, `f`, off the async threads. One that takes too long is told
/// by `cancel`, as when it is stopped, and left to itself.
async fn file_work<T: Serialize + Send + 'static>(
    cancel: &CancellationToken,
    typ: &'static str,
    id: &str,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Outcome {
    match patiently(cancel, tokio::task::spawn_blocking(f)).await {
        Ok(Ok(Ok(body))) => outcome(typ, id, &body),
        Ok(Ok(Err(e))) => error_outcome(id, e),
        Ok(Err(_)) => error_outcome(id, "internal error"),
        Err(e) => {
            cancel.cancel();
            if typ != typ::WRITTEN {
                return error_outcome(id, e.to_string());
            }
            let message = format!("{e}. The file may still be written later: check it before you write it again");
            Outcome { unsettled: true, ..error_outcome(id, message) }
        }
    }
}

/// Cuts stdout and stderr (on whole characters, keeping the start of each)
/// until the encoded result message for `id` is at most [`MAX_REPLY`] bytes,
/// and sets `truncated` if it cut anything. JSON escapes can make output up to
/// six times larger than its bytes, so the raw cap on output is not enough. A
/// stream short enough to fit in half the room is kept whole. If the result
/// cannot fit even with no output, it is returned with empty output.
fn fit_result(id: &str, mut r: RunResult) -> RunResult {
    // The most it can take without output.
    let empty = RunResult { stdout: String::new(), stderr: String::new(), truncated: true, ..r };
    let frame = proto::encode(typ::RESULT, id, &empty).map_or(MAX_REPLY, |b| b.len());
    let room = MAX_REPLY.saturating_sub(frame);
    let (out, err) = (escaped_len(&r.stdout), escaped_len(&r.stderr));
    if out + err <= room {
        return r;
    }
    r.truncated = true;
    let half = room / 2;
    let (out_room, err_room) = if err <= room - half {
        (room - err, err)
    } else if out <= half {
        (out, room - out)
    } else {
        (half, room - half)
    };
    cut_escaped(&mut r.stdout, out_room);
    cut_escaped(&mut r.stderr, err_room);
    r
}

/// The length of `c` inside a JSON string.
fn escaped_char(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\0'..='\u{1f}' => 6,
        _ => c.len_utf8(),
    }
}

fn escaped_len(s: &str) -> usize {
    s.chars().map(escaped_char).sum()
}

/// Cuts `s`, keeping its start, so that it takes at most `room` bytes in JSON.
fn cut_escaped(s: &mut String, room: usize) {
    let mut n = 0;
    let end = s.char_indices().find(|(_, c)| {
        n += escaped_char(*c);
        n > room
    });
    if let Some((i, _)) = end {
        s.truncate(i);
    }
}

/// The script's first non-blank line, trimmed and cut to 60 characters, for
/// the helpee's activity log.
fn first_line(script: &str) -> String {
    script.trim().lines().next().unwrap_or_default().trim().chars().take(60).collect()
}

#[cfg(test)]
mod tests;
