//! In-process fakes of the service's collaborators, for its own tests and
//! those of the programs built on it. They touch nothing on the PC. Lock them
//! up in `Arc`s and hand clones to [`Deps`](crate::Deps).

use crate::deps::{Incoming, Lan, LanIncoming, Launcher, NowFn, Proc, Relay, Sessions};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use nh_core::{
    proto::ConsoleUser,
    relay_client::RelayError,
    transport::{pipe, DynConn},
    CancellationToken,
};
use nh_platform::device::{self, JsonStore, Lock, Release, State, Store};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
};
use tokio::{sync::mpsc, time::Instant};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A clock that shows `start` now and goes on with tokio's, also while that is
/// paused.
pub fn clock(start: DateTime<Utc>) -> NowFn {
    let began = Instant::now();
    Arc::new(move || start + began.elapsed())
}

/// Sessions people log on to and off; at first nobody is.
#[derive(Default)]
pub struct FakeSessions(Mutex<Logons>);

#[derive(Default)]
struct Logons {
    /// By session: the user, whether they see it (it is not disconnected), and
    /// whether it is locked.
    users: BTreeMap<u32, (ConsoleUser, bool, bool)>,
    console: Option<u32>,
}

impl FakeSessions {
    /// Logs `user` on in session `id` (or connects them again); `console` makes
    /// it the console session.
    pub fn logon(&self, id: u32, user: ConsoleUser, console: bool) {
        let mut s = lock(&self.0);
        s.users.insert(id, (user, true, false));
        if console {
            s.console = Some(id);
        }
    }

    /// Session `id` is no longer shown anywhere; its user stays logged on.
    pub fn disconnect(&self, id: u32) {
        if let Some((_, active, _)) = lock(&self.0).users.get_mut(&id) {
            *active = false;
        }
    }

    pub fn logoff(&self, id: u32) {
        lock(&self.0).users.remove(&id);
    }

    pub fn set_locked(&self, id: u32, locked: bool) {
        if let Some((_, _, l)) = lock(&self.0).users.get_mut(&id) {
            *l = locked;
        }
    }
}

impl Sessions for FakeSessions {
    fn interactive(&self) -> Vec<u32> {
        lock(&self.0).users.iter().filter(|(_, (_, active, _))| *active).map(|(id, _)| *id).collect()
    }
    fn console(&self) -> Option<u32> {
        let id = lock(&self.0).console;
        id.filter(|id| self.interactive().contains(id))
    }
    fn user(&self, id: u32) -> Result<ConsoleUser> {
        lock(&self.0).users.get(&id).map(|(u, _, _)| u.clone()).ok_or_else(|| anyhow!("nobody in session {id}"))
    }
    fn locked(&self, id: u32) -> bool {
        lock(&self.0).users.get(&id).is_none_or(|(_, active, locked)| *locked || !active)
    }
}

/// A [`Launcher`] whose parts are [`FakeProc`]s.
#[derive(Default)]
pub struct FakeLauncher {
    failing: AtomicBool,
    procs: Mutex<Vec<Arc<FakeProc>>>,
}

impl FakeLauncher {
    /// Makes later launches fail, or work again.
    pub fn fail(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    /// Every part started so far, the oldest first.
    pub fn procs(&self) -> Vec<Arc<FakeProc>> {
        lock(&self.procs).clone()
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self, session: u32) -> Result<Arc<dyn Proc>> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(anyhow!("launching fails"));
        }
        let p = Arc::new(FakeProc { session, killed: AtomicBool::new(false), ended: CancellationToken::new() });
        lock(&self.procs).push(p.clone());
        Ok(p)
    }
}

/// A session part that runs until [`FakeProc::exit`] or it is killed.
pub struct FakeProc {
    pub session: u32,
    killed: AtomicBool,
    ended: CancellationToken,
}

impl FakeProc {
    pub fn exit(&self) {
        self.ended.cancel();
    }
    pub fn exited(&self) -> bool {
        self.ended.is_cancelled()
    }
    pub fn killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Proc for FakeProc {
    async fn wait(&self) {
        self.ended.cancelled().await;
    }
    fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.exit();
    }
}

/// What a [`FakeStore`] can be made to fail at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StoreCall {
    Load,
    Save,
    Delete,
    LoadJson,
    SaveJson,
}

/// A store in memory.
#[derive(Default)]
pub struct FakeStore {
    state: Mutex<Option<State>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    errors: Mutex<HashMap<StoreCall, String>>,
    on_call: Mutex<Option<OnCall>>,
}

type OnCall = Arc<dyn Fn(StoreCall) + Send + Sync>;

impl FakeStore {
    pub fn new(state: Option<State>) -> FakeStore {
        FakeStore { state: Mutex::new(state), ..Default::default() }
    }

    /// Calls `f` with each call before it is carried out.
    pub fn on_call(&self, f: impl Fn(StoreCall) + Send + Sync + 'static) {
        *lock(&self.on_call) = Some(Arc::new(f));
    }

    /// Makes a call fail with `error` from now on ("": work again).
    pub fn fail(&self, call: StoreCall, error: &str) {
        let mut errors = lock(&self.errors);
        match error {
            "" => drop(errors.remove(&call)),
            e => drop(errors.insert(call, e.into())),
        }
    }

    pub fn state(&self) -> Option<State> {
        lock(&self.state).clone()
    }

    /// Changes the state, not as a call.
    pub fn set_state(&self, state: Option<State>) {
        *lock(&self.state) = state;
    }

    /// The raw content of a file.
    pub fn file(&self, name: &str) -> Option<Vec<u8>> {
        lock(&self.files).get(name).cloned()
    }

    pub fn set_file(&self, name: &str, content: &[u8]) {
        lock(&self.files).insert(name.into(), content.into());
    }

    fn call(&self, call: StoreCall) -> device::Result<()> {
        let on_call = lock(&self.on_call).clone();
        if let Some(f) = on_call {
            f(call);
        }
        match lock(&self.errors).get(&call) {
            Some(e) => Err(anyhow!("{e}").into()),
            None => Ok(()),
        }
    }
}

impl Store for FakeStore {
    fn load(&self) -> device::Result<State> {
        self.call(StoreCall::Load)?;
        self.state().ok_or(device::Error::NoState)
    }
    fn save(&self, st: &State) -> device::Result<()> {
        self.call(StoreCall::Save)?;
        self.set_state(Some(st.clone()));
        Ok(())
    }
    fn delete(&self) -> device::Result<()> {
        self.call(StoreCall::Delete)?;
        self.set_state(None);
        Ok(())
    }
}

impl JsonStore for FakeStore {
    fn save_raw(&self, name: &str, json: &[u8]) -> device::Result<()> {
        self.call(StoreCall::SaveJson)?;
        self.set_file(name, json);
        Ok(())
    }
    fn load_raw(&self, name: &str) -> device::Result<Vec<u8>> {
        self.call(StoreCall::LoadJson)?;
        self.file(name).ok_or(device::Error::NoState)
    }
}

/// The PC's session lock.
#[derive(Default)]
pub struct FakeLock {
    held: Arc<AtomicBool>,
    other: AtomicBool,
    error: Mutex<Option<fn() -> device::Error>>,
    tries: AtomicUsize,
}

impl FakeLock {
    /// Another session takes the lock, or lets it go.
    pub fn hold(&self, other: bool) {
        self.other.store(other, Ordering::SeqCst);
    }

    /// Makes taking the lock fail (`None`: work again).
    pub fn fail(&self, error: Option<fn() -> device::Error>) {
        *lock(&self.error) = error;
    }

    /// Whether the service holds the lock.
    pub fn held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// How often anyone tried to take it.
    pub fn tries(&self) -> usize {
        self.tries.load(Ordering::SeqCst)
    }
}

impl Lock for FakeLock {
    fn try_lock(&self) -> device::Result<Option<Release>> {
        self.tries.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = *lock(&self.error) {
            return Err(error());
        }
        if self.other.load(Ordering::SeqCst) || self.held.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        let held = self.held.clone();
        Ok(Some(Release::new(move || held.store(false, Ordering::SeqCst))))
    }
}

/// A relay that knows the device; [`FakeRelay::call`] plays the supporter.
#[derive(Default)]
pub struct FakeRelay(Mutex<RelayState>);

#[derive(Default)]
struct RelayState {
    errors: VecDeque<RelayError>,
    unknown: bool,
    connects: Vec<Instant>,
    forgets: usize,
    on_forget: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Tokens of supporters no connection has announced yet.
    calls: VecDeque<String>,
    conns: HashMap<String, DynConn>,
    last: usize,
    /// The open device connection.
    open: Option<mpsc::UnboundedSender<Result<String, RelayError>>>,
}

impl FakeRelay {
    /// Makes the next connects fail, one with each error.
    pub fn fail_connects(&self, errors: impl IntoIterator<Item = RelayError>) {
        lock(&self.0).errors.extend(errors);
    }

    /// The relay does not know the device while this is set: the supporter has
    /// not registered it.
    pub fn set_unknown(&self, unknown: bool) {
        lock(&self.0).unknown = unknown;
    }

    /// Calls `f` when the device is to be forgotten, before that succeeds.
    pub fn on_forget(&self, f: impl Fn() + Send + Sync + 'static) {
        lock(&self.0).on_forget = Some(Arc::new(f));
    }

    /// When the service connected or tried to.
    pub fn connects(&self) -> Vec<Instant> {
        lock(&self.0).connects.clone()
    }

    /// How often the device was forgotten.
    pub fn forgets(&self) -> usize {
        lock(&self.0).forgets
    }

    /// Whether the device connection is open.
    pub fn online(&self) -> bool {
        lock(&self.0).open.as_ref().is_some_and(|c| !c.is_closed())
    }

    /// Ends the device connection with an error.
    pub fn drop_device(&self, error: RelayError) {
        if let Some(c) = lock(&self.0).open.take() {
            let _ = c.send(Err(error));
        }
    }

    /// Joins a supporter to the device and returns their end of the session.
    pub fn call(&self) -> DynConn {
        let (device, supporter) = pipe();
        let mut s = lock(&self.0);
        s.last += 1;
        let token = format!("t{}", s.last);
        s.conns.insert(token.clone(), device);
        s.calls.push_back(token);
        s.announce();
        supporter
    }
}

impl RelayState {
    fn announce(&mut self) {
        while let (Some(open), Some(token)) = (&self.open, self.calls.front()) {
            if open.send(Ok(token.clone())).is_err() {
                return;
            }
            self.calls.pop_front();
        }
    }
}

#[async_trait]
impl Relay for Arc<FakeRelay> {
    async fn connect(&self) -> Result<Box<dyn Incoming>, RelayError> {
        let mut s = lock(&self.0);
        s.connects.push(Instant::now());
        if let Some(e) = s.errors.pop_front() {
            return Err(e);
        }
        if s.unknown {
            return Err(RelayError::UnknownDevice);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        s.open = Some(tx);
        s.announce();
        Ok(Box::new(FakeIncoming(tokio::sync::Mutex::new(rx))))
    }

    async fn session(&self, token: &str) -> Result<DynConn, RelayError> {
        lock(&self.0).conns.remove(token).ok_or_else(|| RelayError::Conn("unknown token".into()))
    }

    async fn forget(&self) -> Result<(), RelayError> {
        let f = {
            let mut s = lock(&self.0);
            s.forgets += 1;
            s.on_forget.clone()
        };
        if let Some(f) = f {
            f();
        }
        Ok(())
    }
}

struct FakeIncoming(tokio::sync::Mutex<mpsc::UnboundedReceiver<Result<String, RelayError>>>);

#[async_trait]
impl Incoming for FakeIncoming {
    async fn next(&self) -> Result<String, RelayError> {
        self.0.lock().await.recv().await.unwrap_or_else(|| Err(RelayError::Conn("closed".into())))
    }
    async fn close(&self) {
        self.0.lock().await.close();
    }
}

/// A local network; [`FakeLan::call`] plays a supporter in it.
#[derive(Default)]
pub struct FakeLan(Mutex<LanState>);

#[derive(Default)]
struct LanState {
    failing: bool,
    listens: Vec<(String, Instant)>,
    open: Option<mpsc::UnboundedSender<DynConn>>,
}

impl FakeLan {
    /// Makes listening fail, and ends a listener that is open, until this is
    /// called with false.
    pub fn fail(&self, failing: bool) {
        let mut s = lock(&self.0);
        s.failing = failing;
        if failing {
            s.open = None;
        }
    }

    /// The device IDs the service listened or tried to listen as, and when.
    pub fn listens(&self) -> Vec<(String, Instant)> {
        lock(&self.0).listens.clone()
    }

    /// Whether the service listens.
    pub fn listening(&self) -> bool {
        lock(&self.0).open.as_ref().is_some_and(|c| !c.is_closed())
    }

    /// Connects a supporter and returns their end, `None` if nobody listens.
    pub fn call(&self) -> Option<DynConn> {
        let (device, supporter) = pipe();
        lock(&self.0).open.as_ref()?.send(device).ok()?;
        Some(supporter)
    }
}

#[async_trait]
impl Lan for Arc<FakeLan> {
    async fn listen(&self, id: &str) -> io::Result<Box<dyn LanIncoming>> {
        let mut s = lock(&self.0);
        s.listens.push((id.into(), Instant::now()));
        if s.failing {
            return Err(io::Error::other("no network"));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        s.open = Some(tx);
        Ok(Box::new(rx))
    }
}

#[async_trait]
impl LanIncoming for mpsc::UnboundedReceiver<DynConn> {
    async fn next(&mut self) -> io::Result<DynConn> {
        self.recv().await.ok_or_else(|| io::Error::other("the network failed"))
    }
}
