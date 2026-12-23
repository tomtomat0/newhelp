//! Updates: of an installed helper when its window closes, and the parts of
//! the service's updates that belong to the program.

use crate::eventlog;
use nh_core::{i18n::tf, relay_client::http_url, version, CancellationToken};
use nh_platform::{
    device::{FileLock, FileStore, Lock, Release, Store},
    install::{self, ServiceState, System},
};
use nh_session::{is_elevated, LogFn};
use nh_update::{
    decide, github, manifest::Manifest, release_key, start_watchdog, Client, SelfUpdate, SystemClock, SystemFiles,
    UpdateError, Updater, UpdaterDeps, Watchdog, HELPER_HERE,
};
use std::{
    env, mem,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{runtime::Runtime, time::sleep};

/// The longest an installed helper stays around, with no window, to update
/// itself after its window was closed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How often that looks for an uninstall.
const UNINSTALL_POLL: Duration = Duration::from_millis(500);

/// The relay as a source of updates; `None` if this PC has none. If
/// device.json can't be read, every request fails, harmlessly.
fn relay_source(store: &dyn Store) -> Option<Client> {
    match store.load() {
        Ok(st) if st.relay_url.is_empty() => None,
        Ok(st) => Some(Client::relay(http_url(&st.relay_url))),
        Err(_) => Some(Client::default()),
    }
}

/// The service's updater. `activity` is the client's activity log (in `lang`),
/// `log` the diagnostic log.
pub fn service_updater(
    store: &FileStore,
    sys: &Arc<dyn System>,
    lock: Arc<dyn Lock>,
    lang: &str,
    activity: LogFn,
    log: LogFn,
) -> Updater {
    let shown = sys.clone();
    Updater::new(UpdaterDeps {
        github: Some(github(HELPER_HERE)),
        relay: relay_source(store),
        key: release_key(),
        current: version::current(),
        program_dir: sys.program_dir(),
        files: Arc::new(SystemFiles::new(sys.clone())),
        state: Arc::new(store.clone()),
        lock,
        start_watchdog: Box::new(start_watchdog),
        set_display_version: Some(Box::new(move |v| install::set_display_version(&*shown, v))),
        activity,
        log,
        lang: lang.into(),
        clock: Arc::new(SystemClock),
    })
}

/// The last check before `m` takes the installed program's place: no session
/// runs on this PC, there is still no service, and what is installed now is
/// older than `m`. Returns the session lock, held.
fn ready_to_swap(sys: &dyn System, lock: &dyn Lock, m: &Manifest) -> Result<Release, UpdateError> {
    let other = |e: anyhow::Error| UpdateError::Other(e);
    // Without the lock the next close tries again.
    let held = lock.try_lock().map_err(|e| other(e.into()))?.ok_or(UpdateError::NotNeeded)?;
    let service = sys.service().map_err(|e| other(anyhow::anyhow!("{e:#}")))?;
    let installed = sys.installed_version().map_err(|e| other(anyhow::anyhow!("{e:#}")))?; // "": uninstalled
    match version::parse(&installed) {
        Ok(installed) if service == ServiceState::Missing && decide(m, installed, "") => Ok(held),
        _ => Err(UpdateError::NotNeeded),
    }
}

/// Updates an installed helper that has no service, after its window was
/// closed: it is the only time such a PC runs NewHelp with administrator
/// rights. It does nothing for a one-time helper (not in the program folder),
/// a build with no release key, and a PC with the service, which updates with
/// its watchdog. It stops if NewHelp is uninstalled meanwhile. `log` is the
/// client's activity log.
pub fn on_close(rt: &Runtime, lang: &str, log: Option<LogFn>) {
    let key = release_key();
    if key.is_none() || !is_elevated() {
        return;
    }
    let sys = install::system();
    let Ok(exe) = env::current_exe() else { return };
    if !install::is_installed_program(&*sys, &exe) || !matches!(sys.service(), Ok(ServiceState::Missing)) {
        return;
    }
    let checked = sys.clone();
    let update = SelfUpdate {
        clients: vec![github(HELPER_HERE)],
        key,
        product: HELPER_HERE,
        current: version::current(),
        exe,
        log: Arc::new(|_| ()),
        try_new: None,
        ready: Some(Arc::new(move |m| {
            // Held until this process ends: no session, and so no new permanent
            // access, starts between this check and the swap.
            mem::forget(ready_to_swap(&*checked, &FileLock::new(), m)?);
            Ok(())
        })),
    };
    // Problems are not shown: the next time the helper runs, it tries again.
    let updated = rt.block_on(async {
        let cancel = CancellationToken::new();
        let polled = sys.clone();
        // An uninstall can't remove the program folder while this runs.
        let stop = async {
            let uninstalled = async {
                loop {
                    let sys = polled.clone();
                    let version = tokio::task::spawn_blocking(move || sys.installed_version()).await;
                    if matches!(version, Ok(Ok(v)) if v.is_empty()) {
                        return;
                    }
                    sleep(UNINSTALL_POLL).await;
                }
            };
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, uninstalled).await;
            cancel.cancel();
            std::future::pending().await
        };
        tokio::select! {
            updated = update.run(&cancel) => updated.ok().flatten(),
            () = stop => None,
        }
    });
    let Some(version) = updated else { return };
    let _ = install::set_display_version(&*sys, &version);
    if let Some(log) = log {
        log(&tf(lang, "act_updated", &[&version]));
    }
}

/// The hidden `update-watch` role: the watchdog of an update, started by the
/// service from helper.old.exe (helper.old on Linux). It runs only as
/// LocalSystem (root) from the program folder (exit code 2 otherwise); what it
/// does goes to the system's log ([`eventlog`]).
pub fn watch() -> i32 {
    let sys = install::system();
    let in_place = env::current_exe().is_ok_and(|exe| in_folder(&exe, &sys.program_dir()));
    if !in_place || !is_system().unwrap_or(false) {
        return 2;
    }
    let log = eventlog::log_fn();
    let store = FileStore::new();
    let files = Arc::new(SystemFiles::new(sys.clone()));
    let watchdog = Watchdog {
        relay: relay_source(&store),
        files: files.clone(),
        scm: files,
        state: Arc::new(store),
        program_dir: sys.program_dir(),
        log: log.clone(),
        clock: Arc::new(SystemClock),
    };
    match Runtime::new().map_err(|e| UpdateError::Other(e.into())).and_then(|rt| rt.block_on(watchdog.run())) {
        Ok(()) => 0,
        Err(UpdateError::NoSwap) => 1,
        Err(e) => {
            log(&format!("update watchdog: {e:#}"));
            1
        }
    }
}

/// Whether this process runs as root.
#[cfg(not(windows))]
fn is_system() -> std::io::Result<bool> {
    Ok(is_elevated())
}

/// Whether this process runs as LocalSystem.
#[cfg(windows)]
fn is_system() -> std::io::Result<bool> {
    use nh_platform::winutil::check;
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Security::{GetTokenInformation, IsWellKnownSid, TokenUser, WinLocalSystemSid, TOKEN_QUERY, TOKEN_USER},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = null_mut();
    // SAFETY: `token` is valid for the handle.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    // SAFETY: the call succeeded, so this is a new handle that nobody else
    // closes.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut buf = [0u64; 32]; // room for the longest SID; aligned for a TOKEN_USER
    let mut len = 0;
    // SAFETY: the buffer has the size passed.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            mem::size_of_val(&buf) as u32,
            &mut len,
        )
    })?;
    // SAFETY: Windows wrote a TOKEN_USER, whose SID is in the same buffer.
    Ok(unsafe { IsWellKnownSid((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, WinLocalSystemSid) } != 0)
}

/// Whether the file `exe` is directly in `dir` (on Windows ignoring case, as it
/// does).
fn in_folder(exe: &Path, dir: &Path) -> bool {
    let clean = |path: &Path| {
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => drop(clean.pop()),
                Component::CurDir => {}
                part => clean.push(part),
            }
        }
        clean
    };
    let name = |path: &Path| match path.to_string_lossy() {
        name if cfg!(windows) => name.to_lowercase(),
        name => name.into_owned(),
    };
    let same = |a: &Path| name(a) == name(&clean(dir));
    !dir.as_os_str().is_empty() && clean(exe).parent().is_some_and(same)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nh_platform::{
        device::new_identity,
        testing::{FakeSystem, MemLock, MemStore},
    };

    #[test]
    fn the_last_check() {
        let m = |version: &str| Manifest { product: HELPER_HERE.into(), version: version.into(), ..Default::default() };
        let entry = |v: &str| install::UninstallEntry { display_version: v.into(), ..Default::default() };
        let installed = |v: &str, service| {
            let sys = FakeSystem::new();
            sys.set_uninstall_entry(&entry(v)).unwrap();
            sys.set_state(service);
            sys
        };
        let lock = MemLock::default();
        let check = |sys: &FakeSystem, v: &str| ready_to_swap(sys, &lock, &m(v));
        let old = installed("1.0.0", ServiceState::Missing);
        let held = check(&old, "1.1.0").unwrap();
        assert!(lock.held());
        assert!(matches!(check(&old, "1.1.0"), Err(UpdateError::NotNeeded)), "a session runs");
        drop(held);
        for (sys, v) in [
            (&old, "1.0.0"),                                       // not newer
            (&installed("1.0.0", ServiceState::Stopped), "1.1.0"), // the service updates
            (&FakeSystem::new(), "1.1.0"),                         // uninstalled
        ] {
            assert!(matches!(check(sys, v), Err(UpdateError::NotNeeded)), "{v}");
            assert!(!lock.held());
        }
        old.fail("InstalledVersion", "no registry");
        assert!(matches!(check(&old, "1.1.0"), Err(UpdateError::Other(_))));
        assert!(!lock.held());
    }

    #[test]
    fn sources() {
        let store = MemStore::new();
        assert_eq!(relay_source(&store).unwrap().base_url, "", "unreadable");
        let (device_id, key) = new_identity();
        let mut st = nh_platform::device::State {
            device_id,
            key,
            relay_url: "wss://relay.example/x".into(),
            lang: "de".into(),
            pairing: None,
            last_client_end: None,
            registration: Default::default(),
            no_lan: false,
        };
        store.save(&st).unwrap();
        assert_eq!(relay_source(&store).unwrap().base_url, "https://relay.example/x");
        st.relay_url = String::new();
        store.save(&st).unwrap();
        assert!(relay_source(&store).is_none());
    }

    #[test]
    fn the_watchdog_runs_only_in_place() {
        assert_eq!(watch(), 2);
        #[cfg(windows)]
        assert!(!is_system().unwrap());
        #[cfg(not(windows))]
        let cases = [
            ("/opt/newhelp/bin/helper.old", "/opt/newhelp/bin", true),
            ("/opt/newhelp/bin/x/../helper", "/opt/newhelp/bin/", true),
            ("/opt/newhelp/BIN/helper", "/opt/newhelp/bin", false),
            ("/opt/newhelp/bin/x/helper", "/opt/newhelp/bin", false),
            ("/home/x/helper", "/opt/newhelp/bin", false),
            ("/helper", "", false),
        ];
        #[cfg(windows)]
        let cases = [
            (r"C:\Program Files\NewHelp\helper.old.exe", r"C:\Program Files\NewHelp", true),
            (r"c:\program files\newhelp\HELPER.OLD.EXE", r"C:\Program Files\NewHelp\", true),
            (r"C:\Program Files\NewHelp\x\..\helper.exe", r"C:\Program Files\NewHelp", true),
            (r"C:\Program Files\NewHelp\x\helper.exe", r"C:\Program Files\NewHelp", false),
            (r"C:\Users\x\Downloads\helper.exe", r"C:\Program Files\NewHelp", false),
            (r"C:\helper.exe", "", false),
        ];
        for (exe, dir, want) in cases {
            assert_eq!(in_folder(Path::new(exe), Path::new(dir)), want, "{exe}");
        }
    }
}
