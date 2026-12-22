//! Summaries of sessions the client may have missed.

use super::*;
use chrono::TimeDelta;

fn old(id: &str, hours_ago: i64) -> Summary {
    let start = t0() - TimeDelta::hours(hours_ago);
    Summary {
        id: id.into(),
        start,
        end: start + TimeDelta::minutes(5),
        supporter: "Tom".into(),
        lines: vec!["x".into()],
    }
}

/// What happens during a session: seconds that pass, or a change.
#[derive(Clone, Copy, Debug)]
enum Then {
    Wait(u64),
    Lock(bool),
    PartGoes,
    PartComes,
}
use Then::*;

#[tokio::test(start_paused = true)]
async fn kept_unless_the_client_was_there() {
    let cases: [(&str, &[Then], bool); 7] = [
        ("present all the time", &[PartComes, Wait(600)], false),
        ("locked 20 %", &[PartComes, Wait(240), Lock(true), Wait(120), Lock(false), Wait(240)], false),
        ("locked 30 %", &[PartComes, Wait(210), Lock(true), Wait(180), Lock(false), Wait(210)], true),
        ("locked at the end", &[PartComes, Wait(540), Lock(true), Wait(60)], true),
        ("part gone at the end", &[PartComes, Wait(540), PartGoes, Wait(60)], true),
        ("part came late", &[Wait(300), PartComes, Wait(300)], true),
        ("no part", &[Wait(600)], true),
    ];
    for (what, course, kept) in cases {
        let mut r = Rig::new();
        r.sessions.logon(1, alice(), true);
        r.start().await;
        let mut part = None;
        if let PartComes = course[0] {
            part = Some(r.part(1, PartKind::Part, silent).await);
        }
        let (s, _) = r.session(Mode::Supervised).await;
        for then in course {
            match *then {
                Wait(n) => sleep(secs(n)).await,
                Lock(on) => r.set_locked(1, on).await,
                PartGoes => part.take().unwrap().close().await,
                PartComes if part.is_none() => part = Some(r.part(1, PartKind::Part, silent).await),
                PartComes => {}
            }
        }
        r.end(s).await;
        sleep(SHORT).await;
        let pending = r.pending();
        assert_eq!(pending.len(), kept as usize, "{what}");
        if let [sum] = &pending[..] {
            assert_eq!((sum.end - sum.start).num_seconds(), 600, "{what}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn shown_at_the_next_logon() {
    let mut r = Rig::new();
    r.pairing().screen_away = true;
    r.sessions.logon(1, alice(), true);
    r.start().await;
    let p = r.part(1, PartKind::Part, capturing).await;
    let (s, _) = r.session(Mode::Supervised).await;
    s.run_script("before logoff").await;
    // The user logs off: the part goes, the session stays.
    p.close().await;
    r.sessions.logoff(1);
    r.event(SessionEvent::Logoff, 1).await;
    check_error(&s.screenshot().await, proto::ERR_NOBODY_LOGGED_IN);
    s.run_script("after logoff").await;
    r.end(s).await;
    eventually("summary", || r.pending().len() == 1).await;

    r.sessions.logon(1, alice(), true);
    r.event(SessionEvent::Logon, 1).await;
    eventually("a new part", || r.launcher.procs().len() == 2).await;
    let mut p = r.part(1, PartKind::Part, silent).await;
    let (_, sum) = p.summary().await;
    assert_eq!(sum.id, r.pending()[0].id);
    let lines = sum.lines.join("\n");
    assert!(lines.contains("before logoff") && lines.contains("after logoff"), "{lines}");
}

#[tokio::test(start_paused = true)]
async fn shown_one_after_the_other() {
    let mut r = Rig::new();
    r.seed_summaries(&[old("a", 2), old("b", 1)]);
    r.sessions.logon(1, alice(), true);
    r.sessions.set_locked(1, true);
    r.sessions.logon(2, user("Bob", "S-2"), false);
    r.start().await;
    let mut p = r.part(1, PartKind::Part, silent).await;
    let mut other = r.part(2, PartKind::Part, silent).await;
    p.none(typ::SUMMARY).await;

    r.set_locked(1, false).await;
    let (id, sum) = p.summary().await;
    assert_eq!((sum.id.as_str(), r.pending().len()), ("a", 2));
    p.conn.reply(&id, Reply::ack()).await.unwrap();
    let (id, sum) = p.summary().await;
    assert_eq!((sum.id.as_str(), r.pending().len()), ("b", 1));
    p.conn.reply(&id, Reply::ack()).await.unwrap();
    eventually("none left", || r.pending().is_empty()).await;

    // One the client saw only half of is shown at its end.
    let (s, _) = r.session(Mode::Supervised).await;
    r.set_locked(1, true).await;
    sleep(secs(300)).await;
    r.set_locked(1, false).await;
    sleep(secs(300)).await;
    r.end(s).await;
    let (_, sum) = p.summary().await;
    assert_eq!((sum.end - sum.start).num_seconds(), 600);
    assert_eq!(r.pending().len(), 1);
    // A part that goes without OK gets it again.
    p.close().await;
    let mut p = r.part(1, PartKind::Part, silent).await;
    assert_eq!(p.summary().await.1.id, sum.id);
    other.none(typ::SUMMARY).await;
}

#[tokio::test(start_paused = true)]
async fn at_most_so_many() {
    let mut r = Rig::new();
    r.seed_summaries(&(0..20).map(|i| old(&format!("s{i}"), 30 - i)).collect::<Vec<_>>());
    r.start().await;
    let (s, _) = r.session(Mode::Supervised).await;
    for i in 0..250 {
        s.run_script(&format!("step {i}")).await;
    }
    r.end(s).await;
    sleep(SHORT).await;
    let pending = r.pending();
    assert_eq!((pending.len(), &*pending[0].id), (20, "s1"));
    // 252 lines: the first 53 make way for a note.
    let lines = &pending[19].lines;
    assert_eq!((lines.len(), &*lines[0]), (200, "(53 lines were not recorded)"));
    assert!(lines[1].ends_with("Checked: step 52") && lines[199].ends_with("Session with Tom ended."), "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn kept_in_memory_while_writing_fails() {
    let mut r = Rig::new();
    r.start().await;
    r.store.fail(StoreCall::SaveJson, "disk full");
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
    eventually("the failure", || r.diag.have("disk full")).await;
    assert_eq!(r.store.file("summaries.json"), None);
    r.store.fail(StoreCall::SaveJson, "");
    r.event(SessionEvent::Lock, 7).await;
    assert_eq!(r.pending().len(), 1);

    // Read while writing fails: not shown again, and removed later.
    r.sessions.logon(1, alice(), true);
    let mut p = r.part(1, PartKind::Part, silent).await;
    let (id, _) = p.summary().await;
    r.store.fail(StoreCall::SaveJson, "disk full");
    p.conn.reply(&id, Reply::ack()).await.unwrap();
    p.none(typ::SUMMARY).await;
    r.set_locked(1, false).await;
    p.none(typ::SUMMARY).await;
    assert_eq!(r.pending().len(), 1);
    r.store.fail(StoreCall::SaveJson, "");
    r.event(SessionEvent::Lock, 7).await;
    assert!(r.pending().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_file_is_left_alone() {
    let mut r = Rig::new();
    r.seed_summaries(&[old("a", 2), old("b", 1)]);
    let seeded = r.store.file("summaries.json");
    r.start().await;
    r.store.fail(StoreCall::LoadJson, "sharing violation");
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
    eventually("the failure", || r.diag.have("sharing violation")).await;
    assert_eq!(r.store.file("summaries.json"), seeded);
    r.store.fail(StoreCall::LoadJson, "");
    r.event(SessionEvent::Lock, 7).await;
    let pending = r.pending();
    assert!(pending.len() == 3 && pending[0].id == "a" && pending[1].id == "b", "{pending:?}");

    // So is one of a version from the future; the summary in memory is shown.
    let mut r = Rig::new();
    let future = br#"{"v":2,"pending":[{"id":"z"}],"more":true}"#;
    r.store.set_file("summaries.json", future);
    r.sessions.logon(1, alice(), true);
    r.sessions.set_locked(1, true);
    r.start().await;
    let mut p = r.part(1, PartKind::Part, silent).await;
    let (s, _) = r.session(Mode::Supervised).await;
    r.end(s).await;
    eventually("the failure", || r.diag.have("version 2")).await;
    assert_eq!(r.store.file("summaries.json").as_deref(), Some(&future[..]));
    r.set_locked(1, false).await;
    let (_, sum) = p.summary().await;
    assert!(sum.id != "z" && sum.supporter == "Tom");
}
