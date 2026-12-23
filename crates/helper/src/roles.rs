//! Permanent access: the `service` role, and `agent` in each user's session.

use crate::{
    agent_ui::{FallbackUi, PartUi},
    args::Agent,
    eventlog,
    one_time::{LOG_CLOSE_WAIT, MAX_OUTPUT},
    ui::{message, TITLE},
    update::service_updater,
};
use async_trait::async_trait;
use nh_core::{
    i18n::{detect, t, tf},
    lan,
    link::LinkError,
    transport::DynConn,
    CancellationToken,
};
use nh_platform::{
    device::{self, FileLock, FileStore, State, Store},
    install::{self, exe_path},
};
use nh_service::{
    agent::{self, display_name, Link, Ui as _},
    net_relay,
    os::{dial_pipe, is_service, own_session, run_service, service_pid, OsSessions, SessionPipes, UserLauncher},
    valid_pipe_name, Deps, NetLan, PipeDirectory, PipeError, PipeTable,
};
use nh_session::{host_info, screen, system_info, ActivityLog, LogFn, ScriptClassifier, ScriptExecutor};
use nh_winui::{ask_yes_no, DialogIcon};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    runtime::{Handle, Runtime},
    task::spawn_blocking,
    time::sleep,
};

/// How long the session part waits for its session's pipe (the service makes
/// it as it starts the part).
const PART_DIAL: Duration = Duration::from_secs(30);
/// How long `agent --turn-off` waits for the pipe.
const TURN_OFF_DIAL: Duration = Duration::from_secs(5);
/// How often a part that shows the fallback icon tries the service again.
const FALLBACK_RETRY: Duration = Duration::from_secs(10);
/// How long each of these tries waits.
const FALLBACK_DIAL: Duration = Duration::from_secs(2);

/// Who the service, and so every script, runs as.
const SERVICE_USER: &str = if cfg!(windows) { r"NT AUTHORITY\SYSTEM" } else { "root" };

/// The `service` role: the NewHelp service, started by the service control
/// manager as LocalSystem, on Linux by systemd as root. Started any other way it does nothing (exit code
/// 2).
///
/// The client's activity log is activity.log in the data folder, in the
/// language the PC was paired in. The service's own problems (a file in the
/// data folder that could not be read or written, a pipe that could not be
/// made) go to the system's log ([`eventlog`]), which lies outside the data
/// folder, so a folder that fails is still reported.
pub fn service() -> i32 {
    if !is_service() {
        return 2;
    }
    let diag = eventlog::log_fn();
    let store = FileStore::new();
    let lang = service_lang(store.load());
    let log = Arc::new(ActivityLog::new(device::data_dir(), lang));
    let pipes = Arc::new(PipeTable::new(Arc::new(SessionPipes::default()), Some(diag.clone())));
    let activity = log.clone();
    let deps = service_deps(store, pipes.clone(), lang, Arc::new(move |line| activity.add(line)), diag.clone());
    if let Err(e) = run_service(deps, pipes, Some(Box::new(move || log.close(LOG_CLOSE_WAIT)))) {
        diag(&format!("the service could not run: {e:#}"));
        return 1;
    }
    0
}

/// The activity log's language: the one the PC was paired in, else the
/// display language.
fn service_lang(state: device::Result<State>) -> &'static str {
    match state.as_ref().map(|st| st.lang.as_str()) {
        Ok("de") => "de",
        Ok("en") => "en",
        _ => detect(),
    }
}

/// The service's collaborators: `store` keeps device.json and summaries.json,
/// `names` has the session pipes (for the parts' command lines), `log` is the
/// client's activity log (in `lang`), `diag` the diagnostic log.
fn service_deps(store: FileStore, names: Arc<PipeTable>, lang: &str, log: LogFn, diag: LogFn) -> Deps {
    let sys = install::system();
    let lock = Arc::new(FileLock::new());
    let updater = service_updater(&store, &sys, lock.clone(), lang, log.clone(), diag.clone());
    let store = Arc::new(store);
    let exec = Arc::new(ScriptExecutor::new(MAX_OUTPUT));
    let exe = exe_path(&*sys);
    let firewall = sys.clone();
    Deps {
        store: store.clone(),
        lock,
        summaries: store,
        new_relay: Arc::new(net_relay),
        lan: Some(Arc::new(NetLan { port: lan::port() })),
        open_firewall: Some(Arc::new(move || install::allow_lan(&*firewall))),
        sessions: Arc::new(OsSessions::default()),
        launcher: Arc::new(UserLauncher { exe, names }),
        exec: exec.clone(),
        classify: Arc::new(ScriptClassifier::new()),
        system_info: Some(system_info(exec)),
        info: Arc::new(|lang| {
            let mut info = host_info(lang);
            info.user = SERVICE_USER.into();
            info
        }),
        log: Some(log),
        diag: Some(diag),
        remove: Arc::new(move || install::remove_permanent(&*sys)),
        updates: Some(Arc::new(updater)),
        now: Arc::new(chrono::Utc::now),
    }
}

/// The `agent [--pipe NAME] [--turn-off] [--lang de|en]` role, in the user's
/// session, in the display language unless `--lang` says otherwise.
///
/// Plain `agent` is the session part the service starts in every session while
/// permanent access is on (tray icon, banner, questions, summary), with its
/// session's pipe name in `--pipe`; it ends when the service closes the pipe
/// (it stops, or permanent access is turned off), so an uninstall can delete
/// the program.
///
/// `agent --turn-off` is the entry in the Start menu (the program menu): it asks, then turns permanent
/// access off through the service, without administrator rights; it finds the
/// session's pipe in the directory the service publishes.
pub fn agent(o: Agent) -> i32 {
    let (Ok(session), Ok(rt)) = (own_session(), Runtime::new()) else {
        if o.turn_off {
            message(t(o.lang, "turn_off_failed"), DialogIcon::Error);
        }
        return 1;
    };
    let access: Arc<dyn Access> = Arc::new(Installed { session, pipes: SessionPipes::default() });
    let code = if o.turn_off {
        rt.block_on(turn_off(o.lang, &*access, Arc::new(Dialogs)))
    } else {
        let pipe = Some(o.pipe).filter(|name| valid_pipe_name(session, name));
        rt.block_on(part(o.lang, access, pipe))
    };
    rt.shutdown_background();
    code
}

/// How the programs in a user's session reach the service.
#[async_trait]
trait Access: Send + Sync {
    /// The service's process.
    fn service(&self) -> Result<u32, PipeError>;
    /// The published name of the session's pipe.
    fn lookup(&self) -> Result<String, PipeError>;
    /// Connects to the pipe `name`, waiting up to `wait`, if its server is the
    /// service.
    async fn dial(&self, name: &str, wait: Duration) -> Result<DynConn, PipeError>;
}

struct Installed {
    session: u32,
    pipes: SessionPipes,
}

#[async_trait]
impl Access for Installed {
    fn service(&self) -> Result<u32, PipeError> {
        service_pid()
    }
    fn lookup(&self) -> Result<String, PipeError> {
        self.pipes.lookup(self.session)
    }
    async fn dial(&self, name: &str, wait: Duration) -> Result<DynConn, PipeError> {
        dial_pipe(name, service_pid, wait).await
    }
}

/// Shows the fallback icon with a reason until what it returns is dropped.
type Fallback<'a> = Box<dyn FnOnce(&str) -> io::Result<Box<dyn Send>> + Send + 'a>;

/// The session part, on the pipe `pipe` (`None`: the published one).
async fn part(lang: &'static str, access: Arc<dyn Access>, pipe: Option<String>) -> i32 {
    struct Icon(FallbackUi);
    impl Drop for Icon {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let (rt, by_hand) = (Handle::current(), access.clone());
    let fallback: Fallback = Box::new(move |reason| {
        let turn_off_here = move || {
            rt.block_on(turn_off(lang, &*by_hand, Arc::new(Dialogs)));
        };
        Ok(Box::new(Icon(FallbackUi::start(lang, reason, turn_off_here)?)))
    });
    let Some(conn) = connect_part(lang, &*access, pipe, fallback, FALLBACK_RETRY).await else {
        return 1; // the service starts the part again
    };
    let link = Link::new(conn);
    let Ok(ui) = PartUi::start(lang, Arc::new(link.clone())) else { return 1 };
    // It returns when the service closes the pipe; then everything closes.
    let _ = link
        .run(
            &CancellationToken::new(),
            Arc::new(ui.clone()),
            Some(screen::capture_fn(screen::MAX_SHOT)),
            Some(Arc::new(agent::idle)),
        )
        .await;
    ui.off();
    // The client reads how turning off went.
    let _ = spawn_blocking(move || ui.wait()).await;
    0
}

/// Connects the session part to the service: on the pipe named on the command
/// line (else the published one), waiting up to [`PART_DIAL`]. If that fails
/// while the service is not installed, there is nothing to show: `None`. If it
/// is installed, permanent access may be on, so the client must still see it:
/// the fallback icon says so (with what failed) while the published name (a
/// restarted pipe has a new one) is tried every `retry`, until a verified
/// service answers (the part then runs as usual) or the service is gone
/// (`None`).
async fn connect_part(
    lang: &str,
    access: &dyn Access,
    pipe: Option<String>,
    fallback: Fallback<'_>,
    retry: Duration,
) -> Option<DynConn> {
    let connect = |name: Option<String>, wait| async move {
        let name = name.map_or_else(|| access.lookup(), Ok)?;
        access.dial(&name, wait).await
    };
    let gone = || matches!(access.service(), Err(PipeError::NoService));
    let failed = match connect(pipe, PART_DIAL).await {
        Ok(conn) => return Some(conn),
        Err(e) => e,
    };
    if gone() {
        return None;
    }
    let _shown = fallback(conn_reason(lang, &failed)).ok()?;
    loop {
        sleep(retry).await;
        if gone() {
            return None;
        }
        if let Ok(conn) = connect(None, FALLBACK_DIAL).await {
            return Some(conn);
        }
    }
}

/// Why the service could not be reached.
fn conn_reason(lang: &str, e: &PipeError) -> &'static str {
    t(
        lang,
        match e {
            PipeError::WrongServer { .. } => "conn_wrong_server",
            PipeError::NoPipe | PipeError::TimedOut => "conn_no_pipe",
            _ => "conn_failed",
        },
    )
}

/// What [`turn_off`] shows. It waits for the user.
trait Prompt: Send + Sync {
    /// Asks a question that Enter does not answer.
    fn ask(&self, text: &str) -> bool;
    fn tell(&self, text: &str, icon: DialogIcon);
}

struct Dialogs;

impl Prompt for Dialogs {
    fn ask(&self, text: &str) -> bool {
        ask_yes_no(None, TITLE, text, DialogIcon::Warning, true)
    }
    fn tell(&self, text: &str, icon: DialogIcon) {
        message(text, icon);
    }
}

/// `agent --turn-off`: no NewHelp service means permanent access is not on,
/// and there is nothing to do; otherwise it connects to the service over this
/// session's pipe (its published name), asks, naming the supporter, and turns
/// permanent access off. Everything that fails is told in plain words; a
/// service that is running but can't be reached (no pipe published, or another
/// program answers) names the problem instead of "not responding". Returns the
/// exit code.
async fn turn_off(lang: &'static str, access: &dyn Access, prompt: Arc<dyn Prompt>) -> i32 {
    let (text, icon, code) = match try_turn_off(lang, access, prompt.clone()).await {
        Ok(Some(key)) => (t(lang, key).to_string(), DialogIcon::Info, 0),
        Ok(None) => return 0, // the user said No
        Err(text) => (text, DialogIcon::Error, 1),
    };
    let _ = spawn_blocking(move || prompt.tell(&text, icon)).await;
    code
}

/// [`turn_off`] but for telling how it went: the key of a good end's text
/// (`None`: the user said No), or the text of a bad one.
async fn try_turn_off(
    lang: &'static str,
    access: &dyn Access,
    prompt: Arc<dyn Prompt>,
) -> Result<Option<&'static str>, String> {
    let unreachable = |e: PipeError| tf(lang, "turn_off_unreachable", &[&conn_reason(lang, &e)]);
    match access.service() {
        Ok(_) => {}
        Err(PipeError::NoService) => return Ok(Some("turn_off_none")),
        // Installed but not running: it starts again, so it is not off.
        Err(_) => return Err(t(lang, "turn_off_failed").into()),
    }
    let name = access.lookup().map_err(unreachable)?;
    let conn = access.dial(&name, TURN_OFF_DIAL).await.map_err(unreachable)?;
    let confirm = |supporter: String| async move {
        let name = display_name(lang, &supporter);
        let question = tf(lang, "turn_off_q", &[&name, &name]);
        spawn_blocking(move || prompt.ask(&question)).await.unwrap_or(false)
    };
    match agent::turn_off(conn, confirm).await {
        Ok(true) => Ok(Some("turn_off_done")),
        Ok(false) => Ok(None),
        Err(LinkError::Remote(_)) => Err(t(lang, "turn_off_error").into()),
        Err(_) => Err(t(lang, "turn_off_failed").into()),
    }
}

#[cfg(test)]
mod tests;
