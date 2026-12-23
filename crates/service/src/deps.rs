//! What the service works with.

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use nh_core::{
    proto::{ConsoleUser, Hello},
    relay_client::RelayError,
    transport::DynConn,
    CancellationToken,
};
use nh_platform::device::{JsonStore, Lock, State, Store};
use nh_session::{Classifier, Executor, LogFn, SystemInfoFn};
use std::{io, sync::Arc};

/// The PC's side of the relay for one device state. Dropping a future stops
/// what it does.
#[async_trait]
pub trait Relay: Send + Sync {
    /// Opens the device connection ([`RelayError::UnknownDevice`] if the relay
    /// does not know the device, [`RelayError::DeviceRemoved`] if the supporter
    /// removed it).
    async fn connect(&self) -> Result<Box<dyn Incoming>, RelayError>;
    /// Opens the device's end of a session for a token from
    /// [`Incoming::next`].
    async fn session(&self, token: &str) -> Result<DynConn, RelayError>;
    /// Asks the relay to drop the device.
    async fn forget(&self) -> Result<(), RelayError>;
}

/// An open device connection.
#[async_trait]
pub trait Incoming: Send + Sync {
    /// Waits for a supporter and returns the session token.
    async fn next(&self) -> Result<String, RelayError>;
    async fn close(&self);
}

/// The local network, where supporters connect directly.
#[async_trait]
pub trait Lan: Send + Sync {
    /// Starts to listen as the device `id`.
    async fn listen(&self, id: &str) -> io::Result<Box<dyn LanIncoming>>;
}

/// An open listener in the local network; dropping it closes it.
#[async_trait]
pub trait LanIncoming: Send {
    /// Waits for a supporter; nothing about them is proved yet. An error means
    /// that the network failed and it takes a new listener.
    async fn next(&mut self) -> io::Result<DynConn>;
}

/// The PC's sessions (Windows, or systemd-logind). The methods are called from any thread, also
/// while a screenshot is taken, so they must be quick ([`Sessions::user`] may
/// take a while the first time).
pub trait Sessions: Send + Sync {
    /// The sessions with a logged-on user.
    fn interactive(&self) -> Vec<u32>;
    /// The active console session, if a user is logged on there.
    fn console(&self) -> Option<u32>;
    /// The user logged on in session `id`.
    fn user(&self, id: u32) -> Result<ConsoleUser>;
    /// Whether session `id`'s screen is locked.
    fn locked(&self, id: u32) -> bool;
}

/// Starts the session part in a session.
pub trait Launcher: Send + Sync {
    /// It may block for a moment.
    fn launch(&self, session: u32) -> Result<Arc<dyn Proc>>;
}

/// A running session part.
#[async_trait]
pub trait Proc: Send + Sync {
    /// Returns once it has ended.
    async fn wait(&self);
    /// Ends it; nothing if it has ended.
    fn kill(&self);
}

/// A session change the service shell reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Logon,
    Logoff,
    Lock,
    Unlock,
}

/// The program's updates: [`nh_update::Updater`] in production.
#[async_trait]
pub trait Updates: Send + Sync {
    /// Runs as long as [`crate::Service::run`] does, until `cancel` ends.
    /// Calling `exit` ends the service as a turn-off does, so that it stops
    /// with exit code 0 and is not restarted. Returning by itself ends
    /// nothing.
    async fn run_loop(&self, cancel: &CancellationToken, exit: Box<dyn FnOnce() + Send>);
    /// This version works. Called each time the relay answers the device
    /// connection (ready, or it refuses the device: unknown device or bad
    /// key), when a PC listens in the local network that has no relay or whose
    /// relay has not answered for long, and once
    /// when the PC turns out not to be paired. It may block for a moment.
    fn confirm(&self);
}

#[async_trait]
impl Updates for nh_update::Updater {
    async fn run_loop(&self, cancel: &CancellationToken, exit: Box<dyn FnOnce() + Send>) {
        nh_update::Updater::run_loop(self, cancel, exit).await
    }

    fn confirm(&self) {
        nh_update::Updater::confirm(self);
    }
}

pub type NewRelay = Arc<dyn Fn(&State) -> Arc<dyn Relay> + Send + Sync>;
/// Describes the PC for hello in a language.
pub type InfoFn = Arc<dyn Fn(&str) -> Hello + Send + Sync>;
pub type NowFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;
/// Work that may block and may fail.
pub type TaskFn = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// The service's collaborators.
#[derive(Clone)]
pub struct Deps {
    pub store: Arc<dyn Store>,
    /// The PC's session lock.
    pub lock: Arc<dyn Lock>,
    /// Keeps summaries.json.
    pub summaries: Arc<dyn JsonStore>,

    /// [`net_relay`](crate::net_relay) in production. Never called for
    /// a state without a relay.
    pub new_relay: NewRelay,
    /// [`NetLan`](crate::NetLan) in production; `None`: supporters can't
    /// connect in the local network.
    pub lan: Option<Arc<dyn Lan>>,
    /// Lets the program be reached from the local network
    /// ([`nh_platform::install::allow_lan`]). It is called each time the
    /// service starts, before it listens: a PC that got this program by an
    /// update has no firewall rule yet.
    pub open_firewall: Option<TaskFn>,

    pub sessions: Arc<dyn Sessions>,
    pub launcher: Arc<dyn Launcher>,

    pub exec: Arc<dyn Executor>,
    pub classify: Arc<dyn Classifier>,
    pub system_info: Option<SystemInfoFn>,
    /// The computer, its Windows version, the language and the user scripts
    /// run as, `NT AUTHORITY\SYSTEM`; the service adds what is special to a
    /// permanent session.
    pub info: InfoFn,

    /// Gets each line of the client's activity log. It must not block.
    pub log: Option<LogFn>,
    /// Gets the service's own problems (a file that could not be read or
    /// written), for a diagnostic log; never the client's.
    pub diag: Option<LogFn>,
    /// Removes the turn-off shortcut and deletes the service
    /// ([`nh_platform::install::remove_permanent`]).
    pub remove: TaskFn,
    pub updates: Option<Arc<dyn Updates>>,
    /// The time of day: [`Utc::now`].
    pub now: NowFn,
}
