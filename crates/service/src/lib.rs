//! Permanent access on the helped PC.
//!
//! [`Service`] is the NewHelp service (it runs as LocalSystem, on Linux as
//! root): it keeps the device connection to the relay, listens in the local
//! network, runs permanent sessions with the paired supporter, and talks to the
//! session part, the tray icon, banner and questions in each logged-on user's
//! session, over one named pipe (on Linux a Unix socket) per session.
//! [`agent`] is the session part's end of that pipe.
//!
//! Both are portable. What each system has of its own (its service manager, the
//! logged-on users, the pipes or sockets, starting the parts) plugs in from
//! [`os`], under the same names on Windows and Linux; [`testing`] has fakes of
//! all of it.

pub mod agent;
mod deps;
#[cfg(not(windows))]
mod linux;
mod network;
mod pipe_conn;
mod pipe_names;
mod service;
mod shell;
pub mod testing;
#[cfg(windows)]
pub mod win;

/// What this PC's system has of its own.
#[cfg(windows)]
pub mod os {
    pub use crate::{
        pipe_names::valid_pipe_name,
        win::{
            dial_pipe, is_windows_service as is_service, own_session, run_service, service_pid,
            RegistryPipes as SessionPipes, UserLauncher, WtsSessions as OsSessions,
        },
    };
}
/// What this PC's system has of its own.
#[cfg(not(windows))]
pub mod os {
    pub use crate::linux::{
        dial_pipe, is_service, own_session, run_service, service_pid, valid_pipe_name, LogindSessions as OsSessions,
        SessionPipes, UserLauncher,
    };
}

pub use deps::*;
pub use network::{net_relay, NetLan};
pub use os::valid_pipe_name;
pub use pipe_names::{new_pipe_name, PipeDirectory, PipeError, PipeTable};
pub use service::{RunError, Service};
