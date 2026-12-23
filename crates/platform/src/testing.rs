//! Fakes for tests, of this crate and of those that use it: they touch nothing
//! on the PC and record every call in order.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::device::{self, Error, JsonStore, Lock, Release, State, Store};
use crate::install::{Layout, ServiceState, System, UninstallEntry, SERVICE_NAME};

/// A shortcut the fake made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub target: PathBuf,
    pub args: String,
    pub desc: String,
}

/// A fake [`System`].
///
/// Each call is recorded as its name in CamelCase followed by its arguments,
/// space separated (`CopyFile C:\a C:\b`, `StopService`, `CreateService C:\x`),
/// and fails if [`FakeSystem::fail`] says so for that name. The state follows
/// the service calls (create → stopped, start → running, stop → stopped,
/// delete → missing).
pub struct FakeSystem {
    pub layout: Layout,
    pub program_dir: PathBuf,
    pub start_menu: PathBuf,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    calls: Vec<String>,
    fail: HashMap<String, String>,
    same: bool,
    no_services: bool,
    size: u64,
    state: ServiceState,
    entry: Option<UninstallEntry>,
    shortcuts: HashMap<PathBuf, Shortcut>,
    rules: HashMap<String, PathBuf>,
}

impl Inner {
    /// Records `name` with `args` and returns its configured error.
    fn call(&mut self, name: &str, args: &[&dyn std::fmt::Display]) -> Result<()> {
        let mut call = name.to_string();
        for a in args {
            call += &format!(" {a}");
        }
        self.calls.push(call);
        match self.fail.get(name) {
            Some(e) => Err(anyhow!(e.clone())),
            None => Ok(()),
        }
    }
}

impl Default for FakeSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeSystem {
    /// A Windows PC, whatever the tests run on: program folder
    /// `C:\Program Files\NewHelp`, Start menu
    /// `C:\ProgramData\Microsoft\Windows\Start Menu\Programs`, no service, and
    /// every file 8 MiB large and different from every other.
    pub fn new() -> FakeSystem {
        FakeSystem {
            layout: Layout::Windows,
            program_dir: r"C:\Program Files\NewHelp".into(),
            start_menu: r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs".into(),
            inner: Mutex::new(Inner { size: 8 << 20, ..Default::default() }),
        }
    }

    /// The same as a Linux PC: `/opt/newhelp/bin` and
    /// `/usr/local/share/applications`.
    pub fn linux() -> FakeSystem {
        FakeSystem {
            layout: Layout::Linux,
            program_dir: "/opt/newhelp/bin".into(),
            start_menu: "/usr/local/share/applications".into(),
            ..FakeSystem::new()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes every later call of `name` fail with `error` ("": succeed again).
    pub fn fail(&self, name: &str, error: &str) {
        let mut s = self.lock();
        if error.is_empty() {
            s.fail.remove(name);
        } else {
            s.fail.insert(name.into(), error.into());
        }
    }

    /// `same_file`'s answer.
    pub fn set_same(&self, same: bool) {
        self.lock().same = same;
    }

    /// `file_size`'s answer.
    pub fn set_size(&self, size: u64) {
        self.lock().size = size;
    }

    pub fn set_state(&self, state: ServiceState) {
        self.lock().state = state;
    }

    /// `has_services`' answer, true at first.
    pub fn set_services(&self, has: bool) {
        self.lock().no_services = !has;
    }

    pub fn state(&self) -> ServiceState {
        self.lock().state
    }

    /// Adds a call to the log, so a test's other fakes can show where their
    /// calls fall among the system's.
    pub fn record(&self, call: impl Into<String>) {
        self.lock().calls.push(call.into());
    }

    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    /// Forgets the calls so far.
    pub fn reset(&self) {
        self.lock().calls.clear();
    }

    pub fn entry(&self) -> Option<UninstallEntry> {
        self.lock().entry.clone()
    }

    pub fn shortcuts(&self) -> HashMap<PathBuf, Shortcut> {
        self.lock().shortcuts.clone()
    }

    /// The firewall rules by name, with the program they allow.
    pub fn firewall_rules(&self) -> HashMap<String, PathBuf> {
        self.lock().rules.clone()
    }
}

impl System for FakeSystem {
    fn layout(&self) -> Layout {
        self.layout
    }
    /// Not recorded.
    fn has_services(&self) -> bool {
        !self.lock().no_services
    }
    fn program_dir(&self) -> PathBuf {
        self.program_dir.clone()
    }
    fn start_menu_dir(&self) -> PathBuf {
        self.start_menu.clone()
    }
    fn same_file(&self, a: &Path, b: &Path) -> Result<bool> {
        let mut s = self.lock();
        s.call("SameFile", &[&a.display(), &b.display()])?;
        Ok(s.same)
    }
    fn copy_file(&self, src: &Path, dst: &Path) -> Result<()> {
        self.lock().call("CopyFile", &[&src.display(), &dst.display()])
    }
    fn file_size(&self, path: &Path) -> Result<u64> {
        let mut s = self.lock();
        s.call("FileSize", &[&path.display()])?;
        Ok(s.size)
    }
    fn remove_all(&self, path: &Path) -> Result<()> {
        let mut s = self.lock();
        s.call("RemoveAll", &[&path.display()])?;
        let separator = if self.layout == Layout::Windows { '\\' } else { '/' };
        let folder = format!("{}{separator}", path.display()).to_lowercase();
        s.shortcuts.retain(|k, _| !k.to_string_lossy().to_lowercase().starts_with(&folder));
        Ok(())
    }
    fn remove_file(&self, path: &Path) -> Result<()> {
        let mut s = self.lock();
        s.call("RemoveFile", &[&path.display()])?;
        s.shortcuts.remove(path);
        Ok(())
    }
    fn create_shortcut(&self, lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<()> {
        let mut s = self.lock();
        s.call("CreateShortcut", &[&lnk.display(), &target.display(), &args, &desc])?;
        s.shortcuts.insert(lnk.into(), Shortcut { target: target.into(), args: args.into(), desc: desc.into() });
        Ok(())
    }
    fn set_uninstall_entry(&self, e: &UninstallEntry) -> Result<()> {
        let mut s = self.lock();
        s.call("SetUninstallEntry", &[])?;
        s.entry = Some(e.clone());
        Ok(())
    }
    fn installed_version(&self) -> Result<String> {
        let mut s = self.lock();
        s.call("InstalledVersion", &[])?;
        Ok(s.entry.as_ref().map(|e| e.display_version.clone()).unwrap_or_default())
    }
    fn remove_uninstall_entry(&self) -> Result<()> {
        let mut s = self.lock();
        s.call("RemoveUninstallEntry", &[])?;
        s.entry = None;
        Ok(())
    }
    fn service(&self) -> Result<ServiceState> {
        let mut s = self.lock();
        s.call("Service", &[])?;
        Ok(s.state)
    }
    fn create_service(&self, exe: &Path) -> Result<()> {
        let mut s = self.lock();
        s.call("CreateService", &[&exe.display()])?;
        if s.state != ServiceState::Missing {
            return Err(anyhow!("fake: service {SERVICE_NAME} exists"));
        }
        s.state = ServiceState::Stopped;
        Ok(())
    }
    fn start_service(&self) -> Result<()> {
        let mut s = self.lock();
        s.call("StartService", &[])?;
        if s.state == ServiceState::Missing {
            return Err(anyhow!("fake: no service {SERVICE_NAME}"));
        }
        s.state = ServiceState::Running;
        Ok(())
    }
    fn stop_service(&self, _: Duration) -> Result<()> {
        let mut s = self.lock();
        s.call("StopService", &[])?;
        if s.state == ServiceState::Running {
            s.state = ServiceState::Stopped;
        }
        Ok(())
    }
    fn delete_service(&self) -> Result<()> {
        let mut s = self.lock();
        s.call("DeleteService", &[])?;
        s.state = ServiceState::Missing;
        Ok(())
    }
    fn wait_process(&self, pid: u32, timeout: Duration) -> Result<()> {
        self.lock().call("WaitProcess", &[&pid, &format!("{timeout:?}")])
    }
    fn delete_at_reboot(&self, path: &Path) -> Result<()> {
        self.lock().call("DeleteAtReboot", &[&path.display()])
    }
    fn firewall_allow(&self, rule: &str, exe: &Path) -> Result<()> {
        let mut s = self.lock();
        s.call("FirewallAllow", &[&rule, &exe.display()])?;
        s.rules.insert(rule.into(), exe.into());
        Ok(())
    }
    fn firewall_remove(&self, rule: &str) -> Result<()> {
        let mut s = self.lock();
        s.call("FirewallRemove", &[&rule])?;
        s.rules.remove(rule);
        Ok(())
    }
    fn firewall_clean(&self) -> Result<()> {
        self.lock().call("FirewallClean", &[])
    }
}

/// A [`Store`] and [`JsonStore`] in memory. Its changes are recorded in the
/// call log of `sys`, if it has one, as `Store.Save`, `Store.Delete`,
/// `Store.Remove <name>` and `Store.SaveJSON <name>`.
#[derive(Default)]
pub struct MemStore {
    sys: Option<Arc<FakeSystem>>,
    state: Mutex<Option<State>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    save_error: Mutex<String>,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }

    pub fn with_log(sys: Arc<FakeSystem>) -> MemStore {
        MemStore { sys: Some(sys), ..Default::default() }
    }

    pub fn state(&self) -> Option<State> {
        self.state.lock().unwrap().clone()
    }

    /// Sets the state without recording it.
    pub fn set_state(&self, st: Option<State>) {
        *self.state.lock().unwrap() = st;
    }

    /// Makes every later save of the state or a file fail with `error` ("":
    /// succeed again).
    pub fn fail_saves(&self, error: &str) {
        *self.save_error.lock().unwrap() = error.into();
    }

    fn record(&self, call: String) {
        if let Some(sys) = &self.sys {
            sys.record(call);
        }
    }

    fn save_result(&self) -> device::Result<()> {
        match self.save_error.lock().unwrap().as_str() {
            "" => Ok(()),
            e => Err(Error::Other(anyhow!(e.to_string()))),
        }
    }
}

impl Store for MemStore {
    fn load(&self) -> device::Result<State> {
        self.state().ok_or(Error::NoState)
    }
    fn save(&self, st: &State) -> device::Result<()> {
        self.record("Store.Save".into());
        self.save_result()?;
        self.set_state(Some(st.clone()));
        Ok(())
    }
    fn delete(&self) -> device::Result<()> {
        self.record("Store.Delete".into());
        self.set_state(None);
        Ok(())
    }
    fn remove(&self, name: &str) -> device::Result<()> {
        self.record(format!("Store.Remove {name}"));
        self.files.lock().unwrap().remove(name);
        Ok(())
    }
}

impl JsonStore for MemStore {
    fn save_raw(&self, name: &str, json: &[u8]) -> device::Result<()> {
        self.record(format!("Store.SaveJSON {name}"));
        self.save_result()?;
        self.files.lock().unwrap().insert(name.into(), json.into());
        Ok(())
    }
    fn load_raw(&self, name: &str) -> device::Result<Vec<u8>> {
        self.files.lock().unwrap().get(name).cloned().ok_or(Error::NoState)
    }
}

/// A [`Lock`] in memory; clones are the same lock.
#[derive(Clone, Default)]
pub struct MemLock(Arc<Mutex<bool>>);

impl MemLock {
    pub fn new() -> MemLock {
        MemLock::default()
    }

    pub fn held(&self) -> bool {
        *self.0.lock().unwrap()
    }
}

impl Lock for MemLock {
    fn try_lock(&self) -> device::Result<Option<Release>> {
        if std::mem::replace(&mut *self.0.lock().unwrap(), true) {
            return Ok(None);
        }
        let held = self.0.clone();
        Ok(Some(Release::new(move || *held.lock().unwrap() = false)))
    }
}
