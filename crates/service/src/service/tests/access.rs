//! Being reachable, updates, and turning permanent access off.

use super::*;

const NO_ROUTE: fn() -> RelayError = || RelayError::Conn("no route".into());

/// The waits between the service's connects.
fn gaps(r: &Rig) -> Vec<u64> {
    r.relay.connects().windows(2).map(|w| (w[1] - w[0]).as_millis() as u64 / 1000).collect()
}

#[tokio::test(start_paused = true)]
async fn device_loop_backoff() {
    let mut r = Rig::new();
    r.pairing().paired = Some(t0() - chrono::TimeDelta::days(1));
    r.relay.fail_connects((0..8).map(|_| NO_ROUTE()));
    r.relay.fail_connects((0..8).map(|_| RelayError::UnknownDevice));
    r.start_offline();
    sleep(secs(3600)).await;
    assert!(r.relay.online());
    assert_eq!(gaps(&r), [1, 2, 4, 8, 16, 32, 60, 60, 15, 30, 60, 120, 240, 480, 600, 600]);

    // Up for a minute: the backoff starts again.
    r.relay.drop_device(NO_ROUTE());
    sleep(secs(2)).await;
    assert!(r.relay.online());
    // The relay knew the device in between: so does the other one.
    r.relay.drop_device(RelayError::UnknownDevice);
    sleep(secs(80)).await;
    assert_eq!(gaps(&r)[17..], [1 + 15]);
    // device.json can't be read: a minute, and the service stays.
    r.store.fail(StoreCall::Load, "sharing violation");
    r.relay.drop_device(NO_ROUTE());
    sleep(secs(100)).await;
    assert!(!r.relay.online());
    r.store.fail(StoreCall::Load, "");
    sleep(secs(25)).await;
    assert!(r.relay.online() && !r.removed());
    assert_eq!(gaps(&r)[18..], [65 + 1 + 120]);
}

/// Setup starts the service before the supporter has registered the device, so
/// its first connects find an unknown device. While the pairing is recent the
/// service tries every 15 s; after that it backs off.
#[tokio::test(start_paused = true)]
async fn new_pairing_is_online_soon() {
    let mut r = Rig::new();
    r.relay.set_unknown(true);
    r.start_offline();
    sleep(secs(262)).await;
    r.relay.set_unknown(false);
    sleep(secs(16)).await;
    assert!(r.relay.online());

    let mut r = Rig::new();
    r.relay.set_unknown(true);
    r.start_offline();
    sleep(secs(820)).await;
    let gaps = gaps(&r);
    assert!(gaps[..40].iter().all(|g| *g == 15), "{gaps:?}");
    assert_eq!(gaps[40..], [30, 60, 120]);
    // A new pairing is recent again.
    let mut st = r.st.clone();
    st.pairing.as_mut().unwrap().paired = Some(t0() + chrono::TimeDelta::seconds(810));
    r.store.set_state(Some(st));
    sleep(secs(262)).await;
    assert_eq!(self::gaps(&r)[43..], [240, 15, 15]);
}

#[tokio::test(start_paused = true)]
async fn ends_when_not_paired() {
    let mut r = Rig::new();
    r.store.set_state(None);
    r.sessions.logon(1, alice(), true);
    r.start_offline();
    assert_eq!(r.ended().await, Err(RunError::NotPaired));
    assert!(r.relay.connects().is_empty() && r.launcher.procs().is_empty());
    assert_eq!(r.updates.confirmed(), 1);

    let mut r = Rig::new();
    r.store.set_state(Some(State { pairing: None, ..r.st.clone() }));
    r.start_offline();
    assert_eq!(r.ended().await, Err(RunError::NotPaired));

    // Deleted later. The shell removes the service then, not run.
    let mut r = Rig::new();
    r.start().await;
    r.store.set_state(None);
    r.relay.drop_device(NO_ROUTE());
    assert_eq!(r.ended().await, Err(RunError::NotPaired));
    assert!(!r.removed());

    // A file that can't be read is not the end.
    let mut r = Rig::new();
    r.store.fail(StoreCall::Load, "disk");
    r.start_offline();
    sleep(secs(59)).await;
    r.store.fail(StoreCall::Load, "");
    assert_eq!(r.s.run(&r.cancel).await, Err(RunError::RunTwice));
    eventually("device connection", || r.relay.online()).await;
}

/// Windows starts a service again that ends with an error.
#[tokio::test(start_paused = true)]
async fn a_crash_is_an_error() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    r.store.on_call(|call| assert_ne!(call, StoreCall::Load, "a bug"));
    r.relay.drop_device(NO_ROUTE());
    assert_eq!(r.ended().await, Err(RunError::Crashed));
    assert!(!r.removed() && r.launcher.procs().iter().all(|p| p.exited()));
}

#[tokio::test(start_paused = true)]
async fn updates_end_the_service() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    eventually("a part", || r.launcher.procs().len() == 1).await;
    let exit = r.updates.exit.lock().unwrap().take().unwrap();
    exit();
    assert_eq!(r.ended().await, Ok(()));
    assert!(r.updates.ended.is_cancelled() && !r.removed() && r.launcher.procs()[0].exited());

    // Updates that end by themselves (no release key) don't end the service.
    let mut r = Rig::new();
    r.d.updates = Some(Arc::new(FakeUpdates { returns: true, ..Default::default() }));
    r.start().await;
    sleep(secs(3600)).await;
    assert!(!r.run.as_ref().unwrap().is_finished());
}

#[tokio::test(start_paused = true)]
async fn confirms_when_the_relay_answers() {
    let mut r = Rig::new();
    r.start().await;
    assert_eq!(r.updates.confirmed(), 1);
    r.relay.drop_device(NO_ROUTE());
    sleep(secs(2)).await;
    assert_eq!(r.updates.confirmed(), 2);

    for (error, confirmed) in [(RelayError::UnknownDevice, 1), (RelayError::BadDeviceKey, 1), (NO_ROUTE(), 0)] {
        let mut r = Rig::new();
        r.relay.fail_connects([error]);
        r.start_offline();
        sleep(SHORT).await;
        assert_eq!(r.updates.confirmed(), confirmed);
    }
}

#[tokio::test(start_paused = true)]
async fn turn_off_from_the_start_menu() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let mut tray = r.part(1, PartKind::Part, silent).await;
    let off = r.part(1, PartKind::TurnOff, silent).await;
    assert_eq!(off.request(typ::TURN_OFF, json!({})).await.unwrap().typ, typ::ACK);
    assert!(r.store.state().is_none(), "answered before device.json was deleted");
    assert_eq!(r.ended().await, Ok(()));
    tray.expect(typ::OFF).await;
    r.events.check_order(&["Delete", "Forget", "Permanent access turned off", "Remove"]);
    assert_eq!(r.relay.forgets(), 1);
    assert!(!r.relay.online() && r.launcher.procs().iter().all(|p| p.exited()));
}

/// A part that connects while the turn-off is under way is told off at once,
/// never that Tom can connect.
#[tokio::test(start_paused = true)]
async fn part_during_a_turn_off() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    // Hold the turn-off at its last step.
    let (go, held) = std::sync::mpsc::channel::<()>();
    let (held, last_step) = (Mutex::new(held), CancellationToken::new());
    let reached = last_step.clone();
    r.d.remove = Arc::new(move || {
        reached.cancel();
        Ok(held.lock().unwrap().recv()?)
    });
    r.start().await;
    let s = r.s.clone();
    let turning_off = tokio::spawn(async move { s.turn_off().await });
    last_step.cancelled().await; // time stands still from here
    let mut late = r.raw_part(1, silent);
    late.conn.notify(typ::PART_HELLO, Some(&PartHello { kind: PartKind::Part })).await.unwrap();
    assert_eq!(late.got.recv().await.unwrap().typ, typ::OFF);
    go.send(()).unwrap();
    turning_off.await.unwrap().unwrap();
    assert_eq!(r.ended().await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn turn_off_with_end_session() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let p = r.part(1, PartKind::Part, silent).await;
    let (s, _) = r.session(Mode::Supervised).await;
    // It fails: the session has ended, permanent access is still on.
    r.store.fail(StoreCall::Delete, "access denied");
    let error = p.request(typ::END_SESSION, json!({"turn_off": true})).await.unwrap_err();
    assert!(matches!(error, LinkError::Remote(_)), "{error:?}");
    assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
    assert!(r.store.state().is_some() && !r.removed() && r.relay.forgets() == 0);
    r.unlocked().await;

    r.store.fail(StoreCall::Delete, "");
    p.answer(yes);
    let (s, _) = r.session(Mode::Supervised).await;
    assert_eq!(p.request(typ::END_SESSION, json!({"turn_off": true})).await.unwrap().typ, typ::ACK);
    assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
    assert_eq!(r.ended().await, Ok(()));
    assert!(r.store.state().is_none() && r.removed());
}

/// A logoff just after the request does not keep it from being carried out.
#[tokio::test(start_paused = true)]
async fn turn_off_as_the_part_goes() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let p = r.part(1, PartKind::Part, silent).await;
    let (s, _) = r.session(Mode::Supervised).await;
    let stop = p.stop.clone();
    r.store.on_call(move |call| {
        if call == StoreCall::Save {
            stop.cancel(); // while the End is being kept
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let _ = p.request(typ::END_SESSION, json!({"turn_off": true})).await;
    assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
    assert_eq!(r.ended().await, Ok(()));
    assert!(r.store.state().is_none() && r.removed());
}

#[tokio::test(start_paused = true)]
async fn turn_off_during_a_session() {
    let mut r = Rig::new();
    r.start().await;
    let (s, _) = r.session(Mode::Auto).await;
    let (off, reason) = tokio::join!(r.s.turn_off(), s.end_reason());
    off.unwrap();
    assert_eq!(reason, proto::REASON_TURNED_OFF);
    assert_eq!(r.ended().await, Ok(()));
    r.events.check_order(&["Delete", "Forget", "Remove"]);
    r.s.turn_off().await.unwrap(); // it is off already
    assert_eq!(r.relay.forgets(), 1);
}

#[tokio::test(start_paused = true)]
async fn turn_off_without_the_relay() {
    let mut r = Rig::new();
    r.relay.fail_connects((0..10).map(|_| NO_ROUTE()));
    r.start_offline();
    sleep(SHORT).await;
    r.s.turn_off().await.unwrap();
    assert_eq!(r.ended().await, Ok(()));
    r.events.check_order(&["Delete", "Forget", "Permanent access turned off", "Remove"]);
}

#[tokio::test(start_paused = true)]
async fn failed_turn_off_changes_nothing() {
    let mut r = Rig::new();
    r.start().await;
    r.store.fail(StoreCall::Delete, "disk");
    let off = r.part(1, PartKind::TurnOff, silent).await;
    let error = off.request(typ::TURN_OFF, json!({})).await.unwrap_err();
    assert_eq!(error, LinkError::Remote("permanent access could not be turned off".into()));
    assert!(r.s.turn_off().await.is_err());
    assert!(!r.removed() && r.relay.forgets() == 0);
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
}

#[tokio::test(start_paused = true)]
async fn part_hello_comes_first() {
    let mut r = Rig::new();
    r.start().await;
    // Turn-off connections can do nothing else.
    let off = r.part(1, PartKind::TurnOff, silent).await;
    assert_eq!(off.request(typ::SCREEN_TOGGLE, json!({"on": true})).await.unwrap_err(), LinkError::Closed);
    soon("its end", off.served).await.unwrap();
    let raw = r.raw_part(1, silent);
    assert_eq!(raw.request(typ::TURN_OFF, json!({})).await.unwrap_err(), LinkError::Closed);
    soon("its end", raw.served).await.unwrap();
    assert!(r.store.state().is_some());
    let part = r.part(1, PartKind::Part, silent).await;
    assert!(matches!(part.request("nonsense", json!({})).await, Err(LinkError::Remote(_))));
}
