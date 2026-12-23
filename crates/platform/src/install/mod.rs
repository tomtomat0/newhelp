//! Puts helper.exe on the PC like a normal app (Program Files, Start menu, an
//! Apps & features entry, a firewall rule for the local network), sets up
//! permanent access when the helpee allows a supporter's request (device
//! state, the turn-off Start menu entry, the service) and removes all of it
//! again.
//!
//! On Linux the same steps have other targets: `/opt/newhelp/bin/helper`,
//! entries in `/usr/local/share/applications` for the menus of all desktops,
//! `/opt/newhelp/version` for the Apps & features entry and a systemd service.
//! What runs may be deleted there, so [`uninstall`] removes the program folder
//! itself: the last step from a copy of the program (`DataCopy`,
//! [`finish_uninstall`]) is for Windows only, see [`NEEDS_FINISH`].
//!
//! Everything that needs administrator rights or touches the real system goes
//! through [`System`], so the logic here is tested with a fake one. Everything
//! but [`pair`] blocks. Show errors with `{:#}`.

#[cfg(windows)]
mod hold;
#[cfg(not(windows))]
mod linux_system;
mod pair;
mod system;
#[cfg(windows)]
mod win_system;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::future::BoxFuture;
use nh_core::{i18n, version};

use crate::device::{State, Store};
use crate::firewall;

#[cfg(windows)]
pub use hold::{DataCopy, HeldCopy};
pub use pair::{pair, setup_lock, Answer, Ask, Log, PairDeps, Question, ASK_TIMEOUT};
pub use system::{Layout, ServiceState, System, UninstallEntry, SERVICE_NAME};
#[cfg(windows)]
pub use win_system::windows;

/// The real [`System`]. What changes the PC needs administrator rights.
pub fn system() -> Arc<dyn System> {
    #[cfg(windows)]
    return windows();
    #[cfg(not(windows))]
    return linux_system::linux();
}

const PRODUCT_NAME: &str = "NewHelp";
/// The menu entries' files on Linux; the names in them are in both languages.
const DESKTOP_NAME: &str = "newhelp.desktop";
const TURN_OFF_DESKTOP_NAME: &str = "newhelp-turn-off.desktop";

/// How long a stop of the service may take.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the relay is given to forget a device.
const FORGET_TIMEOUT: Duration = Duration::from_secs(10);
/// How long [`finish_uninstall`] waits for the uninstaller.
const FINISH_WAIT: Duration = Duration::from_secs(30);

/// Files in the data folder that [`uninstall`] removes besides `device.json`.
/// The activity log stays: it is the helpee's record of what was done.
const DATA_FILES: [&str; 3] = ["summaries.json", "session.lock", "update.json"];

/// Whether the program folder is still there after [`uninstall`], since
/// Windows can't delete a program that runs, and [`finish_uninstall`] has to
/// remove it from a copy of the program (`DataCopy`). Otherwise an uninstall is
/// complete when [`uninstall`] returns.
pub const NEEDS_FINISH: bool = cfg!(windows);

/// The arguments of the turn-off Start menu entry.
pub const TURN_OFF_ARGS: &str = "agent --turn-off";

/// Asks the relay named in the state to forget the device. It is not called
/// for a device that has no relay.
pub type Forget = Arc<dyn Fn(State) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Where the program is installed: `program_dir()\helper.exe`, on Linux
/// `program_dir()/helper`.
pub fn exe_path(sys: &dyn System) -> PathBuf {
    join(sys, &sys.program_dir(), in_layout(sys, "helper.exe", "helper"))
}

/// The folder that has everything of the installed program.
fn install_dir(sys: &dyn System) -> PathBuf {
    let dir = sys.program_dir();
    match (sys.layout(), dir.parent()) {
        (Layout::Linux, Some(parent)) => parent.into(), // beside bin is the version
        _ => dir,
    }
}

/// The Start menu entry of the program.
fn main_shortcut(sys: &dyn System) -> PathBuf {
    join(sys, &sys.start_menu_dir(), in_layout(sys, "NewHelp.lnk", DESKTOP_NAME))
}

/// The Start menu entry that turns permanent access off, named in `lang`
/// (English for anything but "de"). On Linux it is one for all languages.
pub fn turn_off_shortcut(sys: &dyn System, lang: &str) -> PathBuf {
    let lnk = format!("{}.lnk", i18n::t(lang, "turn_off_shortcut"));
    join(sys, &sys.start_menu_dir(), in_layout(sys, &lnk, TURN_OFF_DESKTOP_NAME))
}

/// The turn-off entries in both languages.
fn turn_off_shortcuts(sys: &dyn System) -> Vec<PathBuf> {
    let mut all = ["de", "en"].map(|lang| turn_off_shortcut(sys, lang)).to_vec();
    all.dedup();
    all
}

/// What the PC's system calls it.
fn in_layout<'a>(sys: &dyn System, windows: &'a str, linux: &'a str) -> &'a str {
    match sys.layout() {
        Layout::Windows => windows,
        Layout::Linux => linux,
    }
}

/// The path of `name` in `dir`, also where the tests run on another system than
/// `sys` is.
fn join(sys: &dyn System, dir: &Path, name: &str) -> PathBuf {
    let mut p = dir.as_os_str().to_owned();
    p.push(in_layout(sys, "\\", "/"));
    p.push(name);
    p.into()
}

/// A finished step of [`install`], in order; `as usize` is its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStep {
    Copy,
    Shortcut,
    Entry,
}

/// A finished group of steps of [`uninstall`], in order; `as usize` is its
/// number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UninstallStep {
    Service,
    /// The relay's record, the device state and the other data files.
    Access,
    Shortcuts,
    /// The firewall rule, the Apps & features entry and, on Linux, the
    /// program folder.
    Entry,
}

/// A finished [`install`].
#[derive(Debug)]
#[must_use = "the firewall may not have been changed"]
pub struct Installed {
    /// Why the firewall could not be told to let the local network in. The
    /// program is installed anyway: it still works through a relay.
    pub firewall_error: Option<anyhow::Error>,
}

/// Puts `this_exe` in Program Files (unless the same file is there; a running
/// service is stopped for the copy and started again after), makes the Start
/// menu entry NewHelp.lnk and the Apps & features entry, and lets the program
/// through the firewall for the local network. It needs administrator rights.
/// `relay`, if not "", is the relay the installing helper uses: the Start menu
/// entry passes it on with --relay. A built-in relay goes there too, since an
/// update from GitHub has none built in and would otherwise no longer know it.
/// Without `lan` the entry gets --no-lan, and the firewall stays as it is.
///
/// A newer installed program (an automatic update brought it, as the Apps &
/// features version says) is never replaced by an older `this_exe`: it stays,
/// and so does its version in the entry.
///
/// `progress` is called after each step has completed, also when a step had
/// nothing to do. A failed step is not reported and ends the installation.
pub fn install(
    sys: &dyn System,
    this_exe: &Path,
    version: &str,
    relay: &str,
    lan: bool,
    progress: &mut dyn FnMut(InstallStep),
) -> Result<Installed> {
    let exe = exe_path(sys);
    let args = shortcut_args(sys.layout(), relay, lan)?;
    let mut version = version.to_string();
    if !sys.same_file(this_exe, &exe).with_context(|| format!("install: compare {}", exe.display()))? {
        let installed = sys.installed_version().context("install: installed version")?;
        if newer(&installed, &version) && sys.file_size(&exe).is_ok() {
            version = installed; // keep the newer program
        } else {
            replace_program(sys, this_exe, &exe)?;
        }
    }
    progress(InstallStep::Copy);
    let e = entry(sys, &version)?;
    sys.create_shortcut(&main_shortcut(sys), &exe, &args, PRODUCT_NAME).context("install: Start menu entry")?;
    progress(InstallStep::Shortcut);
    sys.set_uninstall_entry(&e).context("install: Apps & features entry")?;
    let firewall_error = if lan { allow_lan(sys).err() } else { None };
    progress(InstallStep::Entry);
    Ok(Installed { firewall_error })
}

/// Lets the installed program be reached from the local network. [`install`]
/// does it; the service does it too when it starts, for a PC that got this
/// program by an update from one that did not use the local network.
pub fn allow_lan(sys: &dyn System) -> Result<()> {
    let _ = sys.firewall_clean(); // rules nobody needs any more; the next time will do too
    sys.firewall_allow(firewall::RULE_INSTALLED, &exe_path(sys))
}

/// Whether the program `exe` is the installed one, not only a copy with the
/// same content.
pub fn is_installed_program(sys: &dyn System, exe: &Path) -> bool {
    same_path(sys.layout(), &exe.to_string_lossy(), &exe_path(sys).to_string_lossy())
}

/// Whether `installed` is a newer version than `v`; a version that does not
/// parse is not newer (and nothing is newer than one that doesn't).
fn newer(installed: &str, v: &str) -> bool {
    matches!((version::parse(installed), version::parse(v)), (Ok(a), Ok(b)) if b < a)
}

/// Writes the Apps & features entry for the installed program with `version`
/// (after an automatic update, too).
pub fn set_display_version(sys: &dyn System, version: &str) -> Result<()> {
    sys.set_uninstall_entry(&entry(sys, version)?).context("install: Apps & features entry")
}

/// The Apps & features entry of the installed program.
fn entry(sys: &dyn System, version: &str) -> Result<UninstallEntry> {
    let exe = exe_path(sys);
    let size = sys.file_size(&exe).context("install")?;
    Ok(UninstallEntry {
        display_name: PRODUCT_NAME.into(),
        display_version: version.into(),
        publisher: PRODUCT_NAME.into(),
        install_location: sys.program_dir().display().to_string(),
        display_icon: exe.display().to_string(),
        uninstall_string: format!("\"{}\" uninstall", exe.display()),
        estimated_size_kb: u32::try_from(size / 1024).unwrap_or(u32::MAX),
    })
}

/// Copies `this_exe` over `exe`, stopping a running service for it and
/// starting it again after (also when the copy failed: the old program is
/// still there).
fn replace_program(sys: &dyn System, this_exe: &Path, exe: &Path) -> Result<()> {
    let running = sys.service().context("install: service")? == ServiceState::Running;
    if running {
        sys.stop_service(STOP_TIMEOUT).context("install: stop the service")?;
    }
    let mut errs = Vec::new();
    errs.extend(sys.copy_file(this_exe, exe).with_context(|| format!("install: copy to {}", exe.display())).err());
    if running {
        errs.extend(sys.start_service().context("install: start the service").err());
    }
    join_errors(errs)
}

/// All of `errs` as one error, one per line.
fn join_errors(mut errs: Vec<anyhow::Error>) -> Result<()> {
    match errs.len() {
        0 => Ok(()),
        1 => Err(errs.remove(0)),
        _ => Err(anyhow!(errs.iter().map(|e| format!("{e:#}")).collect::<Vec<_>>().join("\n"))),
    }
}

/// How far [`try_enable`] got, so a failure can be undone.
#[derive(Default)]
struct Enabled {
    saved: bool,
    created: bool,
}

/// Turns permanent access on with `st`: it saves `st` first, makes the
/// turn-off Start menu entry in its language (removing the other language's),
/// then creates the service if it is missing or stops it if it runs (so it
/// loads `st`), and starts it.
pub fn enable_permanent(sys: &dyn System, store: &dyn Store, st: &State) -> Result<()> {
    try_enable(sys, store, st, &mut Enabled::default())
}

fn try_enable(sys: &dyn System, store: &dyn Store, st: &State, done: &mut Enabled) -> Result<()> {
    store.save(st).context("install: save the device state")?;
    done.saved = true;
    turn_off_entry(sys, &st.lang)?;
    match sys.service().context("install: service")? {
        ServiceState::Missing => {
            sys.create_service(&exe_path(sys)).context("install: create the service")?;
            done.created = true;
        }
        ServiceState::Running => sys.stop_service(STOP_TIMEOUT).context("install: stop the service")?,
        ServiceState::Stopped => {}
    }
    sys.start_service().context("install: start the service")
}

/// Makes the turn-off Start menu entry in `lang` and removes the other
/// language's.
fn turn_off_entry(sys: &dyn System, lang: &str) -> Result<()> {
    let lnk = turn_off_shortcut(sys, lang);
    sys.create_shortcut(&lnk, &exe_path(sys), TURN_OFF_ARGS, i18n::t(lang, "turn_off_shortcut"))
        .context("install: turn-off entry")?;
    for other in turn_off_shortcuts(sys).iter().filter(|other| **other != lnk) {
        sys.remove_file(other).context("install: old turn-off entry")?;
    }
    Ok(())
}

/// Puts back what was there before a failed [`try_enable`] that saved its
/// state: the old state with its turn-off entry and its service started again,
/// or no state and no turn-off entry. A service the failed call created is
/// deleted. Best effort: errors are ignored, the caller reports the original
/// one.
fn undo_enable(sys: &dyn System, store: &dyn Store, old: Option<&State>, created: bool) {
    if created {
        let _ = sys.stop_service(STOP_TIMEOUT);
        let _ = sys.delete_service();
    }
    let Some(old) = old else {
        let _ = store.delete();
        for lnk in turn_off_shortcuts(sys) {
            let _ = sys.remove_file(&lnk);
        }
        return;
    };
    let _ = store.save(old);
    let _ = turn_off_entry(sys, &old.lang);
    if !created && matches!(sys.service(), Ok(ServiceState::Stopped)) {
        let _ = sys.start_service();
    }
}

/// The service removing itself when permanent access is turned off or found
/// not set up: it removes the turn-off Start menu entry in both languages and
/// deletes the service (Windows removes it once it has stopped, so the running
/// service may call this). The program and its Start menu entry stay. It goes
/// on after a failed step and returns every error.
pub fn remove_permanent(sys: &dyn System) -> Result<()> {
    let mut errs = Vec::new();
    for lnk in turn_off_shortcuts(sys) {
        errs.extend(sys.remove_file(&lnk).context("turn off: Start menu entry").err());
    }
    errs.extend(sys.delete_service().context("turn off: delete the service").err());
    join_errors(errs)
}

/// Removes everything but the program folder (which on Windows
/// [`finish_uninstall`] removes once this process has ended, see
/// [`NEEDS_FINISH`]; on Linux it goes too) and the activity log: it stops and
/// deletes the service, asks the relay to forget the device (best effort, with
/// `forget`; not without a relay), deletes the device state, the other files
/// in the data folder, the Start menu entries, the firewall rules and the Apps &
/// features entry. It goes on after a failed step and returns every error but
/// those of the firewall.
///
/// `progress` is called after each group, even a failed one.
pub fn uninstall(
    sys: &dyn System,
    store: &dyn Store,
    forget: Option<&Forget>,
    progress: &mut dyn FnMut(UninstallStep),
) -> Result<()> {
    let mut errs = Vec::new();
    let mut check = |what: &str, r: Result<()>| errs.extend(r.with_context(|| format!("uninstall: {what}")).err());

    match sys.service() {
        Err(e) => check("service", Err(e)),
        Ok(ServiceState::Missing) => {}
        Ok(state) => {
            if state == ServiceState::Running {
                check("stop the service", sys.stop_service(STOP_TIMEOUT));
            }
            check("delete the service", sys.delete_service());
        }
    }
    progress(UninstallStep::Service);

    if let (Ok(st), Some(forget)) = (store.load(), forget) {
        if !st.relay_url.is_empty() {
            forget_now(forget, st); // the supporter can still remove the device
        }
    }
    check("delete the device state", store.delete().map_err(Into::into));
    for name in DATA_FILES {
        check(name, store.remove(name).map_err(Into::into));
    }
    progress(UninstallStep::Access);

    for lnk in [vec![main_shortcut(sys)], turn_off_shortcuts(sys)].concat() {
        check("Start menu entry", sys.remove_file(&lnk));
    }
    progress(UninstallStep::Shortcuts);
    // Best effort: without the firewall's service they can't be removed, and a
    // rule for a program that is gone lets nobody in.
    let _ = sys.firewall_remove(firewall::RULE_INSTALLED);
    let _ = sys.firewall_clean();
    check("Apps & features entry", sys.remove_uninstall_entry());
    if sys.layout() == Layout::Linux {
        check("program folder", sys.remove_all(&install_dir(sys)));
    }
    progress(UninstallStep::Entry);
    join_errors(errs)
}

/// Runs `forget` to its end or [`FORGET_TIMEOUT`], best effort. It gets a
/// thread and runtime of its own, so the caller may be on any thread.
fn forget_now(forget: &Forget, st: State) {
    std::thread::scope(|s| {
        let _ = s
            .spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                let result = rt.block_on(async { tokio::time::timeout(FORGET_TIMEOUT, forget(st)).await });
                rt.shutdown_background(); // a stuck name lookup must not hold the uninstall up
                result?
            })
            .join();
    });
}

/// The last step of an uninstall on Windows, run from a copy of the program
/// outside `dir`: it waits (up to 30 s) for the process `wait_pid`, the
/// uninstaller, to end, removes `dir`, which must be the program folder, and
/// has Windows delete this program's own file at the next restart. On Linux
/// there is nothing to finish (see [`NEEDS_FINISH`]): an error.
pub fn finish_uninstall(sys: &dyn System, dir: &str, wait_pid: u32) -> Result<()> {
    if sys.layout() == Layout::Linux {
        bail!("uninstall: there is nothing to finish on Linux");
    }
    let program_dir = sys.program_dir();
    if dir.is_empty() || !same_path(sys.layout(), dir, &program_dir.to_string_lossy()) {
        bail!("uninstall: {dir:?} is not the program folder {}", program_dir.display());
    }
    let mut errs = Vec::new();
    errs.extend(sys.wait_process(wait_pid, FINISH_WAIT).context("uninstall: wait for the uninstaller").err());
    errs.extend(sys.remove_all(Path::new(dir)).with_context(|| format!("uninstall: remove {dir}")).err());
    let own = std::env::current_exe().map_err(Into::into).and_then(|exe| sys.delete_at_reboot(&exe));
    errs.extend(own.context("uninstall: remove this program at the next restart").err());
    join_errors(errs)
}

/// Whether `a` and `b` name the same path, with "." and ".." resolved and
/// without a trailing separator; on Windows also ignoring case.
fn same_path(layout: Layout, a: &str, b: &str) -> bool {
    let clean = |p: &str| {
        let p = match layout {
            Layout::Windows => p.replace('/', "\\").to_lowercase(),
            Layout::Linux => p.to_string(),
        };
        let separator = if layout == Layout::Windows { '\\' } else { '/' };
        let rooted = p.len() - p.trim_start_matches(separator).len();
        let mut parts: Vec<String> = Vec::new();
        for part in p.split(separator) {
            match part {
                "" | "." => {}
                ".." if parts.last().is_some_and(|p| p != ".." && !p.ends_with(':')) => {
                    parts.pop();
                }
                _ => parts.push(part.into()),
            }
        }
        (rooted, parts)
    };
    clean(a) == clean(b)
}

/// The Start menu entry's arguments for `relay` ("" for none) and `lan`. The
/// address is quoted; one with a quote or a control character can't be.
fn shortcut_args(layout: Layout, relay: &str, lan: bool) -> Result<String> {
    let no_lan = if lan { "" } else { "--no-lan" };
    if relay.is_empty() {
        return Ok(no_lan.into());
    }
    if relay.contains(|c: char| c == '"' || c.is_ascii_control()) {
        bail!("install: relay address {relay:?} can't go in the Start menu entry");
    }
    let relay = match layout {
        Layout::Windows => format!("\"{relay}\""),
        Layout::Linux => desktop_quote(relay),
    };
    Ok(format!("--relay {relay} {no_lan}").trim_end().into())
}

/// `arg`, which has no control characters, as one argument in the Exec line of
/// a desktop entry.
fn desktop_quote(arg: &str) -> String {
    // A % would begin a field code, also in quotes.
    let arg = arg.replace('%', "%%");
    if !arg.is_empty() && arg.chars().all(|c| c.is_alphanumeric() || "%+,-./:=@_".contains(c)) {
        return arg;
    }
    // Quoted first as an argument, then as the string that the line is.
    let mut quoted = String::from("\"");
    for c in arg.chars() {
        match c {
            '\\' => quoted += r"\\\\",
            '"' | '`' | '$' => {
                quoted += r"\\";
                quoted.push(c);
            }
            c => quoted.push(c),
        }
    }
    quoted + "\""
}

#[cfg(test)]
mod tests;
