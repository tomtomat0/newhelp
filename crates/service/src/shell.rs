//! The service shell: turns what the service control manager reports into
//! [`Service`](crate::Service) calls and keeps one pipe server per interactive
//! session.
//!
//! | session change | |
//! |---|---|
//! | logon | Logon (pipe started first) |
//! | logoff | Logoff (pipe stopped after) |
//! | lock, unlock | Lock, Unlock |
//! | console or remote disconnect | Lock (nobody sees the session) |
//! | console or remote connect | Logon for a session that has no pipe yet, else Unlock (presence and summaries checked again); nothing while nobody is logged on |
//!
//! The shell does not rely on the events alone, which can get lost: after a
//! logon, connect or unlock and every 30 s it compares the interactive sessions
//! with the pipes it serves, starting the missing ones (and restarting one
//! whose user changed) and stopping those nobody is logged on to any more.

use crate::{
    deps::{SessionEvent, Sessions, TaskFn},
    pipe_names::PipeTable,
    service::RunError,
};
use futures_util::future::BoxFuture;
use nh_core::CancellationToken;
use nh_session::LogFn;
use std::{collections::HashMap, future::Future, sync::Arc, time::Duration};
use tokio::{
    sync::mpsc,
    time::{interval_at, Instant},
};
use tokio_util::task::TaskTracker;

pub(crate) const RECONCILE_EVERY: Duration = Duration::from_secs(30);

/// What the service control manager asks.
pub(crate) enum Control {
    /// Also when Windows shuts down.
    Stop,
    SessionChange {
        change: Change,
        session: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Logon,
    Logoff,
    Lock,
    Unlock,
    Connect,
    Disconnect,
}

/// What the shell tells the service control manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    StopPending,
}

pub(crate) type EventFn = Box<dyn Fn(SessionEvent, u32) -> BoxFuture<'static, ()> + Send + Sync>;
/// Serves session's pipe for the user with a SID until the token ends.
pub(crate) type PipesFn = Box<dyn Fn(CancellationToken, u32, String) -> BoxFuture<'static, ()> + Send + Sync>;

pub(crate) struct Shell {
    pub event: EventFn,
    pub pipes: PipesFn,
    /// Removes the service.
    pub remove: TaskFn,
    pub sessions: Arc<dyn Sessions>,
    /// The session pipes' names: a new one is made up for each pipe server
    /// before it starts (so that the launcher has it at once), and every name
    /// is withdrawn as the service starts and stops.
    pub names: Arc<PipeTable>,
    pub diag: Option<LogFn>,
    pub every: Duration,
}

/// The running pipe servers.
struct Pipes<'a> {
    shell: &'a Shell,
    stop: CancellationToken,
    served: HashMap<u32, ServedPipe>,
    /// When each session's latest server, which may still be ending, has ended.
    last: HashMap<u32, CancellationToken>,
    tasks: TaskTracker,
}

struct ServedPipe {
    sid: String,
    stop: CancellationToken,
}

impl Shell {
    /// Runs the service, `run`, until it ends or is asked to stop, and returns
    /// the exit code once everything has ended: not 0 after an error, so that
    /// Windows starts it again. It may block the thread for a moment.
    pub async fn execute<R>(
        &self,
        run: impl FnOnce(CancellationToken) -> R,
        mut controls: mpsc::UnboundedReceiver<Control>,
        status: impl Fn(Phase),
    ) -> u32
    where
        R: Future<Output = Result<(), RunError>> + Send + 'static,
    {
        self.names.clear(); // names left by a service that did not stop cleanly
        let mut pipes = Pipes {
            shell: self,
            stop: CancellationToken::new(),
            served: HashMap::new(),
            last: HashMap::new(),
            tasks: TaskTracker::new(),
        };

        // The service starts the parts of the sessions there now; the shell only
        // adds their pipes.
        pipes.reconcile(false).await;
        let stop = CancellationToken::new();
        let mut running = tokio::spawn(run(stop.clone()));
        status(Phase::Running);

        let mut tick = interval_at(Instant::now() + self.every, self.every);
        let result = loop {
            let stopping = stop.is_cancelled();
            tokio::select! {
                r = &mut running => break r,
                Some(c) = controls.recv(), if !stopping => match c {
                    Control::Stop => {
                        status(Phase::StopPending);
                        stop.cancel();
                    }
                    Control::SessionChange { change, session } => pipes.session_change(change, session).await,
                },
                _ = tick.tick(), if !stopping => pipes.reconcile(true).await,
            }
        };
        if !stop.is_cancelled() {
            status(Phase::StopPending);
        }

        let code = match result {
            Ok(Ok(())) => 0,
            Ok(Err(RunError::NotPaired)) => {
                if let Err(e) = (self.remove)() {
                    self.diag(format_args!(
                        "permanent access is not set up, and the service could not remove itself: {e:#}"
                    ));
                }
                0
            }
            Ok(Err(e)) => {
                self.diag(format_args!("service stopped: {e}"));
                1
            }
            Err(e) => {
                self.diag(format_args!("service stopped: {e}"));
                1
            }
        };
        pipes.stop.cancel();
        pipes.tasks.close();
        pipes.tasks.wait().await;
        self.names.clear();
        code
    }

    fn diag(&self, problem: std::fmt::Arguments) {
        if let Some(diag) = &self.diag {
            diag(&problem.to_string());
        }
    }
}

impl Pipes<'_> {
    async fn session_change(&mut self, change: Change, id: u32) {
        let event = &self.shell.event;
        match change {
            Change::Logon => {
                self.start_session(id, true).await;
                self.reconcile(true).await;
            }
            Change::Logoff => self.stop_session(id).await,
            Change::Lock | Change::Disconnect => event(SessionEvent::Lock, id).await,
            Change::Unlock => {
                event(SessionEvent::Unlock, id).await;
                self.reconcile(true).await;
            }
            Change::Connect => {
                let sessions = &self.shell.sessions;
                let same_user = self.served.get(&id).is_some_and(|cur| {
                    sessions.interactive().contains(&id) && sessions.user(id).is_ok_and(|u| u.sid == cur.sid)
                });
                if same_user {
                    event(SessionEvent::Unlock, id).await;
                } else {
                    self.start_session(id, true).await;
                }
                self.reconcile(true).await;
            }
        }
    }

    /// Serves session `id`'s pipe if it is interactive (and tells the service
    /// about the logon if `notify`), restarting it if another user is logged on
    /// there now.
    async fn start_session(&mut self, id: u32, notify: bool) {
        let sessions = &self.shell.sessions;
        if !sessions.interactive().contains(&id) {
            return;
        }
        let sid = match sessions.user(id) {
            Ok(u) if !u.sid.is_empty() => u.sid,
            Ok(_) => return self.shell.diag(format_args!("session {id}: no user for its pipe")),
            Err(e) => return self.shell.diag(format_args!("session {id}: no user for its pipe: {e:#}")),
        };
        if let Some(cur) = self.served.get(&id) {
            if cur.sid == sid {
                return;
            }
            self.stop_session(id).await; // a logoff the shell missed
        }
        self.start_pipe(id, sid);
        if notify {
            (self.shell.event)(SessionEvent::Logon, id).await;
        }
    }

    /// Starts the session's pipe server, once its last one (which may still hold
    /// the name) has ended.
    fn start_pipe(&mut self, id: u32, sid: String) {
        self.shell.names.fresh(id);
        let (stop, ended) = (self.stop.child_token(), CancellationToken::new());
        let last = self.last.insert(id, ended.clone());
        let serve = (self.shell.pipes)(stop.clone(), id, sid.clone());
        self.served.insert(id, ServedPipe { sid, stop });
        self.tasks.spawn(async move {
            let _ended = ended.drop_guard();
            if let Some(last) = last {
                last.cancelled().await;
            }
            serve.await;
        });
    }

    /// Tells the service about the logoff and stops the session's pipe server.
    async fn stop_session(&mut self, id: u32) {
        (self.shell.event)(SessionEvent::Logoff, id).await;
        if let Some(pipe) = self.served.remove(&id) {
            pipe.stop.cancel();
        }
    }

    /// Stops the pipes of sessions nobody is logged on to any more and starts
    /// those of interactive sessions that have none (or another user's).
    async fn reconcile(&mut self, notify: bool) {
        let served: Vec<_> = self.served.keys().copied().collect();
        for id in served {
            if self.shell.sessions.user(id).is_err() {
                self.stop_session(id).await;
            }
        }
        for id in self.shell.sessions.interactive() {
            self.start_session(id, notify).await;
        }
    }
}

#[cfg(test)]
mod tests;
