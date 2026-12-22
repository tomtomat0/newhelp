//! The session parts.

use super::*;

impl Rig {
    async fn launches(&self, n: usize) -> Arc<FakeProc> {
        eventually("a launch", || self.launcher.procs().len() == n).await;
        self.launcher.procs().pop().unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn are_kept_running() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    // Restarted after 2 s, then 4 s; from the start again after 10 minutes.
    for (n, wait, up) in [(1, 2, 0), (2, 4, 0), (3, 2, 600), (4, 4, 0)] {
        let p = r.launches(n).await;
        sleep(secs(up)).await;
        p.exit();
        sleep(secs(wait) - SHORT).await;
        assert_eq!(r.launcher.procs().len(), n, "too soon");
        sleep(2 * SHORT).await;
        assert_eq!(r.launches(n + 1).await.session, 1);
    }
    // A logon gets a part, once.
    r.sessions.logon(3, user("Carl", "S-3"), false);
    r.event(SessionEvent::Logon, 3).await;
    r.event(SessionEvent::Logon, 3).await;
    sleep(SHORT).await;
    let carl = r.launches(6).await;
    assert_eq!(carl.session, 3);
    // Not started again after a logoff.
    r.sessions.logoff(3);
    r.event(SessionEvent::Logoff, 3).await;
    carl.exit();
    sleep(secs(600)).await;
    assert_eq!(r.launcher.procs().len(), 6);
    // A failed launch is tried again.
    r.launcher.fail(true);
    r.sessions.logon(4, user("Dora", "S-4"), false);
    r.event(SessionEvent::Logon, 4).await;
    sleep(SHORT).await;
    r.launcher.fail(false);
    sleep(secs(2)).await;
    assert_eq!(r.launches(7).await.session, 4);

    // Those that don't exit when the service stops are killed.
    let began = tokio::time::Instant::now();
    assert_eq!(r.stop().await, Ok(()));
    assert_eq!(began.elapsed().as_secs(), 5);
    assert!(r.launcher.procs()[4].killed() && r.launcher.procs()[6].killed());
    sleep(secs(600)).await;
    assert_eq!(r.launcher.procs().len(), 7);
}

#[tokio::test(start_paused = true)]
async fn get_status_and_activity() {
    let mut r = Rig::new();
    r.pairing().screen_away = true;
    r.sessions.logon(1, alice(), true);
    r.sessions.logon(2, user("Bob", "S-2"), false);
    r.start().await;
    let mut a = r.part(1, PartKind::Part, silent).await;
    let mut b = r.part(2, PartKind::Part, silent).await;
    let (s, _) = r.session(Mode::Supervised).await;
    for p in [&mut a, &mut b] {
        assert_eq!(p.status(|s| s.connected).await.supporter, "Tom");
    }
    s.run_script("look").await;
    a.expect(typ::ACTIVITY).await;
    b.expect(typ::ACTIVITY).await;
    // Any part may switch screen view off, only the console's on.
    b.request(typ::SCREEN_TOGGLE, json!({"on": false})).await.unwrap();
    a.status(|s| !s.screen_on).await;
    b.request(typ::SCREEN_TOGGLE, json!({"on": true})).await.unwrap();
    check_error(&s.screenshot().await, proto::ERR_SCREEN_VIEW_OFF);
    b.request(typ::END_SESSION, json!({})).await.unwrap();
    assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
}

/// A part that stops reading is dropped instead of holding up the service.
#[tokio::test(start_paused = true)]
async fn that_cannot_keep_up_are_dropped() {
    let mut r = Rig::new();
    r.start().await;
    let (near, far) = tokio::io::duplex(64);
    let conn: DynConn = Arc::new(nh_core::transport::StreamConn::new(near, link::MAX_FRAME));
    let served = tokio::spawn({
        let s = r.s.clone();
        async move { s.serve_part(&CancellationToken::new(), 1, conn).await }
    });
    let far = nh_core::transport::StreamConn::new(far, link::MAX_FRAME);
    use nh_core::transport::MsgConn;
    far.write(br#"{"type":"part_hello","body":{"kind":"part"}}"#).await.unwrap();
    eventually("the part", || !r.s.state().parts.is_empty()).await;
    for _ in 0..400 {
        r.s.broadcast_activity("line");
    }
    soon("its end", served).await.unwrap();
    assert!(r.s.state().parts.is_empty());
    assert_eq!(r.stop().await, Ok(()));
}
