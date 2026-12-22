//! The service: what runs from [`Service::run`] until it stops or permanent
//! access is turned off.

mod device_loop;
mod lan_loop;
mod launcher;
mod parts;
mod session;
mod summary;
#[cfg(test)]
pub(crate) mod tests;
mod turn_off;

use crate::deps::Deps;
use launcher::PartLauncher;
use nh_core::CancellationToken;
use nh_platform::device::{self, Registration, State};
use parts::Part;
use session::Permanent;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use summary::Unwritten;
use tokio::time::{timeout, Instant};
use tokio_util::task::TaskTracker;

/// The device connection's backoff doubles from the first to the second.
const CONNECT_MIN: Duration = Duration::from_secs(1);
const CONNECT_MAX: Duration = Duration::from_secs(60);
/// The backoff while the relay does not know the device.
const UNKNOWN_MIN: Duration = Duration::from_secs(15);
const UNKNOWN_MAX: Duration = Duration::from_secs(10 * 60);
/// The relay may not know a device paired this recently yet.
const RECENT_PAIR: Duration = Duration::from_secs(10 * 60);
/// The wait after device.json could not be read.
const STORE_RETRY: Duration = Duration::from_secs(60);
/// How often a PC without a relay checks that it is still paired.
const LAN_RECHECK: Duration = Duration::from_secs(60);
/// A connection up this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// The session part's restart backoff.
const RELAUNCH_MIN: Duration = Duration::from_secs(2);
const RELAUNCH_MAX: Duration = Duration::from_secs(5 * 60);
/// A part up this long resets it.
const RELAUNCH_OK: Duration = Duration::from_secs(10 * 60);
/// Parts get this long to exit before they are killed.
pub(crate) const PART_GRACE: Duration = Duration::from_secs(5);
/// Bounds opening a session at the relay, with the handshake.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);
const ALLOW_TIMEOUT: Duration = Duration::from_secs(120);
/// After the client has ended a session, their Allow is needed for this long.
const ALLOW_WINDOW: Duration = Duration::from_secs(60 * 60);
const CAPTURE_WAIT: Duration = Duration::from_secs(30);
const FORGET_WAIT: Duration = Duration::from_secs(10);
/// A turn-off waits this long for the session to end.
const END_WAIT: Duration = Duration::from_secs(15);

/// The most characters of the supporter's name the client sees.
const MAX_NAME: usize = 80;

/// Why [`Service::run`] ended without being asked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    /// device.json is gone or was never written: the service shell then
    /// removes the service.
    #[error("service: permanent access is not set up")]
    NotPaired,
    #[error("service: run called twice")]
    RunTwice,
    /// A bug: what keeps the PC reachable has panicked. The service must be
    /// started again.
    #[error("service: the device connection crashed")]
    Crashed,
}

/// The permanent-access service.
pub struct Service {
    d: Deps,
    /// Held while device.json or summaries.json changes.
    files: Mutex<Unwritten>,
    /// One turn-off at a time.
    turning_off: tokio::sync::Mutex<()>,
    /// Permanent access is off for good.
    off_done: CancellationToken,
    /// The updater wants the service to exit.
    exit: CancellationToken,
    state: Mutex<Inner>,
    sessions: TaskTracker,
    launchers: TaskTracker,
    last_id: AtomicU64,
}

#[derive(Default)]
struct Inner {
    /// The last state loaded.
    st: Option<State>,
    /// The client's last End, and whether it is not in device.json yet.
    last_end: Option<chrono::DateTime<chrono::Utc>>,
    end_dirty: bool,
    /// The same if they ended a session since the service started: setting the
    /// PC's clock does not change how long ago that was.
    ended: Option<Instant>,
    /// Set once `run` has started: ends its sessions.
    running: Option<CancellationToken>,
    /// Ends the device connection and the local network.
    stop_loop: CancellationToken,
    /// `run` is shutting down or done.
    closed: bool,
    /// Turned off (device.json is deleted).
    off: bool,
    /// The session holding the lock.
    current: Option<Arc<Permanent>>,
    /// The connected session parts by connection.
    parts: HashMap<u64, Arc<Part>>,
    /// Every connection, those of a turn-off too.
    conns: HashMap<u64, Arc<Part>>,
    /// The session parts to keep running, by session.
    launchers: HashMap<u32, Arc<PartLauncher>>,
    /// Every launcher that has not ended.
    live: HashMap<u64, Arc<PartLauncher>>,
    /// A summary is on screen.
    showing: bool,
}

impl Inner {
    /// Whether nobody may connect: permanent access was turned off, or the
    /// supporter removed the PC at the relay.
    fn revoked(&self) -> bool {
        self.off || self.st.as_ref().is_some_and(|st| st.registration == Registration::Removed)
    }
}

impl Service {
    pub fn new(d: Deps) -> Arc<Service> {
        Arc::new(Service {
            d,
            files: Mutex::default(),
            turning_off: Default::default(),
            off_done: CancellationToken::new(),
            exit: CancellationToken::new(),
            state: Mutex::default(),
            sessions: TaskTracker::new(),
            launchers: TaskTracker::new(),
            last_id: AtomicU64::new(0),
        })
    }

    /// Runs until `cancel` ends or permanent access is turned off. It fails
    /// with [`RunError::NotPaired`] at once, or later if device.json
    /// disappears, when there is no pairing. Session parts are started in every
    /// interactive session and get closed (and killed if they do not exit)
    /// when this returns. Don't drop the future before.
    pub async fn run(self: &Arc<Self>, cancel: &CancellationToken) -> Result<(), RunError> {
        match self.blocking(|s| s.d.store.load()).await {
            Ok(st) if st.pairing.is_some() => self.set_state(st),
            Ok(_) | Err(device::Error::NoState) => {
                self.works().await;
                return Err(RunError::NotPaired);
            }
            Err(_) => {} // the device loop tries again
        }
        let running = cancel.child_token();
        let stop_loop = running.child_token();
        let _stop = running.clone().drop_guard();
        {
            let mut s = self.state();
            if s.running.is_some() {
                return Err(RunError::RunTwice);
            }
            if s.off {
                stop_loop.cancel(); // turned off before it began
            }
            (s.running, s.stop_loop) = (Some(running.clone()), stop_loop.clone());
        }
        for id in self.d.sessions.interactive() {
            self.start_launcher(id);
        }
        let mut device_loop = tokio::spawn({
            let (s, running) = (self.clone(), running.clone());
            async move { s.device_loop(&stop_loop, &running).await }
        });
        let updates = self.d.updates.clone().map(|u| {
            let (running, exit) = (running.clone(), self.exit.clone());
            tokio::spawn(async move { u.run_loop(&running, Box::new(move || exit.cancel())).await })
        });

        let mut ended = None;
        tokio::select! {
            _ = cancel.cancelled() => {}
            r = &mut device_loop => ended = Some(r.unwrap_or(Err(RunError::Crashed))),
            _ = self.off_done.cancelled() => {}
            _ = self.exit.cancelled() => {}
        }
        let mut result = ended.unwrap_or(Ok(()));
        if self.is_off() {
            // A turn-off is under way: let it finish (it removes the service).
            tokio::select! {
                _ = self.off_done.cancelled() => {}
                _ = cancel.cancelled() => {}
            }
            result = Ok(());
        }
        running.cancel();
        if ended.is_none() {
            let _ = device_loop.await;
        }
        if let Some(updates) = updates {
            let _ = updates.await;
        }
        self.shutdown().await;
        result
    }

    /// Ends what `run` started: the sessions (they are cancelled already), the
    /// connections to the parts and the parts themselves.
    async fn shutdown(self: &Arc<Self>) {
        let launchers: Vec<_> = {
            let mut s = self.state();
            s.closed = true;
            s.launchers.drain().collect()
        };
        launchers.iter().for_each(|(_, l)| l.stop());
        self.sessions.close();
        self.sessions.wait().await;

        let conns: Vec<_> = self.state().conns.values().cloned().collect();
        conns.iter().for_each(|p| p.close_after_flush());
        for p in &conns {
            p.flushed().await;
        }

        self.launchers.close();
        if timeout(PART_GRACE, self.launchers.wait()).await.is_err() {
            let live: Vec<_> = self.state().live.values().cloned().collect();
            live.iter().for_each(|l| l.kill());
            self.launchers.wait().await;
        }
    }

    fn state(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn files(&self) -> MutexGuard<'_, Unwritten> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_id(&self) -> u64 {
        self.last_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs `f`, which may wait for files, Windows or the registry, away from
    /// the async threads.
    async fn blocking<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Arc<Self>) -> T + Send + 'static) -> T {
        let s = self.clone();
        match tokio::task::spawn_blocking(move || f(&s)).await {
            Ok(v) => v,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }

    fn set_state(&self, st: State) {
        let mut s = self.state();
        s.last_end = s.last_end.max(st.last_client_end);
        s.st = Some(st);
    }

    /// Changes device.json, unless permanent access has been turned off
    /// meanwhile. It blocks.
    fn change_state(&self, change: impl FnOnce(&mut State)) -> device::Result<()> {
        let _files = self.files();
        if self.is_off() {
            return Ok(());
        }
        match self.d.store.load() {
            Err(device::Error::NoState) => Ok(()), // nothing to keep it for
            Err(e) => Err(e),
            Ok(mut st) => {
                change(&mut st);
                self.d.store.save(&st)
            }
        }
    }

    fn is_off(&self) -> bool {
        self.state().off
    }

    fn current(&self) -> Option<Arc<Permanent>> {
        self.state().current.clone()
    }

    fn diag(&self, problem: impl AsRef<str>) {
        if let Some(diag) = &self.d.diag {
            diag(problem.as_ref());
        }
    }

    /// Writes what an earlier write failed to keep: the client's End and
    /// pending summaries. It is called on every change (a session event, a part
    /// connects, a session ends, a reconnect). It blocks.
    fn retry_unwritten(&self) {
        let end = {
            let s = self.state();
            s.last_end.filter(|_| s.end_dirty)
        };
        if let Some(t) = end {
            self.save_last_end(t);
        }
        self.flush_summaries();
    }

    /// Tells the updater that this version works.
    async fn works(self: &Arc<Self>) {
        if self.d.updates.is_some() {
            self.blocking(|s| s.d.updates.iter().for_each(|u| u.confirm())).await;
        }
    }
}

/// Waits for `d`; false if `stop` ends first.
async fn wait(stop: &CancellationToken, d: Duration) -> bool {
    stop.run_until_cancelled(tokio::time::sleep(d)).await.is_some() && !stop.is_cancelled()
}
