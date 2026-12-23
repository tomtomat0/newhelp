use super::*;
use nh_core::{proto::Image, transport::pipe};
use serde_json::{json, Value};
use std::collections::VecDeque;
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

const LONG: Duration = Duration::from_secs(5);

/// Records what it is told; questions get the next answer, or stay open.
#[derive(Default)]
struct FakeUi {
    told: Mutex<Vec<String>>,
    answers: Mutex<VecDeque<bool>>,
    /// Questions on screen.
    open: std::sync::atomic::AtomicUsize,
}

/// A question on screen until it is dropped.
struct Open<'a>(&'a FakeUi);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeUi {
    fn tell(&self, s: String) {
        self.told.lock().unwrap().push(s);
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }
    fn answer(&self, yes: bool) {
        self.answers.lock().unwrap().push_back(yes);
    }
    async fn ask(&self, s: String) -> bool {
        self.tell(s);
        self.open.fetch_add(1, Ordering::SeqCst);
        let _open = Open(self);
        let answer = self.answers.lock().unwrap().pop_front();
        match answer {
            Some(yes) => yes,
            None => std::future::pending().await,
        }
    }
}

#[async_trait]
impl Ui for FakeUi {
    fn set_status(&self, s: Status) {
        self.tell(format!("status {} {} {:?} {} {}", s.supporter, s.connected, s.mode, s.screen_on, s.lang));
    }
    fn add_activity(&self, line: &str) {
        self.tell(format!("activity {line}"));
    }
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool {
        self.ask(format!("allow {supporter} {mode:?}")).await
    }
    async fn ask_screen(&self, supporter: &str, note: &str) -> bool {
        self.ask(format!("screen {supporter} {note}")).await
    }
    async fn show_summary(&self, s: &Summary) -> bool {
        self.ask(format!("summary {} {:?}", s.id, s.lines)).await
    }
    fn turned_off(&self, result: Result<(), LinkError>) {
        self.tell(format!("turned off {result:?}"));
    }
    fn request_failed(&self, what: &'static str, error: LinkError) {
        self.tell(format!("failed {what} {error:?}"));
    }
    fn off(&self) {
        self.tell("off".into());
    }
}

/// A part and the service's end of its link.
struct Rig {
    service: Arc<Conn>,
    got: mpsc::UnboundedReceiver<Envelope>,
    /// The service answers with an error, not an ack.
    refuse: Arc<AtomicBool>,
    ui: Arc<FakeUi>,
    part: Arc<Link>,
    run: JoinHandle<Result<(), LinkError>>,
}

/// The service's end of a link: what it gets, and whether it refuses requests.
fn service_end(conn: DynConn) -> (Arc<Conn>, mpsc::UnboundedReceiver<Envelope>, Arc<AtomicBool>) {
    let (conn, refuse) = (Conn::new(conn), Arc::new(AtomicBool::new(false)));
    let (tx, got) = mpsc::unbounded_channel();
    let (c, r) = (conn.clone(), refuse.clone());
    tokio::spawn(async move {
        c.run(|env| {
            let reply = (!env.id.is_empty()).then(|| match r.load(Ordering::SeqCst) {
                true => Reply::error("no"),
                false => Reply::ack(),
            });
            let _ = tx.send(env);
            async { reply }
        })
        .await
    });
    (conn, got, refuse)
}

async fn start(capture: Option<CaptureFn>, idle: Option<IdleFn>) -> Rig {
    let (near, far) = pipe();
    let (service, got, refuse) = service_end(far);
    let (ui, part) = (Arc::new(FakeUi::default()), Link::new(near));
    let (p, u) = (part.clone(), ui.clone());
    let run = tokio::spawn(async move { p.run(&CancellationToken::new(), u, capture, idle).await });
    let mut r = Rig { service, got, refuse, ui, part, run };
    assert_eq!(r.next(typ::PART_HELLO).await, json!({"kind": "part"}));
    settle().await;
    r
}

async fn settle() {
    sleep(Duration::from_millis(50)).await;
}

impl Rig {
    /// The body of the next message, which must be of type `typ`.
    async fn next(&mut self, typ: &str) -> Value {
        let env = timeout(LONG, self.got.recv()).await.expect("no message").unwrap();
        assert_eq!(env.typ, typ);
        env.body.map_or(Value::Null, |b| serde_json::from_str(b.get()).unwrap())
    }

    async fn request(&self, typ: &str, body: Value) -> Result<Envelope, LinkError> {
        self.service.request(typ, Some(&body)).await
    }

    async fn ask_allow(&self) -> bool {
        let env = self.request(typ::ASK_ALLOW, json!({"supporter": "Tom", "mode": "auto"})).await.unwrap();
        assert_eq!(env.typ, typ::ANSWER);
        env.parse::<Answer>().unwrap().yes
    }
}

#[tokio::test(start_paused = true)]
async fn status_activity_and_off() {
    let r = start(None, None).await;
    let status =
        Status { supporter: "Tom".into(), connected: true, mode: Some(Mode::Auto), screen_on: true, lang: "de".into() };
    r.service.notify(typ::STATUS, Some(&status)).await.unwrap();
    r.service.notify(typ::ACTIVITY, Some(&json!({"line": "15:04  Checked: disk"}))).await.unwrap();
    r.service.notify("from the future", NO_BODY).await.unwrap();
    assert!(matches!(r.request("from the future", json!({})).await, Err(LinkError::Remote(_))));
    r.service.notify(typ::OFF, NO_BODY).await.unwrap();
    assert_eq!(timeout(LONG, r.run).await.unwrap().unwrap(), Ok(()));
    assert_eq!(r.ui.take(), ["status Tom true Some(Auto) true de", "activity 15:04  Checked: disk", "off"]);
    r.part.turn_off(); // nothing after the end
    settle().await;
    assert!(r.ui.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn capture() {
    let fail = Arc::new(AtomicBool::new(false));
    let f = fail.clone();
    let capture: CaptureFn = Arc::new(move || {
        let failing = f.load(Ordering::SeqCst);
        Box::pin(async move {
            if failing {
                anyhow::bail!("the screen is locked");
            }
            Ok(Image { mime: "image/jpeg".into(), data: vec![1, 2, 3], width: 4, height: 3 })
        })
    });
    let r = start(Some(capture), None).await;
    let env = r.request(typ::CAPTURE, json!({})).await.unwrap();
    assert_eq!((env.typ.as_str(), env.parse::<Image>().unwrap().data), (typ::IMAGE, vec![1, 2, 3]));
    fail.store(true, Ordering::SeqCst);
    assert_eq!(r.request(typ::CAPTURE, json!({})).await.unwrap_err(), LinkError::Remote("the screen is locked".into()));
    let r = start(None, None).await;
    assert!(matches!(r.request(typ::CAPTURE, json!({})).await, Err(LinkError::Remote(_))));
}

#[tokio::test(start_paused = true)]
async fn questions() {
    let r = start(None, None).await;
    r.ui.answer(true);
    assert!(r.ask_allow().await);
    // No answer in 2 minutes is no, and the question goes.
    let asked = Instant::now();
    assert!(!r.ask_allow().await);
    assert_eq!(asked.elapsed().as_secs(), 120);
    assert_eq!(r.ui.open.load(Ordering::SeqCst), 0);
    r.ui.answer(true);
    let env = r.request(typ::ASK_SCREEN, json!({"supporter": "Tom", "note": "to see the error"})).await.unwrap();
    assert!(env.parse::<Answer>().unwrap().yes);
    assert_eq!(r.ui.take(), ["allow Tom Auto", "allow Tom Auto", "screen Tom to see the error"]);
}

/// A closed link ends the part with an error and closes its open questions.
#[tokio::test(start_paused = true)]
async fn link_closes() {
    let r = start(None, None).await;
    let service = r.service.clone();
    tokio::spawn(
        async move { service.request(typ::ASK_ALLOW, Some(&json!({"supporter": "Tom", "mode": "auto"}))).await },
    );
    settle().await;
    assert_eq!(r.ui.open.load(Ordering::SeqCst), 1);
    r.service.close();
    assert!(timeout(LONG, r.run).await.unwrap().unwrap().is_err());
    assert_eq!(r.ui.open.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn summary() {
    let mut r = start(None, None).await;
    let sum = json!({"id": "1", "supporter": "Tom", "lines": ["10:00  Checked: disk"],
        "start": "2026-11-26T10:00:00Z", "end": "2026-11-26T10:30:00Z"});
    r.ui.answer(false);
    assert_eq!(r.request(typ::SUMMARY, sum.clone()).await.unwrap().typ, typ::ACK);
    assert_eq!(r.ui.take(), [r#"summary 1 ["10:00  Checked: disk"]"#]);
    assert!(r.got.try_recv().is_err());
    // With "turn off": the ack, then the request.
    r.ui.answer(true);
    assert_eq!(r.request(typ::SUMMARY, sum).await.unwrap().typ, typ::ACK);
    r.next(typ::TURN_OFF).await;
    settle().await;
    assert_eq!(r.ui.take()[1..], ["turned off Ok(())"]);
}

#[tokio::test(start_paused = true)]
async fn idle_reports() {
    let secs = Arc::new(std::sync::atomic::AtomicU64::new(5));
    let s = secs.clone();
    let mut r =
        start(None, Some(Arc::new(move || Some(s.load(Ordering::SeqCst)).filter(|s| *s > 0).map(Duration::from_secs))))
            .await;
    assert_eq!(r.next(typ::IDLE).await, json!({"sec": 5}));
    // Nothing is said while it is not known.
    secs.store(0, Ordering::SeqCst);
    sleep(IDLE_EVERY + Duration::from_secs(1)).await;
    assert!(r.got.try_recv().is_err());
    secs.store(95, Ordering::SeqCst);
    sleep(IDLE_EVERY - Duration::from_secs(2)).await;
    assert!(r.got.try_recv().is_err());
    assert_eq!(r.next(typ::IDLE).await, json!({"sec": 95}));
}

#[tokio::test(start_paused = true)]
async fn actions() {
    let mut r = start(None, None).await;
    // From any thread, as the windows do.
    let part = r.part.clone();
    std::thread::spawn(move || part.end_session(false)).join().unwrap();
    assert_eq!(r.next(typ::END_SESSION).await, json!({"turn_off": false}));
    r.part.screen_view(true);
    assert_eq!(r.next(typ::SCREEN_TOGGLE).await, json!({"on": true}));
    settle().await;
    assert!(r.ui.take().is_empty(), "both went well");
    r.part.end_session(true);
    assert_eq!(r.next(typ::END_SESSION).await, json!({"turn_off": true}));
    settle().await;
    assert_eq!(r.ui.take(), ["turned off Ok(())"]);

    r.refuse.store(true, Ordering::SeqCst);
    let acts: [fn(&Arc<Link>); 3] = [|p| p.end_session(false), |p| p.screen_view(false), |p| p.turn_off()];
    for act in acts {
        act(&r.part);
        settle().await;
    }
    let no = r#"Remote("no")"#;
    assert_eq!(
        r.ui.take(),
        [format!("failed end_session {no}"), format!("failed screen_toggle {no}"), format!("turned off Err({no})")]
    );
}

#[tokio::test(start_paused = true)]
async fn turn_off_command() {
    for (confirmed, refuse, want) in
        [(true, false, Ok(true)), (false, false, Ok(false)), (true, true, Err(LinkError::Remote("no".into())))]
    {
        let (near, far) = pipe();
        let (service, mut got, refused) = service_end(far);
        refused.store(refuse, Ordering::SeqCst);
        let off = tokio::spawn(turn_off(near, move |supporter| async move {
            assert_eq!(supporter, "Tom");
            confirmed
        }));
        let hello = got.recv().await.unwrap();
        assert!(hello.typ == typ::PART_HELLO && hello.body.unwrap().get().contains("turn_off"));
        service.notify(typ::STATUS, Some(&Status { supporter: "Tom".into(), ..Default::default() })).await.unwrap();
        assert_eq!(off.await.unwrap(), want);
        assert_eq!(got.recv().await.map(|e| e.typ), confirmed.then(|| typ::TURN_OFF.into()));
    }
    // A service that says nothing, and one that goes.
    let (near, _far) = pipe();
    assert!(matches!(turn_off(near, |_| async { true }).await, Err(LinkError::Failed(_))));
    let (near, far) = pipe();
    let (off, _) = tokio::join!(turn_off(near, |_| async { true }), async {
        far.read().await.unwrap();
        far.close().await
    });
    assert!(off.is_err());
}

#[test]
fn display_names() {
    for (lang, name, want) in [
        ("en", "Tom", "Tom"),
        ("en", " \x1b[2JTom\u{202e} ", "[2JTom"),
        ("en", "", "Your supporter"),
        ("de", "\x07", "Ihr Helfer"),
        ("en", &"x".repeat(100), &"x".repeat(80)),
    ] {
        assert_eq!(display_name(lang, name), want);
    }
}
