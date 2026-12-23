//! What the tests connect to and are asked by: a PC whose answers they write
//! themselves, and a supporter who answers as told.

use crate::{
    approval::{Approval, Approver, PermanentRequest},
    client::{Client, Options, Session},
    config::Files,
    feed::{FeedEvent, Subscription},
    manager::Manager,
};
use nh_core::{
    proto::{self, cap, typ, ConsoleUser, Envelope, Hello, Mode, Shell, Start},
    secure::{self, Channel, Role},
    transport::{pipe, DynConn},
    CancellationToken,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;

pub const SECRET: &str = "5678";
pub const ALL_CAPS: [&str; 7] =
    [cap::CANCEL, cap::SET_MODE, cap::FILES, cap::SCREENSHOT, cap::SYSTEM_INFO, cap::PERMANENT_SETUP, cap::PERMANENT];

/// Never cancelled.
pub fn go_on() -> CancellationToken {
    CancellationToken::new()
}

/// Fails the test rather than waiting for ever.
pub async fn soon<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), f).await.expect("it took too long")
}

/// What a PC answers to a message: a type and a body, or nothing.
pub type Answer = Option<(&'static str, Value)>;
type Answers = Box<dyn FnMut(&Envelope) -> Answer + Send>;

/// A PC that allows every session. `caps` is what its hello lists.
pub fn hello(caps: Option<&[&str]>) -> impl Fn(&Envelope) -> Answer + Clone + Send + 'static {
    let h = Hello {
        computer: "OMA-PC".into(),
        user: "oma".into(),
        os_version: "Windows 11".into(),
        lang: "de".into(),
        mode: Mode::Supervised,
        permanent: false,
        console_user: None,
        locked: false,
        idle_sec: 0,
        screen_away: false,
        version: "1.4.0".into(),
        caps: caps.map(|c| c.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    };
    move |env| match env.typ.as_str() {
        typ::START => Some((typ::HELLO, json!(Hello { mode: env.parse::<Start>().unwrap().mode, ..h.clone() }))),
        _ => None,
    }
}

/// What a PC says that runs these scripts, somebody at it.
pub fn hello_of(shell: Shell) -> Hello {
    let linux = shell != Shell::PowerShell;
    Hello {
        computer: if linux { "oma-linux" } else { "OMA-PC" }.into(),
        user: if linux { "root" } else { "SYSTEM" }.into(),
        os_version: if linux { "Ubuntu 24.04" } else { "Windows 11" }.into(),
        lang: "de".into(),
        permanent: true,
        console_user: Some(ConsoleUser {
            name: "oma".into(),
            sid: if linux { "1000" } else { "S-1-5-21-1" }.into(),
            profile: if linux { "/home/oma" } else { r"C:\Users\oma" }.into(),
        }),
        version: "1.5.0".into(),
        caps: Some(ALL_CAPS.map(String::from).into()),
        shell,
        ..Default::default()
    }
}

/// [`helpful`] on a PC that says `h` and refuses scripts it does not run.
pub fn helpful_on(h: Hello) -> impl FnMut(&Envelope) -> Answer + Send + 'static {
    let mut answers = helpful();
    move |env| match env.typ.as_str() {
        typ::START => {
            answers(env);
            Some((typ::HELLO, json!(Hello { mode: env.parse::<Start>().unwrap().mode, ..h.clone() })))
        }
        typ::RUN if env.parse::<proto::Run>().unwrap().shell != h.shell => {
            Some((typ::ERROR, json!({"message": proto::ERR_WRONG_SHELL})))
        }
        _ => answers(env),
    }
}

/// A PC that does everything at once. A script that restarts something needs
/// approval in Supervised mode, one called "slow" is left to the test.
pub fn helpful() -> impl FnMut(&Envelope) -> Answer + Send + 'static {
    let hello = hello(Some(&ALL_CAPS));
    let mut supervised = false;
    move |env| {
        let ask = |reason: &str| Some((typ::APPROVAL_REQUIRED, json!({"reason": reason})));
        Some(match env.typ.as_str() {
            typ::START => {
                supervised = env.parse::<Start>().unwrap().mode == Mode::Supervised;
                return hello(env);
            }
            typ::SET_MODE => {
                supervised = true;
                (typ::MODE_SET, json!({"mode": "supervised"}))
            }
            typ::RUN => {
                let r: proto::Run = env.parse().unwrap();
                if r.script == "slow" {
                    return None;
                }
                let restarts = r.script.starts_with("Restart") || r.script.starts_with("systemctl restart");
                if supervised && restarts && r.approved_sha256 != proto::script_hash(&r.script) {
                    return ask("restarts a service");
                }
                (
                    typ::RESULT,
                    json!({"stdout": format!("ran {}", r.script), "stderr": "warn", "exit_code": 3, "duration_ms": 42}),
                )
            }
            typ::WRITE_FILE => {
                let w: proto::WriteFile = env.parse().unwrap();
                if supervised && w.approved_sha256 != proto::write_hash(&w.path, &w.data) {
                    return ask("writes a file");
                }
                (typ::WRITTEN, json!({"path": w.path, "bytes": w.data.len()}))
            }
            typ::READ_FILE => {
                (typ::FILE_DATA, json!({"path": r"C:\a.txt", "size": 9, "offset": 1, "data": "aGk=", "eof": false}))
            }
            typ::LIST_DIR => (
                typ::DIR_LIST,
                json!({"path": r"C:\", "entries": [{"name": "Users", "dir": true, "size": 0, "modified": "2026-12-01T10:00:00.5+01:00"}], "truncated": true}),
            ),
            typ::SCREENSHOT => (typ::ERROR, json!({"message": proto::ERR_SCREEN_VIEW_OFF})),
            typ::ASK_SCREEN_VIEW => (typ::SCREEN_VIEW, json!({"on": true})),
            typ::SYSTEM_INFO => (typ::SYS_INFO, json!({"info": {"os": "Windows 11"}})),
            _ => return None,
        })
    }
}

/// The PC's end of a session.
pub struct Pc {
    pub ch: Arc<Channel>,
    got: mpsc::UnboundedReceiver<Envelope>,
}

impl Pc {
    /// Answers what comes in as `answers` says and keeps it for the test.
    pub fn serve(ch: Channel, mut answers: impl FnMut(&Envelope) -> Answer + Send + 'static) -> Pc {
        let ch = Arc::new(ch);
        let (tx, got) = mpsc::unbounded_channel();
        let c = ch.clone();
        tokio::spawn(async move {
            while let Ok(b) = c.recv().await {
                let env = proto::decode(&b).unwrap();
                if let Some((typ, body)) = answers(&env) {
                    let _ = c.send(&proto::encode(typ, &env.id, &body).unwrap()).await;
                }
                let end = env.typ == typ::END;
                let _ = tx.send(env);
                if end {
                    break;
                }
            }
            c.close().await;
        });
        Pc { ch, got }
    }

    pub async fn send(&self, typ: &str, id: &str, body: impl Serialize) {
        self.ch.send(&proto::encode(typ, id, &body).unwrap()).await.unwrap();
    }

    /// The next message the PC got.
    pub async fn next(&mut self) -> Envelope {
        soon(self.got.recv()).await.expect("the session is over")
    }

    /// The next message but start.
    pub async fn expect(&mut self, typ: &str) -> Envelope {
        loop {
            let env = self.next().await;
            if env.typ != typ::START || typ == typ::START {
                assert_eq!(env.typ, typ);
                return env;
            }
        }
    }

    /// Nothing is waiting.
    pub fn quiet(&mut self) -> bool {
        self.got.try_recv().is_err()
    }
}

/// Proves the code's secret as the helped PC.
pub async fn helper_side(conn: DynConn) -> Result<Channel, secure::SecureError> {
    secure::handshake(conn, Role::Helper, SECRET).await
}

/// Both ends of a fresh channel: the supporter's and the PC's.
pub async fn channels() -> (Channel, Channel) {
    let (a, b) = pipe();
    let (s, h) = tokio::join!(secure::handshake(a, Role::Supporter, SECRET), helper_side(b));
    (s.unwrap(), h.unwrap())
}

/// A supporter who answers as told.
pub struct Human {
    pub mode: Mode,
    pub yes: Mutex<bool>,
    /// Leaves questions open.
    pub away: bool,
    pub asked: Mutex<Vec<Approval>>,
    pub confirmed: Mutex<Vec<PermanentRequest>>,
    /// Told when a question closes unanswered.
    pub closed: mpsc::UnboundedSender<()>,
    pub closings: Mutex<mpsc::UnboundedReceiver<()>>,
}

impl Human {
    pub fn new(mode: Mode, yes: bool) -> Human {
        let (closed, closings) = mpsc::unbounded_channel();
        Human {
            mode,
            yes: yes.into(),
            away: false,
            asked: Mutex::default(),
            confirmed: Mutex::default(),
            closed,
            closings: closings.into(),
        }
    }
    pub fn away(self) -> Human {
        Human { away: true, ..self }
    }
    async fn answer(&self) -> anyhow::Result<bool> {
        if self.away {
            struct Told(mpsc::UnboundedSender<()>);
            impl Drop for Told {
                fn drop(&mut self) {
                    let _ = self.0.send(());
                }
            }
            let _told = Told(self.closed.clone());
            std::future::pending::<()>().await;
        }
        Ok(*self.yes.lock().unwrap())
    }
}

#[async_trait::async_trait]
impl Approver for Human {
    async fn choose_mode(&self) -> anyhow::Result<Mode> {
        Ok(self.mode)
    }
    async fn approve(&self, a: &Approval) -> anyhow::Result<bool> {
        self.asked.lock().unwrap().push(a.clone());
        self.answer().await
    }
    async fn confirm_permanent(&self, r: &PermanentRequest) -> anyhow::Result<bool> {
        self.confirmed.lock().unwrap().push(r.clone());
        self.answer().await
    }
}

/// An audit log the test can read.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Log {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
    pub fn lines(&self, op: &str) -> Vec<Value> {
        self.text().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|l| l["op"] == op).collect()
    }
}

/// A supporter's PC with its own files.
pub struct Desk {
    pub files: Files,
    pub log: Log,
    pub human: Arc<Human>,
    _dir: tempfile::TempDir,
}

impl Desk {
    pub fn new(human: Human) -> Desk {
        let dir = tempfile::tempdir().unwrap();
        Desk { files: Files::in_dir(dir.path()), log: Log::default(), human: Arc::new(human), _dir: dir }
    }

    /// Without a relay and the local network, unless `o` says so.
    pub fn manager(&self, o: Options) -> Arc<Manager> {
        Manager::new(self.client(o))
    }

    pub fn client(&self, o: Options) -> Arc<Client> {
        Client::new(Options {
            approver: Some(self.human.clone()),
            audit: Some(Box::new(self.log.clone())),
            files: self.files.clone(),
            ..o
        })
    }

    /// A session "s1" with a PC that answers so.
    pub async fn session(
        &self,
        answers: impl FnMut(&Envelope) -> Answer + Send + 'static,
    ) -> (Arc<Manager>, Arc<Session>, Pc) {
        self.session_with(Options::default(), Box::new(answers)).await
    }

    pub async fn session_with(&self, o: Options, answers: Answers) -> (Arc<Manager>, Arc<Session>, Pc) {
        let client = self.client(o);
        let (ours, theirs) = channels().await;
        let pc = Pc::serve(theirs, answers);
        let s = soon(Session::new(client.clone(), ours).start(&go_on(), Duration::from_secs(10), false)).await.unwrap();
        let m = Manager::new(client);
        m.add(s.clone());
        (m, s, pc)
    }
}

/// The events up to and including the first with this outcome.
pub async fn until(feed: &mut Subscription, outcome: &str) -> Vec<FeedEvent> {
    let mut got = vec![];
    loop {
        got.push(soon(feed.next()).await.unwrap());
        if got.last().unwrap().outcome == outcome {
            return got;
        }
    }
}
