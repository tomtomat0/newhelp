//! The one-time helper: the start screen, then a code and the session with
//! whoever proves they know it, in the window or the console.

use crate::{
    args::OneTime,
    code_window::CodeWindow,
    console::{self, ConsoleUi},
    flow::{Elevator, StartFlow, Wizard},
    setup,
    ui::{message, TITLE},
    update,
};
use nh_core::{
    i18n::t,
    lan,
    version::{DEFAULT_RELAY, VERSION},
    CancellationToken,
};
use nh_platform::{
    device::{self, FileLock, FileStore, Store},
    firewall,
    install::{self, PairDeps},
};
use nh_session::{
    host::{relaunch_elevated, Elevation},
    host_info, is_elevated, run_client, screen, session_lock, system_info,
    text::busy_name,
    ActivityLog, CancelReason, ClientError, ClientOpts, Deps, LogFn, PairFn, ScriptClassifier, ScriptExecutor,
    ServeError, Ui, WaitRetryFn,
};
use nh_winui::DialogIcon;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
#[cfg(not(windows))]
use tokio::signal::unix as signals;
#[cfg(windows)]
use tokio::signal::windows as signals;
use tokio::{runtime::Runtime, task::spawn_blocking, time::timeout};

/// The most each of a command's stdout and stderr may be.
pub const MAX_OUTPUT: usize = 1 << 20;
/// How long closing the window waits for the session to tell the supporter
/// that it has ended.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// The same when Windows shuts down: it gives a program some 5 seconds for
/// everything.
const SESSION_END_WAIT: Duration = Duration::from_secs(2);
/// How long the end of the program waits for the setup of permanent access,
/// which the helpee has allowed, to finish or be undone.
const SETUP_WAIT: Duration = Duration::from_secs(60);
/// How long the end of the program waits for the activity log's last lines.
pub const LOG_CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How long a code waits for the firewall to be changed.
const FIREWALL_WAIT: Duration = Duration::from_secs(10);

const NO_RELAY: &str = "This program has no relay address built in, and --no-lan switches the local network off. Start it with --relay URL.
Dieses Programm enthält keine Relay-Adresse, und --no-lan schaltet das lokale Netzwerk aus. Starten Sie es mit --relay URL.";

/// Runs the one-time helper. `args` are this process's arguments, which `o`
/// was read from. Returns the exit code.
pub fn run(o: OneTime, args: &[String]) -> i32 {
    if o.console {
        return run_console(o, args);
    }
    #[cfg(not(windows))]
    if !nh_winui::has_display() || !nh_winui::has_font() {
        // No screen a window can be shown on, for instance through SSH, or nothing to
        // write in it with.
        let args = [args, &["--console".into()]].concat();
        return run_console(OneTime { console: true, ..o }, &args);
    }
    run_window(o, args)
}

fn run_window(o: OneTime, args: &[String]) -> i32 {
    if o.relay.is_empty() && !o.lan {
        message(NO_RELAY, DialogIcon::Error);
        return 2;
    }
    if !o.no_admin && !o.started {
        // The start screen comes first. Without administrator rights "Get help
        // now" asks for them and starts a copy with --started; with them (UAC
        // off, or Run as administrator) it goes on here.
        return run_start(o, args);
    }
    if !o.no_admin && !is_elevated() {
        return setup::elevate(o.lang, args); // --started without rights
    }
    show_code(o)
}

/// The start screen.
fn run_start(o: OneTime, args: &[String]) -> i32 {
    let Some((window, w)) = setup::window(o.lang, TITLE, o.at) else { return 1 };
    let wizard: Arc<OnceLock<Arc<Wizard>>> = Arc::default(); // the installation here, if chosen
    let install_here = is_elevated().then(|| {
        let (wizard, window, relay) = (wizard.clone(), window.clone(), o.relay.clone());
        Arc::new(move || wizard.get_or_init(|| setup::install_wizard(&window, &relay, o.lan, o.lang)).start())
            as crate::setup_window::Act
    });
    let flow = Arc::new(StartFlow {
        elevator: Elevator::new(window, o.lang, Arc::new(relaunch_elevated)),
        args: args.to_vec(),
        relay: o.relay.clone(),
        lan: o.lan,
        builtin: DEFAULT_RELAY,
        program_dir: install::system().program_dir(),
        installed: setup::is_installed_copy(),
        install_here,
        help_at: Mutex::new(None),
    });
    flow.start();
    w.run();
    let help_at = *flow.help_at.lock().unwrap_or_else(|e| e.into_inner());
    if help_at.is_some() {
        return show_code(OneTime { at: help_at, ..o });
    }
    i32::from(wizard.get().is_some_and(|w| !w.ok()))
}

/// The code window and the session.
fn show_code(o: OneTime) -> i32 {
    let opened = Runtime::new().and_then(|rt| Ok((rt, CodeWindow::open(o.lang, o.no_admin, o.at)?)));
    let Ok((rt, (ui, w))) = opened else {
        message(t(o.lang, "error_generic"), DialogIcon::Error);
        return 1;
    };
    let firewall = Arc::new(Firewall::new(&o));
    let log = Log::open(o.lang);
    let retry = ui.clone();
    let mut d =
        deps(Arc::new(ui.clone()), o.lang, log.sink(), move |ui| Box::pin(async move { ui.wait_retry().await }), retry);
    if !o.no_admin {
        // One session per PC; permanent access can be set up only with
        // administrator rights.
        d.lock = Some(lock());
        d.pair = pair(&o, &ui);
    }
    let (cancel, over) = (CancelReason::new(), CancellationToken::new());
    w.set_on_session_end({
        let (cancel, over, firewall, log) = (cancel.clone(), over.clone(), firewall.clone(), log.clone());
        let rt = rt.handle().clone();
        move || {
            cancel.cancel(); // the supporter is told
            let _ = rt.block_on(async { timeout(SESSION_END_WAIT, over.cancelled()).await });
            firewall.close();
            log.close();
        }
    });
    let client = {
        let (ui, cancel, firewall, opts) = (ui.clone(), cancel.clone(), firewall.clone(), client_opts(&o));
        rt.spawn(async move {
            let over = over.drop_guard();
            firewall.open().await;
            // A session refused because the PC is busy ends the run too (the
            // window says who is connected): no new code.
            let result = run_client(&cancel, opts, d, |code, reach| ui.show_code(code, reach)).await;
            drop(over);
            if !cancel.is_cancelled() {
                ui.finished(result); // the window stays until the helpee closes it
            }
            // Not only then: nothing listens any more.
            let _ = spawn_blocking(move || firewall.close()).await;
        })
    };
    // End session, Close or closing the window ends the session: the supporter
    // is told, then the window goes.
    rt.spawn({
        let (ui, cancel) = (ui.clone(), cancel.clone());
        async move {
            ui.done().cancelled().await;
            cancel.cancel();
            let _ = timeout(CLOSE_WAIT, client).await;
            ui.destroy();
        }
    });
    // The PC shuts down, or the user logs off.
    #[cfg(not(windows))]
    rt.spawn({
        let done = ui.done().clone();
        async move {
            interrupted().await;
            done.cancel();
        }
    });
    ui.status("connecting");
    w.run();

    cancel.cancel();
    let _ = rt.block_on(async { timeout(SETUP_WAIT, install::setup_lock().lock_owned()).await });
    firewall.close();
    if !o.no_admin {
        update::on_close(&rt, o.lang, log.sink());
    }
    log.close();
    rt.shutdown_background();
    0
}

/// The session's collaborators for `ui`. After several failed handshakes no
/// new code is shown until `wait_retry`, which gets `retry`, returns.
fn deps<R: Clone + Send + Sync + 'static>(
    ui: Arc<dyn Ui>,
    lang: &str,
    log: Option<LogFn>,
    wait_retry: fn(R) -> futures_util::future::BoxFuture<'static, anyhow::Result<()>>,
    retry: R,
) -> Deps {
    let exec = Arc::new(ScriptExecutor::new(MAX_OUTPUT));
    let mut d = Deps::new(ui, exec.clone(), Arc::new(ScriptClassifier::new()), host_info(lang));
    d.capture = Some(screen::capture_fn(screen::MAX_SHOT));
    d.system_info = Some(system_info(exec));
    d.log = log;
    d.wait_retry = Some(Arc::new(move || wait_retry(retry.clone())) as WaitRetryFn);
    d
}

fn client_opts(o: &OneTime) -> ClientOpts {
    ClientOpts { relay_url: o.relay.clone(), lan: o.lan, lan_port: lan::port() }
}

fn lock() -> nh_session::LockFn {
    session_lock(Arc::new(FileLock::new()), || FileStore::new().load())
}

/// Sets up permanent access for a supporter's request, asking in the window.
/// The device connects to the relay this helper uses. `None` if this program's
/// own file can't be told: it is what gets installed.
fn pair(o: &OneTime, ui: &CodeWindow) -> Option<PairFn> {
    let ui = ui.clone();
    let d = Arc::new(PairDeps {
        sys: install::system(),
        store: Arc::new(FileStore::new()),
        this_exe: std::env::current_exe().ok()?,
        version: VERSION.into(),
        relay_url: o.relay.clone(),
        lan: o.lan,
        lang: o.lang.into(),
        ask: Arc::new(move |q| {
            let ui = ui.clone();
            Box::pin(async move { ui.ask_permanent(q).await })
        }),
        forget: Some(setup::forget_device()),
        now: chrono::Utc::now,
        log: None,
        busy: install::setup_lock(),
    });
    Some(Arc::new(move |cancel, supporter, request| {
        let d = d.clone();
        Box::pin(async move { install::pair(&cancel, &d, &supporter.name, supporter.verified, &request).await })
    }))
}

/// Lets the local network reach this program while it shows a code or serves a
/// session, with a rule of this process: another helper may run too. Without
/// administrator rights nothing is changed: Windows may then ask the user, or
/// block it; Linux may block it.
struct Firewall {
    elevated: bool,
    exe: Option<PathBuf>,
    rule: String,
    state: Mutex<FirewallState>,
}

#[derive(Default)]
struct FirewallState {
    /// The rule may be there.
    open: bool,
    closed: bool,
}

impl Firewall {
    fn new(o: &OneTime) -> Firewall {
        let elevated = is_elevated();
        let exe = if o.lan && elevated { std::env::current_exe().ok() } else { None };
        Firewall { elevated, exe, rule: firewall::one_time_rule(), state: Mutex::default() }
    }

    /// Adds the rule, and removes those of helpers that could not do it
    /// themselves. Without it the relay may still work, and the local network
    /// too if Windows lets it.
    async fn open(self: &Arc<Self>) {
        let firewall = self.clone();
        let added = spawn_blocking(move || {
            let mut state = firewall.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            if let Some(exe) = &firewall.exe {
                state.open = true;
                let _ = firewall::allow(&firewall.rule, exe);
            }
            if firewall.elevated {
                let _ = firewall::remove_leftovers();
            }
        });
        let _ = timeout(FIREWALL_WAIT, added).await;
    }

    /// Removes the rule, once and for all.
    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        if std::mem::take(&mut state.open) {
            // What is left is removed by the next run or an uninstall.
            let _ = firewall::remove(&self.rule);
        }
    }
}

impl Drop for Firewall {
    fn drop(&mut self) {
        self.close();
    }
}

/// The helpee's own record of what was done, activity.log in the data folder.
/// It is kept only with administrator rights: the folder and its files must be
/// owned by Administrators, so that a user can't redirect what the helper
/// writes with them.
#[derive(Clone)]
struct Log(Option<Arc<ActivityLog>>);

impl Log {
    fn open(lang: &str) -> Log {
        Log(is_elevated().then(|| Arc::new(ActivityLog::new(device::data_dir(), lang))))
    }

    fn sink(&self) -> Option<LogFn> {
        let log = self.0.clone()?;
        Some(Arc::new(move |line| log.add(line)))
    }

    /// Writes the last lines, which would be lost otherwise.
    fn close(&self) {
        if let Some(log) = &self.0 {
            log.close(LOG_CLOSE_WAIT);
        }
    }
}

/// The console instead of the window.
fn run_console(o: OneTime, args: &[String]) -> i32 {
    let (Ok((ui, _restore)), Ok(rt)) = (console::open(o.lang), Runtime::new()) else {
        #[cfg(not(windows))]
        eprintln!("NewHelp: neither a desktop nor a terminal / weder Desktop noch Terminal");
        return 1;
    };
    let ui = Arc::new(ui);
    let code = rt.block_on(console_session(&o, args, &ui));
    rt.shutdown_background(); // a read may wait for ever
    code
}

async fn console_session(o: &OneTime, args: &[String], ui: &Arc<ConsoleUi>) -> i32 {
    if o.relay.is_empty() && !o.lan {
        ui.line(NO_RELAY);
        ui.wait_enter().await;
        return 2;
    }
    if !o.no_admin && !is_elevated() {
        ui.say("admin_needed", &[]);
        match relaunch_elevated(args) {
            Ok(Elevation::Started) => return 0, // it has its own console
            Ok(Elevation::Declined) => {}
            Err(e) => ui.say("error", &[&e]),
        }
        if cfg!(not(windows)) {
            return 1; // the terminal stays open
        }
        ui.wait_enter().await;
        return 1;
    }

    // Ctrl+C and closing the console cancel the session, so the supporter is
    // told that it has ended. Windows waits for this process meanwhile.
    let cancel = CancelReason::new();
    let interrupted = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            interrupted().await;
            cancel.cancel();
        }
    });
    let firewall = Arc::new(Firewall::new(o));
    let log = Log::open(o.lang);
    let mut d = deps(ui.clone(), o.lang, log.sink(), |ui| Box::pin(async move { ui.wait_retry().await }), ui.clone());
    if !o.no_admin {
        d.lock = Some(lock());
    }
    ui.say("connecting", &[]);
    firewall.open().await;
    let result = run_client(&cancel, client_opts(o), d, |code, reach| ui.show_code(code, reach)).await;
    // Before anything waits for the helpee: from now on closing the console
    // ends the process at once.
    let end = spawn_blocking(move || {
        firewall.close();
        log.close();
    });
    let _ = end.await;
    if cancel.is_cancelled() {
        return 0; // the helpee closed the console
    }
    interrupted.abort();
    tokio::spawn(async {
        self::interrupted().await;
        std::process::exit(0);
    });

    let code = match &result {
        Ok(()) => 0,
        Err(ClientError::Serve(ServeError::Denied)) => {
            ui.say("denied", &[]);
            0
        }
        Err(ClientError::Serve(e @ ServeError::PcBusy { .. })) => {
            ui.say("busy_permanent", &[&busy_name(o.lang, e)]);
            1
        }
        Err(e) => {
            if !ui.has_ended() {
                ui.say("error", &[e]);
            }
            1
        }
    };
    ui.wait_enter().await;
    code
}

/// Waits for Ctrl+C, Ctrl+Break, or the console being closed (also by logging
/// off); on Linux for the signals of the same.
async fn interrupted() {
    macro_rules! wait {
        ($($signal:ident),*) => {
            tokio::select! { $(_ = async {
                #[cfg(windows)]
                let signal = signals::$signal();
                #[cfg(not(windows))]
                let signal = signals::signal(signals::SignalKind::$signal());
                match signal {
                    Ok(mut s) => drop(s.recv().await),
                    Err(_) => std::future::pending().await,
                }
            } => {})* }
        };
    }
    #[cfg(windows)]
    wait!(ctrl_c, ctrl_break, ctrl_close, ctrl_logoff, ctrl_shutdown);
    #[cfg(not(windows))]
    wait!(interrupt, terminate, hangup, quit)
}
