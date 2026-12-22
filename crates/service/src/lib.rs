//! Permanent access on the helped PC.
//!
//! [`Service`] is the NewHelp service (it runs as LocalSystem): it keeps the
//! device connection to the relay, listens in the local network, runs
//! permanent sessions with the paired supporter, and talks to the session
//! part, the tray icon, banner and questions in each logged-on user's session,
//! over one named pipe per session. [`agent`] is the session part's end of
//! that pipe.
//!
//! Both are portable. What only Windows has (the service control manager,
//! the logged-on users, the pipes, starting the parts) plugs in from [`win`];
//! [`testing`] has fakes of all of it.

pub mod agent;
mod deps;
mod network;
// The names and the shell are used on Windows only, but tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod pipe_names;
mod service;
#[cfg_attr(not(windows), allow(dead_code))]
mod shell;
pub mod testing;
#[cfg(windows)]
pub mod win;

pub use deps::*;
pub use network::{net_relay, NetLan};
pub use pipe_names::*;
pub use service::{RunError, Service};
