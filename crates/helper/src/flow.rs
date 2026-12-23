//! What happens in the setup window: the start screen, the confirmation of
//! installing and removing, and the pages while that runs.
//!
//! Without administrator rights a choice starts this program again with them;
//! that copy goes on where this one stopped.

use crate::{
    args::{install_wizard_args, started_args, uninstall_wizard_args, At},
    setup::relaunch_error,
    setup_window::{Act, SetupWindow},
};
use nh_core::i18n::{t, tf};
use nh_platform::install::{InstallStep, UninstallStep};
use nh_session::host::Elevation;
use nh_winui::StepState;
use std::{
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
};

/// Starts this program again with administrator rights and these arguments
/// (one prompt): [`nh_session::host::relaunch_elevated`].
pub type Relaunch = Arc<dyn Fn(&[String]) -> io::Result<Elevation> + Send + Sync>;

/// Relaunches with administrator rights from the setup window. The prompt
/// waits on a thread of its own, so the window stays alive.
pub struct Elevator {
    pub window: SetupWindow,
    pub lang: String,
    pub relaunch: Relaunch,
    /// A prompt is open.
    pub busy: AtomicBool,
}

impl Elevator {
    pub fn new(window: SetupWindow, lang: &str, relaunch: Relaunch) -> Arc<Elevator> {
        Arc::new(Elevator { window, lang: lang.into(), relaunch, busy: AtomicBool::new(false) })
    }

    /// Relaunches with the arguments `args` makes for the window's position.
    /// The window then goes; if the prompt was declined or failed, it stays
    /// and says so, and the next click asks again.
    fn relaunch(self: &Arc<Self>, args: impl FnOnce(At) -> Vec<String>) {
        if self.busy.swap(true, SeqCst) {
            return;
        }
        let args = args(self.window.position());
        let e = self.clone();
        thread::spawn(move || {
            let result = (e.relaunch)(&args);
            e.busy.store(false, SeqCst);
            match result {
                Ok(Elevation::Started) => e.window.destroy(),
                Ok(Elevation::Declined) => e.window.show_notice(t(&e.lang, "admin_needed")),
                Err(why) => e.window.show_notice(relaunch_error(&e.lang, &why)),
            }
        });
    }
}

/// The start screen: "Get help now" and "Install on this PC".
pub struct StartFlow {
    pub elevator: Arc<Elevator>,
    /// This process's arguments.
    pub args: Vec<String>,
    pub relay: String,
    /// Not started with `--no-lan`.
    pub lan: bool,
    /// The built-in relay.
    pub builtin: &'static str,
    pub program_dir: PathBuf,
    /// This is the installed program: there is nothing to install.
    pub installed: bool,
    /// Runs the install pages in this window. It is there if this process has
    /// administrator rights already; then nothing is relaunched: Help closes
    /// the window and leaves the code window to the caller (`help_at`).
    pub install_here: Option<Act>,
    /// Where the window was when the helpee chose Help.
    pub help_at: Mutex<Option<At>>,
}

impl StartFlow {
    /// Shows the start screen.
    pub fn start(self: &Arc<Self>) {
        let on_help = self.act(StartFlow::on_help);
        let on_install = (!self.installed).then(|| self.act(StartFlow::confirm_install));
        self.window().show_start(on_help, on_install);
    }

    fn act(self: &Arc<Self>, f: fn(&Arc<Self>)) -> Act {
        let flow = self.clone();
        Arc::new(move || f(&flow))
    }

    fn window(&self) -> &SetupWindow {
        &self.elevator.window
    }

    fn on_help(self: &Arc<Self>) {
        if self.install_here.is_some() {
            *self.help_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.window().position());
            return self.window().destroy();
        }
        self.elevator.relaunch(|at| started_args(&self.args, at));
    }

    fn confirm_install(self: &Arc<Self>) {
        let dir = self.program_dir.display().to_string();
        self.window().show_install_confirm(&dir, self.act(StartFlow::on_install), self.act(StartFlow::start));
    }

    fn on_install(self: &Arc<Self>) {
        match &self.install_here {
            Some(install) => install(),
            None => self
                .elevator
                .relaunch(|at| install_wizard_args(&self.relay, self.builtin, self.lan, &self.elevator.lang, at)),
        }
    }
}

/// Uninstalling without administrator rights: asks, then starts the wizard
/// with them. Cancel closes the window.
pub fn confirm_uninstall(e: &Arc<Elevator>) {
    let (remove, window) = (e.clone(), e.window.clone());
    e.window.show_uninstall_confirm(
        Arc::new(move || remove.relaunch(|at| uninstall_wizard_args(&remove.lang, at))),
        Arc::new(move || window.destroy()),
    );
}

/// Work that calls its argument with the number of each finished step.
pub type Work = Box<dyn Fn(&mut dyn FnMut(usize)) -> anyhow::Result<()> + Send + Sync>;

/// A progress page that runs work and ends in a page saying it is done or has
/// failed.
pub struct Wizard {
    window: SetupWindow,
    running: String,
    steps: Vec<String>,
    work: Work,
    done: (String, String),
    /// The done page's extra button.
    primary: Option<(String, Act)>,
    failed: String,
    fail_text: Box<dyn Fn(&anyhow::Error) -> String + Send + Sync>,
    ok: AtomicBool,
}

impl Wizard {
    /// Whether the last run succeeded.
    pub fn ok(&self) -> bool {
        self.ok.load(SeqCst)
    }

    /// Shows the progress page and runs the work on a thread of its own; Try
    /// again on the failed page does it again.
    pub fn start(self: &Arc<Self>) {
        self.ok.store(false, SeqCst);
        self.window.show_progress(&self.running, &self.steps);
        self.window.set_step(0, StepState::Running);
        let w = self.clone();
        thread::spawn(move || {
            let mut running = 0;
            let result = (w.work)(&mut |done| {
                w.window.set_step(done, StepState::Done);
                running = done + 1;
                w.window.set_step(running, StepState::Running);
            });
            if let Err(e) = result {
                w.window.set_step(running, StepState::Failed);
                let again = w.clone();
                return w.window.show_failed(&w.failed, &(w.fail_text)(&e), Arc::new(move || again.start()));
            }
            w.ok.store(true, SeqCst);
            w.window.show_done(&w.done.0, &w.done.1, w.primary.clone());
        });
    }

    /// The install pages. `run` installs and reports its steps; `open` starts
    /// the installed program.
    pub fn install(
        window: SetupWindow,
        lang: &str,
        run: impl Fn(&mut dyn FnMut(InstallStep)) -> anyhow::Result<()> + Send + Sync + 'static,
        open: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Wizard> {
        let text = |key| t(lang, key).to_string();
        let (open, opened, w) = (Arc::new(open), AtomicBool::new(false), window.clone());
        // A double click starts the program once. That takes a moment, so it
        // has its own thread. If it fails, the window just closes: its text
        // says where to find the program.
        let on_open = Arc::new(move || {
            if !opened.swap(true, SeqCst) {
                let (open, w) = (open.clone(), w.clone());
                thread::spawn(move || {
                    open();
                    w.destroy();
                });
            }
        });
        let fail_lang = lang.to_string();
        Arc::new(Wizard {
            window,
            running: text("inst_running"),
            steps: ["inst_step_copy", "inst_step_shortcut", "inst_step_entry"].map(text).to_vec(),
            work: Box::new(move |progress| run(&mut |step| progress(step as usize))),
            done: (text("inst_done_title"), text("installed")),
            primary: Some((text("open_app"), on_open)),
            failed: text("inst_failed_title"),
            fail_text: Box::new(move |e| install_failed(&fail_lang, e)),
            ok: AtomicBool::new(false),
        })
    }

    /// The uninstall pages. `run` does the whole removal but for the program
    /// folder, which goes once this process has ended (see
    /// [`finish_after_close`]); the activity log stays in `data_dir`.
    pub fn uninstall(
        window: SetupWindow,
        lang: &str,
        data_dir: &str,
        run: impl Fn(&mut dyn FnMut(UninstallStep)) -> anyhow::Result<()> + Send + Sync + 'static,
    ) -> Arc<Wizard> {
        let text = |key| t(lang, key).to_string();
        let fail_lang = lang.to_string();
        Arc::new(Wizard {
            window,
            running: text("uninst_running"),
            steps: ["uninst_step_service", "uninst_step_access", "uninst_step_shortcuts", "uninst_step_entry"]
                .map(text)
                .to_vec(),
            work: Box::new(move |progress| run(&mut |step| progress(step as usize))),
            done: (text("uninst_done_title"), tf(lang, "uninstalled", &[&data_dir])),
            primary: None,
            failed: text("uninst_failed_title"),
            fail_text: Box::new(move |e| failed(&fail_lang, e)),
            ok: AtomicBool::new(false),
        })
    }
}

/// "NewHelp could not be installed: …".
pub fn install_failed(lang: &str, e: &anyhow::Error) -> String {
    tf(lang, "install_failed", &[&format!("{e:#}")])
}

/// "Something went wrong: …".
pub fn failed(lang: &str, e: &anyhow::Error) -> String {
    tf(lang, "error", &[&format!("{e:#}")])
}

/// Runs `window`, the wizard window's message loop. Only once it has returned
/// (the window is closed), and only if the removal succeeded, it calls
/// `finish`, which hands the program folder's removal to a copy of this
/// program: that waits for this process to end, so it must not start while the
/// done page is still open. `fail` reports an error of `finish`. Returns the
/// exit code.
pub fn finish_after_close(
    wizard: &Wizard,
    window: impl FnOnce(),
    finish: impl FnOnce() -> anyhow::Result<()>,
    fail: impl FnOnce(anyhow::Error),
) -> i32 {
    window();
    if !wizard.ok() {
        return 1;
    }
    match finish() {
        Ok(()) => 0,
        Err(e) => {
            fail(e);
            1
        }
    }
}

#[cfg(test)]
mod tests;
