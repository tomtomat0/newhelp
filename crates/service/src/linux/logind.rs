//! The sessions of the PC's users, from systemd-logind.
//!
//! One thread per process follows logind and keeps what it says, so that
//! asking is quick: it reads all sessions again shortly after any signal from
//! logind and every [`REFRESH`], and hands the differences to the service
//! shell. What counts are graphical sessions of people: not the login screen,
//! text consoles, SSH or background jobs.
//!
//! A session counts as interactive only while it is the active one of its seat
//! (or has no seat: a remote desktop). One that the client switched away from
//! is shown nowhere, so nobody is at the PC through it, and it is locked as far
//! as the service is concerned; its part keeps running.

use super::{
    users::{self, Passwd},
    LOGIND,
};
use crate::{
    deps::Sessions,
    shell::{Change, Control},
};
use anyhow::{anyhow, Context, Result};
use futures_util::{FutureExt, StreamExt};
use nh_core::proto::ConsoleUser;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};
use tokio::{sync::mpsc::UnboundedSender, sync::Notify, time::timeout};
use zbus::{
    message::Type,
    zvariant::{OwnedObjectPath, OwnedValue},
    Connection, MatchRule, MessageStream,
};

/// How often everything is read again without a signal.
const REFRESH: Duration = Duration::from_secs(30);
/// Signals come in bursts: how long to wait for the rest of one.
const SETTLE: Duration = Duration::from_millis(50);
/// Bounds reading all sessions.
const READ_WAIT: Duration = Duration::from_secs(10);
/// The wait after the bus failed.
const RETRY: Duration = Duration::from_secs(2);
/// How long the first question waits for the first answer.
pub(super) const FIRST_WAIT: Duration = Duration::from_secs(5);
/// A user that no database knew is looked up again after this long.
const UNKNOWN_USER: Duration = Duration::from_secs(60);

/// A graphical session of a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Session {
    /// logind's name of it, such as "2" or "c1".
    pub id: String,
    pub uid: u32,
    pub user: String,
    pub active: bool,
    pub locked: bool,
    /// Empty for a remote desktop.
    pub seat: String,
    /// Else it is an X11 session.
    pub wayland: bool,
    /// The X display, if the login program told logind.
    pub display: String,
}

pub(super) type Snapshot = BTreeMap<u32, Session>;

/// The number that stands for logind's session `id` here: a login's audit
/// number is itself, `c<n>` (no audit number) is n with the highest bit set, and
/// anything else a hash with the two highest.
pub(super) fn session_number(id: &str) -> u32 {
    const C: u32 = 1 << 31;
    const OTHER: u32 = 3 << 30;
    let number = |s: &str| s.parse().ok().filter(|n: &u32| n.to_string() == s);
    if let Some(n) = number(id).filter(|n| *n < C) {
        return n;
    }
    if let Some(n) = id.strip_prefix('c').and_then(number).filter(|n| *n < OTHER - C) {
        return C | n;
    }
    // FNV-1a: the same in every process.
    let hash = id.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    OTHER | hash
}

type Props = HashMap<String, OwnedValue>;

fn text<'a>(props: &'a Props, name: &str) -> &'a str {
    props.get(name).and_then(|v| v.downcast_ref::<&str>().ok()).unwrap_or_default()
}

fn flag(props: &Props, name: &str) -> bool {
    props.get(name).and_then(|v| v.downcast_ref::<bool>().ok()).unwrap_or_default()
}

/// The session with these properties at logind, if it is a graphical one of a
/// person who has not logged out.
pub(super) fn graphical(id: &str, uid: u32, seat: &str, props: &Props) -> Option<Session> {
    let kind = text(props, "Type");
    let person = matches!(text(props, "Class"), "user" | "user-early");
    if !person || !matches!(kind, "x11" | "wayland") || matches!(text(props, "State"), "closing" | "") {
        return None;
    }
    Some(Session {
        id: id.into(),
        uid,
        user: text(props, "Name").into(),
        active: flag(props, "Active"),
        locked: flag(props, "LockedHint"),
        seat: seat.into(),
        wayland: kind == "wayland",
        display: text(props, "Display").into(),
    })
}

/// What happened between two snapshots.
pub(super) fn changes(old: &Snapshot, new: &Snapshot) -> Vec<(Change, u32)> {
    let mut all = vec![];
    for (n, was) in old {
        if new.get(n).is_none_or(|is| (&is.id, is.uid) != (&was.id, was.uid)) {
            all.push((Change::Logoff, *n));
        }
    }
    for (n, is) in new {
        let was = old.get(n).filter(|was| (&is.id, is.uid) == (&was.id, was.uid));
        let change = match was {
            None if is.active => Change::Logon,
            None => continue, // it connects when the client switches to it
            Some(was) if was.active != is.active && is.active => Change::Connect,
            Some(was) if was.active != is.active => Change::Disconnect,
            Some(was) if was.locked != is.locked && is.locked => Change::Lock,
            Some(was) if was.locked != is.locked => Change::Unlock,
            Some(_) => continue,
        };
        all.push((change, *n));
    }
    all
}

/// Calls `method` of logind's manager.
pub(super) async fn manager<A, R>(bus: &Connection, method: &str, args: &A) -> zbus::Result<R>
where
    A: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'a> serde::Deserialize<'a> + zbus::zvariant::Type,
{
    let iface = Some("org.freedesktop.login1.Manager");
    bus.call_method(Some(LOGIND), "/org/freedesktop/login1", iface, method, args).await?.body().deserialize()
}

/// All properties of the session at `path`.
pub(super) async fn session_props(bus: &Connection, path: &OwnedObjectPath) -> zbus::Result<Props> {
    let iface = Some("org.freedesktop.DBus.Properties");
    let of = "org.freedesktop.login1.Session";
    bus.call_method(Some(LOGIND), path, iface, "GetAll", &of).await?.body().deserialize()
}

async fn read_sessions(bus: &Connection) -> zbus::Result<Snapshot> {
    // Session, user ID, user name, seat, object.
    let list: Vec<(String, u32, String, String, OwnedObjectPath)> = manager(bus, "ListSessions", &()).await?;
    let mut all = Snapshot::new();
    for (id, uid, _, seat, path) in list {
        match session_props(bus, &path).await {
            Ok(props) => all.extend(graphical(&id, uid, &seat, &props).map(|s| (session_number(&id), s))),
            Err(zbus::Error::MethodError(..)) => {} // it ended meanwhile
            Err(e) => return Err(e),
        }
    }
    Ok(all)
}

/// What logind says, kept up to date.
#[derive(Default)]
pub(super) struct Logind {
    state: Mutex<State>,
    /// Told when the first snapshot is there.
    first: Condvar,
    users: Mutex<HashMap<u32, (Option<Passwd>, Instant)>>,
}

#[derive(Default)]
struct State {
    /// `None` until logind has answered once.
    sessions: Option<Snapshot>,
    /// A question waited for that in vain: the next ones don't.
    waited: bool,
    listener: Option<UnboundedSender<Control>>,
}

impl Logind {
    /// The one of this process; the first call starts it.
    pub fn get() -> Arc<Logind> {
        static LOGIND: OnceLock<Arc<Logind>> = OnceLock::new();
        let start = || {
            let l = Arc::new(Logind::default());
            let follower = l.clone();
            // Without the thread there is no session, as without logind.
            let _ = std::thread::Builder::new().name("logind".into()).spawn(move || follower.follow());
            l
        };
        LOGIND.get_or_init(start).clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn follow(&self) {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        loop {
            let _ = rt.block_on(self.follow_bus());
            // What was known last stays: the sessions outlive the connection.
            std::thread::sleep(RETRY);
        }
    }

    /// Follows logind until the bus fails.
    async fn follow_bus(&self) -> zbus::Result<()> {
        let bus = Connection::system().await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(LOGIND)?
            .path_namespace("/org/freedesktop/login1")?
            .build();
        let mut signals = MessageStream::for_match_rule(rule, &bus, None).await?;
        let changed = Notify::new();
        // Read all the time, or the bus connection would stand still.
        let listening = async {
            while signals.next().await.is_some_and(|m| m.is_ok()) {
                changed.notify_one();
            }
        };
        let reading = async {
            loop {
                let read = timeout(READ_WAIT, read_sessions(&bus)).await;
                self.update(read.map_err(|_| zbus::Error::Failure("logind does not answer".into()))??);
                let _ = timeout(REFRESH, changed.notified()).await;
                tokio::time::sleep(SETTLE).await;
                let _ = changed.notified().now_or_never(); // read below
            }
        };
        tokio::select! {
            _ = listening => Err(zbus::Error::Failure("the bus closed the connection".into())),
            r = reading => r,
        }
    }

    /// Takes the sessions there are now and reports what changed.
    pub fn update(&self, new: Snapshot) {
        let mut s = self.state();
        let old = s.sessions.replace(new);
        self.first.notify_all();
        let (Some(old), Some(new), Some(listener)) = (&old, &s.sessions, &s.listener) else { return };
        for (change, session) in changes(old, new) {
            let _ = listener.send(Control::SessionChange { change, session });
        }
    }

    /// Reports every change from now on.
    pub fn listen(&self, to: UnboundedSender<Control>) {
        self.state().listener = Some(to);
    }

    /// Asks the sessions. The first question waits for logind's first answer,
    /// [`FIRST_WAIT`] at most (`None`: it has not answered).
    pub fn with<T>(&self, f: impl FnOnce(&Snapshot) -> T) -> Option<T> {
        let waiting = |s: &mut State| s.sessions.is_none() && !s.waited;
        let waited = self.first.wait_timeout_while(self.state(), FIRST_WAIT, waiting);
        let (mut s, _) = waited.unwrap_or_else(|e| e.into_inner());
        s.waited = true;
        s.sessions.as_ref().map(f)
    }

    pub fn session(&self, n: u32) -> Option<Session> {
        self.with(|all| all.get(&n).cloned()).flatten()
    }

    /// The user's account, looked up once.
    pub fn account(&self, uid: u32) -> Option<Passwd> {
        let users = || self.users.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((user, at)) = users().get(&uid) {
            if user.is_some() || at.elapsed() < UNKNOWN_USER {
                return user.clone();
            }
        }
        let user = users::account(uid);
        users().insert(uid, (user.clone(), Instant::now()));
        user
    }
}

/// The PC's sessions as systemd-logind knows them. Any user may ask.
pub struct LogindSessions(Arc<Logind>);

impl Default for LogindSessions {
    /// The first one of a process starts to follow logind.
    fn default() -> LogindSessions {
        LogindSessions(Logind::get())
    }
}

#[cfg(test)]
impl LogindSessions {
    pub(super) fn of(l: Arc<Logind>) -> LogindSessions {
        LogindSessions(l)
    }
}

pub(super) fn at_the_pc(all: &Snapshot) -> Option<u32> {
    let on = |seat: &str| {
        let mut on = all.iter().filter(|(_, s)| s.active && s.seat == seat).map(|(n, _)| *n);
        (on.next(), on.next())
    };
    match (on("seat0"), on("")) {
        ((Some(id), _), _) | (_, (Some(id), None)) => Some(id),
        _ => None,
    }
}

impl Sessions for LogindSessions {
    fn interactive(&self) -> Vec<u32> {
        let active = |all: &Snapshot| all.iter().filter(|(_, s)| s.active).map(|(n, _)| *n).collect();
        self.0.with(active).unwrap_or_default()
    }

    /// The session shown on the PC's own screen. If nobody is logged on there,
    /// the one on a remote desktop, if there is only one.
    fn console(&self) -> Option<u32> {
        self.0.with(at_the_pc).flatten()
    }

    fn user(&self, id: u32) -> Result<ConsoleUser> {
        let s = self.0.session(id).ok_or_else(|| anyhow!("nobody is logged on in session {id}"))?;
        let profile = self.0.account(s.uid).map(|u| u.home).unwrap_or_default();
        Ok(ConsoleUser { name: s.user, sid: s.uid.to_string(), profile })
    }

    fn locked(&self, id: u32) -> bool {
        self.0.session(id).is_none_or(|s| s.locked || !s.active)
    }
}

/// How long the client has not touched the session this process runs in, if
/// its desktop has told logind that it is idle.
pub(super) async fn idle_hint(id: &str) -> Result<Option<Duration>> {
    let bus = Connection::system().await?;
    let path: OwnedObjectPath = manager(&bus, "GetSession", &id).await.with_context(|| format!("session {id}"))?;
    let props = session_props(&bus, &path).await?;
    let since = props.get("IdleSinceHint").and_then(|v| v.downcast_ref::<u64>().ok()).unwrap_or_default();
    if !flag(&props, "IdleHint") || since == 0 {
        return Ok(None);
    }
    let since = std::time::UNIX_EPOCH + Duration::from_micros(since);
    Ok(since.elapsed().ok())
}
