//! Reaching PCs in the local network and through a relay.

use crate::{
    devices::{Device, DeviceList},
    error::Error,
    keys,
    manager::{RelayState, Removed},
    testing::*,
    Options, Relay,
};
use ed25519_dalek::{SigningKey, VerifyingKey};
use nh_core::{
    lan::{Host, Offer, Offered},
    proto::Mode,
    relay_client::{self, RelayError},
    secure::{self, Role, SecureError},
    CancellationToken,
};
use nh_relay::testing::TestRelay;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::mpsc;

fn free_port() -> u16 {
    std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port()
}

fn desk() -> Desk {
    Desk::new(Human::new(Mode::Auto, true))
}

fn via(r: &TestRelay) -> Option<Relay> {
    Some(Relay { url: r.url.clone(), token: r.token.clone() })
}

/// A PC that waits with the code 48295678 in the local network. It tells who
/// connected.
async fn waits_in_lan(port: u16) -> (Host, mpsc::UnboundedReceiver<String>) {
    let host = Host::start("OMA-PC", port).await.unwrap();
    let mut offered = host.offer(Offer::Code { channel: "4829".into() });
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let p = offered.next().await;
        let _ = tx.send(p.supporter.clone());
        match helper_side(p.conn.clone()).await {
            Ok(ch) => drop(Pc::serve(ch, helpful())),
            Err(_) => p.conn.close().await,
        }
    });
    (host, rx)
}

fn is_wrong_code(e: &Error) -> bool {
    match e {
        Error::NotThePc { cause, .. } => is_wrong_code(cause),
        e => matches!(e, Error::Pairing(SecureError::WrongCode)),
    }
}

/// Someone who poses as the PC with the code on `channel`, each time guessing
/// its secret or, with `hang_up`, not saying that the guess was wrong. Counts
/// the connections.
async fn poses_in_lan(port: u16, channel: &str, hang_up: bool) -> (Host, Arc<AtomicUsize>) {
    let host = Host::start("OMA-PC", port).await.unwrap();
    let offer = Offer::Code { channel: channel.into() };
    let mut offered: Offered = host.offer(offer);
    let guesses = Arc::new(AtomicUsize::new(0));
    let n = guesses.clone();
    tokio::spawn(async move {
        let p = offered.next().await;
        n.fetch_add(1, Ordering::Relaxed);
        if !hang_up {
            let _ = secure::handshake(p.conn.clone(), Role::Helper, "0001").await;
        }
        p.conn.close().await;
    });
    (host, guesses)
}

/// A PC that waits with a code at the relay; the result is the code's channel.
async fn waits_at_relay(url: &str) -> String {
    let h = relay_client::dial_helper(url).await.unwrap();
    let channel = h.channel.clone();
    tokio::spawn(async move {
        if h.wait_paired().await.is_ok() {
            match helper_side(h.conn()).await {
                Ok(ch) => drop(Pc::serve(ch, helpful())),
                Err(_) => h.conn().close().await,
            }
        }
    });
    channel
}

#[tokio::test]
async fn code_in_the_local_network() {
    let port = free_port();
    let desk = desk();
    let m = desk.manager(Options { lan_port: Some(port), name: "Tom".into(), ..Default::default() });
    let (_host, mut who) = waits_in_lan(port).await;
    let near = m.nearby(&go_on()).await.unwrap();
    assert_eq!((near.len(), near[0].computer.as_str(), near[0].channel.as_str()), (1, "OMA-PC", "4829"));
    let (id, h) = soon(m.connect(&go_on(), "4829 5678")).await.unwrap();
    assert_eq!((id.as_str(), h.computer.as_str(), h.mode), ("s1", "OMA-PC", Mode::Auto));
    assert_eq!(who.recv().await.unwrap(), "Tom");
    assert_eq!(
        m.get("s1").unwrap().run(&go_on(), "Get-Date", Duration::ZERO, "").await.unwrap().stdout,
        "ran Get-Date"
    );
    m.end_all().await;
    assert!(m.list().is_empty());

    // The code is used up.
    let e = soon(m.connect(&go_on(), "48295678")).await.unwrap_err();
    assert!(matches!(e, Error::CodeUsed), "{e}");
    let e = soon(m.connect(&go_on(), "48291111")).await.unwrap_err();
    assert!(matches!(e, Error::CodeNotInLan), "{e}");
    let (_host, _who) = waits_in_lan(port).await;
    let e = soon(m.connect(&go_on(), "48290000")).await.unwrap_err();
    assert!(is_wrong_code(&e), "{e}");
}

/// Whoever poses as the PC gets one guess at a code, however many ports they
/// answer with and whether or not they admit a wrong guess.
#[tokio::test]
async fn one_guess_for_a_code_in_the_local_network() {
    for hang_up in [false, true] {
        let (port, desk) = (free_port(), desk());
        let m = desk.manager(Options { lan_port: Some(port), ..Default::default() });
        let mut posing = vec![];
        for _ in 0..4 {
            posing.push(poses_in_lan(port, "4829", hang_up).await);
        }
        let guesses = || posing.iter().map(|(_, n)| n.load(Ordering::Relaxed)).sum::<usize>();
        let e = soon(m.connect(&go_on(), "48295678")).await.unwrap_err();
        assert!(matches!(e, Error::NotThePc { .. }) && is_wrong_code(&e) != hang_up, "{e}");
        assert_eq!(guesses(), 1);
        let e = soon(m.connect(&go_on(), "4829 5678")).await.unwrap_err();
        assert!(matches!(e, Error::CodeUsed), "{e}");
        assert_eq!(guesses(), 1);
    }
}

/// The PC is reached through the relay all the same, and the supporter hears
/// of whoever posed as it.
#[tokio::test]
async fn posing_as_a_pc_at_the_relay() {
    let (port, relay, desk) = (free_port(), TestRelay::start(), desk());
    let m = desk.manager(Options { relay: via(&relay), lan_port: Some(port), ..Default::default() });
    let channel = waits_at_relay(&relay.url).await;
    let (_host, guesses) = poses_in_lan(port, &channel, true).await;
    let mut feed = m.feed().subscribe();
    let (id, _) = soon(m.connect(&go_on(), &format!("{channel}5678"))).await.unwrap();
    assert_eq!(guesses.load(Ordering::Relaxed), 1);
    let warning = m.get(&id).unwrap().warning().unwrap();
    assert!(warning.starts_with("warning: ") && warning.contains("answered for this code but"), "{warning}");
    assert_eq!(desk.log.lines("warning")[0]["outcome"], warning);
    let line = until(&mut feed, &warning).await.pop().unwrap().line();
    assert!(line.ends_with(&format!("  OMA-PC  → {warning}")), "{line}");
}

#[tokio::test]
async fn code_with_a_relay() {
    let (port, relay, desk) = (free_port(), TestRelay::start(), desk());
    let m = desk.manager(Options { relay: via(&relay), lan_port: Some(port), ..Default::default() });
    // Not in the local network.
    let channel = waits_at_relay(&relay.url).await;
    soon(m.connect(&go_on(), &format!("{channel}-5678"))).await.unwrap();
    let channel = waits_at_relay(&relay.url).await;
    assert!(soon(m.connect(&go_on(), &format!("{channel}0000"))).await.is_err_and(|e| is_wrong_code(&e)));
    let e = soon(m.connect(&go_on(), "48295678")).await.unwrap_err();
    assert!(matches!(e, Error::Relay(RelayError::NoSuchChannel)), "{e}");
    // Wrong in the local network, unknown at the relay.
    let (_host, _who) = waits_in_lan(port).await;
    assert!(soon(m.connect(&go_on(), "48290000")).await.is_err_and(|e| is_wrong_code(&e)));
    // A relay that is away does not matter in the local network.
    relay.stop();
    let (_host2, _who) = waits_in_lan(port).await;
    soon(m.connect(&go_on(), "48295678")).await.unwrap();
    let bad = desk
        .manager(Options { relay: Some(Relay { url: relay.url.clone(), token: "x".into() }), ..Default::default() });
    assert!(matches!(soon(bad.connect(&go_on(), "48295678")).await, Err(Error::Relay(_))));
}

/// Something accepts the connections in the relay's place and says nothing.
#[tokio::test(start_paused = true)]
async fn a_silent_relay() {
    let desk = desk();
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let m = desk.manager(Options { relay: Some(Relay { url, token: "x".into() }), ..Default::default() });
    let pc = Paired::new(&desk, "Office", 1);
    let no_answer = |e: &RelayError| matches!(e, RelayError::Conn(e) if e == "no answer");
    for target in ["48295678", "Office"] {
        let e = m.connect(&go_on(), target).await.unwrap_err();
        assert!(matches!(&e, Error::Relay(e) if no_answer(e)), "{e}");
    }
    let (infos, state) = m.devices(&go_on()).await.unwrap();
    assert!(infos[0].id == pc.id() && matches!(&state, RelayState::Down(e) if no_answer(e)), "{:?}", state.problem());
    assert!(m.remove_device("Office").await.unwrap_err().to_string().ends_with("no answer"));
}

#[tokio::test]
async fn nowhere_to_connect_and_bad_targets() {
    let desk = desk();
    let m = desk.manager(Options::default());
    assert!(matches!(m.connect(&go_on(), "48295678").await, Err(Error::NoWayToConnect)));
    assert!(matches!(m.nearby(&go_on()).await, Err(Error::LanOff)));
    for bad in ["1234", "1234 567", "123456789"] {
        assert_eq!(m.connect(&go_on(), bad).await.unwrap_err().to_string(), "code must be 8 digits");
    }
    for unknown in ["12ab", "Office", "", " - "] {
        let e = m.connect(&go_on(), unknown).await.unwrap_err();
        assert!(matches!(&e, Error::UnknownDevice { target, .. } if target == unknown.trim()), "{e}");
    }
    let gone = go_on();
    gone.cancel();
    let m = desk.manager(Options { lan_port: Some(free_port()), ..Default::default() });
    assert!(matches!(m.connect(&gone, "48295678").await, Err(Error::Canceled)));
}

/// A PC with permanent access.
#[derive(Clone)]
struct Paired {
    id: [u8; 16],
    key: SigningKey,
    supporter: VerifyingKey,
}

impl Paired {
    fn new(desk: &Desk, name: &str, n: u8) -> Paired {
        let p = Paired {
            id: [n; 16],
            key: SigningKey::from_bytes(&[n; 32]),
            supporter: keys::load_or_create(&desk.files).unwrap().verifying_key(),
        };
        let public_key = p.key.verifying_key().to_bytes().to_vec();
        DeviceList::new(&desk.files).put(Device { id: p.id(), name: name.into(), public_key, paired: None }).unwrap();
        p
    }
    fn id(&self) -> String {
        hex::encode(self.id)
    }
    async fn serve(&self, conn: nh_core::transport::DynConn) {
        match secure::pinned_handshake(conn.clone(), Role::Helper, self.id, &self.key, &self.supporter).await {
            Ok(ch) => drop(Pc::serve(ch, helpful())),
            Err(_) => conn.close().await,
        }
    }
    async fn in_lan(&self, port: u16) -> Host {
        let host = Host::start("OMA-PC", port).await.unwrap();
        let mut offered = host.offer(Offer::Device { id: self.id() });
        let p = self.clone();
        tokio::spawn(async move {
            loop {
                p.serve(offered.next().await.conn).await;
            }
        });
        host
    }
    async fn at_relay(&self, relay: &TestRelay) -> CancellationToken {
        let dev = Arc::new(relay_client::DeviceConn::dial(&relay.url, &self.id(), &self.key).await.unwrap());
        let (stop, p, url) = (CancellationToken::new(), self.clone(), relay.url.clone());
        let stopped = stop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopped.cancelled() => return dev.close().await,
                    t = dev.next() => {
                        let Ok(t) = t else { return };
                        let (conn, account) = relay_client::dial_device_session(&url, &t).await.unwrap();
                        assert_eq!(account, "Tom");
                        p.serve(conn).await;
                    }
                }
            }
        });
        stop
    }
}

#[tokio::test]
async fn paired_pc_in_the_local_network() {
    let (port, desk) = (free_port(), desk());
    let m = desk.manager(Options { lan_port: Some(port), ..Default::default() });
    let pc = Paired::new(&desk, "Müller", 1);
    let e = soon(m.connect(&go_on(), "müller")).await.unwrap_err();
    assert!(
        matches!(&e, Error::DeviceNotInLan(n) if n == "Müller") && e.to_string().contains("another network"),
        "{e}"
    );
    let (infos, relay) = m.devices(&go_on()).await.unwrap();
    assert_eq!(infos[0].line(&relay), format!("Müller  not in this local network  {}", pc.id()));

    let host = pc.in_lan(port).await;
    for target in ["MÜLLER", &pc.id()] {
        soon(m.connect(&go_on(), target)).await.unwrap();
    }
    let (infos, relay) = m.devices(&go_on()).await.unwrap();
    assert_eq!(infos[0].line(&relay), format!("Müller  online (local network)  {}", pc.id()));
    drop(host);

    // Someone else claims to be it.
    let _host = Paired { key: SigningKey::from_bytes(&[9; 32]), ..pc.clone() }.in_lan(port).await;
    let e = soon(m.connect(&go_on(), "Müller")).await.unwrap_err();
    assert!(matches!(e, Error::DeviceHandshake(SecureError::PeerKey)), "{e}");

    assert_eq!(m.remove_device("Müller").await.unwrap(), Removed::HereOnly);
    assert!(m.devices(&go_on()).await.unwrap().0.is_empty());
    assert!(matches!(m.remove_device("Müller").await, Err(Error::UnknownDevice { .. })));
    assert!(matches!(m.remove_device(&pc.id()).await, Err(Error::UnknownDevice { .. })));
}

#[tokio::test]
async fn paired_pc_at_a_relay() {
    let (port, relay, desk) = (free_port(), TestRelay::start(), desk());
    let api = relay_client::Api::new(&relay.url, &relay.token);
    let m = desk.manager(Options { relay: via(&relay), lan_port: Some(port), ..Default::default() });
    let pc = Paired::new(&desk, "Office", 1);
    let relay_error = |e: Error, want: RelayError| assert!(matches!(&e, Error::Relay(r) if *r == want), "{e}");
    relay_error(soon(m.connect(&go_on(), "Office")).await.unwrap_err(), RelayError::NoSuchDevice);
    api.register_device(&pc.id(), &pc.key.verifying_key(), "Office").await.unwrap();
    relay_error(soon(m.connect(&go_on(), "Office")).await.unwrap_err(), RelayError::DeviceOffline);
    // An impostor in the local network does not keep the supporter from the
    // PC, but is not hidden either while the PC is away.
    let impostor = Paired { key: SigningKey::from_bytes(&[9; 32]), ..pc.clone() }.in_lan(port).await;
    let e = soon(m.connect(&go_on(), "Office")).await.unwrap_err();
    assert!(matches!(e, Error::DeviceHandshake(SecureError::PeerKey)), "{e}");
    let online = pc.at_relay(&relay).await;
    soon(m.connect(&go_on(), "Office")).await.unwrap();
    drop(impostor);

    // Its state, a PC the relay does not know, and one only the relay knows.
    let home = Paired::new(&desk, "Home", 2);
    let old = "ff".repeat(16);
    api.register_device(&old, &home.key.verifying_key(), "Old").await.unwrap();
    let (infos, state) = m.devices(&go_on()).await.unwrap();
    let lines: Vec<_> = infos.iter().map(|i| i.line(&state)).collect();
    assert_eq!(
        lines,
        [
            format!("Office  online  {}", pc.id()),
            format!(
                "Home  not registered at the relay (set permanent access up again in a live session)  {}",
                home.id()
            ),
            format!("Old  relay only (no key on this PC; remove with supporter devices remove {old})  {old}"),
        ]
    );
    online.cancel();
    soon(async {
        while m.devices(&go_on()).await.unwrap().0[0].online {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let (infos, state) = m.devices(&go_on()).await.unwrap();
    assert!(infos[0].line(&state).starts_with("Office  offline (last seen 20"), "{}", infos[0].line(&state));

    // Removing.
    assert!(matches!(m.remove_device("Old").await, Err(Error::UnknownDevice { .. })), "only by its ID");
    assert_eq!(m.remove_device(&old).await.unwrap(), Removed::Everywhere);
    assert_eq!(m.remove_device("home").await.unwrap(), Removed::NotAtRelay);
    relay.stop();
    let e = m.remove_device("Office").await.unwrap_err().to_string();
    assert!(e.starts_with("the relay did not remove \"Office\" (nothing was removed; try again): "), "{e}");
    assert!(m
        .remove_device(&old)
        .await
        .unwrap_err()
        .to_string()
        .starts_with(&format!("the relay did not remove {old} (try again): ")));
    let (infos, state) = m.devices(&go_on()).await.unwrap();
    assert!(infos.len() == 1 && matches!(state, RelayState::Down(_)));
    assert_eq!(infos[0].line(&state), format!("Office  state unknown  {}", pc.id()));
    assert!(state.problem().unwrap().starts_with("could not get the PCs' state from the relay: "));
}
