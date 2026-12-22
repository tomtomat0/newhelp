use super::*;
use crate::testing::{fakes, FakeUi};
use futures_util::{SinkExt, StreamExt};
use nh_core::{
    code::parse_code,
    lan::{dial_code, Finder},
    proto::{self, typ, Mode},
    relay_client::{close_code, dial_supporter},
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Mutex,
    },
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, Notify},
    task::JoinHandle,
};
use tokio_tungstenite::{
    tungstenite::{
        handshake::server::{Request, Response},
        protocol::CloseFrame,
        Message,
    },
    WebSocketStream,
};

type Ws = WebSocketStream<TcpStream>;

/// A relay that knows helpers and supporters; it takes any account token.
struct Relay {
    url: String,
    /// The helpers waiting on a channel.
    waiting: Mutex<HashMap<String, Ws>>,
    /// Drops every new connection.
    down: AtomicBool,
    /// Gives out the same channel each time.
    same: AtomicBool,
}

impl Relay {
    async fn start(down: bool) -> Arc<Relay> {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", tcp.local_addr().unwrap());
        let relay = Arc::new(Relay { url, waiting: Default::default(), down: down.into(), same: false.into() });
        let r = relay.clone();
        tokio::spawn(async move {
            while let Ok((conn, _)) = tcp.accept().await {
                if !r.down.load(SeqCst) {
                    tokio::spawn(r.clone().handle(conn));
                }
            }
        });
        relay
    }

    async fn handle(self: Arc<Self>, conn: TcpStream) {
        let mut uri = String::new();
        #[allow(clippy::result_large_err)] // the callback's type
        let take_uri = |r: &Request, resp: Response| {
            uri = r.uri().to_string();
            Ok(resp)
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(conn, take_uri).await else { return };
        let Some(channel) = uri.strip_prefix("/v1/supporter?channel=") else {
            assert_eq!(uri, "/v1/helper");
            let free = |c: &String| !self.waiting.lock().unwrap().contains_key(c);
            let channel = if self.same.load(SeqCst) {
                "1234".into()
            } else {
                std::iter::repeat_with(code::new_digits).find(free).unwrap()
            };
            ws.send(Message::text(format!(r#"{{"type":"channel","channel":"{channel}"}}"#))).await.unwrap();
            self.waiting.lock().unwrap().insert(channel, ws);
            return;
        };
        let helper = self.waiting.lock().unwrap().remove(channel);
        let Some(mut helper) = helper else { return not_found(ws).await };
        // A helper that has closed is gone.
        if timeout(Duration::from_millis(200), helper.next()).await.is_ok() {
            return not_found(ws).await;
        }
        for ws in [&mut helper, &mut ws] {
            if ws.send(Message::text(r#"{"type":"paired","supporter":"Tom"}"#)).await.is_err() {
                return;
            }
        }
        let ((to_helper, from_helper), (to_supporter, from_supporter)) = (helper.split(), ws.split());
        // Either end's close ends both.
        tokio::select! {
            _ = from_helper.forward(to_supporter) => {}
            _ = from_supporter.forward(to_helper) => {}
        }
    }

    fn take(&self, code: &str) -> Ws {
        self.waiting.lock().unwrap().remove(&code[..4]).expect("a helper waits")
    }
}

async fn not_found(mut ws: Ws) {
    let _ = ws.close(Some(CloseFrame { code: close_code::NOT_FOUND.into(), reason: "".into() })).await;
}

/// [`run_with`] with fakes, and what it showed.
struct Rig {
    codes: mpsc::UnboundedReceiver<(String, Reach)>,
    done: JoinHandle<Result<(), ClientError>>,
    cancel: CancelReason,
    ui: Arc<FakeUi>,
    port: u16,
    waits: Arc<Mutex<Vec<u64>>>,
    asked: Arc<Notify>,
    retry: Arc<Notify>,
    relay: Option<Arc<Relay>>,
}

/// A UDP port no other test uses: they run at the same time.
fn free_port() -> u16 {
    std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port()
}

impl Rig {
    fn new(relay: Option<&Arc<Relay>>, lan: bool) -> Rig {
        Rig::with(relay, lan, free_port(), |_, _| ())
    }

    fn with(relay: Option<&Arc<Relay>>, lan: bool, lan_port: u16, edit: impl FnOnce(&mut Deps, &mut Timing)) -> Rig {
        let (ui, _, _, mut d) = fakes();
        let (asked, retry, waits) = <(Arc<Notify>, Arc<Notify>, Arc<Mutex<Vec<u64>>>)>::default();
        let (a, r, w) = (asked.clone(), retry.clone(), waits.clone());
        d.wait_retry = Some(Arc::new(move || {
            let (a, r) = (a.clone(), r.clone());
            Box::pin(async move {
                a.notify_one();
                r.notified().await;
                Ok(())
            })
        }));
        // Backoffs are recorded and take a hundredth of their time.
        let sleep: Arc<dyn Fn(Duration) -> _ + Send + Sync> = Arc::new(move |d: Duration| {
            w.lock().unwrap().push(d.as_secs());
            sleep(d / 100).boxed()
        });
        let mut timing = Timing { sleep, ..Default::default() };
        edit(&mut d, &mut timing);
        let opts = ClientOpts { relay_url: relay.map(|r| r.url.clone()).unwrap_or_default(), lan, lan_port };
        let (tx, codes) = mpsc::unbounded_channel();
        let cancel = CancelReason::new();
        let c = cancel.clone();
        let done = tokio::spawn(async move {
            let on_code = move |code: &str, reach| drop(tx.send((code.to_string(), reach)));
            run_with(&c, opts, d, on_code, timing).await
        });
        Rig { codes, done, cancel, ui, port: lan_port, waits, asked, retry, relay: relay.cloned() }
    }

    async fn code(&mut self, reach: Reach) -> String {
        let (code, r) = timeout(Duration::from_secs(10), self.codes.recv()).await.expect("no code shown").unwrap();
        assert_eq!(r, reach);
        parse_code(&code).unwrap();
        code
    }

    async fn find(&self, code: &str) -> Option<DynConn> {
        let channel = &code[..4];
        let f = Finder { port: self.port, timeout: Duration::from_millis(700) };
        dial_code(*f.code(channel).await.first()?, channel, "Eve").await.ok()
    }

    async fn dial(&self, code: &str, lan: bool) -> DynConn {
        if lan {
            return self.find(code).await.expect("not found in the local network");
        }
        dial_supporter(&self.relay.as_ref().unwrap().url, "token", &code[..4]).await.unwrap()
    }

    /// Claims `code` and then knows another secret.
    async fn guess(&self, code: &str, lan: bool) {
        let conn = self.dial(code, lan).await;
        let wrong = if code.ends_with("0000") { "1111" } else { "0000" };
        assert!(handshake(conn, Role::Supporter, wrong).await.is_err());
    }

    /// Uses `code` rightly: the helpee is asked for a supporter called
    /// `label`, and the session runs to its end.
    async fn session(self, code: &str, lan: bool, label: &str) {
        let conn = self.dial(code, lan).await;
        // The code is used up, but not at the relay by someone in the local
        // network.
        assert!(self.find(code).await.is_none());
        if let (Some(r), false) = (&self.relay, lan) {
            assert!(dial_supporter(&r.url, "token", &code[..4]).await.is_err());
        }
        let ch = handshake(conn, Role::Supporter, &code[5..]).await.unwrap();
        ch.send(&proto::encode(typ::START, "", &proto::Start { mode: Mode::Auto }).unwrap()).await.unwrap();
        assert_eq!(proto::decode(&ch.recv().await.unwrap()).unwrap().typ, typ::HELLO);
        assert_eq!(self.ui.get().asked, [(label.to_string(), Mode::Auto)]);
        ch.send(&proto::encode_empty(typ::END, "")).await.unwrap();
        self.done.await.unwrap().unwrap();
        assert!(ch.recv().await.is_err()); // closed
    }

    /// [`Rig::session`] in the local network once the code is offered there.
    async fn session_when_found(self, code: &str) {
        let f = Finder { port: self.port, timeout: Duration::from_millis(200) };
        while f.code(&code[..4]).await.is_empty() {}
        self.session(code, true, &eve()).await;
    }

    fn waits(&self) -> Vec<u64> {
        self.waits.lock().unwrap().clone()
    }
}

/// How a supporter from the local network is shown.
fn eve() -> String {
    Supporter { name: "Eve".into(), verified: false }.label("de")
}

#[tokio::test]
async fn relay_alone() {
    let relay = Relay::start(false).await;
    let mut r = Rig::new(Some(&relay), false);
    let first = r.code(Reach::Everywhere).await;
    assert!(r.find(&first).await.is_none()); // the local network is off
                                             // An expired code is no failure.
    not_found(relay.take(&first)).await;
    let second = r.code(Reach::Everywhere).await;
    assert!(first != second && r.waits().is_empty());
    // A wrong code, a supporter who drops, and trouble with the relay are.
    r.guess(&second, false).await;
    let third = r.code(Reach::Everywhere).await;
    r.dial(&third, false).await.close().await;
    let fourth = r.code(Reach::Everywhere).await;
    drop(relay.take(&fourth));
    let fifth = r.code(Reach::Everywhere).await;
    assert_eq!(r.waits(), [1, 2, 1]); // the relay has a backoff of its own
    r.session(&fifth, false, "Tom").await;
}

/// Two codes in a row with the same first half, by chance.
#[tokio::test]
async fn same_channel_again() {
    let relay = Relay::start(false).await;
    relay.same.store(true, SeqCst);
    let mut r = Rig::new(Some(&relay), true);
    let first = r.code(Reach::Everywhere).await;
    not_found(relay.take(&first)).await;
    let second = r.code(Reach::Everywhere).await;
    assert!(first[..4] == second[..4] && first != second);
    r.session(&second, false, "Tom").await;
}

#[tokio::test(start_paused = true)]
async fn what_lasted_starts_the_backoff_over() {
    let mut way = Way::<(), ()>::default();
    for (up, next) in [(1, 1), (59, 2), (1, 4), (60, 1), (0, 2)] {
        way.up();
        tokio::time::advance(Duration::from_secs(up)).await;
        way.lost();
        assert_eq!(way.backoff.next().as_secs(), next);
    }
}

#[tokio::test]
async fn relay_alone_unreachable() {
    let relay = Relay::start(true).await;
    let r = Rig::new(Some(&relay), false);
    let e = timeout(Duration::from_secs(20), r.done).await.unwrap().unwrap().unwrap_err();
    assert!(matches!(e, ClientError::RelayUnreachable(_)), "{e}");
    assert_eq!(*r.waits.lock().unwrap(), [1, 2, 4, 8, 16, 30, 30, 30, 30]);
}

#[tokio::test]
async fn no_way_to_connect() {
    let r = Rig::new(None, false);
    assert!(matches!(r.done.await.unwrap(), Err(ClientError::NoConnection)));

    // The ports are taken by a program that does not share them.
    let take = |port| std::net::UdpSocket::bind(("0.0.0.0", port));
    let (port, taken) = loop {
        let port = free_port().min(65534);
        if let (Ok(a), Ok(b)) = (take(port), take(port + 1)) {
            break (port, (a, b));
        }
    };
    let r = Rig::with(None, true, port, |_, _| ());
    match timeout(Duration::from_secs(5), r.done).await {
        Ok(r) => assert!(matches!(r.unwrap(), Err(ClientError::Lan(_)))),
        Err(_) => return eprintln!("skipped: the port is shared here"),
    }
    let relay = Relay::start(false).await;
    let mut r = Rig::with(Some(&relay), true, port, |_, _| ());
    let code = r.code(Reach::Everywhere).await;
    r.guess(&code, false).await;
    let code = r.code(Reach::Everywhere).await;
    // Once the network works again, so does the code there.
    drop(taken);
    r.session_when_found(&code).await;
}

#[tokio::test]
async fn lan_alone() {
    let mut r = Rig::with(None, true, free_port(), |_, t| t.ttl = Duration::from_millis(1500));
    let first = r.code(Reach::LanNoRelay).await;
    let second = r.code(Reach::LanNoRelay).await; // the first has expired
    assert!(first != second && r.waits().is_empty());
    assert!(r.find(&first).await.is_none());
    r.session(&second, true, &eve()).await;
}

#[tokio::test]
async fn relay_and_lan() {
    let relay = Relay::start(false).await;
    for lan in [false, true] {
        let mut r = Rig::new(Some(&relay), true);
        let code = r.code(Reach::Everywhere).await;
        r.session(&code, lan, &if lan { eve() } else { "Tom".into() }).await;
    }
}

/// After five failed handshakes the helpee is asked before there is another
/// code.
#[tokio::test]
async fn guesses() {
    let relay = Relay::start(false).await;
    for (relay, reach) in [(Some(&relay), Reach::Everywhere), (None, Reach::LanNoRelay)] {
        let mut r = Rig::new(relay, true);
        for round in 0..2 {
            for _ in 0..5 {
                let code = r.code(reach).await;
                r.guess(&code, relay.is_none()).await;
            }
            r.asked.notified().await;
            sleep(Duration::from_millis(100)).await;
            assert!(r.codes.try_recv().is_err());
            assert_eq!(r.waits(), [1, 2, 4, 8].repeat(round + 1));
            r.retry.notify_one();
        }
        r.code(reach).await;
    }

    let mut r = Rig::with(None, true, free_port(), |d, _| d.wait_retry = None);
    for _ in 0..5 {
        let code = r.code(Reach::LanNoRelay).await;
        r.guess(&code, true).await;
    }
    assert!(matches!(r.done.await.unwrap(), Err(ClientError::TooManyFailures(5))));

    let give_up = |d: &mut Deps, t: &mut Timing| {
        d.wait_retry = Some(Arc::new(|| Box::pin(async { anyhow::bail!("closed") })));
        t.lan_handshake = Duration::from_millis(100); // supporters stall
    };
    let mut r = Rig::with(None, true, free_port(), give_up);
    let mut stalled = Vec::new();
    for _ in 0..5 {
        let code = r.code(Reach::LanNoRelay).await;
        stalled.push(r.dial(&code, true).await);
    }
    assert!(matches!(r.done.await.unwrap(), Err(ClientError::Retry(e)) if e.to_string() == "closed"));
}

/// Someone in the local network who guesses can't keep out the supporter who
/// was told a code: it goes on working at the relay.
#[tokio::test]
async fn strangers_in_the_lan() {
    let relay = Relay::start(false).await;
    for told in [0, 2] {
        let mut r = Rig::new(Some(&relay), true);
        let mut codes = Vec::new();
        for _ in 0..5 {
            codes.push(r.code(Reach::Everywhere).await);
            r.guess(codes.last().unwrap(), true).await;
        }
        assert!(r.find(&codes[4]).await.is_none());
        // From now on the relay alone; the helpee need not do anything.
        sleep(Duration::from_millis(100)).await;
        assert!(r.codes.try_recv().is_err());
        assert_eq!(r.waits(), [1, 2, 4, 8]);
        if told > 0 {
            r.session(&codes[told], false, "Tom").await;
            continue;
        }
        // A new code is for the relay alone too, and without the relay the
        // helpee is asked.
        r.guess(&codes[4], false).await;
        let code = r.code(Reach::Everywhere).await;
        assert!(r.find(&code).await.is_none());
        relay.down.store(true, SeqCst);
        drop(relay.take(&code));
        r.asked.notified().await;
        r.retry.notify_one();
        let code = r.code(Reach::LanRelayDown).await;
        r.session(&code, true, &eve()).await;
        relay.down.store(false, SeqCst);
    }
}

/// One who only stalls does not hold up the relay's supporter either, and
/// nor does a relay that does not answer hold up the local network.
#[tokio::test]
async fn nobody_holds_up_the_others() {
    let relay = Relay::start(false).await;
    let mut r = Rig::new(Some(&relay), true);
    let code = r.code(Reach::Everywhere).await;
    let _stalls = r.dial(&code, true).await;
    timeout(Duration::from_secs(5), r.session(&code, false, "Tom")).await.unwrap();

    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = Arc::new(Relay {
        url: format!("http://{}", silent.local_addr().unwrap()),
        waiting: Default::default(),
        down: false.into(),
        same: false.into(),
    });
    let mut r = Rig::with(Some(&relay), true, free_port(), |_, t| t.patience = Duration::from_millis(300));
    let code = r.code(Reach::LanRelayDown).await;
    // It answers late after all.
    tokio::spawn(relay.clone().handle(silent.accept().await.unwrap().0));
    let second = r.code(Reach::Everywhere).await;
    assert!(r.waits().is_empty() && code != second);
    r.session(&code, true, &eve()).await;
}

/// A relay connection that says nothing more ends with its code.
#[tokio::test]
async fn a_code_never_outlives_its_time() {
    let relay = Relay::start(false).await;
    let short =
        |_: &mut Deps, t: &mut Timing| (t.ttl, t.grace) = (Duration::from_millis(400), Duration::from_millis(400));
    let mut r = Rig::with(Some(&relay), false, free_port(), short);
    let first = r.code(Reach::Everywhere).await;
    let start = Instant::now();
    assert_ne!(first, r.code(Reach::Everywhere).await);
    assert!(start.elapsed() > Duration::from_millis(600) && r.waits().is_empty());
}

/// While the relay is down the code works in the local network; when it
/// answers there is a new one, and both work.
#[tokio::test]
async fn relay_comes_back() {
    for use_first in [true, false] {
        let relay = Relay::start(true).await;
        let mut r = Rig::new(Some(&relay), true);
        let first = r.code(Reach::LanRelayDown).await;
        while r.waits().len() < 4 {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(r.codes.try_recv().is_err());
        relay.down.store(false, SeqCst);
        let second = r.code(Reach::Everywhere).await;
        assert_ne!(first, second);
        assert_eq!(r.waits()[..4], [1, 2, 4, 8]);
        if use_first {
            r.session(&first, true, &eve()).await;
        } else {
            r.session(&second, false, "Tom").await;
        }
    }
}

/// Trouble with the relay while a code is shown: it goes on working in the
/// local network, and the helpee is told so.
#[tokio::test]
async fn relay_goes_away() {
    let relay = Relay::start(false).await;
    let mut r = Rig::new(Some(&relay), true);
    let code = r.code(Reach::Everywhere).await;
    relay.down.store(true, SeqCst);
    drop(relay.take(&code));
    assert_eq!(r.code(Reach::LanRelayDown).await, code);
    // A new round shows a code at once, without asking the relay first.
    r.guess(&code, true).await;
    let next = r.code(Reach::LanRelayDown).await;
    assert_ne!(code, next);
    r.session(&next, true, &eve()).await;
}

/// The relay's code expiring ends the round, with every code in it.
#[tokio::test]
async fn relay_code_expires() {
    let relay = Relay::start(true).await;
    let mut r = Rig::new(Some(&relay), true);
    let first = r.code(Reach::LanRelayDown).await;
    relay.down.store(false, SeqCst);
    let second = r.code(Reach::Everywhere).await;
    not_found(relay.take(&second)).await;
    let third = r.code(Reach::Everywhere).await;
    assert!(r.find(&first).await.is_none());
    r.session(&third, true, &eve()).await;
}

#[tokio::test]
async fn cancelled_while_waiting() {
    let mut r = Rig::new(None, true);
    let code = r.code(Reach::LanNoRelay).await;
    r.cancel.cancel();
    assert!(matches!((&mut r.done).await.unwrap(), Err(ClientError::Cancelled)));
    assert!(r.find(&code).await.is_none());
}
