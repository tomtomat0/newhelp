//! Permanent sessions.

use super::*;

#[tokio::test(start_paused = true)]
async fn nobody_logged_on() {
    let mut r = Rig::new();
    r.pairing().screen_away = true;
    r.start().await;
    let (s, h) = r.session(Mode::Supervised).await;
    assert!(h.permanent && h.console_user.is_none() && h.idle_sec == -1 && !h.locked && h.screen_away, "{h:?}");
    assert!(h.user == r"NT AUTHORITY\SYSTEM" && h.mode == Mode::Supervised && h.lang == "en", "{h:?}");
    s.run_script("check the date").await;
    assert_eq!(r.scripts(), 1);
    check_error(&s.screenshot().await, proto::ERR_NOBODY_LOGGED_IN);
    check_error(&s.request(t::ASK_SCREEN_VIEW, json!({"note": "look"})).await, proto::ERR_NOBODY_AT_PC);
    r.end(s).await;

    eventually("summary", || r.pending().len() == 1).await;
    let sum = r.pending().pop().unwrap();
    assert!(
        sum.supporter == "Tom" && !sum.id.is_empty() && sum.start - t0() < chrono::TimeDelta::seconds(1),
        "{sum:?}"
    );
    for want in ["09:00  Session started with Tom", "09:00  Checked: check the date", "Session with Tom ended."] {
        assert!(sum.lines.iter().any(|l| l.contains(want)), "{want:?} not in {:?}", sum.lines);
    }
    assert!(r.events.have("Checked: check the date"), "{:?}", r.events.all());
}

#[tokio::test(start_paused = true)]
async fn user_present() {
    let mut r = Rig::new();
    r.pairing().screen_away = true;
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let mut p = r.part(1, PartKind::Part, capturing).await;
    p.conn.notify(typ::IDLE, Some(&json!({"sec": 42}))).await.unwrap();
    p.conn.notify(typ::IDLE, Some(&json!({"sec": -5}))).await.unwrap();
    sleep(secs(3)).await;

    let (s, h) = r.session(Mode::Auto).await;
    assert!(h.console_user == Some(alice()) && h.idle_sec == 45 && !h.locked && h.screen_away, "{h:?}");
    let st = p.status(|s| s.connected).await;
    assert!(st.supporter == "Tom" && st.mode == Some(Mode::Auto) && st.screen_on && st.lang == "en", "{st:?}");
    s.run_script("restart the printer").await;
    loop {
        let a: link::Activity = p.expect(typ::ACTIVITY).await.parse().unwrap();
        if a.line == "09:00  Ran: restart the printer" {
            break;
        }
    }
    let env = s.screenshot().await;
    assert_eq!(env.typ, t::IMAGE, "{env:?}");
    assert_eq!(env.parse::<proto::Image>().unwrap().data, b"PNG!");
    p.expect(typ::CAPTURE).await;
    r.end(s).await;
    p.status(|s| !s.connected).await;
    assert!(r.pending().is_empty(), "the client was there");
}

#[tokio::test(start_paused = true)]
async fn screen_view() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    // Without a part there is nobody to take the picture.
    let (s, h) = r.session(Mode::Supervised).await;
    assert!(!h.screen_away && h.idle_sec == -1);
    check_error(&s.screenshot().await, proto::ERR_SCREEN_VIEW_OFF);
    let mut p = r.part(1, PartKind::Part, capturing).await;
    assert_eq!(p.request(typ::SCREEN_TOGGLE, json!({"on": true})).await.unwrap().typ, typ::ACK);
    p.status(|s| s.connected && s.screen_on).await;
    assert_eq!(s.screenshot().await.typ, t::IMAGE);
    p.request(typ::SCREEN_TOGGLE, json!({"on": false})).await.unwrap();
    check_error(&s.screenshot().await, proto::ERR_SCREEN_VIEW_OFF);
    // Asking asks the console's part.
    p.answer(no);
    let env = s.request(t::ASK_SCREEN_VIEW, json!({"note": "the dialog"})).await;
    assert_eq!(env.parse::<proto::ScreenView>().unwrap(), proto::ScreenView { on: false });
    p.answer(|env| {
        if env.typ == typ::ASK_SCREEN {
            let q: link::AskScreen = env.parse().unwrap();
            assert_eq!((&*q.supporter, &*q.note), ("Tom", "the dialog"));
        }
        capturing(env)
    });
    let env = s.request(t::ASK_SCREEN_VIEW, json!({"note": "the dialog"})).await;
    assert_eq!(env.parse::<proto::ScreenView>().unwrap(), proto::ScreenView { on: true });
    assert_eq!(s.screenshot().await.typ, t::IMAGE);
    // No part, no picture; a part that does not answer, none either.
    p.answer(silent);
    let id = s.send(t::SCREENSHOT, &json!({})).await;
    let env = timeout(secs(40), s.ch.recv()).await.unwrap().map(|b| proto::decode(&b).unwrap()).unwrap();
    assert_eq!(env.id, id);
    check_error(&env, "screen could not be captured: the session part did not answer");
    p.close().await;
    check_error(&s.screenshot().await, "screen could not be captured: the session part is not running");
}

#[tokio::test(start_paused = true)]
async fn locked_screen() {
    let mut r = Rig::new();
    r.pairing().screen_away = true;
    r.sessions.logon(1, alice(), true);
    r.sessions.set_locked(1, true);
    r.start().await;
    let _p = r.part(1, PartKind::Part, capturing).await;
    let (s, h) = r.session(Mode::Supervised).await;
    assert!(h.console_user.is_some() && h.locked, "{h:?}");
    check_error(&s.screenshot().await, proto::ERR_SCREEN_LOCKED);
    check_error(&s.request(t::ASK_SCREEN_VIEW, json!({})).await, proto::ERR_NOBODY_AT_PC);
    r.end(s).await;
    eventually("summary", || r.pending().len() == 1).await;
}

#[tokio::test(start_paused = true)]
async fn session_lock() {
    let mut r = Rig::new();
    r.start().await;
    let unsafe_folder: fn() -> device::Error = || device::Error::Unsafe(r"C:\ProgramData\NewHelp".into());
    let broken: fn() -> device::Error = || device::Error::Other(anyhow::anyhow!("disk on fire"));
    for (error, message) in [
        (None, proto::ERR_PC_BUSY),
        (Some(unsafe_folder), proto::ERR_DATA_FOLDER_UNSAFE),
        (Some(broken), proto::ERR_SESSION_LOCK),
    ] {
        r.lock.hold(error.is_none());
        r.lock.fail(error);
        let s = r.connect(Mode::Supervised).await;
        check_error(&s.recv().await, message);
        assert!(s.try_recv().await.is_err(), "still open");
        assert_eq!(r.scripts(), 0);
    }
    r.lock.fail(None);
    r.lock.hold(false);
    let (s, _) = r.session(Mode::Supervised).await;
    // One session at a time.
    check_error(&r.connect(Mode::Supervised).await.recv().await, proto::ERR_PC_BUSY);
    r.end(s).await;
}

#[tokio::test(start_paused = true)]
async fn wrong_key() {
    let mut r = Rig::new();
    r.start().await;
    if let Ok(s) = r.handshake(r.relay.call(), &new_key()).await {
        assert!(s.try_recv().await.is_err());
    }
    assert_eq!((r.scripts(), r.lock.tries()), (0, 0));
    let (s, _) = r.session(Mode::Supervised).await;
    // Stopping the service ends the session.
    let (reason, stopped) = tokio::join!(s.end_reason(), r.stop());
    assert_eq!(stopped, Ok(()));
    assert_ne!(reason, proto::REASON_ENDED_AT_PC);
}

impl Rig {
    /// Runs a session that the client ends at the PC.
    async fn end_at_pc(&self, p: &TestPart) {
        let (s, _) = self.session(Mode::Supervised).await;
        assert_eq!(p.request(typ::END_SESSION, json!({})).await.unwrap().typ, typ::ACK);
        assert_eq!(s.end_reason().await, proto::REASON_ENDED_AT_PC);
        self.unlocked().await;
    }
}

#[tokio::test(start_paused = true)]
async fn allow_after_an_end_at_the_pc() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let mut p = r.part(1, PartKind::Part, silent).await;
    r.end_at_pc(&p).await;
    assert!(r.store.state().unwrap().last_client_end.is_some_and(|t| t - t0() < chrono::TimeDelta::seconds(1)));

    sleep(secs(600)).await;
    p.answer(no);
    let s = r.connect(Mode::Auto).await;
    let q: link::AskAllow = p.expect(typ::ASK_ALLOW).await.parse().unwrap();
    assert!(q.supporter == "Tom" && q.mode == Mode::Auto);
    assert_eq!(s.recv().await.typ, t::DENIED);
    r.unlocked().await;

    p.answer(yes);
    let (s, _) = r.session(Mode::Supervised).await;
    p.expect(typ::ASK_ALLOW).await;
    r.end(s).await;

    // No answer in 2 minutes.
    p.answer(silent);
    let asked = tokio::time::Instant::now();
    let s = r.connect(Mode::Supervised).await;
    let env = timeout(secs(130), s.ch.recv()).await.unwrap().map(|b| proto::decode(&b).unwrap()).unwrap();
    assert_eq!((env.typ.as_str(), asked.elapsed().as_secs()), (t::DENIED, 120));
    r.unlocked().await;

    // More than an hour later nobody is asked.
    sleep(secs(51 * 60)).await;
    while p.got.try_recv().is_ok() {}
    let (s, _) = r.session(Mode::Supervised).await;
    p.none(typ::ASK_ALLOW).await;
    r.end(s).await;
}

/// Windows sets the clock while the service runs. After a restart there is
/// nothing but the clock.
#[tokio::test(start_paused = true)]
async fn allow_when_the_clock_changes() {
    for hours in [2, -2] {
        let mut r = Rig::new();
        let (now, ahead) = (r.d.now.clone(), Arc::new(Mutex::new(chrono::TimeDelta::zero())));
        let set = ahead.clone();
        r.d.now = Arc::new(move || now() + *ahead.lock().unwrap());
        r.sessions.logon(1, alice(), true);
        r.start().await;
        let p = r.part(1, PartKind::Part, no).await;
        r.end_at_pc(&p).await;
        *set.lock().unwrap() = chrono::TimeDelta::hours(hours);
        assert_eq!(r.connect(Mode::Supervised).await.recv().await.typ, t::DENIED, "{hours}");
        r.unlocked().await;
        sleep(secs(3600)).await;
        let (s, _) = r.session(Mode::Supervised).await;
        r.end(s).await;
    }

    for (minutes, asked) in [(59, true), (61, false), (-5, true)] {
        let mut r = Rig::new();
        r.st.last_client_end = Some(t0() - chrono::TimeDelta::minutes(minutes));
        r.sessions.logon(1, alice(), true);
        r.start().await;
        let _p = r.part(1, PartKind::Part, no).await;
        let answer = r.connect(Mode::Supervised).await.recv().await.typ;
        assert_eq!(answer, if asked { t::DENIED } else { t::HELLO }, "{minutes}");
    }
}

#[tokio::test(start_paused = true)]
async fn allow_when_nobody_can_answer() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let mut p = r.part(1, PartKind::Part, yes).await;
    r.end_at_pc(&p).await;
    r.set_locked(1, true).await;
    assert_eq!(r.connect(Mode::Supervised).await.recv().await.typ, t::DENIED);
    p.none(typ::ASK_ALLOW).await;
    // Unlocked, but the part is gone.
    r.unlocked().await;
    r.set_locked(1, false).await;
    p.close().await;
    assert_eq!(r.connect(Mode::Supervised).await.recv().await.typ, t::DENIED);
    r.unlocked().await;
    // Nobody logged on: as usual.
    r.sessions.logoff(1);
    r.event(SessionEvent::Logoff, 1).await;
    let (s, h) = r.session(Mode::Supervised).await;
    assert!(h.console_user.is_none());
    r.end(s).await;
}

#[tokio::test(start_paused = true)]
async fn end_at_the_pc_is_kept_if_it_cannot_be_saved() {
    let mut r = Rig::new();
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let p = r.part(1, PartKind::Part, silent).await;
    r.store.fail(StoreCall::Save, "disk full");
    r.end_at_pc(&p).await;
    assert!(r.diag.have("disk full"));
    assert_eq!(r.store.state().unwrap().last_client_end, None);
    p.answer(no);
    assert_eq!(r.connect(Mode::Supervised).await.recv().await.typ, t::DENIED);
    // The next change writes it.
    r.store.fail(StoreCall::Save, "");
    r.event(SessionEvent::Lock, 7).await;
    assert!(r.store.state().unwrap().last_client_end.is_some());
}
