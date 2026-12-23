//! The Linux parts: the session sockets, the logged-on users (systemd-logind),
//! starting the session part, and the service under systemd.

mod idle;
mod launch;
mod logind;
mod socket;
mod svc;
mod systemd;
#[cfg(test)]
mod tests;
mod users;

pub use idle::idle;
pub use launch::UserLauncher;
pub use logind::LogindSessions;
pub use socket::{dial_pipe, valid_pipe_name, SessionPipes};
pub use svc::run_service;
pub use systemd::{is_service, own_session, service_pid};

use anyhow::{anyhow, Result};
use std::{future::Future, time::Duration};

/// systemd-logind on the system bus.
const LOGIND: &str = "org.freedesktop.login1";
/// Bounds what is asked over the bus in passing.
const BUS_WAIT: Duration = Duration::from_secs(5);

/// Runs what `ask` makes, which talks to a bus, and waits for it, for
/// [`BUS_WAIT`] at most. It works on every thread, those of a tokio runtime
/// too: it has a thread of its own.
fn on_bus<T: Send, F: Future<Output = Result<T>>>(ask: impl FnOnce() -> F + Send) -> Result<T> {
    std::thread::scope(|s| {
        let asking = s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(async { tokio::time::timeout(BUS_WAIT, ask()).await })
                .map_err(|_| anyhow!("the bus does not answer"))?
        });
        asking.join().map_err(|_| anyhow!("asking the bus failed"))?
    })
}

/// logind's name of the session that a /proc/PID/cgroup says a process is in.
fn session_of_cgroup(cgroup: &str) -> Option<String> {
    let scope = |part: &str| part.strip_prefix("session-")?.strip_suffix(".scope").map(String::from);
    cgroup.lines().flat_map(|l| l.split('/')).find_map(scope)
}
