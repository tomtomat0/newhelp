//! What a swap does to the PC.

use anyhow::{anyhow, Result};
use nh_platform::install::{ServiceState, System};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// The file operations of a swap, on full paths. They block.
pub trait Files: Send + Sync {
    /// Copies `from` to `to` (through a temp file renamed over `to`).
    fn copy(&self, from: &Path, to: &Path) -> Result<()>;
    /// Moves `from` over `to` in one step: `to` is the whole old or the whole
    /// new file, also after a power loss.
    fn replace(&self, from: &Path, to: &Path) -> Result<()>;
    /// Removes `p`; missing is not an error.
    fn remove(&self, p: &Path) -> Result<()>;
    fn exists(&self, p: &Path) -> bool;
}

/// The NewHelp service, as the watchdog sees it. The calls block.
pub trait Scm: Send + Sync {
    /// Stops the service and waits up to `timeout` until it has stopped; not
    /// running is not an error.
    fn stop(&self, timeout: Duration) -> Result<()>;
    /// Starts the service; running already is not an error.
    fn start(&self) -> Result<()>;
    /// Waits up to `timeout` until the service has stopped (or is missing).
    fn wait_stopped(&self, timeout: Duration) -> Result<()>;
    /// Whether the service exists (not after a turn-off deleted it).
    fn installed(&self) -> Result<bool>;
}

/// [`Files`] and [`Scm`] on top of [`System`] (the same service and file calls
/// installing uses); only `replace` is its own.
#[derive(Clone)]
pub struct SystemFiles {
    pub sys: Arc<dyn System>,
    /// How often `wait_stopped` looks.
    pub poll: Duration,
}

impl SystemFiles {
    pub fn new(sys: Arc<dyn System>) -> SystemFiles {
        SystemFiles { sys, poll: Duration::from_millis(250) }
    }
}

impl Files for SystemFiles {
    fn copy(&self, from: &Path, to: &Path) -> Result<()> {
        self.sys.copy_file(from, to)
    }
    fn replace(&self, from: &Path, to: &Path) -> Result<()> {
        Ok(crate::replace_file(from, to)?)
    }
    fn remove(&self, p: &Path) -> Result<()> {
        self.sys.remove_file(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.sys.file_size(p).is_ok()
    }
}

impl Scm for SystemFiles {
    fn stop(&self, timeout: Duration) -> Result<()> {
        self.sys.stop_service(timeout)
    }
    fn start(&self) -> Result<()> {
        self.sys.start_service()
    }
    fn wait_stopped(&self, timeout: Duration) -> Result<()> {
        let end = Instant::now() + timeout;
        loop {
            let state = self.sys.service();
            if matches!(state, Ok(ServiceState::Stopped | ServiceState::Missing)) {
                return Ok(());
            }
            if Instant::now() > end {
                return Err(state.err().unwrap_or_else(|| anyhow!("update: the service still runs after {timeout:?}")));
            }
            std::thread::sleep(self.poll);
        }
    }
    fn installed(&self) -> Result<bool> {
        Ok(self.sys.service()? != ServiceState::Missing)
    }
}
