//! `install`, `uninstall` and, on Windows, its hidden last step
//! `finish-uninstall`.

#[cfg(windows)]
use crate::args::FinishUninstall;
use crate::{
    args::{At, Install, Uninstall},
    flow::{confirm_uninstall, failed, finish_after_close, install_failed, Elevator, Wizard},
    setup_window::SetupWindow,
    ui::message,
};
use nh_core::{
    i18n::{t, tf},
    relay_client,
    version::VERSION,
};
#[cfg(windows)]
use nh_platform::install::{finish_uninstall, DataCopy};
use nh_platform::{
    device::{self, FileStore},
    install::{self, exe_path, Forget, InstallStep, System, UninstallStep},
};
use nh_session::{
    host::{relaunch_elevated, start_as_shell_user, Elevation},
    is_elevated,
};
use nh_winui::{DialogIcon, Window};
use std::{env, sync::Arc};

/// Asks a device's relay to drop it, signed with the device's key.
pub fn forget_device() -> Forget {
    Arc::new(|st| {
        Box::pin(async move { Ok(relay_client::forget_device(&st.relay_url, &st.device_id, &st.key).await?) })
    })
}

/// Starts this program again with administrator rights and `args` (one
/// prompt). Returns this copy's exit code.
pub fn elevate(lang: &str, args: &[String]) -> i32 {
    match relaunch_elevated(args) {
        Ok(Elevation::Started) => return 0, // it goes on there
        Ok(Elevation::Declined) => {
            message(&format!("{}\n\n{}", t(lang, "admin_needed"), t(lang, "admin_retry")), DialogIcon::Warning);
        }
        Err(e) => message(&relaunch_error(lang, &e), DialogIcon::Error),
    }
    1
}

/// Why there are no administrator rights. On Linux something can often be done
/// about it (another user, a missing program), so it says what failed.
pub fn relaunch_error(lang: &str, e: &std::io::Error) -> String {
    if cfg!(windows) {
        t(lang, "error_generic").into()
    } else {
        tf(lang, "error", &[e])
    }
}

/// `args` after the name of their subcommand.
fn with_command(command: &str, args: &[String]) -> Vec<String> {
    [&[command.to_string()], args].concat()
}

/// Makes the setup window on this thread; `None`, once the helpee was told,
/// if that fails.
pub fn window(lang: &str, caption: &str, at: Option<At>) -> Option<(SetupWindow, Window)> {
    let made = SetupWindow::open(lang, VERSION, at, caption);
    if made.is_err() {
        message(t(lang, "error_generic"), DialogIcon::Error);
    }
    made.ok()
}

/// Whether this program is the installed one, or a copy with the same
/// content.
pub fn is_installed_copy() -> bool {
    let sys = install::system();
    env::current_exe().is_ok_and(|exe| sys.same_file(&exe, &exe_path(&*sys)).unwrap_or(false))
}

fn install_program(
    sys: &dyn System,
    relay: &str,
    lan: bool,
    progress: &mut dyn FnMut(InstallStep),
) -> anyhow::Result<()> {
    let this_exe = env::current_exe()?;
    // Not while permanent access is set up, which installs the program too.
    let busy = install::setup_lock();
    let _busy = busy.blocking_lock();
    // Without its firewall rule the program is installed all the same: the
    // relay works, and a one-time session adds a rule of its own.
    let _ = install::install(sys, &this_exe, VERSION, relay, lan, progress)?.firewall_error;
    Ok(())
}

/// The install pages in `window`, not started yet. This process must have
/// administrator rights.
pub fn install_wizard(window: &SetupWindow, relay: &str, lan: bool, lang: &str) -> Arc<Wizard> {
    let sys = install::system();
    let exe = exe_path(&*sys);
    let mut args = if relay.is_empty() { vec![] } else { vec!["--relay".to_string(), relay.into()] };
    if !lan {
        args.push("--no-lan".into());
    }
    let relay = relay.to_string();
    Wizard::install(
        window.clone(),
        lang,
        move |progress| install_program(&*sys, &relay, lan, progress),
        move || drop(start_as_shell_user(&exe, &args)),
    )
}

/// `helper install`: Program Files, Start menu, Apps & features (on Linux
/// /opt, the program menu). The relay and --no-lan go into the Start menu entry. With `--wizard` (from the start
/// screen) it shows the pages, without it a dialog at the end.
pub fn install(o: Install, args: &[String]) -> i32 {
    if !is_elevated() {
        return elevate(o.lang, &with_command("install", args));
    }
    if o.wizard {
        let Some((window, w)) = window(o.lang, t(o.lang, "inst_title"), o.at) else { return 1 };
        let wizard = install_wizard(&window, &o.relay, o.lan, o.lang);
        wizard.start();
        w.run();
        return i32::from(!wizard.ok());
    }
    match install_program(&*install::system(), &o.relay, o.lan, &mut |_| ()) {
        Ok(()) => {
            message(t(o.lang, "installed"), DialogIcon::Info);
            0
        }
        Err(e) => {
            message(&install_failed(o.lang, &e), DialogIcon::Error);
            1
        }
    }
}

/// `helper uninstall` (also from Apps & features, or the program menu).
/// Without administrator rights it asks the helpee and then starts `uninstall
/// --wizard` with them, which removes the service, permanent access and the
/// entries, then hands over to a copy of itself that removes the program folder
/// once this process has ended (on Windows a running program can't delete its
/// own file). With them but without `--wizard` (a script, a terminal, UAC off)
/// it removes everything, and the last step ends with a dialog. `args` are the
/// ones `o` was read from.
pub fn uninstall(o: Uninstall, args: &[String]) -> i32 {
    let lang = o.lang;
    if !is_elevated() {
        // On Linux without a screen (or a font) the terminal asks for the password.
        #[cfg(not(windows))]
        if !nh_winui::has_display() || !nh_winui::has_font() {
            return elevate(lang, &with_command("uninstall", args));
        }
        #[cfg(windows)]
        let _ = args;
        let Some((window, w)) = window(lang, crate::ui::TITLE, o.at) else { return 1 };
        confirm_uninstall(&Elevator::new(window, lang, Arc::new(relaunch_elevated)));
        w.run();
        return 0;
    }
    let sys = install::system();
    let remove = {
        let sys = sys.clone();
        move |progress: &mut dyn FnMut(UninstallStep)| {
            install::uninstall(&*sys, &FileStore::new(), Some(&forget_device()), progress)
        }
    };
    let fail = |e| message(&failed(lang, &e), DialogIcon::Error);
    if o.wizard {
        let Some((window, w)) = window(lang, t(lang, "uninst_title"), o.at) else { return 1 };
        let wizard = Wizard::uninstall(window, lang, &device::data_dir().display().to_string(), remove);
        wizard.start();
        return finish_after_close(&wizard, || w.run(), || start_finish(&*sys, lang, true), fail);
    }
    match remove(&mut |_| ()).and_then(|()| start_finish(&*sys, lang, false)) {
        Ok(()) => {
            if !install::NEEDS_FINISH {
                uninstalled(lang);
            }
            0
        }
        Err(e) => {
            fail(e);
            1
        }
    }
}

/// Copies this program into the data folder and starts the copy with
/// finish-uninstall. It runs with administrator rights, so its path must have
/// no part a user can write or swap (not %TEMP%, which the user's environment
/// names): the copy is written in the protected data folder and held, checked,
/// until it has started. finish-uninstall has it deleted at the next restart.
#[cfg(windows)]
fn start_finish(sys: &dyn System, lang: &str, quiet: bool) -> anyhow::Result<()> {
    use std::{fs, process::Command};
    let name = format!("uninstall-{:08x}.exe", rand::random::<u32>());
    let copy = DataCopy::new().place(&env::current_exe()?, &name)?;
    let path = copy.path().to_path_buf();
    let mut cmd = Command::new(&path);
    cmd.args(FinishUninstall::args(&sys.program_dir().display().to_string(), std::process::id(), lang, quiet));
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir); // not the program folder, which it deletes
    }
    let started = cmd.spawn();
    drop(copy);
    if let Err(e) = started {
        let _ = fs::remove_file(&path);
        return Err(e.into());
    }
    Ok(())
}

/// On Linux the program folder is gone already.
#[cfg(not(windows))]
fn start_finish(_sys: &dyn System, _lang: &str, _quiet: bool) -> anyhow::Result<()> {
    Ok(())
}

/// Says that all is removed.
fn uninstalled(lang: &str) {
    message(&tf(lang, "uninstalled", &[&device::data_dir().display()]), DialogIcon::Info);
}

/// The hidden last step of an uninstall. Without `--quiet` it ends with a
/// dialog.
#[cfg(windows)]
pub fn finish(o: FinishUninstall) -> i32 {
    if let Err(e) = finish_uninstall(&*install::windows(), &o.dir, o.wait) {
        message(&failed(o.lang, &e), DialogIcon::Error);
        return 1;
    }
    if !o.quiet {
        uninstalled(o.lang);
    }
    0
}
