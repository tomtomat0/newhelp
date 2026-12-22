//! The connections from the session parts.

use super::*;
use crate::deps::SessionEvent;
use nh_core::{
    link::{self, typ, Conn, LinkError, PartKind, Reply, Status},
    proto::Envelope,
    textsafe,
    transport::DynConn,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::value::{to_raw_value, RawValue};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

/// How many notifications may wait for a slow part before it is dropped.
const QUEUE_SIZE: usize = 256;

/// One connection from a session part.
pub(super) struct Part {
    pub session: u32,
    pub conn: Arc<Conn>,
    state: Mutex<PartState>,
    flushed: CancellationToken,
}

struct PartState {
    /// `None` until part_hello.
    kind: Option<PartKind>,
    /// The last idle report, and when it came.
    idle: Option<(i64, Instant)>,
    /// Notifications, sent in order by [`Part::send_queued`]; `None` once no
    /// more are taken.
    queue: Option<mpsc::Sender<Queued>>,
}

enum Queued {
    Message(&'static str, Option<Box<RawValue>>),
    /// Told once everything before it is sent.
    Barrier(oneshot::Sender<()>),
}

fn to_body(body: &impl Serialize) -> Option<Box<RawValue>> {
    to_raw_value(body).ok()
}

/// The body of a message that must have one.
fn required<T: DeserializeOwned>(env: &Envelope) -> Option<T> {
    env.body.as_ref().and_then(|b| serde_json::from_str(b.get()).ok())
}

impl Part {
    fn state(&self) -> MutexGuard<'_, PartState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends the queued notifications, then closes the connection.
    async fn send_queued(&self, mut queue: mpsc::Receiver<Queued>) {
        while let Some(q) = queue.recv().await {
            match q {
                Queued::Barrier(sent) => drop(sent.send(())),
                Queued::Message(typ, body) => {
                    if self.conn.notify(typ, body.as_ref()).await.is_err() {
                        break;
                    }
                }
            }
        }
        self.conn.close();
        self.flushed.cancel();
    }

    /// Queues a notification; a part that can't keep up is closed.
    fn notify(&self, typ: &'static str, body: Option<Box<RawValue>>) {
        let mut s = self.state();
        let Some(queue) = &s.queue else { return };
        if queue.try_send(Queued::Message(typ, body)).is_err() {
            s.queue = None;
            self.conn.close();
        }
    }

    /// Sends a request to the part after the notifications queued before it,
    /// so that the part sees them in order.
    pub async fn request<T: Serialize>(&self, typ: &str, body: Option<&T>) -> Result<Envelope, LinkError> {
        let (tx, sent) = oneshot::channel();
        let queued = self.state().queue.as_ref().is_some_and(|q| q.try_send(Queued::Barrier(tx)).is_ok());
        if !queued {
            return Err(LinkError::Closed);
        }
        tokio::select! {
            r = sent => r.map_err(|_| LinkError::Closed)?,
            _ = self.conn.done().cancelled() => return Err(LinkError::Closed),
        }
        self.conn.request(typ, body).await
    }

    /// Closes the connection once the queued notifications are sent.
    pub fn close_after_flush(&self) {
        self.state().queue = None;
    }

    /// Returns once the notifications are sent and the connection is closed.
    pub async fn flushed(&self) {
        self.flushed.cancelled().await;
    }

    /// The client's idle time now, -1 if the part has not said.
    pub fn idle_sec(&self) -> i64 {
        self.state().idle.map_or(-1, |(sec, at)| sec.saturating_add(at.elapsed().as_secs() as i64))
    }
}

impl Service {
    /// Serves one session part connection (already verified to come from the
    /// installed program in session `session`) until it closes, `cancel` ends
    /// or the service stops. The first message must be part_hello; a turn_off
    /// connection may then only send turn_off.
    pub async fn serve_part(self: &Arc<Self>, cancel: &CancellationToken, session: u32, conn: DynConn) {
        let (tx, rx) = mpsc::channel(QUEUE_SIZE);
        let part = Arc::new(Part {
            session,
            conn: Conn::new(conn),
            state: Mutex::new(PartState { kind: None, idle: None, queue: Some(tx) }),
            flushed: CancellationToken::new(),
        });
        let id = self.next_id();
        let closed = {
            let mut s = self.state();
            if !s.closed {
                s.conns.insert(id, part.clone());
            }
            s.closed
        };
        if closed {
            part.conn.close();
            return;
        }
        let p = part.clone();
        tokio::spawn(async move { p.send_queued(rx).await });

        let handle = |env: Envelope| {
            let (s, part) = (self.clone(), part.clone());
            async move { s.handle_part(id, &part, env).await }
        };
        {
            let run = std::pin::pin!(part.conn.run(handle));
            // The message being handled then is still finished: a turn-off, for
            // example, is not lost with the connection.
            let cancelled = async {
                cancel.cancelled().await;
                part.conn.close();
                std::future::pending::<()>().await
            };
            tokio::select! {
                _ = run => {}
                _ = cancelled => {}
            }
        }
        part.close_after_flush();

        let was_part = {
            let mut s = self.state();
            s.conns.remove(&id);
            s.parts.remove(&id).is_some()
        };
        if was_part {
            self.presence_changed();
        }
    }

    /// Handles one message from a part.
    async fn handle_part(self: &Arc<Self>, id: u64, part: &Arc<Part>, env: Envelope) -> Option<Reply> {
        let kind = part.state().kind;
        match kind {
            None => {
                let hello = required::<link::PartHello>(&env).filter(|_| env.typ == typ::PART_HELLO);
                match hello {
                    Some(h) => self.part_hello(id, part, h.kind).await,
                    None => part.conn.close(),
                }
                return None;
            }
            Some(PartKind::TurnOff) if env.typ != typ::TURN_OFF => {
                part.conn.close();
                return None;
            }
            Some(_) => {}
        }

        match env.typ.as_str() {
            typ::TURN_OFF => {
                self.turn_off_from(part, env.id);
                None
            }
            typ::END_SESSION => {
                let e: link::EndSession = env.parse().unwrap_or_default();
                self.end_at_pc().await;
                if e.turn_off {
                    // Answered once device.json is gone, or with an error.
                    self.turn_off_from(part, env.id);
                    return None;
                }
                Some(Reply::ack())
            }
            typ::SCREEN_TOGGLE => {
                let t: link::ScreenToggle = env.parse().unwrap_or_default();
                self.screen_toggle(part, t.on);
                Some(Reply::ack())
            }
            typ::IDLE => {
                if let Some(i) = required::<link::Idle>(&env).filter(|i| i.sec >= 0) {
                    part.state().idle = Some((i.sec, Instant::now()));
                }
                None
            }
            _ => Some(Reply::error("unknown message type")),
        }
    }

    async fn part_hello(self: &Arc<Self>, id: u64, part: &Arc<Part>, kind: PartKind) {
        part.state().kind = Some(kind);
        if kind == PartKind::Part {
            // Checked and registered at once: a turn-off either finds it among
            // the parts (and tells it off) or has happened already.
            let off = {
                let mut s = self.state();
                if !s.off {
                    s.parts.insert(id, part.clone());
                }
                s.off
            };
            if off {
                // Permanent access is off already (the service is going): a
                // part started now must not show "Tom can connect".
                part.notify(typ::OFF, None);
                return;
            }
            self.presence_changed();
        }
        part.notify(typ::STATUS, to_body(&self.status()));
        if kind == PartKind::Part {
            self.blocking(|s| s.retry_unwritten()).await;
            self.offer_summary().await;
        }
    }

    /// The status every part is told.
    fn status(&self) -> Status {
        let (st, current) = {
            let s = self.state();
            (s.st.clone(), s.current.clone())
        };
        let mut status = Status::default();
        if let Some(st) = st {
            status.lang = st.lang;
            if let Some(p) = st.pairing {
                status.supporter = textsafe::cut(&p.supporter_name, MAX_NAME);
                status.screen_on = p.screen_away;
            }
        }
        if let Some(session) = current {
            session.add_to(&mut status);
        }
        status
    }

    pub(super) fn broadcast_status(&self) {
        self.broadcast(typ::STATUS, to_body(&self.status()));
    }

    pub(super) fn broadcast_activity(&self, line: &str) {
        self.broadcast(typ::ACTIVITY, to_body(&link::Activity { line: line.into() }));
    }

    /// Queues a notification for every part.
    pub(super) fn broadcast(&self, typ: &'static str, body: Option<Box<RawValue>>) {
        let parts: Vec<_> = self.state().parts.values().cloned().collect();
        parts.iter().for_each(|p| p.notify(typ, body.clone()));
    }

    /// The part connected in session `id` (the newest, if an old one is still
    /// going).
    pub(super) fn part_in(&self, id: u32) -> Option<Arc<Part>> {
        let s = self.state();
        s.parts.iter().filter(|(_, p)| p.session == id).max_by_key(|(id, _)| **id).map(|(_, p)| p.clone())
    }

    /// The console session's part if its screen is unlocked: the client is at
    /// the PC.
    pub(super) fn unlocked_console_part(&self) -> Option<Arc<Part>> {
        let id = self.d.sessions.console().filter(|id| !self.d.sessions.locked(*id))?;
        self.part_in(id)
    }

    pub(super) fn client_present(&self) -> bool {
        self.unlocked_console_part().is_some()
    }

    /// Measures the running session's presence anew.
    pub(super) fn presence_changed(&self) {
        let present = self.client_present();
        if let Some(session) = self.current() {
            session.mark(present);
        }
    }

    /// Reports a session change from Windows.
    pub async fn session_event(self: &Arc<Self>, event: SessionEvent, session: u32) {
        self.blocking(|s| s.retry_unwritten()).await;
        match event {
            SessionEvent::Logon => self.start_launcher(session),
            SessionEvent::Logoff => self.stop_launcher(session),
            SessionEvent::Lock | SessionEvent::Unlock => {}
        }
        self.presence_changed();
        if matches!(event, SessionEvent::Unlock | SessionEvent::Logon) {
            self.offer_summary().await;
        }
    }
}
