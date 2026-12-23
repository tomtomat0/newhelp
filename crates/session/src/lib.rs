//! The helped PC's side of a NewHelp session, without its windows: it asks
//! the helpee to allow the supporter ([`Ui`]), then carries out requests
//! while enforcing the session's mode and time limits ([`serve`]);
//! [`run_client`] shows a code and serves whoever proves they know it, through
//! the relay and in the local network.

pub mod activitylog;
pub mod classify;
pub mod client;
pub mod exec;
mod files;
pub mod host;
pub mod screen;
mod session;
mod sessionlock;
mod sysinfo;
pub mod text;

#[cfg(test)]
mod testing;

pub use activitylog::ActivityLog;
pub use classify::{BashClassifier, Classifier, PowerShellClassifier, ScriptClassifier, Verdict};
pub use client::{run_client, ClientError, ClientOpts, Reach};
#[cfg(not(windows))]
pub use exec::BashExecutor;
pub use exec::{ExecError, ExecResult, Executor, PowerShellExecutor, ScriptExecutor};
pub use host::{host_info, is_elevated};
pub use session::*;
pub use sessionlock::session_lock;
pub use sysinfo::system_info;
pub use text::{activity_line, activity_text, banner_mode, busy_name, mode_text};
