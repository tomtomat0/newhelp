use super::*;
use crate::{
    pipe_names::{tests::MemDir, valid_pipe_name, PipeDirectory},
    testing::FakeSessions,
};
use futures_util::FutureExt;
use nh_core::proto::ConsoleUser;
use std::sync::{Mutex, PoisonError};
use tokio::{sync::oneshot, task::JoinHandle, time::sleep};

/// A shell with fakes; `log` gets what it does, in order.
struct Rig {
    sessions: Arc<FakeSessions>,
    dir: Arc<MemDir>,
    names: Arc<PipeTable>,
    log: Log,
    controls: mpsc::UnboundedSender<Control>,
    /// Ends `run` with a result.
    end: Option<oneshot::Sender<Result<(), RunError>>>,
    ready: Option<Ready>,
    running: Option<JoinHandle<u32>>,
}

/// What a shell starts with: itself, the end of `run`, and the controls.
type Ready = (Shell, oneshot::Receiver<Result<(), RunError>>, mpsc::UnboundedReceiver<Control>);

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn add(&self, s: String) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(s);
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl Rig {
    fn new(every: Duration) -> Rig {
        let (sessions, dir, log) = (Arc::new(FakeSessions::default()), Arc::new(MemDir::default()), Log::default());
        let names = Arc::new(PipeTable::new(dir.clone(), None));
        let (controls, rx) = mpsc::unbounded_channel();
        let (end, ended) = oneshot::channel();
        let (l2, l3, l4) = (log.clone(), log.clone(), log.clone());
        let shell = Shell {
            event: Box::new(move |event, id| {
                l2.add(format!("{event:?} {id}"));
                async {}.boxed()
            }),
            pipes: Box::new(move |cancel, id, sid| {
                let log = l3.clone();
                async move {
                    log.add(format!("start {id} {sid}"));
                    cancel.cancelled().await;
                    log.add(format!("stop {id}"));
                }
                .boxed()
            }),
            remove: Arc::new(move || {
                l4.add("remove".into());
                Ok(())
            }),
            sessions: sessions.clone(),
            names: names.clone(),
            diag: None,
            every,
        };
        Rig { sessions, dir, names, log, controls, end: Some(end), ready: Some((shell, ended, rx)), running: None }
    }

    async fn start(&mut self) {
        let (shell, ended, controls) = self.ready.take().unwrap();
        let log = self.log.clone();
        self.running = Some(tokio::spawn(async move {
            let run = |cancel: CancellationToken| async move {
                cancel.run_until_cancelled(ended).await.map_or(Ok(()), |r| r.unwrap())
            };
            shell.execute(run, controls, |phase| log.add(format!("{phase:?}"))).await
        }));
        self.settle().await;
    }

    async fn settle(&self) {
        sleep(Duration::from_millis(50)).await;
    }

    fn logon(&self, id: u32, sid: &str) {
        self.sessions.logon(id, ConsoleUser { name: r"PC\u".into(), sid: sid.into(), profile: String::new() }, false);
    }

    /// Reports a change and returns what the shell did.
    async fn change(&self, change: Change, session: u32) -> Vec<String> {
        self.controls.send(Control::SessionChange { change, session }).ok().unwrap();
        self.settle().await;
        self.log.take()
    }

    async fn code(&mut self) -> u32 {
        self.running.take().unwrap().await.unwrap()
    }

    async fn stop(&mut self) -> Vec<String> {
        self.controls.send(Control::Stop).ok().unwrap();
        assert_eq!(self.code().await, 0);
        self.log.take()
    }
}

const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test(start_paused = true)]
async fn session_changes() {
    let mut r = Rig::new(HOUR);
    r.logon(1, "S-1");
    r.start().await;
    // No event for a session there at the start: run starts its part.
    assert_eq!(r.log.take(), ["Running", "start 1 S-1"]);

    r.logon(3, "S-3");
    assert_eq!(r.change(Change::Logon, 3).await, ["Logon 3", "start 3 S-3"]);
    assert_eq!(r.change(Change::Lock, 3).await, ["Lock 3"]);
    assert_eq!(r.change(Change::Unlock, 3).await, ["Unlock 3"]);
    r.sessions.logoff(3);
    assert_eq!(r.change(Change::Logoff, 3).await, ["Logoff 3", "stop 3"]);

    assert_eq!(r.stop().await, ["StopPending", "stop 1"]);
}

/// A disconnected session keeps its part (its user is still logged on) but is
/// not someone at the PC; connecting it checks that again.
#[tokio::test(start_paused = true)]
async fn connect_and_disconnect() {
    let mut r = Rig::new(HOUR);
    r.logon(2, "S-2");
    r.logon(4, "S-4");
    r.sessions.disconnect(4);
    r.start().await;
    assert_eq!(r.log.take(), ["Running", "start 2 S-2"]);

    r.sessions.disconnect(2);
    assert_eq!(r.change(Change::Disconnect, 2).await, ["Lock 2"]);
    r.logon(2, "S-2");
    assert_eq!(r.change(Change::Connect, 2).await, ["Unlock 2"]);
    // The console connects before anyone has logged on there.
    assert!(r.change(Change::Connect, 5).await.is_empty());
    // Found disconnected at the start: its part comes when it connects.
    r.logon(4, "S-4");
    assert_eq!(r.change(Change::Connect, 4).await, ["Logon 4", "start 4 S-4"]);
}

#[tokio::test(start_paused = true)]
async fn finds_what_the_events_missed() {
    let mut r = Rig::new(Duration::from_secs(30));
    r.logon(1, "S-1");
    r.start().await;
    r.log.take();
    // Another user in the same session: a new pipe, once the old one is gone.
    r.logon(1, "S-9");
    assert_eq!(r.change(Change::Logon, 1).await, ["Logoff 1", "Logon 1", "stop 1", "start 1 S-9"]);
    r.logon(7, "S-7");
    sleep(Duration::from_secs(30)).await;
    assert_eq!(r.log.take(), ["Logon 7", "start 7 S-7"]);
    r.sessions.logoff(7);
    sleep(Duration::from_secs(30)).await;
    assert_eq!(r.log.take(), ["Logoff 7", "stop 7"]);
}

#[tokio::test(start_paused = true)]
async fn how_run_ends() {
    for (result, code, removed) in
        [(Ok(()), 0, false), (Err(RunError::NotPaired), 0, true), (Err(RunError::RunTwice), 1, false)]
    {
        let mut r = Rig::new(HOUR);
        r.start().await;
        r.log.take();
        r.end.take().unwrap().send(result).unwrap();
        assert_eq!(r.code().await, code);
        let want: &[&str] = if removed { &["StopPending", "remove"] } else { &["StopPending"] };
        assert_eq!(r.log.take(), want);
    }
}

/// Every pipe server gets a new name before it starts, so that the launcher
/// has it at once, and the names go as the service starts and stops.
#[tokio::test(start_paused = true)]
async fn pipe_names() {
    let mut r = Rig::new(HOUR);
    r.dir.publish(9, "stale").unwrap(); // left by a service that crashed
    r.logon(1, "S-1");
    r.start().await;
    assert!(r.dir.lookup(9).is_err());
    let first = r.names.name(1).unwrap();
    assert!(valid_pipe_name(1, &first));
    r.logon(1, "S-2");
    r.change(Change::Logon, 1).await;
    let second = r.names.name(1).unwrap();
    assert!(valid_pipe_name(1, &second) && second != first);
    r.stop().await;
    assert_eq!(r.names.name(1), None);
}
