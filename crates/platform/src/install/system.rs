use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;

/// The name of the NewHelp service.
pub const SERVICE_NAME: &str = "NewHelp";

/// How files are named and where they go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// `C:\Program Files\NewHelp\helper.exe`, Start menu shortcuts.
    Windows,
    /// `/opt/newhelp/bin/helper`, menu entries for all desktops.
    Linux,
}

/// Whether the service exists and runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceState {
    #[default]
    Missing,
    Stopped,
    /// Running, or starting, stopping or paused.
    Running,
}

impl std::fmt::Display for ServiceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ServiceState::Missing => "missing",
            ServiceState::Stopped => "stopped",
            ServiceState::Running => "running",
        })
    }
}

/// The Apps & features entry
/// (`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NewHelp`).
/// [`System::set_uninstall_entry`] also writes NoModify=1 and NoRepair=1.
/// Linux keeps only the version, in `/opt/newhelp/version`: the menu entry has
/// an "Uninstall" action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallEntry {
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: String,
    pub display_icon: String,
    pub uninstall_string: String,
    pub estimated_size_kb: u32,
}

/// What this module needs from Windows or Linux. [`super::system`] is the real
/// one; tests use [`crate::testing::FakeSystem`]. The calls block.
pub trait System: Send + Sync {
    /// Which system's names and paths this one has: the one this program was
    /// built for, but for fakes.
    fn layout(&self) -> Layout {
        if cfg!(windows) {
            Layout::Windows
        } else {
            Layout::Linux
        }
    }
    /// `FOLDERID_ProgramFiles\NewHelp`; `/opt/newhelp/bin`.
    fn program_dir(&self) -> PathBuf;
    /// FOLDERID_CommonPrograms, the Start menu of all users;
    /// `/usr/local/share/applications`.
    fn start_menu_dir(&self) -> PathBuf;
    /// Whether `a` and `b` have the same content (SHA-256); a missing `b` is
    /// false, not an error.
    fn same_file(&self, a: &Path, b: &Path) -> Result<bool>;
    /// Copies the program `src` to `dst` through a temp file in `dst`'s folder
    /// (made if missing) that is renamed over `dst`.
    fn copy_file(&self, src: &Path, dst: &Path) -> Result<()>;
    /// The size of `path` in bytes.
    fn file_size(&self, path: &Path) -> Result<u64>;
    /// Removes `path` and everything in it; missing is not an error.
    fn remove_all(&self, path: &Path) -> Result<()>;
    /// Removes the file `path`; missing is not an error.
    fn remove_file(&self, path: &Path) -> Result<()>;
    /// Makes the shortcut `lnk` to `target` with the arguments `args` (quoted
    /// as [`System::layout`] wants it) and the description `desc`, replacing
    /// one that is there. A Linux entry shows its names in both languages.
    fn create_shortcut(&self, lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<()>;
    /// Writes the Apps & features entry.
    fn set_uninstall_entry(&self, e: &UninstallEntry) -> Result<()>;
    /// The entry's DisplayVersion, "" if there is no entry.
    fn installed_version(&self) -> Result<String>;
    /// Removes the entry; missing is not an error.
    fn remove_uninstall_entry(&self) -> Result<()>;
    /// Whether this PC can have the service at all: not a Linux without
    /// systemd.
    fn has_services(&self) -> bool {
        true
    }
    /// Whether the service [`SERVICE_NAME`] exists and runs.
    fn service(&self) -> Result<ServiceState>;
    /// Creates the service: `"exe" service`, LocalSystem or root, automatic
    /// start, restarted after failures.
    fn create_service(&self, exe: &Path) -> Result<()>;
    /// Starts the service; already running is not an error.
    fn start_service(&self) -> Result<()>;
    /// Stops the service and waits up to `timeout` until it has stopped; not
    /// running is not an error.
    fn stop_service(&self, timeout: Duration) -> Result<()>;
    /// Removes the service (once it has stopped, so the running service may
    /// call it); missing is not an error.
    fn delete_service(&self) -> Result<()>;
    /// Waits up to `timeout` for the process `pid` to end; a process that is
    /// not there has ended. An error if it still runs after that.
    fn wait_process(&self, pid: u32, timeout: Duration) -> Result<()>;
    /// Has Windows delete `path` at the next restart. Linux can delete a
    /// program that runs, and does it now.
    fn delete_at_reboot(&self, path: &Path) -> Result<()>;
    /// Lets `exe` be reached from the local network with the firewall rule
    /// `rule`, see [`crate::firewall::allow`].
    fn firewall_allow(&self, rule: &str, exe: &Path) -> Result<()>;
    /// Removes the firewall rule `rule`; missing is not an error.
    fn firewall_remove(&self, rule: &str) -> Result<()>;
    /// Removes the rules that ended one-time helpers left behind, see
    /// [`crate::firewall::remove_leftovers`].
    fn firewall_clean(&self) -> Result<()>;
}
