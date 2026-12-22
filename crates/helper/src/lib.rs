//! helper.exe: NewHelp's program on the PC that gets help. One file has every
//! role:
//!
//! - without a subcommand, the one-time helper: a code to read out and a
//!   session with whoever proves they know it ([`one_time`]);
//! - `install`, `uninstall`, `finish-uninstall` ([`setup`]);
//! - `service` and `agent`, permanent access ([`roles`]);
//! - `update-watch`, the watchdog of an update ([`update`]);
//! - `version`, the self-test of a downloaded update.

pub mod args;
pub mod console;

#[cfg(windows)]
pub mod agent_ui;
#[cfg(windows)]
mod code_window;
#[cfg(windows)]
mod eventlog;
#[cfg(windows)]
mod flow;
#[cfg(windows)]
mod one_time;
#[cfg(windows)]
mod roles;
#[cfg(windows)]
mod setup;
#[cfg(windows)]
mod setup_window;
#[cfg(all(test, windows))]
mod shots;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod update;

/// Runs the role the command line names and returns the exit code: 2 for a bad
/// command line.
#[cfg(windows)]
pub fn run() -> i32 {
    use args::{Agent, FinishUninstall, Install, OneTime, Uninstall};
    use nh_winui::DialogIcon;

    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if let [role] = &args[..] {
        match role.as_str() {
            "service" => return roles::service(),
            "update-watch" => return update::watch(),
            "version" => return 0, // it runs: that is the test
            _ => {}
        }
    }
    nh_winui::init_dpi();
    /// Runs `role` in the language its arguments name, or shows what is wrong
    /// with them.
    fn start<T>(parsed: Result<T, String>, lang: impl Fn(&T) -> &'static str, role: impl FnOnce(T) -> i32) -> i32 {
        match parsed {
            Ok(parsed) => {
                nh_winui::set_language(lang(&parsed));
                role(parsed)
            }
            Err(text) => {
                ui::message(&text, DialogIcon::Error);
                2
            }
        }
    }
    match args.split_first().map(|(role, rest)| (role.as_str(), rest)) {
        Some(("install", rest)) => start(Install::parse(rest), |o| o.lang, |o| setup::install(o, rest)),
        Some(("uninstall", rest)) => start(Uninstall::parse(rest), |o| o.lang, setup::uninstall),
        Some(("finish-uninstall", rest)) => start(FinishUninstall::parse(rest), |o| o.lang, setup::finish),
        Some(("agent", rest)) => start(Agent::parse(rest), |o| o.lang, roles::agent),
        _ => start(OneTime::parse(&args), |o| o.lang, |o| one_time::run(o, &args)),
    }
}

/// The helper is a Windows program.
#[cfg(not(windows))]
pub fn run() -> i32 {
    eprintln!("helper runs only on Windows");
    2
}
