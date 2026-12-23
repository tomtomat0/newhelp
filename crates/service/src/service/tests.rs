//! The service with fakes all round, on tokio's paused clock: waits cost
//! nothing, and what takes how long is measured exactly.

mod access;
mod lan;
mod parts;
mod sessions;
mod summaries;

use super::*;
use crate::{deps::SessionEvent, testing::*};
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Local, TimeZone, Utc};
use ed25519_dalek::SigningKey;
use nh_core::{
    link::{self, typ, Conn, LinkError, PartHello, PartKind, Reply, Status, Summary},
    proto::{self, typ as t, ConsoleUser, Envelope, Hello, Mode, Start},
    relay_client::RelayError,
    secure::{pinned_handshake, Channel, Role, SecureError},
    transport::{pipe, DynConn},
};
use nh_platform::device::{new_identity, parse_id, Pairing};
use nh_session::{Classifier, ExecError, ExecResult, Executor, Verdict};
use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use tokio::{sync::mpsc, task::JoinHandle, time::sleep};

const LONG: Duration = Duration::from_secs(5);
const SHORT: Duration = Duration::from_millis(50);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// When the tests begin: 09:00 here.
fn t0() -> DateTime<Utc> {
    Local.with_ymd_and_hms(2026, 11, 26, 9, 0, 0).unwrap().to_utc()
}

fn user(name: &str, sid: &str) -> ConsoleUser {
    ConsoleUser { name: format!(r"PC\{name}"), sid: sid.into(), profile: format!(r"C:\Users\{name}") }
}

fn alice() -> ConsoleUser {
    user("Alice", "S-1-5-21-1-2-3-1001")
}

fn new_key() -> SigningKey {
    new_identity().1
}

#[derive(Default)]
struct FakeExec(Mutex<Vec<String>>);

#[async_trait]
impl Executor for FakeExec {
    async fn run(&self, _: &CancellationToken, script: &str, _: Duration) -> Result<ExecResult, ExecError> {
        self.0.lock().unwrap().push(script.into());
        Ok(ExecResult { stdout: "ok".into(), ..Default::default() })
    }
}

struct ReadOnly;

#[async_trait]
impl Classifier for ReadOnly {
    async fn read_only(&self, _: &CancellationToken, _: &str) -> Result<Verdict> {
        Ok(Verdict::ReadOnly)
    }
}

/// Lines that something wrote.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn add(&self, line: impl Into<String>) {
        self.0.lock().unwrap().push(line.into());
    }
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn have(&self, part: &str) -> bool {
        self.all().iter().any(|l| l.contains(part))
    }
    /// Checks that these lines came in this order.
    fn check_order(&self, order: &[&str]) {
        let all = self.all();
        let at: Vec<_> = order.iter().map(|o| all.iter().position(|l| l == o)).collect();
        assert!(at.iter().all(Option::is_some) && at.is_sorted(), "{order:?} not in this order in {all:?}");
    }
}

/// Ends a Run through its exit when asked to.
#[derive(Default)]
struct FakeUpdates {
    exit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    returns: bool,
    ended: CancellationToken,
    confirmed: AtomicU64,
}

#[async_trait]
impl crate::Updates for FakeUpdates {
    async fn run_loop(&self, cancel: &CancellationToken, exit: Box<dyn FnOnce() + Send>) {
        if !self.returns {
            *self.exit.lock().unwrap() = Some(exit);
            cancel.cancelled().await;
            self.ended.cancel();
        }
    }
    fn confirm(&self) {
        self.confirmed.fetch_add(1, Ordering::SeqCst);
    }
}

impl FakeUpdates {
    fn confirmed(&self) -> u64 {
        self.confirmed.load(Ordering::SeqCst)
    }
}

struct Rig {
    s: Arc<Service>,
    /// What the service will be made of; changes count until `start`.
    d: Deps,
    st: State,
    supporter: SigningKey,
    sessions: Arc<FakeSessions>,
    launcher: Arc<FakeLauncher>,
    store: Arc<FakeStore>,
    lock: Arc<FakeLock>,
    relay: Arc<FakeRelay>,
    updates: Arc<FakeUpdates>,
    exec: Arc<FakeExec>,
    /// In order: Delete, Save, Forget, activity log lines, Remove.
    events: Lines,
    diag: Lines,
    cancel: CancellationToken,
    run: Option<JoinHandle<Result<(), RunError>>>,
}

impl Rig {
    fn new() -> Rig {
        let (device_id, key) = new_identity();
        let supporter = new_key();
        let st = State {
            device_id,
            key,
            relay_url: "ws://relay.test".into(),
            lang: "en".into(),
            pairing: Some(Pairing {
                supporter_name: "Tom".into(),
                supporter_key: supporter.verifying_key(),
                screen_away: false,
                paired: Some(t0()),
            }),
            last_client_end: None,
            registration: Registration::Known,
            no_lan: false,
        };
        let (events, diag) = (Lines::default(), Lines::default());
        let store = Arc::new(FakeStore::new(Some(st.clone())));
        let relay = Arc::new(FakeRelay::default());
        let e = events.clone();
        store.on_call(move |c| {
            if matches!(c, StoreCall::Delete | StoreCall::Save) {
                e.add(format!("{c:?}"));
            }
        });
        let e = events.clone();
        relay.on_forget(move || e.add("Forget"));
        let (sessions, launcher) = (Arc::new(FakeSessions::default()), Arc::new(FakeLauncher::default()));
        let (lock, exec, updates) =
            (Arc::new(FakeLock::default()), Arc::new(FakeExec::default()), Arc::new(FakeUpdates::default()));
        let (r, log, di, e) = (relay.clone(), events.clone(), diag.clone(), events.clone());
        let d = Deps {
            store: store.clone(),
            lock: lock.clone(),
            summaries: store.clone(),
            new_relay: Arc::new(move |_| Arc::new(r.clone())),
            lan: None,
            open_firewall: None,
            sessions: sessions.clone(),
            launcher: launcher.clone(),
            exec: exec.clone(),
            classify: Arc::new(ReadOnly),
            system_info: None,
            info: Arc::new(|lang| Hello {
                computer: "PC".into(),
                user: r"NT AUTHORITY\SYSTEM".into(),
                os_version: "10".into(),
                lang: lang.into(),
                ..Default::default()
            }),
            log: Some(Arc::new(move |l| log.add(l))),
            diag: Some(Arc::new(move |l| di.add(l))),
            remove: Arc::new(move || {
                e.add("Remove");
                Ok(())
            }),
            updates: Some(updates.clone()),
            now: clock(t0()),
        };
        Rig {
            s: Service::new(d.clone()),
            d,
            st,
            supporter,
            sessions,
            launcher,
            store,
            lock,
            relay,
            updates,
            exec,
            events,
            diag,
            cancel: CancellationToken::new(),
            run: None,
        }
    }

    fn pairing(&mut self) -> &mut Pairing {
        self.st.pairing.as_mut().unwrap()
    }

    fn start_offline(&mut self) {
        // As long as it was set up; not if a test has changed the stored one.
        if self.store.state().is_some_and(|st| st.pairing.is_some()) {
            self.store.set_state(Some(self.st.clone()));
        }
        self.s = Service::new(self.d.clone());
        let (s, cancel) = (self.s.clone(), self.cancel.clone());
        self.run = Some(tokio::spawn(async move { s.run(&cancel).await }));
    }

    /// Runs the service until it is online at the relay.
    async fn start(&mut self) {
        self.start_offline();
        eventually("device connection", || self.relay.online()).await;
    }

    /// Waits for `run` to end.
    async fn ended(&mut self) -> Result<(), RunError> {
        timeout(secs(20), self.run.take().unwrap()).await.expect("run did not end").unwrap()
    }

    async fn stop(&mut self) -> Result<(), RunError> {
        self.cancel.cancel();
        self.ended().await
    }

    fn removed(&self) -> bool {
        self.events.all().iter().any(|e| e == "Remove")
    }

    fn scripts(&self) -> usize {
        self.exec.0.lock().unwrap().len()
    }

    async fn event(&self, event: SessionEvent, session: u32) {
        self.s.session_event(event, session).await;
    }

    async fn set_locked(&self, session: u32, locked: bool) {
        self.sessions.set_locked(session, locked);
        self.event(if locked { SessionEvent::Lock } else { SessionEvent::Unlock }, session).await;
    }

    /// The pending summaries in summaries.json.
    fn pending(&self) -> Vec<Summary> {
        let Some(file) = self.store.file("summaries.json") else { return vec![] };
        let file: Value = serde_json::from_slice(&file).unwrap();
        assert_eq!(file["v"], 1);
        serde_json::from_value(file["pending"].clone()).unwrap()
    }

    fn seed_summaries(&self, pending: &[Summary]) {
        self.store.set_file("summaries.json", json!({"v": 1, "pending": pending}).to_string().as_bytes());
    }

    /// Runs the supporter's handshake with `key` on `conn`.
    async fn handshake(&self, conn: DynConn, key: &SigningKey) -> Result<Supporter, SecureError> {
        let id = parse_id(&self.st.device_id).unwrap();
        let r = pinned_handshake(conn.clone(), Role::Supporter, id, key, &self.st.key.verifying_key()).await;
        if r.is_err() {
            conn.close().await;
        }
        Ok(Supporter { ch: r?, last: 0.into() })
    }

    /// Joins the paired supporter through the relay and sends start.
    async fn connect(&self, mode: Mode) -> Supporter {
        let s = self.handshake(self.relay.call(), &self.supporter).await.unwrap();
        s.send(t::START, &Start { mode }).await;
        s
    }

    /// Joins the paired supporter and waits for hello.
    async fn session(&self, mode: Mode) -> (Supporter, Hello) {
        let s = self.connect(mode).await;
        let hello = s.hello().await;
        (s, hello)
    }

    async fn unlocked(&self) {
        eventually("lock released", || !self.lock.held()).await;
    }

    /// Ends the session from the supporter's side.
    async fn end(&self, s: Supporter) {
        s.send(t::END, &json!({"reason": "done"})).await;
        self.unlocked().await;
    }

    /// Connects a session part in `session` that has said nothing yet; `answer`
    /// answers the service's requests.
    fn raw_part(&self, session: u32, answer: Answers) -> TestPart {
        let (near, far) = pipe();
        let (s, stop) = (self.s.clone(), CancellationToken::new());
        let stopped = stop.clone();
        let served = tokio::spawn(async move { s.serve_part(&stopped, session, near).await });
        let (tx, got) = mpsc::unbounded_channel();
        let (conn, answer) = (Conn::new(far), Arc::new(Mutex::new(answer)));
        let (c, a) = (conn.clone(), answer.clone());
        tokio::spawn(async move {
            c.run(|env| {
                let reply = (!env.id.is_empty()).then(|| (*a.lock().unwrap())(&env)).flatten();
                let _ = tx.send(env);
                async { reply }
            })
            .await
        });
        TestPart { conn, got, answer, served, stop }
    }

    /// Connects a session part and waits for its first status.
    async fn part(&self, session: u32, kind: PartKind, answer: Answers) -> TestPart {
        let mut p = self.raw_part(session, answer);
        p.conn.notify(typ::PART_HELLO, Some(&PartHello { kind })).await.unwrap();
        p.expect(typ::STATUS).await;
        p
    }
}

/// A service of fakes only, that says "up" once it is at the relay.
#[cfg(windows)]
pub(crate) fn service_deps(log: nh_session::LogFn) -> Deps {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _in = runtime.enter(); // for the clock
    let r = Rig::new();
    let relay = r.d.new_relay.clone();
    let new_relay = move |st: &State| {
        log("up");
        relay(st)
    };
    Deps { new_relay: Arc::new(new_relay), ..r.d }
}

/// Waits (up to 5 s of the paused clock) until `cond` holds.
async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..5000 {
        if cond() {
            return;
        }
        sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn soon<T>(what: &str, f: impl Future<Output = T>) -> T {
    timeout(LONG, f).await.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// The supporter's end of a permanent session.
struct Supporter {
    ch: Channel,
    last: AtomicU64,
}

impl Supporter {
    async fn send(&self, typ: &str, body: &impl Serialize) -> String {
        let id = format!("r{}", self.last.fetch_add(1, Ordering::SeqCst));
        self.ch.send(&proto::encode(typ, &id, body).unwrap()).await.unwrap();
        id
    }

    async fn try_recv(&self) -> Result<Envelope, SecureError> {
        soon("a message", self.ch.recv()).await.map(|b| proto::decode(&b).unwrap())
    }

    async fn recv(&self) -> Envelope {
        self.try_recv().await.unwrap()
    }

    async fn hello(&self) -> Hello {
        let env = self.recv().await;
        assert_eq!(env.typ, t::HELLO, "{env:?}");
        env.parse().unwrap()
    }

    /// Sends a request and returns the reply.
    async fn request(&self, typ: &str, body: Value) -> Envelope {
        let id = self.send(typ, &body).await;
        let env = self.recv().await;
        assert_eq!(env.id, id, "{env:?}");
        env
    }

    async fn run_script(&self, note: &str) {
        let env = self.request(t::RUN, json!({"script": "x", "shell": proto::Shell::HERE, "note": note})).await;
        assert_eq!(env.typ, t::RESULT, "{env:?}");
    }

    async fn screenshot(&self) -> Envelope {
        self.request(t::SCREENSHOT, json!({})).await
    }

    /// The reason of the end that comes.
    async fn end_reason(&self) -> String {
        loop {
            let env = self.recv().await;
            if env.typ == t::END {
                return env.parse::<Value>().unwrap()["reason"].as_str().unwrap().into();
            }
        }
    }
}

fn check_error(env: &Envelope, message: &str) {
    assert_eq!(env.typ, t::ERROR, "{env:?}");
    assert_eq!(env.parse::<Value>().unwrap()["message"], message);
}

/// Answers a request from the service.
type Answers = fn(&Envelope) -> Option<Reply>;

fn silent(_: &Envelope) -> Option<Reply> {
    None
}

fn yes(_: &Envelope) -> Option<Reply> {
    Some(Reply::new(typ::ANSWER, &link::Answer { yes: true }))
}

fn no(_: &Envelope) -> Option<Reply> {
    Some(Reply::new(typ::ANSWER, &link::Answer { yes: false }))
}

/// Answers capture with a picture and everything else with yes.
fn capturing(env: &Envelope) -> Option<Reply> {
    if env.typ == typ::CAPTURE {
        return Some(Reply::new(
            typ::IMAGE,
            &json!({"mime": "image/png", "data": "UE5HIQ==", "width": 2, "height": 1}),
        ));
    }
    yes(env)
}

/// The other end of a session part's link.
struct TestPart {
    conn: Arc<Conn>,
    /// Everything the service sent.
    got: mpsc::UnboundedReceiver<Envelope>,
    answer: Arc<Mutex<Answers>>,
    served: JoinHandle<()>,
    /// Ends serving it, as a logoff does.
    stop: CancellationToken,
}

impl TestPart {
    fn answer(&self, answer: Answers) {
        *self.answer.lock().unwrap() = answer;
    }

    async fn next(&mut self) -> Envelope {
        soon("a message to the part", self.got.recv()).await.expect("link closed")
    }

    /// The next message of a type.
    async fn expect(&mut self, typ: &str) -> Envelope {
        loop {
            let env = self.next().await;
            if env.typ == typ {
                return env;
            }
        }
    }

    /// The next status that `is` what the test waits for.
    async fn status(&mut self, is: impl Fn(&Status) -> bool) -> Status {
        loop {
            let status = self.expect(typ::STATUS).await.parse().unwrap();
            if is(&status) {
                return status;
            }
        }
    }

    async fn summary(&mut self) -> (String, Summary) {
        let env = self.expect(typ::SUMMARY).await;
        (env.id.clone(), env.parse().unwrap())
    }

    /// Checks that no message of a type comes for a while.
    async fn none(&mut self, typ: &str) {
        sleep(SHORT).await;
        while let Ok(env) = self.got.try_recv() {
            assert_ne!(env.typ, typ, "{env:?}");
        }
    }

    async fn request(&self, typ: &str, body: Value) -> Result<Envelope, LinkError> {
        soon("the service's reply", self.conn.request(typ, Some(&body))).await
    }

    async fn close(self) {
        self.conn.close();
        soon("the part's end", self.served).await.unwrap();
    }
}
