//! NewHelp's signed automatic update: the manifest with its signature by the
//! owner's release key ([`manifest`]), where it comes from ([`Client`],
//! [`latest`]), the service's updater ([`Updater`]) with the watchdog that
//! swaps the program and takes a bad version back ([`Watchdog`]), and the
//! simpler [`SelfUpdate`] of programs without a service.

mod client;
mod clock;
mod files;
mod latest;
pub mod manifest;
mod self_update;
mod system;
pub mod testing;
#[cfg(test)]
mod tests;
mod updater;
mod watchdog;

pub use client::{decide, http_client, Client};
pub use clock::{Clock, SystemClock};
pub use files::{file_matches, replace_file, start_watchdog};
pub use latest::{github, latest, manifest_name, Found};
pub use manifest::{Manifest, HELPER, HELPER_HERE, HELPER_LINUX, SUPPORTER, SUPPORTER_HERE, SUPPORTER_LINUX};
pub use self_update::{Ready, SelfUpdate, Try, VERSION_ARG};
pub use system::{Files, Scm, SystemFiles};
pub use updater::{
    Outcome, Pending, SetVersion, StartWatchdog, Updater, UpdaterDeps, BUSY_RETRY, CHECK_INTERVAL, CONFIRM_WINDOW,
    FIRST_CHECK, HEALTHY_AFTER, MAX_BLAME_WAIT, STATE_FILE,
};
pub use watchdog::Watchdog;

use ed25519_dalek::VerifyingKey;
use nh_core::version;
use std::sync::Arc;

/// Gets a line of text.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The manifest is not signed by the release key (or is damaged so that
    /// it cannot be checked).
    #[error("update: manifest signature is not valid")]
    BadSignature,
    /// [`SelfUpdate::ready`]'s answer when the update is not wanted any more.
    #[error("update: not needed any more")]
    NotNeeded,
    /// update.json describes no swap under way.
    #[error("update: no update is under way")]
    NoSwap,
    /// An HTTP answer other than 200 OK.
    #[error("update: server answered {0}")]
    Status(reqwest::StatusCode),
    /// What each source answered.
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Sources(Vec<UpdateError>),
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}

impl UpdateError {
    /// Whether a manifest with a bad signature is (one of) the reasons.
    pub fn is_bad_signature(&self) -> bool {
        match self {
            UpdateError::BadSignature => true,
            UpdateError::Sources(s) => s.iter().any(UpdateError::is_bad_signature),
            _ => false,
        }
    }
}

impl From<std::io::Error> for UpdateError {
    fn from(e: std::io::Error) -> Self {
        UpdateError::Other(anyhow::Error::from(e).context("update"))
    }
}

impl From<reqwest::Error> for UpdateError {
    fn from(e: reqwest::Error) -> Self {
        UpdateError::Other(e.into())
    }
}

/// The owner's public release key, baked in at build time (see build.rs):
/// only updates whose manifest it signed are installed. `None` in a developer
/// build (version 0.0.0) or one without a key, which never updates itself.
pub fn release_key() -> Option<VerifyingKey> {
    release_key_of(env!("NH_RELEASE_KEY"), version::VERSION)
}

fn release_key_of(key: &str, version: &str) -> Option<VerifyingKey> {
    if version::parse(version).unwrap_or_default() == version::V::default() {
        return None;
    }
    manifest::parse_public_key(key).ok()
}
