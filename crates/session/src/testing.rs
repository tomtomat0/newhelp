//! Fakes for the tests: the helpee, the shell and a supporter at the other
//! end of a session. Tests run with tokio's clock paused, so time passes only
//! while everything waits.

use crate::*;
use async_trait::async_trait;
use nh_core::{
    proto::{self, typ, Envelope, Hello, Mode, Shell},
    secure::{handshake, Channel, Role},
    transport::{pipe, DynConn},
    CancellationToken,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

/// Counts itself in `closed` when dropped: a question that was closed.
struct Question<'a>(&'a AtomicUsize);

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[derive(Default)]
pub struct UiState {
    /// The answer to the Allow question; `None`: never answers.
    pub allow: Option<bool>,
    pub asked: Vec<(String, Mode)>,
    pub acts: Vec<(ActivityKind, String)>,
    pub ended: Vec<String>,
    pub modes: Vec<Mode>,
    pub screen_on: bool,
    /// The answer to the screen view question; `None`: never answers.
    pub screen_answer: Option<bool>,
    pub screen_asked: Vec<(String, String)>,
}

#[derive(Default)]
pub struct FakeUi {
    pub state: Mutex<UiState>,
    asking: Notify,
    /// Questions that are over.
    pub closed: AtomicUsize,
}

impl FakeUi {
    pub fn get(&self) -> MutexGuard<'_, UiState> {
        self.state.lock().unwrap()
    }

    /// Waits until a question is open.
    pub async fn asking(&self) {
        self.asking.notified().await;
    }

    pub fn last_act(&self) -> (ActivityKind, String) {
        self.get().acts.last().unwrap().clone()
    }

    pub fn has_act(&self, kind: ActivityKind) -> bool {
        self.get().acts.iter().any(|a| a.0 == kind)
    }
}

#[async_trait]
impl Ui for FakeUi {
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool {
        let _open = Question(&self.closed);
        let answer = {
            let mut s = self.get();
            s.asked.push((supporter.into(), mode));
            s.allow
        };
        self.asking.notify_one();
        match answer {
            Some(yes) => yes,
            None => std::future::pending().await,
        }
    }

    fn activity(&self, kind: ActivityKind, detail: &str) {
        self.get().acts.push((kind, detail.into()));
    }

    fn ended(&self, reason: &str) {
        self.get().ended.push(reason.into());
    }

    fn screen_view_on(&self) -> bool {
        self.get().screen_on
    }

    async fn ask_screen_view(&self, supporter: &str, note: &str) -> bool {
        let _open = Question(&self.closed);
        let answer = {
            let mut s = self.get();
            s.screen_asked.push((supporter.into(), note.into()));
            s.screen_on |= s.screen_answer == Some(true);
            s.screen_answer
        };
        self.asking.notify_one();
        match answer {
            Some(yes) => yes,
            None => std::future::pending().await,
        }
    }

    fn mode_changed(&self, mode: Mode) {
        self.get().modes.push(mode);
    }
}

/// Records what it is given to run and answers with `result`.
pub struct FakeExec {
    pub calls: Mutex<Vec<(String, Duration)>>,
    /// How many of `calls` nobody was asked about.
    pub read_only: AtomicUsize,
    pub result: Mutex<Result<ExecResult, String>>,
    /// Runs wait for `release`.
    pub hold: Mutex<bool>,
    pub release: Notify,
    /// A held run goes on when it is cancelled.
    pub ignore_cancel: Mutex<bool>,
    pub started: Notify,
    pub cancelled: AtomicUsize,
}

impl Default for FakeExec {
    fn default() -> Self {
        let res = ExecResult {
            stdout: "fake output".into(),
            stderr: "warn".into(),
            exit_code: 3,
            duration: Duration::from_millis(42),
            ..Default::default()
        };
        FakeExec {
            calls: Default::default(),
            read_only: Default::default(),
            result: Mutex::new(Ok(res)),
            hold: Default::default(),
            release: Default::default(),
            ignore_cancel: Default::default(),
            started: Default::default(),
            cancelled: Default::default(),
        }
    }
}

impl FakeExec {
    pub fn set_stdout(&self, s: impl Into<String>) {
        self.result.lock().unwrap().as_mut().unwrap().stdout = s.into();
    }

    pub fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl Executor for FakeExec {
    async fn run(&self, cancel: &CancellationToken, script: &str, timeout: Duration) -> Result<ExecResult, ExecError> {
        self.calls.lock().unwrap().push((script.into(), timeout));
        let (hold, ignore) = (*self.hold.lock().unwrap(), *self.ignore_cancel.lock().unwrap());
        self.started.notify_one();
        if hold {
            tokio::select! {
                _ = self.release.notified() => {}
                _ = cancel.cancelled(), if !ignore => {
                    self.cancelled.fetch_add(1, SeqCst);
                    return Err(ExecError::Stopped);
                }
            }
        }
        self.result.lock().unwrap().clone().map_err(|e| ExecError::Io("start the shell", std::io::Error::other(e)))
    }

    async fn run_read_only(
        &self,
        cancel: &CancellationToken,
        script: &str,
        timeout: Duration,
    ) -> Result<ExecResult, ExecError> {
        self.read_only.fetch_add(1, SeqCst);
        self.run(cancel, script, timeout).await
    }
}

/// Answers with `verdict` (an error if `Err`).
pub struct FakeClassifier {
    pub verdict: Mutex<Result<Verdict, String>>,
    pub calls: AtomicUsize,
}

impl Default for FakeClassifier {
    fn default() -> Self {
        FakeClassifier { verdict: Mutex::new(Ok(Verdict::ReadOnly)), calls: Default::default() }
    }
}

#[async_trait]
impl Classifier for FakeClassifier {
    async fn read_only(&self, _: &CancellationToken, _: &str) -> anyhow::Result<Verdict> {
        self.calls.fetch_add(1, SeqCst);
        self.verdict.lock().unwrap().clone().map_err(anyhow::Error::msg)
    }
}

/// A supporter's end of a session served with fakes.
pub struct Harness {
    pub ch: Channel,
    pub conn: DynConn,
    pub cancel: CancelReason,
    pub done: JoinHandle<Result<(), ServeError>>,
    pub ui: Arc<FakeUi>,
    pub exec: Arc<FakeExec>,
    pub cls: Arc<FakeClassifier>,
}

/// A script in this system's language, with nothing else set.
pub fn run_here(script: &str) -> proto::Run {
    proto::Run { script: script.into(), shell: Shell::HERE, ..Default::default() }
}

pub fn fakes() -> (Arc<FakeUi>, Arc<FakeExec>, Arc<FakeClassifier>, Deps) {
    let ui = Arc::new(FakeUi::default());
    ui.get().allow = Some(true);
    let (exec, cls) = <(Arc<FakeExec>, Arc<FakeClassifier>)>::default();
    let info = Hello {
        computer: "PC-OMA".into(),
        user: "oma".into(),
        os_version: "Windows 11".into(),
        lang: "de".into(),
        ..Default::default()
    };
    let d = Deps::new(ui.clone(), exec.clone(), cls.clone(), info);
    (ui, exec, cls, d)
}

impl Harness {
    /// Serves a session for a supporter whom the helpee allows; `edit` may
    /// change that and the Deps. Nothing is sent yet.
    pub async fn new(edit: impl FnOnce(&FakeUi, &mut Deps)) -> Harness {
        Harness::with(Supporter { name: "Tom".into(), verified: true }, edit).await
    }

    pub async fn with(supporter: Supporter, edit: impl FnOnce(&FakeUi, &mut Deps)) -> Harness {
        let (ui, exec, cls, mut d) = fakes();
        edit(&ui, &mut d);
        let (a, b) = pipe();
        let (a, ch) = tokio::join!(handshake(a, Role::Helper, "1234"), handshake(b.clone(), Role::Supporter, "1234"));
        let cancel = CancelReason::new();
        let done = tokio::spawn({
            let cancel = cancel.clone();
            async move { serve(&cancel, Arc::new(a.unwrap()), &supporter, d).await }
        });
        Harness { ch: ch.unwrap(), conn: b, cancel, done, ui, exec, cls }
    }

    /// A running session: hello has come.
    pub async fn started(mode: Mode) -> Harness {
        Harness::started_with(mode, |_, _| ()).await
    }

    pub async fn started_with(mode: Mode, edit: impl FnOnce(&FakeUi, &mut Deps)) -> Harness {
        let h = Harness::new(edit).await;
        h.start(mode).await;
        h.expect::<Hello>(typ::HELLO, "").await;
        h
    }

    pub async fn start(&self, mode: Mode) {
        self.send(typ::START, "", &proto::Start { mode }).await;
    }

    pub async fn send(&self, typ: &str, id: &str, body: &impl Serialize) {
        self.ch.send(&proto::encode(typ, id, body).unwrap()).await.unwrap();
    }

    pub async fn send_raw(&self, msg: &str) {
        self.ch.send(msg.as_bytes()).await.unwrap();
    }

    pub async fn run(&self, id: &str, script: &str) {
        self.send(typ::RUN, id, &run_here(script)).await;
    }

    pub async fn recv(&self) -> Envelope {
        proto::decode(&self.ch.recv().await.expect("connection open")).unwrap()
    }

    #[track_caller]
    pub fn expect<'a, T: DeserializeOwned>(
        &'a self,
        typ: &'a str,
        id: &'a str,
    ) -> impl std::future::Future<Output = T> + 'a {
        let caller = std::panic::Location::caller();
        async move {
            let env = self.recv().await;
            assert!(env.typ == typ && env.id == id, "{caller}: got {env:?}, want {typ} {id:?}");
            env.parse().unwrap()
        }
    }

    /// The message of the error that must come now.
    #[track_caller]
    pub fn error<'a>(&'a self, id: &'a str) -> impl std::future::Future<Output = String> + 'a {
        let e = self.expect::<proto::ErrorMsg>(typ::ERROR, id);
        async move { e.await.message }
    }

    /// The session's result; nothing more must have been sent.
    pub async fn wait(self) -> Result<(), ServeError> {
        let r = self.done.await.unwrap();
        // The other end is gone with the session, after what it had sent.
        assert!(self.ch.recv().await.is_err(), "a message is left");
        r
    }
}

/// A PowerShell to test the scripts with.
pub struct TestPowerShell {
    /// `None`: the system's own.
    pub exe: Option<std::path::PathBuf>,
    pub modules: std::ffi::OsString,
}

/// The PowerShell that NEWHELP_TEST_PWSH names (a pwsh of any system), or
/// Windows PowerShell where it works; `None` skips the test.
pub async fn powershell() -> Option<TestPowerShell> {
    let exe = std::env::var_os("NEWHELP_TEST_PWSH").map(std::path::PathBuf::from);
    if exe.is_none() {
        // Wine has a powershell.exe that does nothing.
        let r =
            PowerShellExecutor::new(0).run(&CancellationToken::new(), "Write-Output ok", Duration::from_secs(60)).await;
        if !r.is_ok_and(|r| r.stdout.trim() == "ok") {
            eprintln!("skipped: no PowerShell here (NEWHELP_TEST_PWSH can name one)");
            return None;
        }
    }
    #[cfg(windows)]
    let modules = host::system_directory().unwrap().join(r"WindowsPowerShell\v1.0\Modules").into();
    #[cfg(not(windows))]
    let modules = exe.as_ref()?.with_file_name("Modules").into();
    Some(TestPowerShell { exe, modules })
}
