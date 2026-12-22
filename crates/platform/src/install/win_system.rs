use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use windows::core::{Interface, HSTRING};
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE, ERROR_SERVICE_NOT_ACTIVE, ERROR_SHARING_VIOLATION,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, DELETE, MOVEFILE_DELAY_UNTIL_REBOOT, SYNCHRONIZE};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_SET_VALUE};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QueryServiceStatus, StartServiceW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_FAILURE_ACTIONS_FLAG, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_WIN32_OWN_PROCESS,
};
use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_ProgramFiles, SHGetKnownFolderPath};

use super::*;
use crate::winutil::{self, check, wide, RegKey, Root};

/// The Apps & features entry under HKLM.
const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NewHelp";

const SERVICE_DISPLAY_NAME: &str = "NewHelp";
const SERVICE_DESCRIPTION: &str = "Dauerhafter Zugang für Ihren Helfer / Permanent access for your supporter";
/// The failure count starts again after a day.
const RECOVERY_RESET_SECONDS: u32 = 24 * 60 * 60;
/// How long after each failure the service is started again.
const RECOVERY_DELAYS_MS: [u32; 3] = [5_000, 30_000, 60_000];

/// The real [`System`]. Everything but `program_dir`, `start_menu_dir`,
/// `same_file`, `file_size`, `installed_version`, `service` and
/// `wait_process` needs administrator rights.
pub fn windows() -> Arc<dyn System> {
    Arc::new(WinSystem { service: SERVICE_NAME, root: Root::LocalMachine, uninstall_key: UNINSTALL_KEY.into() })
}

/// Tests use a service name and registry key of their own.
struct WinSystem {
    service: &'static str,
    /// Where `uninstall_key` is.
    root: Root,
    uninstall_key: String,
}

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    let mut p = null_mut();
    // SAFETY: p is set to a string that is ours to free, also on failure.
    unsafe {
        let hr = SHGetKnownFolderPath(id, 0, null_mut(), &mut p);
        let path = (hr >= 0 && !p.is_null()).then(|| winutil::from_wide_ptr(p));
        CoTaskMemFree(p.cast());
        path.filter(|p| !p.is_empty()).map(PathBuf::from)
    }
}

pub(super) fn file_hash(path: &Path) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    io::copy(&mut File::open(path)?, &mut h)?;
    Ok(h.finalize().into())
}

/// `r`, but nothing there is fine.
fn missing_ok(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Deletes a file (a link as itself), also a read-only one.
fn delete_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut perms = match fs::symlink_metadata(path) {
                Ok(m) if m.is_file() && m.permissions().readonly() => m.permissions(),
                _ => return Err(e),
            };
            #[allow(clippy::permissions_set_readonly_false)] // Windows only: the read-only attribute
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
            fs::remove_file(path)
        }
        r => r,
    }
}

impl System for WinSystem {
    fn program_dir(&self) -> PathBuf {
        // FOLDERID_ProgramFiles comes from HKLM, not from the environment.
        known_folder(&FOLDERID_ProgramFiles)
            .unwrap_or_else(|| (winutil::system_volume() + r"\Program Files").into())
            .join(PRODUCT_NAME)
    }

    fn start_menu_dir(&self) -> PathBuf {
        known_folder(&FOLDERID_CommonPrograms).unwrap_or_else(|| {
            (winutil::system_volume() + r"\ProgramData\Microsoft\Windows\Start Menu\Programs").into()
        })
    }

    fn same_file(&self, a: &Path, b: &Path) -> Result<bool> {
        let ha = file_hash(a)?;
        match file_hash(b) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            hb => Ok(ha == hb?),
        }
    }

    /// If `dst` is a running program (which can't be replaced, but can be
    /// renamed), it is first renamed aside and deleted at the next restart.
    fn copy_file(&self, src: &Path, dst: &Path) -> Result<()> {
        let (Some(dir), Some(name)) = (dst.parent(), dst.file_name()) else {
            bail!("{} is not a file", dst.display());
        };
        fs::create_dir_all(dir)?;
        let mut from = File::open(src)?;
        let mut tmp_name = OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(".{:016x}.tmp", rand::random::<u64>()));
        let tmp = dir.join(tmp_name);
        let mut to = File::options().write(true).create_new(true).open(&tmp)?;
        let written = io::copy(&mut from, &mut to).and_then(|_| to.sync_all());
        drop(to);
        let done = written.and_then(|()| self.replace(&tmp, dst));
        if done.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        Ok(done?)
    }

    fn file_size(&self, path: &Path) -> Result<u64> {
        Ok(fs::metadata(path).with_context(|| path.display().to_string())?.len())
    }

    fn remove_all(&self, path: &Path) -> Result<()> {
        let is_dir = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            m => m?.is_dir(),
        };
        // A link to a folder is removed as itself, like an empty folder.
        let removed = if is_dir {
            fs::remove_dir_all(path)
        } else {
            delete_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e))
        };
        Ok(missing_ok(removed)?)
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        Ok(missing_ok(delete_file(path))?)
    }

    fn create_shortcut(&self, lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<()> {
        winutil::with_com(|| shortcut(lnk, target, args, desc)).with_context(|| format!("shortcut {}", lnk.display()))
    }

    fn set_uninstall_entry(&self, e: &UninstallEntry) -> Result<()> {
        let k = RegKey::create(self.root, &self.uninstall_key, KEY_SET_VALUE)?;
        for (name, value) in [
            ("DisplayName", &e.display_name),
            ("DisplayVersion", &e.display_version),
            ("Publisher", &e.publisher),
            ("InstallLocation", &e.install_location),
            ("DisplayIcon", &e.display_icon),
            ("UninstallString", &e.uninstall_string),
        ] {
            k.set_string(name, value)?;
        }
        for (name, value) in [("EstimatedSize", e.estimated_size_kb), ("NoModify", 1), ("NoRepair", 1)] {
            k.set_dword(name, value)?;
        }
        Ok(())
    }

    fn installed_version(&self) -> Result<String> {
        let version =
            RegKey::open(self.root, &self.uninstall_key, KEY_QUERY_VALUE).and_then(|k| k.get_string("DisplayVersion"));
        match version {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            v => Ok(v?),
        }
    }

    fn remove_uninstall_entry(&self) -> Result<()> {
        Ok(missing_ok(RegKey::delete(self.root, &self.uninstall_key))?)
    }

    fn service(&self) -> Result<ServiceState> {
        let Some(s) = self.open_service(SERVICE_QUERY_STATUS)? else {
            return Ok(ServiceState::Missing);
        };
        Ok(if s.state()? == SERVICE_STOPPED { ServiceState::Stopped } else { ServiceState::Running })
    }

    fn create_service(&self, exe: &Path) -> Result<()> {
        let s = self.new_service(exe)?;
        configure(&s).inspect_err(|_| {
            // SAFETY: s is the service just made.
            unsafe { DeleteService(s.0) };
        })
    }

    fn start_service(&self) -> Result<()> {
        let s = self.open_service(SERVICE_START)?.ok_or_else(|| anyhow!("no service {}", self.service))?;
        // SAFETY: s is open; no arguments.
        match check(unsafe { StartServiceW(s.0, 0, null()) }) {
            Err(e) if !is(&e, ERROR_SERVICE_ALREADY_RUNNING) => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn stop_service(&self, timeout: Duration) -> Result<()> {
        let Some(s) = self.open_service(SERVICE_STOP | SERVICE_QUERY_STATUS)? else {
            return Ok(());
        };
        match s.stop() {
            // Starting or stopping: wait below.
            Err(e) if !is(&e, ERROR_SERVICE_NOT_ACTIVE) && !is(&e, ERROR_SERVICE_CANNOT_ACCEPT_CTRL) => {
                return Err(e.into())
            }
            _ => {}
        }
        let deadline = Instant::now() + timeout;
        loop {
            match s.state()? {
                SERVICE_STOPPED => return Ok(()),
                SERVICE_RUNNING => _ = s.stop(), // it was still starting when asked before
                _ => {}
            }
            if Instant::now() > deadline {
                bail!("service {} did not stop within {timeout:?}", self.service);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn delete_service(&self) -> Result<()> {
        let Some(s) = self.open_service(DELETE)? else {
            return Ok(());
        };
        // SAFETY: s is open.
        match check(unsafe { DeleteService(s.0) }) {
            Err(e) if !is(&e, ERROR_SERVICE_MARKED_FOR_DELETE) => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn wait_process(&self, pid: u32, timeout: Duration) -> Result<()> {
        // SAFETY: takes any process ID.
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if h.is_null() {
            let e = io::Error::last_os_error();
            if is(&e, ERROR_INVALID_PARAMETER) {
                return Ok(()); // no such process: it has ended
            }
            return Err(e.into());
        }
        // SAFETY: a new handle nobody else owns.
        let h = unsafe { OwnedHandle::from_raw_handle(h) };
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: h is open.
        match unsafe { WaitForSingleObject(h.as_raw_handle(), ms) } {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => bail!("process {pid} still runs after {timeout:?}"),
            _ => Err(io::Error::last_os_error().into()),
        }
    }

    fn delete_at_reboot(&self, path: &Path) -> Result<()> {
        let path = wide(path)?;
        // SAFETY: path is NUL-terminated; no new name means delete.
        Ok(check(unsafe { MoveFileExW(path.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) })?)
    }

    fn firewall_allow(&self, rule: &str, exe: &Path) -> Result<()> {
        firewall::allow(rule, exe)
    }

    fn firewall_remove(&self, rule: &str) -> Result<()> {
        firewall::remove(rule)
    }

    fn firewall_clean(&self) -> Result<()> {
        firewall::remove_leftovers()
    }
}

fn is(e: &io::Error, code: u32) -> bool {
    e.raw_os_error() == Some(code as i32)
}

/// Whether `e` can mean that another program has the file open.
fn held(e: &io::Error) -> bool {
    is(e, ERROR_ACCESS_DENIED) || is(e, ERROR_SHARING_VIOLATION)
}

impl WinSystem {
    /// [`Self::replace_once`], for up to two seconds: virus scanners open a
    /// program that was just written, and until they are done it can't be
    /// renamed.
    fn replace(&self, tmp: &Path, dst: &Path) -> io::Result<()> {
        let mut tries = 20;
        loop {
            match self.replace_once(tmp, dst) {
                Err(e) if tries > 0 && held(&e) => tries -= 1,
                r => return r,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Renames `tmp` over `dst`, which may be a running program.
    fn replace_once(&self, tmp: &Path, dst: &Path) -> io::Result<()> {
        let Err(e) = fs::rename(tmp, dst) else {
            return Ok(());
        };
        let mut old = dst.as_os_str().to_owned();
        old.push(format!(".{:08x}.old", rand::random::<u32>()));
        let old = PathBuf::from(old);
        if fs::rename(dst, &old).is_err() {
            return Err(e);
        }
        if let Err(e) = fs::rename(tmp, dst) {
            let _ = fs::rename(&old, dst); // put it back
            return Err(e);
        }
        if fs::remove_file(&old).is_err() {
            let _ = self.delete_at_reboot(&old); // still running: gone at the next restart
        }
        Ok(())
    }

    /// Creates the service without [`configure`]'s settings.
    fn new_service(&self, exe: &Path) -> io::Result<ScHandle> {
        // SAFETY: null for this PC and its default database.
        let scm =
            ScHandle::new(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE) })?;
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" service");
        let (name, display_name, command) = (wide(self.service)?, wide(SERVICE_DISPLAY_NAME)?, wide(command)?);
        // SAFETY: the strings are NUL-terminated. No account: LocalSystem.
        ScHandle::new(unsafe {
            CreateServiceW(
                scm.0,
                name.as_ptr(),
                display_name.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                command.as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            )
        })
    }

    /// `None` if there is no such service.
    fn open_service(&self, access: u32) -> io::Result<Option<ScHandle>> {
        // SAFETY: null for this PC and its default database.
        let scm = ScHandle::new(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
        let name = wide(self.service)?;
        // SAFETY: name is NUL-terminated.
        match ScHandle::new(unsafe { OpenServiceW(scm.0, name.as_ptr(), access) }) {
            Err(e) if is(&e, ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
            s => s.map(Some),
        }
    }
}

/// An open service or service manager.
struct ScHandle(SC_HANDLE);

impl ScHandle {
    fn new(h: SC_HANDLE) -> io::Result<ScHandle> {
        if h.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(ScHandle(h))
        }
    }

    fn state(&self) -> io::Result<SERVICE_STATUS_CURRENT_STATE> {
        let mut st = SERVICE_STATUS::default();
        // SAFETY: the handle is open.
        check(unsafe { QueryServiceStatus(self.0, &mut st) })?;
        Ok(st.dwCurrentState)
    }

    fn stop(&self) -> io::Result<()> {
        let mut st = SERVICE_STATUS::default();
        // SAFETY: the handle is open.
        check(unsafe { ControlService(self.0, SERVICE_CONTROL_STOP, &mut st) })
    }
}

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: opened by us and closed once.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// Sets the new service's description and what happens when it fails: it is
/// started again, also if it stops with an error exit code.
fn configure(s: &ScHandle) -> Result<()> {
    let mut text = wide(SERVICE_DESCRIPTION)?;
    let description = SERVICE_DESCRIPTIONW { lpDescription: text.as_mut_ptr() };
    let mut actions = RECOVERY_DELAYS_MS.map(|ms| SC_ACTION { Type: SC_ACTION_RESTART, Delay: ms });
    let failure = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: RECOVERY_RESET_SECONDS,
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
        ..Default::default()
    };
    let also_errors = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
    // SAFETY: each structure is the one that goes with its level, and what it
    // points at outlives the call.
    unsafe {
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DESCRIPTION, (&raw const description).cast()))
            .context("description")?;
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS, (&raw const failure).cast()))
            .context("recovery actions")?;
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, (&raw const also_errors).cast()))
            .context("recovery actions")
    }
}

/// Makes the shortcut `lnk`; the thread must have COM set up.
fn shortcut(lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<()> {
    // SAFETY: plain COM calls with strings that outlive them.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target))?;
        link.SetArguments(&HSTRING::from(args))?;
        link.SetDescription(&HSTRING::from(desc))?;
        if let Some(dir) = target.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir))?;
        }
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk), true)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "win_system_tests.rs"]
mod tests;
