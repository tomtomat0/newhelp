//! The names of the session pipes.
//!
//! On Linux a session's pipe is a socket in a folder that only root can change,
//! so its name is fixed (see `linux::socket`).
//!
//! On Windows pipe names are global across sessions and any user may create a
//! new one, so a fixed name per session could be taken by another user before
//! the session exists (the part would then refuse that server, and the client would see no
//! tray icon and could not turn off). Each time the service serves a session's
//! pipe it therefore makes up a name nobody can guess,
//! `\\.\pipe\NewHelp.<session ID>.<32 random hex>`, makes its first instance
//! (never joining an instance someone else made), and only then publishes it.
//! The part gets the name on its command line (`agent --pipe NAME`, set by the
//! service when it starts it); `agent --turn-off`, started from the Start
//! menu, reads it from the published directory ([`PipeDirectory`]): a registry
//! key that only SYSTEM and Administrators may change and Users may read. If
//! the first instance of a name can't be made, a new name is made up.

use nh_session::LogFn;
use rand::RngCore;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

const PIPE_PREFIX: &str = r"\\.\pipe\NewHelp.";

/// Why a session's pipe can't be used.
#[derive(Debug, thiserror::Error)]
pub enum PipeError {
    /// Someone else holds the name.
    #[error("service: the pipe's server is not the NewHelp service (process {is}, not {want})")]
    WrongServer { is: u32, want: u32 },
    #[error("service: no pipe is published for this session")]
    NoPipe,
    /// Permanent access is not on.
    #[error("service: the NewHelp service is not installed")]
    NoService,
    /// The pipe was not there, or busy, for as long as the caller waited.
    #[error("service: the pipe did not answer in time")]
    TimedOut,
    #[error("service: {0:#}")]
    Other(#[from] anyhow::Error),
}

/// Makes up a pipe name for a session: 128 random bits.
pub fn new_pipe_name(session: u32) -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    format!("{PIPE_PREFIX}{session}.{}", hex::encode(b))
}

/// Whether `name` is one that [`new_pipe_name`] could have made for `session`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn valid_pipe_name(session: u32, name: &str) -> bool {
    name.strip_prefix(&format!("{PIPE_PREFIX}{session}."))
        .is_some_and(|r| r.len() == 32 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Where the service publishes the names of the session pipes it serves, for
/// `agent --turn-off`. Only SYSTEM (and Administrators) may write it, every
/// user may read it.
pub trait PipeDirectory: Send + Sync {
    /// The name to serve a session's pipe under next.
    fn new_name(&self, session: u32) -> String {
        new_pipe_name(session)
    }
    /// Makes `name` the session's pipe.
    fn publish(&self, session: u32, name: &str) -> anyhow::Result<()>;
    /// Removes the session's pipe if it is still `name`.
    fn unpublish(&self, session: u32, name: &str) -> anyhow::Result<()>;
    /// Removes every published name (the service starts or stops).
    fn clear(&self) -> anyhow::Result<()>;
    /// The session's pipe; [`PipeError::NoPipe`] if there is none.
    fn lookup(&self, session: u32) -> Result<String, PipeError>;
}

/// The name each session's pipe is (to be) served under, for the launcher,
/// published through a [`PipeDirectory`] once the pipe is made.
pub struct PipeTable {
    dir: Arc<dyn PipeDirectory>,
    diag: Option<LogFn>,
    names: Mutex<HashMap<u32, String>>,
}

impl PipeTable {
    /// An empty table publishing through `dir`; `diag` gets its problems.
    pub fn new(dir: Arc<dyn PipeDirectory>, diag: Option<LogFn>) -> PipeTable {
        PipeTable { dir, diag, names: Mutex::default() }
    }

    fn names(&self) -> MutexGuard<'_, HashMap<u32, String>> {
        self.names.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The session's pipe name, for the part's command line.
    pub fn name(&self, session: u32) -> Option<String> {
        self.names().get(&session).cloned()
    }

    fn report(&self, r: anyhow::Result<()>, what: impl std::fmt::Display) {
        if let (Err(e), Some(diag)) = (r, &self.diag) {
            diag(&format!("{what}: {e:#}"));
        }
    }

    /// Makes up a new name for the session.
    pub(crate) fn fresh(&self, session: u32) -> String {
        let name = self.dir.new_name(session);
        self.names().insert(session, name.clone());
        name
    }

    /// Publishes `name` for the session, if it is still its name. The names
    /// stay locked meanwhile, so that a withdrawal can't overtake it.
    fn publish(&self, session: u32, name: &str) {
        let names = self.names();
        if names.get(&session).is_some_and(|n| n == name) {
            self.report(self.dir.publish(session, name), format_args!("pipe of session {session}: publish"));
        }
    }

    /// Forgets `name` for the session (if it is still its name) and unpublishes
    /// it.
    fn withdraw(&self, session: u32, name: &str) {
        let mut names = self.names();
        if names.get(&session).is_some_and(|n| n == name) {
            names.remove(&session);
        }
        self.report(self.dir.unpublish(session, name), format_args!("pipe of session {session}: unpublish"));
    }

    /// Forgets and unpublishes every name.
    pub(crate) fn clear(&self) {
        let mut names = self.names();
        names.clear();
        self.report(self.dir.clear(), "pipe directory: clear");
    }
}

/// Names a pipe while it is served.
pub(crate) trait PipeNames: Send + Sync {
    /// The name to start with.
    fn first(&self) -> String;
    /// The first instance of `name` can't be made (someone holds it, or it
    /// failed): the name to try next.
    fn taken(&self, name: &str) -> String;
    /// The first instance of `name` is made: clients may be told the name.
    fn ready(&self, name: &str);
    /// `name` is no longer served.
    fn gone(&self, name: &str);
}

/// A session's names in a [`PipeTable`].
pub(crate) struct SessionPipe {
    pub table: Arc<PipeTable>,
    pub session: u32,
}

impl PipeNames for SessionPipe {
    fn first(&self) -> String {
        self.table.name(self.session).unwrap_or_else(|| self.table.fresh(self.session))
    }
    fn taken(&self, name: &str) -> String {
        self.table.withdraw(self.session, name);
        self.table.fresh(self.session)
    }
    fn ready(&self, name: &str) {
        self.table.publish(self.session, name);
    }
    fn gone(&self, name: &str) {
        self.table.withdraw(self.session, name);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A directory in memory.
    #[derive(Default)]
    pub struct MemDir {
        pub names: Mutex<HashMap<u32, String>>,
        pub clears: std::sync::atomic::AtomicUsize,
    }

    impl PipeDirectory for MemDir {
        fn publish(&self, session: u32, name: &str) -> anyhow::Result<()> {
            self.names.lock().unwrap().insert(session, name.into());
            Ok(())
        }
        fn unpublish(&self, session: u32, name: &str) -> anyhow::Result<()> {
            let mut names = self.names.lock().unwrap();
            if names.get(&session).is_some_and(|n| n == name) {
                names.remove(&session);
            }
            Ok(())
        }
        fn clear(&self) -> anyhow::Result<()> {
            self.names.lock().unwrap().clear();
            self.clears.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn lookup(&self, session: u32) -> Result<String, PipeError> {
            self.names.lock().unwrap().get(&session).cloned().ok_or(PipeError::NoPipe)
        }
    }

    #[test]
    fn names_are_random_and_checked() {
        let (a, b) = (new_pipe_name(3), new_pipe_name(3));
        assert!(a != b && a.starts_with(r"\\.\pipe\NewHelp.3."), "{a}");
        assert!(valid_pipe_name(3, &a) && !valid_pipe_name(4, &a));
        for bad in [
            r"\\.\pipe\NewHelp.3",
            r"\\.\pipe\NewHelp.3.",
            r"\\.\pipe\NewHelp.3.0123456789abcdef0123456789abcdeF",
            r"\\.\pipe\NewHelp.3.0123456789abcdef0123456789abcde",
            r"\\.\pipe\NewHelp.3.0123456789abcdef0123456789abcdef0",
            r"\\.\pipe\NewHelp.33.0123456789abcdef0123456789abcdef",
            r"\\.\pipe\Other.3.0123456789abcdef0123456789abcdef",
            r"\\.\pipe\NewHelp.3.0123456789abcdef 123456789abcdef",
        ] {
            assert!(!valid_pipe_name(3, bad), "{bad}");
        }
    }

    /// A session's name is made up before its pipe exists (for the launcher),
    /// published only once the pipe is ready, and a server that ends late
    /// withdraws only its own name.
    #[test]
    fn table_publishes_ready_pipes() {
        let dir = Arc::new(MemDir::default());
        let table = Arc::new(PipeTable::new(dir.clone(), None));
        let published = || dir.lookup(5).ok();
        assert_eq!(table.name(5), None);
        let n1 = table.fresh(5);
        assert!(valid_pipe_name(5, &n1));
        assert_eq!(table.name(5).unwrap(), n1);
        assert_eq!(published(), None, "published before the pipe is ready");
        let pipe = SessionPipe { table: table.clone(), session: 5 };
        assert_eq!(pipe.first(), n1);
        pipe.ready(&n1);
        assert_eq!(published().unwrap(), n1);
        // The user changes: a new name, while the old server is still ending.
        let n2 = table.fresh(5);
        pipe.gone(&n1);
        assert_eq!(table.name(5).unwrap(), n2, "the late end took the new name");
        pipe.ready(&n1);
        assert_eq!(published(), None, "stale name published");
        pipe.ready(&n2);
        // Taken: withdrawn, and a new one.
        let n3 = pipe.taken(&n2);
        assert!(n3 != n2 && valid_pipe_name(5, &n3) && published().is_none());
        table.clear();
        assert!(table.name(5).is_none() && dir.clears.load(std::sync::atomic::Ordering::SeqCst) == 1);
    }
}
