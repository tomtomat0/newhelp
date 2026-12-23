use super::*;
use crate::{
    exec::ExecResult,
    testing::{fakes, run_here, Harness},
};
use nh_core::proto::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use ActivityKind as Act;
use Mode::{Auto, Supervised};

const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

fn note(s: &str) -> String {
    s.into()
}

fn never<T: Send + 'static>() -> BoxFuture<'static, T> {
    Box::pin(std::future::pending())
}

// --- Start and the Allow question ---

#[tokio::test(start_paused = true)]
async fn hello_describes_the_pc() {
    let h = Harness::new(|_, _| ()).await;
    h.start(Auto).await;
    let hello: Hello = h.expect(typ::HELLO, "").await;
    assert_eq!((&*hello.computer, &*hello.user, &*hello.lang, hello.mode), ("PC-OMA", "oma", "de", Auto));
    assert_eq!(hello.version, nh_core::version::VERSION);
    assert_eq!(hello.caps.unwrap(), LEGACY_CAPS);
    assert_eq!(hello.shell, Shell::HERE);
    assert_eq!(h.ui.get().asked, [("Tom".into(), Auto)]);
    assert_eq!(h.ui.last_act(), (Act::Connected, "Tom".into()));

    let h = Harness::new(|_, d| {
        d.info.permanent = true;
        d.pair = Some(Arc::new(|_, _, _| never()));
    })
    .await;
    h.send(typ::START, "", &serde_json::json!({"mode": ""})).await;
    let hello: Hello = h.expect(typ::HELLO, "").await;
    assert_eq!(
        (hello.caps.unwrap(), hello.mode),
        (
            [LEGACY_CAPS, &[cap::PERMANENT_SETUP, cap::PERMANENT]].concat().into_iter().map(String::from).collect(),
            Supervised
        )
    );
}

/// A name from the local network is shown with the remark that nobody vouches
/// for it.
#[tokio::test(start_paused = true)]
async fn unverified_supporter() {
    let s = Supporter { name: "Tom\u{202e}".into(), verified: false };
    let label = s.label("de");
    assert!(label != "Tom" && label.starts_with("Tom"), "{label}");
    let h = Harness::with(s, |_, _| ()).await;
    h.start(Supervised).await;
    h.expect::<Hello>(typ::HELLO, "").await;
    assert_eq!(h.ui.get().asked, [(label.clone(), Supervised)]);
    assert_eq!(h.ui.last_act(), (Act::Connected, label));
}

#[tokio::test(start_paused = true)]
async fn denied() {
    let h = Harness::new(|ui, _| ui.get().allow = Some(false)).await;
    h.start(Supervised).await;
    h.expect::<Denied>(typ::DENIED, "").await;
    assert!(h.ui.get().acts.is_empty());
    assert!(matches!(h.wait().await, Err(ServeError::Denied)));
}

#[tokio::test(start_paused = true)]
async fn first_message_must_be_a_valid_start() {
    for (msg, id, want) in [
        (r#"{"type":"run","id":"1","body":{"script":"Get-Date"}}"#, "1", "expected start"),
        ("garbage", "", "expected start"),
        (r#"{"type":"start","id":"2"}"#, "2", "invalid start"),
        (r#"{"type":"start","id":"3","body":{"mode":7}}"#, "3", "invalid start"),
        (r#"{"type":"start","id":"4","body":{"mode":"root"}}"#, "4", "invalid mode"),
    ] {
        let locked = Arc::new(AtomicUsize::new(0));
        let h = Harness::new(|_, d| d.lock = Some(counting_lock(&locked, &Default::default()))).await;
        h.send_raw(msg).await;
        assert_eq!(h.error(id).await, want);
        assert!(h.ui.get().asked.is_empty());
        assert!(matches!(h.wait().await, Err(ServeError::Protocol(_))));
        assert_eq!(locked.load(SeqCst), 0); // only taken after a valid start
    }
}

#[tokio::test(start_paused = true)]
async fn requests_wait_for_the_answer() {
    let h = Harness::new(|ui, _| ui.get().allow = None).await;
    h.start(Auto).await;
    h.ui.asking().await;
    h.run("r1", "Get-Date").await;
    assert_eq!(h.error("r1").await, "not allowed yet");
    h.send_raw("garbage").await;
    assert_eq!(h.error("").await, "not allowed yet");
    assert_eq!((h.exec.count(), h.ui.closed.load(SeqCst)), (0, 0));

    // The supporter gives up: the question closes.
    h.send(typ::END, "", &End::default()).await;
    let ui = h.ui.clone();
    h.wait().await.unwrap();
    assert_eq!(ui.closed.load(SeqCst), 1);
    assert!(ui.get().acts.is_empty() && ui.get().ended.is_empty());
}

#[tokio::test(start_paused = true)]
async fn question_closes_with_the_connection() {
    let h = Harness::new(|ui, _| ui.get().allow = None).await;
    h.start(Auto).await;
    h.ui.asking().await;
    h.conn.close().await;
    assert!(matches!(h.done.await.unwrap(), Err(ServeError::Connection(_))));
    assert_eq!(h.ui.closed.load(SeqCst), 1);
}

/// Closing the helper is no refusal, whatever the question gives then.
#[tokio::test(start_paused = true)]
async fn cancelled_before_allowed() {
    let h = Harness::new(|_, _| ()).await;
    h.cancel.cancel_with(REASON_TURNED_OFF);
    assert_eq!(h.expect::<End>(typ::END, "").await.reason, REASON_TURNED_OFF);
    assert!(matches!(h.wait().await, Err(ServeError::Cancelled)));

    for answers in [false, true] {
        let h = Harness::new(|ui, _| ui.get().allow = None).await;
        h.start(Supervised).await;
        h.ui.asking().await;
        if answers {
            h.ui.get().allow = Some(false);
        }
        h.cancel.cancel();
        assert_eq!(h.expect::<End>(typ::END, "").await.reason, "helper closed");
        assert_eq!(h.ui.closed.load(SeqCst), 1);
        assert!(matches!(h.wait().await, Err(ServeError::Cancelled)));
    }
}

// --- The session lock ---

fn counting_lock(taken: &Arc<AtomicUsize>, released: &Arc<AtomicUsize>) -> LockFn {
    let (taken, released) = (taken.clone(), released.clone());
    Arc::new(move || {
        taken.fetch_add(1, SeqCst);
        let released = released.clone();
        Ok(Release::new(move || {
            released.fetch_add(1, SeqCst);
        }))
    })
}

#[tokio::test(start_paused = true)]
async fn lock_refused() {
    type Case = (fn() -> LockError, &'static str, fn(&ServeError) -> bool);
    let cases: [Case; 3] = [
        (
            || LockError::Busy { supporter: "Anna".into() },
            ERR_PC_BUSY,
            |e| matches!(e, ServeError::PcBusy { supporter } if supporter == "Anna"),
        ),
        (
            || nh_platform::device::Error::Unsafe("x".into()).into(),
            ERR_DATA_FOLDER_UNSAFE,
            |e| matches!(e, ServeError::SessionLock(_)),
        ),
        (
            || LockError::Failed(anyhow::anyhow!("access is denied")),
            ERR_SESSION_LOCK,
            |e| matches!(e, ServeError::SessionLock(_)),
        ),
    ];
    for (err, message, is) in cases {
        let h = Harness::new(|_, d| d.lock = Some(Arc::new(move || Err(err())))).await;
        h.send(typ::START, "s", &Start { mode: Auto }).await;
        assert_eq!(h.error("s").await, message);
        assert!(h.ui.get().asked.is_empty());
        let e = h.wait().await.unwrap_err();
        assert!(is(&e), "{e:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn lock_held_until_the_end() {
    for allow in [Some(true), Some(false), None] {
        let (taken, released) = <(Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
        let h = Harness::new(|ui, d| {
            ui.get().allow = allow;
            d.lock = Some(counting_lock(&taken, &released));
        })
        .await;
        h.start(Auto).await;
        h.ui.asking().await;
        assert_eq!((taken.load(SeqCst), allow.is_none() && released.load(SeqCst) > 0), (1, false));
        match allow {
            Some(true) => {
                h.expect::<Hello>(typ::HELLO, "").await;
                h.run("r", "Get-Date").await;
                h.expect::<RunResult>(typ::RESULT, "r").await;
                assert_eq!(released.load(SeqCst), 0);
            }
            Some(false) => {
                h.expect::<Denied>(typ::DENIED, "").await;
            }
            None => {}
        }
        if allow != Some(false) {
            h.send(typ::END, "", &End::default()).await;
        }
        let _ = h.wait().await;
        assert_eq!((taken.load(SeqCst), released.load(SeqCst)), (1, 1));
    }
}

// --- run ---

#[tokio::test(start_paused = true)]
async fn supervised_runs_only_what_reads() {
    let h = Harness::started(Supervised).await;
    h.run("1", "\n  Get-Date  \nGet-Item x").await;
    let r: RunResult = h.expect(typ::RESULT, "1").await;
    assert_eq!((&*r.stdout, &*r.stderr, r.exit_code, r.duration_ms), ("fake output", "warn", 3, 42));
    assert_eq!(h.ui.last_act(), (Act::RanReadOnly, note("Get-Date")));

    for (verdict, reason) in [
        (Ok(Verdict::Changes("x is not read-only".into())), "x is not read-only"),
        (Ok(Verdict::Changes(String::new())), "the script may change the computer"),
        (Err(note("no answer")), "could not check the script: no answer"),
    ] {
        *h.cls.verdict.lock().unwrap() = verdict;
        h.run("2", "Restart-Service Audiosrv").await;
        assert_eq!(h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "2").await.reason, reason);
        assert_eq!(h.ui.last_act(), (Act::ApprovalAsked, note("Restart-Service Audiosrv")));
    }
    assert_eq!(h.exec.count(), 1);

    // The hash must be the script's own.
    let script = note("Restart-Service Audiosrv");
    let run = |of: &str| Run {
        approved_sha256: script_hash(of),
        note: "Restart the\u{202e} sound".into(),
        ..run_here(&script)
    };
    h.send(typ::RUN, "3", &run("Get-Date")).await;
    h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "3").await;
    let classified = h.cls.calls.load(SeqCst);
    h.send(typ::RUN, "4", &run(&script)).await;
    h.expect::<RunResult>(typ::RESULT, "4").await;
    assert_eq!((h.exec.count(), h.cls.calls.load(SeqCst)), (2, classified));
    assert_eq!(h.exec.read_only.load(SeqCst), 1);
    assert_eq!(h.ui.last_act(), (Act::RanChange, note("Restart the sound")));

    // A second start does not change the mode.
    h.send(typ::START, "s2", &Start { mode: Auto }).await;
    assert_eq!(h.error("s2").await, "unknown message type");
    h.run("5", "Restart-Service Audiosrv").await;
    h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "5").await;
}

#[tokio::test(start_paused = true)]
async fn auto_runs_everything() {
    let h = Harness::started(Auto).await;
    let secs = |s| Duration::from_secs(s);
    for (i, (asked, want)) in [(0, 120), (-5, 120), (30, 30), (3600, 3600), (i64::MAX, 3600)].into_iter().enumerate() {
        h.send(typ::RUN, "1", &Run { timeout_sec: asked, ..run_here("Stop-Service x") }).await;
        h.expect::<RunResult>(typ::RESULT, "1").await;
        assert_eq!(h.exec.calls.lock().unwrap()[i], (note("Stop-Service x"), secs(want)));
    }
    assert_eq!(h.cls.calls.load(SeqCst), 0);
    assert_eq!(h.ui.last_act(), (Act::RanChange, note("Stop-Service x")));

    *h.exec.result.lock().unwrap() = Err("not found".into());
    h.run("e", "Get-Date").await;
    assert_eq!(h.error("e").await, "start the shell: not found");
}

/// Neither run nor judged nor asked about, also if approved.
#[tokio::test(start_paused = true)]
async fn scripts_for_another_shell() {
    let (other, tool) = if cfg!(windows) { (Shell::Bash, "run_powershell") } else { (Shell::PowerShell, "run_shell") };
    for mode in [Auto, Supervised] {
        let h = Harness::started(mode).await;
        let acts = h.ui.get().acts.len();
        for shell in [other, Shell::Unknown] {
            let r = Run { shell, approved_sha256: script_hash("ls"), ..run_here("ls") };
            h.send(typ::RUN, "1", &r).await;
            let e = h.error("1").await;
            assert!(e.starts_with(ERR_WRONG_SHELL) && e.ends_with(&format!("use {tool}")), "{e}");
        }
        assert_eq!((h.cls.calls.load(SeqCst), h.exec.count(), h.ui.get().acts.len()), (0, 0, acts));
        // What an old supporter sends is for PowerShell.
        h.send_raw(r#"{"type":"run","id":"2","body":{"script":"ls"}}"#).await;
        if cfg!(windows) {
            h.expect::<RunResult>(typ::RESULT, "2").await;
        } else {
            assert!(h.error("2").await.starts_with(ERR_WRONG_SHELL));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn bad_messages_do_not_end_the_session() {
    let h = Harness::started(Auto).await;
    for (msg, id, want) in [
        (r#"{"type":"dance","id":"1"}"#, "1", "unknown message type"),
        ("garbage", "", "unknown message type"),
        (r#"{"type":"run","id":"2","body":{"script":7}}"#, "2", "invalid run"),
        (r#"{"type":"read_file","id":"3","body":{"path":42}}"#, "3", "invalid read_file"),
        // A missing body reads as {}.
        (r#"{"type":"screenshot","id":"4"}"#, "4", ERR_SCREEN_VIEW_OFF),
        (r#"{"type":"screenshot","id":"5","body":null}"#, "5", ERR_SCREEN_VIEW_OFF),
    ] {
        h.send_raw(msg).await;
        assert_eq!(h.error(id).await, want);
    }
    for (typ, id) in [(typ::READ_FILE, "r"), (typ::LIST_DIR, "l"), (typ::WRITE_FILE, "w")] {
        h.send_raw(&format!(r#"{{"type":"{typ}","id":"{id}"}}"#)).await;
        assert!(h.error(id).await.starts_with("path must be a full "));
    }
    h.run("ok", "Get-Date").await;
    h.expect::<RunResult>(typ::RESULT, "ok").await;
}

#[tokio::test(start_paused = true)]
async fn one_request_at_a_time() {
    let h = Harness::started(Auto).await;
    *h.exec.hold.lock().unwrap() = true;
    h.run("b1", "Start-Sleep 60").await;
    h.exec.started.notified().await;
    for typ in [
        typ::RUN,
        typ::READ_FILE,
        typ::LIST_DIR,
        typ::WRITE_FILE,
        typ::SCREENSHOT,
        typ::SYSTEM_INFO,
        typ::ASK_SCREEN_VIEW,
        typ::PAIR_REQUEST,
    ] {
        h.send(typ, "x", &serde_json::json!({})).await;
        assert_eq!(h.error("x").await, "busy", "{typ}");
    }
    h.exec.release.notify_one();
    h.expect::<RunResult>(typ::RESULT, "b1").await;
    assert_eq!(h.exec.count(), 1);
}

/// Output whose JSON is far larger than itself is cut to fit the channel.
#[tokio::test(start_paused = true)]
async fn large_output_is_cut() {
    let h = Harness::started(Auto).await;
    for out in ["\0".repeat(1 << 20), "\u{1}ä".repeat(1 << 19)] {
        h.exec.set_stdout(&*out);
        h.run("big", "Get-Big").await;
        let r: RunResult = h.expect(typ::RESULT, "big").await;
        assert!(r.truncated && !r.stdout.is_empty() && out.starts_with(&r.stdout));
        assert_eq!((r.exit_code, &*r.stderr), (3, "warn"));
    }
    h.exec.set_stdout("small");
    // A reply too large whatever is cut is an error, and the session goes on.
    let rest = encode(typ::RUN, "i", &run_here("x")).unwrap().len();
    h.run(&"i".repeat(MAX_PLAINTEXT - rest), "x").await;
    assert_eq!(h.error("").await, "result too large");
    h.run("next", "Get-Date").await;
    let r: RunResult = h.expect(typ::RESULT, "next").await;
    assert_eq!((&*r.stdout, r.truncated), ("small", false));
}

#[test]
fn fitting() {
    let big = "\u{1}".repeat(1 << 20);
    for (out, err) in [(&*big, "warn"), ("out", &*big), (&*big, &*big)] {
        let r =
            fit_result("r1", RunResult { stdout: out.into(), stderr: err.into(), exit_code: 1, ..Default::default() });
        let n = proto::encode(typ::RESULT, "r1", &r).unwrap().len();
        assert!((MAX_REPLY - 64..=MAX_REPLY).contains(&n), "{n}");
        assert!(r.truncated && r.exit_code == 1 && out.starts_with(&r.stdout) && err.starts_with(&r.stderr));
        assert!(out == big || r.stdout == out);
        assert!(err == big || r.stderr == err);
        assert!(out != err || (r.stdout.len() > 300_000 / 2 && r.stderr.len() > 300_000 / 2));
    }
    let small = RunResult { stdout: "ok".into(), ..Default::default() };
    assert_eq!(fit_result("r1", small.clone()), small);
    let all: String = ('\0'..='\u{2ff}').chain(['\u{2028}', '😀']).collect();
    assert_eq!(escaped_len(&all) + 2, serde_json::to_string(&all).unwrap().len());
}

#[test]
fn first_lines() {
    assert_eq!(first_line("\n \r\n  Get-Date  \r\nx"), "Get-Date");
    assert_eq!(first_line("  \n"), "");
    assert_eq!(first_line(&"ä".repeat(100)), "ä".repeat(60));
}

// --- cancel, set_mode and end ---

#[tokio::test(start_paused = true)]
async fn cancel_stops_the_running_request() {
    let h = Harness::started(Auto).await;
    *h.exec.hold.lock().unwrap() = true;
    h.run("r1", "Start-Sleep 60").await;
    h.exec.started.notified().await;
    // Not the running request: ignored.
    for id in ["", "r0"] {
        h.send(typ::CANCEL, id, &serde_json::json!({})).await;
    }
    h.run("r2", "Get-Date").await;
    assert_eq!(h.error("r2").await, "busy");
    assert_eq!(h.exec.cancelled.load(SeqCst), 0);

    h.send_raw(r#"{"type":"cancel","id":"r1"}"#).await;
    assert_eq!(h.error("r1").await, ERR_STOPPED);
    assert_eq!(h.exec.cancelled.load(SeqCst), 1);
    assert_eq!(h.ui.last_act(), (Act::Stopped, note("")));
    *h.exec.hold.lock().unwrap() = false;
    h.run("r3", "Get-Date").await;
    h.expect::<RunResult>(typ::RESULT, "r3").await;
}

/// Work that finishes although it was to be stopped is answered as it is.
#[tokio::test(start_paused = true)]
async fn cancel_too_late() {
    let h = Harness::started(Auto).await;
    (*h.exec.hold.lock().unwrap(), *h.exec.ignore_cancel.lock().unwrap()) = (true, true);
    h.run("r1", "Restart-Service Spooler").await;
    h.exec.started.notified().await;
    h.send_raw(r#"{"type":"cancel","id":"r1"}"#).await;
    h.run("r2", "Get-Date").await;
    assert_eq!(h.error("r2").await, "busy");
    h.exec.release.notify_one();
    let r: RunResult = h.expect(typ::RESULT, "r1").await;
    assert_eq!((&*r.stdout, r.exit_code), ("fake output", 3));
    assert!(!h.ui.has_act(Act::Stopped));
}

#[tokio::test(start_paused = true)]
async fn set_mode_supervised() {
    let h = Harness::started(Auto).await;
    *h.cls.verdict.lock().unwrap() = Ok(Verdict::Changes("changes".into()));
    *h.exec.hold.lock().unwrap() = true;
    h.run("r1", "Stop-Service x").await;
    h.exec.started.notified().await;
    for id in ["m1", "m2"] {
        // At once, even while a request runs; the second changes nothing.
        h.send(typ::SET_MODE, id, &SetMode { mode: Supervised }).await;
        assert_eq!(h.expect::<ModeSet>(typ::MODE_SET, id).await.mode, Supervised);
    }
    assert_eq!(h.ui.last_act(), (Act::ModeSupervised, note("")));
    assert_eq!(h.ui.get().modes, [Supervised]);
    h.exec.release.notify_one();
    h.expect::<RunResult>(typ::RESULT, "r1").await;
    h.run("r2", "Stop-Service x").await;
    h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "r2").await;
}

/// Only supervised can be set, so a session never gets more rights than the
/// helpee allowed.
#[tokio::test(start_paused = true)]
async fn set_mode_auto_rejected() {
    for mode in [Supervised, Auto] {
        let h = Harness::started(mode).await;
        *h.cls.verdict.lock().unwrap() = Ok(Verdict::Changes("changes".into()));
        for (body, want) in [
            (r#","body":{"mode":"auto"}"#, ERR_ONLY_SUPERVISED),
            (r#","body":{}"#, ERR_ONLY_SUPERVISED),
            (r#","body":{"mode":7}"#, "invalid set_mode"),
            ("", "invalid set_mode"),
        ] {
            h.send_raw(&format!(r#"{{"type":"set_mode","id":"m"{body}}}"#)).await;
            assert_eq!(h.error("m").await, want);
        }
        assert!(h.ui.get().modes.is_empty());
        h.run("c", "Stop-Service x").await;
        assert_eq!(h.recv().await.typ, if mode == Auto { typ::RESULT } else { typ::APPROVAL_REQUIRED });
    }
}

#[tokio::test(start_paused = true)]
async fn end_stops_everything() {
    for (reason, shown) in [("done", "done"), ("", "ended by supporter")] {
        let h = Harness::started(Auto).await;
        *h.exec.hold.lock().unwrap() = true;
        h.run("r1", "Start-Sleep 60").await;
        h.exec.started.notified().await;
        h.send(typ::END, "", &End { reason: reason.into() }).await;
        let (ui, exec) = (h.ui.clone(), h.exec.clone());
        h.wait().await.unwrap();
        assert_eq!(exec.cancelled.load(SeqCst), 1);
        assert_eq!((ui.last_act(), &*ui.get().ended), ((Act::Ended, note(shown)), &[note(shown)][..]));
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_reason_ends_the_session() {
    for reason in [None, Some(REASON_ENDED_AT_PC)] {
        let h = Harness::started(Auto).await;
        match reason {
            None => h.cancel.cancel(),
            Some(r) => h.cancel.cancel_with(r),
        }
        h.cancel.cancel_with("too late");
        let want = reason.unwrap_or("helper closed");
        assert_eq!(h.expect::<End>(typ::END, "").await.reason, want);
        let ui = h.ui.clone();
        h.wait().await.unwrap();
        assert_eq!(ui.get().ended, [want]);
    }
}

/// A session whose activity log is stuck still answers.
#[tokio::test(start_paused = true)]
async fn log_never_blocks() {
    let (log, _writer) = crate::ActivityLog::stuck();
    let log = Arc::new(log);
    let h = Harness::started_with(Auto, |_, d| d.log = Some(Arc::new(move |l| log.add(l)))).await;
    for i in 0..300 {
        let id = format!("r{i}");
        h.run(&id, "Get-Date").await;
        h.expect::<RunResult>(typ::RESULT, &id).await;
    }
}

#[tokio::test(start_paused = true)]
async fn connection_lost() {
    let h = Harness::started(Auto).await;
    *h.exec.hold.lock().unwrap() = true;
    h.run("r1", "Start-Sleep 60").await;
    h.exec.started.notified().await;
    h.conn.close().await;
    assert!(matches!(h.done.await.unwrap(), Err(ServeError::Connection(_))));
    assert_eq!(h.exec.cancelled.load(SeqCst), 1);
    assert_eq!(h.ui.get().ended, ["connection lost"]);
}

#[tokio::test(start_paused = true)]
async fn time_limits() {
    let h = Harness::started(Auto).await;
    let start = Instant::now();
    sleep(IDLE_TIMEOUT - Duration::from_secs(1)).await;
    h.run("r1", "Get-Date").await;
    h.expect::<RunResult>(typ::RESULT, "r1").await;
    assert_eq!(h.expect::<End>(typ::END, "").await.reason, "idle");
    assert_eq!(start.elapsed().as_secs(), 2 * IDLE_TIMEOUT.as_secs() - 1);
    h.wait().await.unwrap();

    // A running request is not idle, but the session limit holds.
    let h = Harness::started(Auto).await;
    let start = Instant::now();
    *h.exec.hold.lock().unwrap() = true;
    h.run("r1", "Start-Sleep 99999").await;
    assert_eq!(h.expect::<End>(typ::END, "").await.reason, "time limit");
    assert_eq!(start.elapsed().as_secs(), MAX_SESSION.as_secs());
    let exec = h.exec.clone();
    h.wait().await.unwrap();
    assert_eq!(exec.cancelled.load(SeqCst), 1);
}

// --- Screen view ---

fn fake_capture(ui: &Arc<AtomicUsize>) -> CaptureFn {
    let calls = ui.clone();
    Arc::new(move || {
        calls.fetch_add(1, SeqCst);
        Box::pin(async { Ok(Image { mime: "image/jpeg".into(), data: vec![1, 2, 3], width: 4, height: 5 }) })
    })
}

#[tokio::test(start_paused = true)]
async fn screenshot_needs_screen_view() {
    for mode in [Supervised, Auto] {
        let calls = Arc::new(AtomicUsize::new(0));
        let h = Harness::started_with(mode, |_, d| d.capture = Some(fake_capture(&calls))).await;
        let shot = Screenshot { note: "the error".into() };
        h.send(typ::SCREENSHOT, "1", &shot).await;
        assert_eq!(h.error("1").await, ERR_SCREEN_VIEW_OFF);
        assert!(calls.load(SeqCst) == 0 && !h.ui.has_act(Act::Screenshot));
        h.ui.get().screen_on = true;
        h.send(typ::SCREENSHOT, "2", &shot).await;
        let img: Image = h.expect(typ::IMAGE, "2").await;
        assert_eq!((&*img.data, img.width), (&[1u8, 2, 3][..], 4));
        assert_eq!(h.ui.last_act(), (Act::Screenshot, note("the error")));
        assert_eq!(h.cls.calls.load(SeqCst), 0);
    }
}

/// A picture taken while the helpee switched screen view off, or the screen
/// was locked, is dropped.
#[tokio::test(start_paused = true)]
async fn screenshot_checked_again_after_capture() {
    let locked = Arc::new(Mutex::new(Presence::User));
    let h = Harness::started_with(Auto, |ui, d| {
        ui.get().screen_on = true;
        let l = locked.clone();
        d.presence = Some(Arc::new(move || *l.lock().unwrap()));
        let l = locked.clone();
        d.capture = Some(Arc::new(move || {
            *l.lock().unwrap() = Presence::Locked;
            Box::pin(async { Ok(Image::default()) })
        }));
    })
    .await;
    h.send(typ::SCREENSHOT, "1", &Screenshot::default()).await;
    assert_eq!(h.error("1").await, ERR_SCREEN_LOCKED);
    // Now locked from the start.
    h.send(typ::SCREENSHOT, "2", &Screenshot::default()).await;
    assert_eq!(h.error("2").await, ERR_SCREEN_LOCKED);
    h.send(typ::ASK_SCREEN_VIEW, "3", &AskScreenView::default()).await;
    assert_eq!(h.error("3").await, ERR_NOBODY_AT_PC);
    *locked.lock().unwrap() = Presence::Nobody;
    h.send(typ::SCREENSHOT, "4", &Screenshot::default()).await;
    assert_eq!(h.error("4").await, ERR_NOBODY_LOGGED_IN);
    h.send(typ::ASK_SCREEN_VIEW, "5", &AskScreenView::default()).await;
    assert_eq!(h.error("5").await, ERR_NOBODY_AT_PC);
    assert!(!h.ui.has_act(Act::Screenshot) && !h.ui.has_act(Act::ScreenViewAsked));
    assert!(h.ui.get().screen_asked.is_empty());

    let (ui, _, _, mut d) = fakes();
    let toggled = ui.clone();
    d.capture = Some(Arc::new(move || {
        toggled.get().screen_on = false;
        Box::pin(async { Ok(Image::default()) })
    }));
    let h = Harness::started_with(Auto, |_, deps| (deps.ui, deps.capture) = (ui.clone(), d.capture)).await;
    ui.get().screen_on = true;
    h.send(typ::SCREENSHOT, "1", &Screenshot::default()).await;
    assert_eq!(h.error("1").await, ERR_SCREEN_VIEW_OFF);
}

#[tokio::test(start_paused = true)]
async fn screenshot_failures() {
    let h = Harness::started_with(Auto, |ui, _| ui.get().screen_on = true).await;
    h.send(typ::SCREENSHOT, "1", &Screenshot::default()).await;
    assert_eq!(h.error("1").await, "screen capture is not available");

    let h = Harness::started_with(Auto, |ui, d| {
        ui.get().screen_on = true;
        d.capture = Some(Arc::new(|| Box::pin(async { anyhow::bail!("the screen is black") })));
    })
    .await;
    h.send(typ::SCREENSHOT, "1", &Screenshot::default()).await;
    assert_eq!(h.error("1").await, "screen could not be captured: the screen is black");
    assert!(!h.ui.has_act(Act::Screenshot));

    let h = Harness::started_with(Auto, |ui, d| {
        ui.get().screen_on = true;
        d.capture = Some(Arc::new(|| never()));
    })
    .await;
    h.send(typ::SCREENSHOT, "1", &Screenshot::default()).await;
    h.send_raw(r#"{"type":"cancel","id":"1"}"#).await;
    assert_eq!(h.error("1").await, ERR_STOPPED);
}

#[tokio::test(start_paused = true)]
async fn ask_screen_view() {
    let h = Harness::started(Supervised).await;
    for (id, note, answer) in [("1", " To see\u{202e} the error ", false), ("2", "", true)] {
        h.ui.get().screen_answer = Some(answer);
        h.send(typ::ASK_SCREEN_VIEW, id, &AskScreenView { note: note.into() }).await;
        assert_eq!(h.expect::<ScreenView>(typ::SCREEN_VIEW, id).await.on, answer);
        let shown = note.replace('\u{202e}', "").trim().to_string();
        assert_eq!(h.ui.last_act(), (Act::ScreenViewAsked, shown.clone()));
        assert_eq!(h.ui.get().screen_asked.last().unwrap(), &("Tom".into(), shown));
    }
    // Already on: answered without asking or logging.
    let acts = h.ui.get().acts.len();
    h.send(typ::ASK_SCREEN_VIEW, "3", &AskScreenView::default()).await;
    assert!(h.expect::<ScreenView>(typ::SCREEN_VIEW, "3").await.on);
    assert_eq!(h.ui.get().screen_asked.len(), 2);
    assert_eq!(h.ui.get().acts.len(), acts);
    assert_eq!(h.cls.calls.load(SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn unanswered_screen_view_question() {
    let h = Harness::started(Auto).await;
    let start = Instant::now();
    h.send(typ::ASK_SCREEN_VIEW, "1", &AskScreenView::default()).await;
    assert!(!h.expect::<ScreenView>(typ::SCREEN_VIEW, "1").await.on);
    assert_eq!((start.elapsed(), h.ui.closed.load(SeqCst)), (ASK_SCREEN_VIEW_TIMEOUT, 2));

    // Stopped is not "no".
    h.ui.asking().await;
    h.send(typ::ASK_SCREEN_VIEW, "2", &AskScreenView::default()).await;
    h.ui.asking().await;
    h.send_raw(r#"{"type":"cancel","id":"2"}"#).await;
    assert_eq!(h.error("2").await, ERR_STOPPED);

    h.send(typ::ASK_SCREEN_VIEW, "3", &AskScreenView::default()).await;
    h.ui.asking().await;
    h.send(typ::END, "", &End::default()).await;
    let ui = h.ui.clone();
    h.wait().await.unwrap();
    assert_eq!(ui.closed.load(SeqCst), 4);
}

// --- system_info ---

#[tokio::test(start_paused = true)]
async fn system_info_request() {
    let h = Harness::started(Supervised).await;
    h.send(typ::SYSTEM_INFO, "1", &SystemInfo::default()).await;
    assert_eq!(h.error("1").await, "system information is not available");

    let h = Harness::started_with(Supervised, |_, d| d.system_info = Some(crate::system_info(d.exec.clone()))).await;
    for out in ["\u{feff}{\"os\": {\"name\": \"Windows\"}}\r\n", "{\"os\": {\"name\": \"Windows\"}}"] {
        *h.exec.result.lock().unwrap() = Ok(ExecResult { stdout: out.into(), ..Default::default() });
        h.send(typ::SYSTEM_INFO, "2", &SystemInfo { note: "specs".into() }).await;
        let i: SysInfo = h.expect(typ::SYS_INFO, "2").await;
        assert_eq!(i.info.get().replace(' ', ""), r#"{"os":{"name":"Windows"}}"#);
        assert_eq!(h.ui.last_act(), (Act::SystemInfo, note("specs")));
    }
    assert_eq!((h.cls.calls.load(SeqCst), h.exec.calls.lock().unwrap()[0].1), (0, Duration::from_secs(60)));

    let res = |stdout: &str, stderr: &str, exit_code, timed_out| ExecResult {
        stdout: stdout.into(),
        stderr: stderr.into(),
        exit_code,
        timed_out,
        ..Default::default()
    };
    let shell = Shell::HERE.name();
    for (res, want) in [
        (res("half", "", -1, true), "no answer within 60s: half"),
        (res("", " boom \n", 1, false), &*format!("{shell} exited with 1: boom")),
        (res("[1]", "", 0, false), "unexpected output: [1]"),
        (res("", "", 0, false), "unexpected output"),
        (res(&"ä".repeat(900), "", 2, false), &*format!("{shell} exited with 2: {}", "ä".repeat(500))),
    ] {
        *h.exec.result.lock().unwrap() = Ok(res);
        h.send(typ::SYSTEM_INFO, "3", &SystemInfo::default()).await;
        assert_eq!(h.error("3").await, format!("could not read system information: {want}"));
    }
}

// --- Permanent access ---

#[tokio::test(start_paused = true)]
async fn pairing() {
    let logged = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let allowed = Arc::new(Mutex::new(Ok(true)));
    let h = Harness::started_with(Supervised, |_, d| {
        let (log, asked, allowed) = (logged.clone(), asked.clone(), allowed.clone());
        d.log = Some(Arc::new(move |l| log.lock().unwrap().push(l.to_string())));
        d.pair = Some(Arc::new(move |_, s, r| {
            asked.lock().unwrap().push((s.name, r.pc_name));
            let r = allowed.lock().unwrap().clone();
            Box::pin(async move {
                r.map(|allowed| PairResult { allowed, device_id: "dev-1".into(), ..Default::default() })
                    .map_err(anyhow::Error::msg)
            })
        }));
    })
    .await;
    let req =
        |note: &str| PairRequest { pc_name: "Müller office".into(), supporter_key: KEY.into(), note: note.into() };
    for (sent, shown) in [
        ("", "Tom".to_string()),
        (" For\x1b[2J updates\u{202e} ", "Tom\nFor[2J updates".into()),
        (&"x".repeat(100), format!("Tom\n{}", "x".repeat(80))),
    ] {
        h.send(typ::PAIR_REQUEST, "1", &req(sent)).await;
        let r: PairResult = h.expect(typ::PAIR_RESULT, "1").await;
        assert!(r.allowed && r.device_id == "dev-1");
        assert_eq!(h.ui.last_act(), (Act::PermanentOn, shown));
    }
    assert_eq!(asked.lock().unwrap()[0], (note("Tom"), note("Müller office")));
    assert_eq!(
        logged.lock().unwrap()[..2],
        ["Sitzung mit Tom begonnen (Änderungen nur mit Freigabe).", "Dauerhafter Zugang für Tom eingerichtet"]
    );
    let acts = h.ui.get().acts.len();

    *allowed.lock().unwrap() = Ok(false);
    h.send(typ::PAIR_REQUEST, "2", &req("")).await;
    assert!(!h.expect::<PairResult>(typ::PAIR_RESULT, "2").await.allowed);
    *allowed.lock().unwrap() = Err(note("disk full"));
    h.send(typ::PAIR_REQUEST, "3", &req("")).await;
    assert_eq!(h.error("3").await, "setup failed: disk full");
    let n = asked.lock().unwrap().len();
    for key in [vec![], vec![1; 31], vec![1; 33]] {
        h.send(typ::PAIR_REQUEST, "4", &PairRequest { supporter_key: key, ..req("") }).await;
        assert_eq!(h.error("4").await, "invalid supporter key");
    }
    assert_eq!((h.ui.get().acts.len(), asked.lock().unwrap().len()), (acts, n));
    assert_eq!((h.cls.calls.load(SeqCst), h.exec.count()), (0, 0));

    let h = Harness::started(Auto).await;
    h.send(typ::PAIR_REQUEST, "1", &req("")).await;
    assert_eq!(h.error("1").await, "permanent access cannot be set up from this helper");
}

/// A stopped pairing is told so and waited for: what it still did counts.
#[tokio::test(start_paused = true)]
async fn pairing_stopped() {
    for (allowed, stopped) in [(false, true), (true, false)] {
        let h = Harness::started_with(Auto, |_, d| {
            d.pair = Some(Arc::new(move |cancel, _, _| {
                Box::pin(async move {
                    cancel.cancelled().await;
                    sleep(Duration::from_secs(5)).await;
                    Ok(PairResult { allowed, ..Default::default() })
                })
            }))
        })
        .await;
        h.send(typ::PAIR_REQUEST, "1", &PairRequest { supporter_key: KEY.into(), ..Default::default() }).await;
        h.run("2", "Get-Date").await;
        assert_eq!(h.error("2").await, "busy");
        h.send_raw(r#"{"type":"cancel","id":"1"}"#).await;
        if stopped {
            assert_eq!(h.error("1").await, ERR_STOPPED);
        } else {
            assert!(h.expect::<PairResult>(typ::PAIR_RESULT, "1").await.allowed);
        }
        assert_eq!((h.ui.has_act(Act::Stopped), h.ui.has_act(Act::PermanentOn)), (stopped, !stopped));
    }
}

// --- Files (their work itself is tested in files.rs) ---

#[tokio::test(start_paused = true)]
async fn writes_need_approval() {
    let h = Harness::started(Supervised).await;
    // A folder that is on no PC, so that nothing is written.
    let (path, shown) = match Shell::HERE {
        Shell::PowerShell => (r"C:/no-such-folder-nh\\x\a.txt", note(r"C:\no-such-folder-nh\x\a.txt")),
        _ => ("/no-such-folder-nh//x/./a.txt", note("/no-such-folder-nh/x/a.txt")),
    };
    let w = WriteFile { path: path.into(), data: b"hi".to_vec(), ..Default::default() };
    for hash in [String::new(), write_hash(&w.path, b"ho"), write_hash(&shown, b"hi")] {
        h.send(typ::WRITE_FILE, "1", &WriteFile { approved_sha256: hash, ..w.clone() }).await;
        assert_eq!(h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "1").await.reason, "writes a file");
        assert_eq!(h.ui.last_act(), (Act::ApprovalAsked, shown.clone()));
    }
    h.send(
        typ::WRITE_FILE,
        "2",
        &WriteFile { approved_sha256: write_hash(&w.path, b"hi"), note: "why".into(), ..w.clone() },
    )
    .await;
    assert!(h.error("2").await.contains("does not exist"));
    assert_eq!(h.ui.last_act(), (Act::WroteFile, note("why")));

    h.send(typ::READ_FILE, "3", &ReadFile { path: w.path.clone(), ..Default::default() }).await;
    assert_eq!(h.error("3").await, format!("{shown} does not exist"));
    assert_eq!(h.ui.last_act(), (Act::ReadFile, shown.clone()));
    h.send(typ::LIST_DIR, "4", &ListDir { path: w.path.clone(), ..Default::default() }).await;
    assert_eq!(h.error("4").await, format!("{shown} does not exist"));
    assert_eq!(h.ui.last_act(), (Act::ListDir, shown.clone()));

    h.send(typ::WRITE_FILE, "5", &WriteFile { data: vec![0; files::MAX_WRITE_BYTES + 1], ..w.clone() }).await;
    assert!(h.error("5").await.contains("at most 2 MiB"));

    let h = Harness::started(Auto).await;
    h.send(typ::WRITE_FILE, "1", &w).await;
    assert!(h.error("1").await.contains("does not exist"));
    assert_eq!(h.ui.last_act(), (Act::WroteFile, shown));
}

// --- Work that never ends, as with a dead network drive ---

/// Asks a file on a dead network drive.
struct Hanging;

#[async_trait]
impl Classifier for Hanging {
    async fn read_only(&self, _: &CancellationToken, _: &str) -> anyhow::Result<Verdict> {
        never().await
    }
}

/// It can be stopped, ends by itself in the end, and does not keep a session
/// from ending.
#[tokio::test(start_paused = true)]
async fn hanging_work() {
    let hanging = || Harness::started_with(Supervised, |_, d| d.classify = Arc::new(Hanging));
    let h = hanging().await;
    let start = Instant::now();
    h.run("1", "cat /mnt/nas/x").await;
    h.run("2", "date").await;
    assert_eq!(h.error("2").await, "busy");
    h.send_raw(r#"{"type":"cancel","id":"1"}"#).await;
    assert_eq!(h.error("1").await, ERR_STOPPED);
    assert_eq!(h.ui.last_act(), (Act::Stopped, note("")));
    assert_eq!(start.elapsed().as_secs(), STOP_GRACE.as_secs());

    h.run("3", "cat /mnt/nas/x").await;
    let reason = h.expect::<ApprovalRequired>(typ::APPROVAL_REQUIRED, "3").await.reason;
    assert!(reason.starts_with("could not check the script: no answer within 60 s"), "{reason}");
    assert_eq!(h.exec.count(), 0);

    h.run("4", "cat /mnt/nas/x").await;
    h.cancel.cancel_with(REASON_ENDED_AT_PC);
    assert_eq!(h.expect::<End>(typ::END, "").await.reason, REASON_ENDED_AT_PC);
    let (ui, start) = (h.ui.clone(), Instant::now());
    h.wait().await.unwrap();
    assert_eq!(ui.get().ended, [REASON_ENDED_AT_PC]);
    assert!(start.elapsed() <= STOP_GRACE, "{:?}", start.elapsed());

    let h = hanging().await;
    h.run("1", "cat /mnt/nas/x").await;
    h.send(typ::END, "", &End { reason: "done".into() }).await;
    let ui = h.ui.clone();
    h.wait().await.unwrap();
    assert_eq!(ui.get().ended, ["done"]);
}

/// The same for the work with files, whose thread nothing can stop.
#[tokio::test(start_paused = true)]
async fn hanging_file_work() {
    let message = |o: &Outcome| proto::decode(&o.msg).unwrap().parse::<ErrorMsg>().unwrap().message;
    for (typ, stop) in [
        (typ::DIR_LIST, true),
        (typ::DIR_LIST, false),
        (typ::FILE_DATA, true),
        (typ::WRITTEN, true),
        (typ::WRITTEN, false),
    ] {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let cancel = CancellationToken::new();
        let work = file_work(&cancel, typ, "1", move || held.recv().map_err(|e| e.to_string()));
        // Time does not pass by itself while a blocking thread works.
        let time = async {
            if stop {
                cancel.cancel();
            }
            let limit = if stop { STOP_GRACE } else { FILE_LIMIT };
            tokio::task::yield_now().await;
            tokio::time::advance(limit - Duration::from_millis(10)).await;
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(20)).await;
        };
        let start = Instant::now();
        let (o, ()) = tokio::join!(work, time);
        assert!(start.elapsed() < FILE_LIMIT + Duration::from_secs(1));
        assert!(o.typ == typ::ERROR && o.id == "1" && o.interrupted, "{typ}");
        // A write that has not happened yet must not.
        assert!(cancel.is_cancelled());
        let said = message(&o);
        assert!(said.starts_with(if stop { "stopped" } else { "no answer within 60 s" }), "{said}");
        // Whether the file is written is not known, and the supporter hears it.
        let written = typ == typ::WRITTEN;
        assert_eq!(said.contains("may still be written"), written, "{said}");
        assert_eq!(message(&o.stopped()), if written { &said } else { ERR_STOPPED });
        drop(release);
    }

    // What ends in time is answered as it is.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let o = file_work(&cancel, typ::DIR_LIST, "1", || Ok(7)).await;
    assert!(o.typ == typ::DIR_LIST && !o.interrupted);
    let o = file_work(&cancel, typ::DIR_LIST, "1", || Err::<(), _>("no".into())).await;
    assert_eq!((message(&o), o.unsettled), ("no".into(), false));
}
