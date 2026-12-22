//! One permanent session: the helpee's side that [`nh_session::serve`] talks
//! to.

use super::*;
use async_trait::async_trait;
use chrono::{DateTime, Local, Utc};
use futures_util::FutureExt;
use nh_core::{
    link::{typ, Answer, AskAllow, AskScreen, LinkError, Status, NO_BODY},
    proto::{Hello, Image, Mode, REASON_ENDED_AT_PC},
    secure::Channel,
    textsafe,
};
use nh_platform::device::{Pairing, Release};
use nh_session::{activity_line, serve, ActivityKind, CancelReason, LockError, Presence, Supporter, Ui};
use std::{collections::VecDeque, sync::atomic::AtomicBool};

/// How many lines a session's summary keeps; the oldest make way for a note.
const MAX_LINES: usize = 200;

/// A running permanent session.
pub(super) struct Permanent {
    s: Arc<Service>,
    /// The paired supporter's name, printable and cut.
    pub supporter: String,
    pub lang: String,
    pub cancel: CancelReason,
    screen_on: AtomicBool,
    /// Cancelled once the session is over and its summary kept.
    pub done: CancellationToken,
    state: Mutex<Course>,
}

/// How a session went so far.
#[derive(Default)]
pub(super) struct Course {
    mode: Option<Mode>,
    /// When hello was sent.
    pub start: Option<(DateTime<Utc>, Instant)>,
    pub end: Option<(DateTime<Utc>, Instant)>,
    /// The newest activity lines, and how many made way for them.
    pub lines: VecDeque<String>,
    pub dropped: usize,
    /// The client is "present" while an unlocked console part is connected.
    present_since: Option<Instant>,
    pub present_for: Duration,
    pub present_at_end: bool,
}

impl Course {
    /// Notes whether the client is present from now on.
    fn mark(&mut self, present: bool) {
        if self.start.is_none() || self.end.is_some() {
            return;
        }
        if let Some(since) = self.present_since.take() {
            self.present_for += since.elapsed();
        }
        self.present_since = present.then(Instant::now);
    }
}

impl Service {
    /// Runs one permanent session on `ch`, which has passed the pinned
    /// handshake.
    pub(super) async fn serve_session(
        self: &Arc<Self>,
        running: &CancellationToken,
        ch: Arc<Channel>,
        st: &Arc<State>,
        pairing: &Pairing,
    ) {
        let session = Arc::new(Permanent {
            s: self.clone(),
            supporter: textsafe::cut(&pairing.supporter_name, MAX_NAME),
            lang: st.lang.clone(),
            cancel: CancelReason::new(),
            screen_on: pairing.screen_away.into(),
            done: CancellationToken::new(),
            state: Mutex::default(),
        });
        let (lang, screen_away) = (st.lang.clone(), pairing.screen_away);
        let info = self.blocking(move |s| s.hello(&lang, screen_away)).await;

        let mut d = nh_session::Deps::new(session.clone(), self.d.exec.clone(), self.d.classify.clone(), info);
        let capturing = session.clone();
        d.capture = Some(Arc::new(move || capturing.clone().capture().boxed()));
        d.system_info = self.d.system_info.clone();
        d.log = self.d.log.clone();
        let s = self.clone();
        d.presence = Some(Arc::new(move || s.presence()));
        let locking = session.clone();
        d.lock = Some(Arc::new(move || locking.lock()));

        // The pinned key vouches for the supporter, also in the local network.
        let supporter = Supporter { name: pairing.supporter_name.clone(), verified: true };
        let served = serve(&session.cancel, ch, &supporter, d);
        tokio::pin!(served);
        tokio::select! {
            _ = &mut served => {}
            _ = running.cancelled() => {
                session.cancel.cancel();
                let _ = served.await;
            }
        }
        self.session_over(&session).await;
        session.done.cancel();
    }

    /// The hello for a permanent session now. It may block.
    fn hello(&self, lang: &str, screen_away: bool) -> Hello {
        let mut h = Hello { permanent: true, screen_away, idle_sec: -1, ..(self.d.info)(lang) };
        if let Some(id) = self.d.sessions.console() {
            h.console_user = self.d.sessions.user(id).ok();
            h.locked = self.d.sessions.locked(id);
            if let Some(p) = self.part_in(id) {
                h.idle_sec = p.idle_sec();
            }
        }
        h
    }

    fn presence(&self) -> Presence {
        match self.d.sessions.console() {
            None => Presence::Nobody,
            Some(id) if self.d.sessions.locked(id) => Presence::Locked,
            Some(_) => Presence::User,
        }
    }

    /// Whether anyone is logged on at the PC.
    fn logged_in(&self) -> bool {
        self.d.sessions.console().is_some() || !self.d.sessions.interactive().is_empty()
    }

    /// Ends the session because the client asked.
    pub(super) async fn end_at_pc(self: &Arc<Self>) {
        let Some(session) = self.current() else { return };
        let now = (self.d.now)();
        {
            let mut s = self.state();
            (s.last_end, s.ended) = (Some(now), Some(Instant::now()));
        }
        session.cancel.cancel_with(REASON_ENDED_AT_PC);
        self.blocking(move |s| s.save_last_end(now)).await;
    }

    /// Writes the client's End to device.json, unless turned off. If that
    /// fails, the End stays marked dirty and [`Service::retry_unwritten`]
    /// writes it on the next change; until then the service keeps it in memory,
    /// so the Allow rule holds as long as the service runs.
    pub(super) fn save_last_end(&self, t: DateTime<Utc>) {
        let saved = self.change_state(|st| st.last_client_end = st.last_client_end.max(Some(t)));
        if let Err(e) = &saved {
            self.diag(format!("service: keeping the client's End ({}): {e:#}", t.to_rfc3339()));
        }
        let mut s = self.state();
        // A later End stays dirty.
        if saved.is_err() || s.last_end <= Some(t) {
            s.end_dirty = saved.is_err();
        }
    }

    /// Whether the client ended a session less than [`ALLOW_WINDOW`] ago.
    fn ended_lately(&self) -> bool {
        let (ended, last_end) = {
            let s = self.state();
            (s.ended, s.last_end)
        };
        match (ended, last_end) {
            (Some(t), _) => t.elapsed() < ALLOW_WINDOW,
            // Before the service started: the PC's clock is all there is.
            (None, Some(t)) => ((self.d.now)() - t).to_std().map_or(true, |ago| ago < ALLOW_WINDOW),
            (None, None) => false,
        }
    }

    /// Switches screen view for the session; only the unlocked console's part
    /// may switch it on.
    pub(super) fn screen_toggle(&self, part: &Arc<Part>, on: bool) {
        let Some(session) = self.current() else { return };
        if on && !self.unlocked_console_part().is_some_and(|p| Arc::ptr_eq(&p, part)) {
            return;
        }
        session.screen_on.store(on, Ordering::SeqCst);
        self.broadcast_status();
    }
}

impl Permanent {
    pub fn course(&self) -> MutexGuard<'_, Course> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn mark(&self, present: bool) {
        self.course().mark(present);
    }

    /// The session's part of a status.
    pub fn add_to(&self, status: &mut Status) {
        let c = self.course();
        if c.start.is_some() && c.end.is_none() {
            status.connected = true;
            status.mode = c.mode;
            status.screen_on = self.screen_view_on();
        }
    }

    /// Takes the PC's session lock; this is the current session while it holds
    /// it. Only a taken lock is "someone else is connected"; one that fails (an
    /// unsafe data folder, for example) refuses the session with an error of its
    /// own.
    fn lock(self: &Arc<Self>) -> Result<Release, LockError> {
        // Only the supporter is told: no name needed.
        let busy = || LockError::Busy { supporter: String::new() };
        let held = self.s.d.lock.try_lock()?.ok_or_else(busy)?;
        let mut s = self.s.state();
        if s.revoked() || s.closed {
            // Refused as busy: the connection goes moments later.
            drop(s);
            return Err(busy());
        }
        s.current = Some(self.clone());
        let session = self.clone();
        Ok(Release::new(move || {
            let mut s = session.s.state();
            if s.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &session)) {
                s.current = None;
            }
            drop(s);
            drop(held);
        }))
    }

    /// The console part takes the picture.
    async fn capture(self: Arc<Self>) -> anyhow::Result<Image> {
        let part = self.s.unlocked_console_part().ok_or_else(|| anyhow::anyhow!("the session part is not running"))?;
        let env = timeout(CAPTURE_WAIT, part.request(typ::CAPTURE, NO_BODY))
            .await
            .map_err(|_| anyhow::anyhow!("the session part did not answer"))??;
        match env.parse() {
            Ok(img) if env.typ == typ::IMAGE => Ok(img),
            _ => anyhow::bail!("the session part sent {}", env.typ),
        }
    }
}

/// Whether the part's reply is a yes.
fn is_yes(reply: Result<nh_core::proto::Envelope, LinkError>) -> bool {
    reply.is_ok_and(|env| env.typ == typ::ANSWER && env.parse::<Answer>().is_ok_and(|a| a.yes))
}

#[async_trait]
impl Ui for Permanent {
    /// Lets the session in without asking, unless the client ended a session
    /// less than an hour ago and someone is logged on: then the unlocked
    /// console's part asks them (no answer in 2 minutes is no), and with the
    /// screen locked or no part there it is no at once.
    async fn ask_allow(&self, _supporter: &str, mode: Mode) -> bool {
        self.course().mode = Some(mode);
        if !self.s.ended_lately() || !self.s.logged_in() {
            return true;
        }
        let Some(part) = self.s.unlocked_console_part() else { return false };
        let question = AskAllow { supporter: self.supporter.clone(), mode };
        timeout(ALLOW_TIMEOUT, part.request(typ::ASK_ALLOW, Some(&question))).await.is_ok_and(is_yes)
    }

    /// Sends the line to every part and keeps it for the summary.
    fn activity(&self, kind: ActivityKind, detail: &str) {
        let now = (self.s.d.now)();
        if kind == ActivityKind::Connected {
            self.course().start = Some((now, Instant::now()));
            self.s.presence_changed();
            self.s.broadcast_status();
        }
        let mode = self.course().mode.unwrap_or(Mode::Supervised);
        let line = activity_line(&self.lang, mode, &self.supporter, kind, detail);
        if line.is_empty() {
            return;
        }
        let line = format!("{}  {line}", now.with_timezone(&Local).format("%H:%M"));
        self.s.broadcast_activity(&line);
        let mut c = self.course();
        c.lines.push_back(line);
        if c.lines.len() > MAX_LINES {
            c.lines.pop_front();
            c.dropped += 1;
        }
    }

    /// Marks the session's end for the summary rule.
    fn ended(&self, _reason: &str) {
        let present = self.s.client_present();
        let now = (self.s.d.now)();
        let mut c = self.course();
        c.mark(present);
        c.end = Some((now, Instant::now()));
        c.present_at_end = present;
    }

    fn screen_view_on(&self) -> bool {
        self.screen_on.load(Ordering::SeqCst)
    }

    /// Asks the console's part.
    async fn ask_screen_view(&self, _supporter: &str, note: &str) -> bool {
        let Some(part) = self.s.unlocked_console_part() else { return false };
        let question = AskScreen { supporter: self.supporter.clone(), note: textsafe::cut(note, MAX_NAME) };
        if !is_yes(part.request(typ::ASK_SCREEN, Some(&question)).await) {
            return false;
        }
        self.screen_on.store(true, Ordering::SeqCst);
        self.s.broadcast_status();
        true
    }

    fn mode_changed(&self, mode: Mode) {
        self.course().mode = Some(mode);
        self.s.broadcast_status();
    }
}
