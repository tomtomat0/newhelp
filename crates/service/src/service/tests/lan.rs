//! Being reachable in the local network.

use super::*;
use crate::NetLan;
use nh_core::lan::{dial_device, Finder};

impl Rig {
    /// Lets the service listen in a fake local network.
    fn with_lan(&mut self) -> Arc<FakeLan> {
        let lan = Arc::new(FakeLan::default());
        self.d.lan = Some(Arc::new(lan.clone()));
        lan
    }

    async fn lan_session(&self, lan: &FakeLan) -> (Supporter, Hello) {
        let s = self.handshake(lan.call().expect("not listening"), &self.supporter).await.unwrap();
        s.send(t::START, &Start { mode: Mode::Supervised }).await;
        let hello = s.hello().await;
        (s, hello)
    }
}

#[tokio::test(start_paused = true)]
async fn sessions_as_through_the_relay() {
    let mut r = Rig::new();
    let lan = r.with_lan();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    eventually("listener", || lan.listening()).await;
    assert_eq!(lan.listens()[0].0, r.st.device_id);
    let mut p = r.part(1, PartKind::Part, silent).await;

    let (s, hello) = r.lan_session(&lan).await;
    assert!(hello.permanent);
    assert_eq!(p.status(|s| s.connected).await.supporter, "Tom");
    s.run_script("look").await;
    // Losing the relay does not end it, and there is one session at a time.
    r.relay.drop_device(RelayError::Conn("gone".into()));
    sleep(secs(2)).await;
    check_error(&r.connect(Mode::Supervised).await.recv().await, proto::ERR_PC_BUSY);
    s.run_script("look again").await;
    // The client's End counts for both ways.
    p.request(typ::END_SESSION, json!({})).await.unwrap();
    assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
    r.unlocked().await;
    p.answer(no);
    let s = r.handshake(lan.call().unwrap(), &r.supporter).await.unwrap();
    s.send(t::START, &Start { mode: Mode::Supervised }).await;
    assert_eq!(s.recv().await.typ, t::DENIED);
    assert_eq!(r.updates.confirmed(), 2, "only the relay's answers count");
    assert_eq!(r.stop().await, Ok(()));
    assert!(!lan.listening());
}

#[tokio::test(start_paused = true)]
async fn strangers_get_nothing() {
    let mut r = Rig::new();
    let lan = r.with_lan();
    r.start().await;
    eventually("listener", || lan.listening()).await;
    let stranger = r.handshake(lan.call().unwrap(), &new_key()).await;
    if let Ok(s) = stranger {
        assert!(s.try_recv().await.is_err());
    }
    assert_eq!((r.scripts(), r.lock.tries()), (0, 0));
    // Many that say nothing keep the supporter out for seconds only, and those
    // on the relay not at all.
    let silent: Vec<_> = (0..20).map(|_| lan.call().unwrap()).collect();
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
    let waited = tokio::time::Instant::now();
    let conn = lan.call().unwrap();
    let s = r.handshake(conn, &r.supporter).await.unwrap();
    assert!(waited.elapsed() < secs(31), "{:?}", waited.elapsed());
    drop((s, silent));
}

#[tokio::test(start_paused = true)]
async fn listens_again_when_the_network_fails() {
    let mut r = Rig::new();
    let lan = r.with_lan();
    r.start().await;
    eventually("listener", || lan.listening()).await;
    sleep(secs(100)).await;
    lan.fail(true);
    sleep(secs(200)).await;
    let at = lan.listens();
    let gaps: Vec<_> = at.windows(2).skip(1).map(|w| (w[1].1 - w[0].1).as_secs()).collect();
    assert_eq!(gaps, [2, 4, 8, 16, 32, 60, 60]);
    assert!(r.relay.online());
    let told = r.diag.all();
    assert_eq!(told.iter().filter(|l| l.contains("no network")).count(), 1, "{told:?}");
    lan.fail(false);
    sleep(secs(60)).await;
    let (s, _) = r.lan_session(&lan).await;
    r.end(s).await;
}

#[tokio::test(start_paused = true)]
async fn without_a_relay() {
    let mut r = Rig::new();
    r.st.relay_url = String::new();
    let lan = r.with_lan();
    lan.fail(true);
    r.start_offline();
    sleep(secs(100)).await;
    assert_eq!(r.updates.confirmed(), 0, "works before it is reachable");
    lan.fail(false);
    sleep(secs(60)).await;
    assert!(lan.listening());
    assert_eq!(r.updates.confirmed(), 1);
    let (s, _) = r.lan_session(&lan).await;
    r.end(s).await;

    r.s.turn_off().await.unwrap();
    assert_eq!(r.ended().await, Ok(()));
    assert!(r.relay.connects().is_empty() && r.relay.forgets() == 0 && !lan.listening());
    r.events.check_order(&["Delete", "Permanent access turned off", "Remove"]);

    // device.json goes some other way: noticed within a minute.
    let mut r = Rig::new();
    r.st.relay_url = String::new();
    let lan = r.with_lan();
    r.start_offline();
    sleep(secs(600)).await;
    assert_eq!(lan.listens().len(), 1);
    r.store.set_state(None);
    sleep(secs(61)).await;
    assert_eq!(r.ended().await, Err(RunError::NotPaired));
}

#[tokio::test(start_paused = true)]
async fn opens_the_firewall_first() {
    let mut r = Rig::new();
    let lan = r.with_lan();
    let (events, l) = (r.events.clone(), lan.clone());
    r.d.open_firewall = Some(Arc::new(move || {
        assert!(!events.all().is_empty() || !l.listening());
        events.add("Firewall");
        match events.all().len() {
            1 => Err(anyhow::anyhow!("the firewall does not run")),
            _ => Ok(()),
        }
    }));
    r.start().await;
    // Not reachable from everywhere, but tried: it listens anyway.
    eventually("listener", || lan.listening()).await;
    assert!(r.diag.have("the firewall does not run"));
    sleep(secs(3600)).await;
    assert_eq!(r.events.all(), ["Firewall"; 2]);
}

/// Removing the PC at the relay locks the supporter out in the local network
/// too, also after a restart, until the relay knows the PC again.
#[tokio::test(start_paused = true)]
async fn removed_at_the_relay() {
    let mut r = Rig::new();
    r.st.registration = Registration::New;
    let lan = r.with_lan();
    r.start().await;
    eventually("listener", || lan.listening()).await;
    assert_eq!(r.store.state().unwrap().registration, Registration::Known);
    let (s, _) = r.lan_session(&lan).await;
    let late = lan.call().unwrap(); // connected, but no handshake yet
    r.store.fail(StoreCall::Save, "disk full");
    r.relay.set_unknown(true);
    r.relay.drop_device(RelayError::DeviceRemoved);
    s.end_reason().await;
    r.unlocked().await;
    assert!(!lan.listening());
    if let Ok(s) = r.handshake(late, &r.supporter).await {
        assert!(s.try_recv().await.is_err());
    }
    // It could not be written: the next time.
    sleep(secs(3600)).await;
    assert!(!lan.listening() && r.diag.have("disk full"));
    r.store.fail(StoreCall::Save, "");
    sleep(secs(601)).await;
    assert_eq!(r.store.state().unwrap().registration, Registration::Removed);
    let listens = lan.listens().len();
    assert_eq!(r.stop().await, Ok(()));

    (r.st, r.cancel) = (r.store.state().unwrap(), CancellationToken::new());
    r.start_offline();
    sleep(secs(3600)).await;
    assert_eq!(lan.listens().len(), listens);
    r.relay.set_unknown(false);
    sleep(secs(601)).await;
    assert!(r.relay.online() && lan.listening());
    assert_eq!(r.store.state().unwrap().registration, Registration::Known);
    r.unlocked().await;
    let (s, _) = r.lan_session(&lan).await;
    r.end(s).await;

    // A relay that never knew the PC, or has lost its registry, says nothing
    // about the supporter.
    for registration in [Registration::New, Registration::Known] {
        let mut r = Rig::new();
        r.st.registration = registration;
        let lan = r.with_lan();
        r.relay.set_unknown(true);
        r.start_offline();
        sleep(secs(3600)).await;
        assert!(lan.listening());
    }
}

/// A relay that never answers must not keep an update from settling.
#[tokio::test(start_paused = true)]
async fn works_without_its_relay() {
    let mut r = Rig::new();
    let lan = r.with_lan();
    r.relay.fail_connects((0..1000).map(|_| RelayError::Conn("no route".into())));
    r.start_offline();
    sleep(secs(19 * 60)).await;
    assert_eq!(r.updates.confirmed(), 0);
    sleep(secs(2 * 60)).await;
    assert_eq!(r.updates.confirmed(), 1);
    let (s, _) = r.lan_session(&lan).await;
    r.end(s).await;
}

#[tokio::test(start_paused = true)]
async fn set_up_without_the_local_network() {
    let mut r = Rig::new();
    r.st.no_lan = true;
    let lan = r.with_lan();
    r.d.open_firewall = Some(Arc::new(|| panic!("opened the firewall")));
    r.start().await;
    sleep(secs(60)).await;
    assert!(lan.listens().is_empty());
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
}

/// Over real sockets.
#[tokio::test]
async fn real_network() {
    let port = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
    let mut r = Rig::new();
    r.st.relay_url = String::new();
    r.d.lan = Some(Arc::new(NetLan { port }));
    r.start_offline();
    let id = r.st.device_id.clone();
    let finder = Finder { port, timeout: secs(1) };
    let mut addrs = vec![];
    for _ in 0..10 {
        addrs = finder.device(&id).await;
        if !addrs.is_empty() {
            break;
        }
    }
    for _ in 0..2 {
        let conn = dial_device(addrs[0], &id).await.unwrap();
        let s = r.handshake(conn, &r.supporter).await.unwrap();
        s.send(t::START, &Start { mode: Mode::Supervised }).await;
        s.hello().await;
        s.run_script("look").await;
        r.end(s).await;
    }
    assert_eq!(r.stop().await, Ok(()));
    assert!(dial_device(addrs[0], &id).await.is_err());
}
