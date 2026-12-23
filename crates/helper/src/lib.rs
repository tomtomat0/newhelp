//! The helper (helper.exe on Windows): NewHelp's program on the PC that gets help. One file has every
//! role:
//!
//! - without a subcommand, the one-time helper: a code to read out and a
//!   session with whoever proves they know it ([`one_time`]);
//! - `install`, `uninstall`, and on Windows `finish-uninstall` ([`setup`]);
//! - `service` and `agent`, permanent access ([`roles`]);
//! - `update-watch`, the watchdog of an update ([`update`]);
//! - `version`, the self-test of a downloaded update;
//! - on Linux, `elevated` before the arguments of a copy with root's rights,
//!   and `capture`, a screenshot taken for it as the user.

pub mod args;
pub mod console;

pub mod agent_ui;
mod code_window;
mod eventlog;
mod flow;
mod one_time;
mod roles;
mod setup;
mod setup_window;
#[cfg(test)]
mod shots;
mod ui;
mod update;

/// Runs the role the command line names and returns the exit code: 2 for a bad
/// command line. Call it first thing in main.
pub fn run() -> i32 {
    #[cfg(windows)]
    use args::FinishUninstall;
    use args::{Agent, Install, OneTime, Uninstall};

    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    // While there is one thread.
    #[cfg(not(windows))]
    let args = nh_session::host::adopt_elevated(args);
    if let [role] = &args[..] {
        match role.as_str() {
            "service" => return roles::service(),
            "update-watch" => return update::watch(),
            "version" => {
                // It runs: that is the test. On Windows it has no console.
                #[cfg(not(windows))]
                println!("{}", nh_core::version::VERSION);
                return 0;
            }
            #[cfg(not(windows))]
            "capture" => return nh_session::screen::capture_role(),
            _ => {}
        }
    }
    #[cfg(not(windows))]
    if let Some(user) = nh_session::host::desktop_user() {
        nh_winui::set_display_user(user.uid, user.gid);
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
                ui::usage(&text);
                2
            }
        }
    }
    match args.split_first().map(|(role, rest)| (role.as_str(), rest)) {
        Some(("install", rest)) => start(Install::parse(rest), |o| o.lang, |o| setup::install(o, rest)),
        Some(("uninstall", rest)) => start(Uninstall::parse(rest), |o| o.lang, |o| setup::uninstall(o, rest)),
        #[cfg(windows)]
        Some(("finish-uninstall", rest)) => start(FinishUninstall::parse(rest), |o| o.lang, setup::finish),
        Some(("agent", rest)) => start(Agent::parse(rest), |o| o.lang, roles::agent),
        _ => start(OneTime::parse(&args), |o| o.lang, |o| one_time::run(o, &args)),
    }
}
