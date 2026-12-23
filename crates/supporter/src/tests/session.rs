//! One session: its start, requests, approval, and what ends or stops it.

use crate::{client::Session, error::Error, testing::*, Options};
use nh_core::proto::{self, cap, typ, Envelope, Hello, Mode, Shell};
use serde_json::json;
use std::{sync::Arc, time::Duration};

const LIMIT: Duration = Duration::from_millis(1500);

async fn start(
    desk: &Desk,
    answers: impl FnMut(&Envelope) -> Answer + Send + 'static,
    device: bool,
) -> (Result<Arc<Session>, Error>, Pc) {
    let (ours, theirs) = channels().await;
    let pc = Pc::serve(theirs, answers);
    let s = Session::new(desk.client(Options::default()), ours);
    (soon(s.start(&go_on(), Duration::from_secs(5), device)).await, pc)
}

/// Waits until a request is in flight.
async fn in_flight(m: &crate::Manager, pc: &mut Pc) -> Envelope {
    let run = pc.expect(typ::RUN).await;
    // The request counts as in flight a moment after the PC has it.
    let mut feed = m.feed().subscribe();
    until(&mut feed, "running").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    run
}

#[tokio::test]
async fn hello_and_refusals() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (s, _pc) = start(&desk, helpful(), false).await;
    let h = s.unwrap().hello();
    assert_eq!((h.computer.as_str(), h.user.as_str(), h.lang.as_str(), h.mode), ("OMA-PC", "oma", "de", Mode::Auto));

    let error =
        |m: &'static str| move |env: &Envelope| (env.typ == typ::START).then(|| (typ::ERROR, json!({"message": m})));
    for (r, want) in [
        (
            start(&desk, |e| (e.typ == typ::START).then_some((typ::DENIED, json!(null))), false).await,
            "the helpee did not allow the session",
        ),
        (start(&desk, error(proto::ERR_PC_BUSY), true).await, proto::ERR_PC_BUSY),
        (start(&desk, error(proto::ERR_DATA_FOLDER_UNSAFE), true).await, proto::ERR_DATA_FOLDER_UNSAFE),
        (start(&desk, error(proto::ERR_SESSION_LOCK), false).await, proto::ERR_SESSION_LOCK),
        (start(&desk, error("odd"), false).await, "unexpected \"error\" answer to start: odd"),
        (start(&desk, |_| Some((typ::RESULT, json!({}))), false).await, "unexpected \"result\" answer to start: "),
        (
            start(&desk, |_| Some((typ::HELLO, json!({"mode": "supervised"}))), false).await,
            "helper started the session in \"supervised\" mode, not \"auto\"",
        ),
        (
            start(&desk, |_| Some((typ::END, json!({"reason": "helper closed"}))), false).await,
            "session ended: helper closed",
        ),
    ] {
        assert_eq!(r.0.unwrap_err().to_string(), want);
    }

    // Closing the connection before hello: a PC with permanent access refused.
    for device in [true, false] {
        let (ours, theirs) = channels().await;
        let s = Session::new(desk.client(Options::default()), ours);
        theirs.close().await;
        let e = soon(s.start(&go_on(), Duration::from_secs(5), device)).await.unwrap_err();
        assert_eq!(
            e.to_string(),
            if device { "the PC refused the connection" } else { "session ended: connection lost" }
        );
    }
}

#[tokio::test]
async fn helpee_does_not_answer() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (ours, theirs) = channels().await;
    let mut pc = Pc::serve(theirs, |_| None);
    let s = Session::new(desk.client(Options::default()), ours);
    let e = s.start(&go_on(), Duration::from_millis(50), false).await.unwrap_err();
    assert!(matches!(e, Error::NoAnswer), "{e}");
    pc.expect(typ::END).await;

    // Given up meanwhile.
    let (ours, theirs) = channels().await;
    let mut pc = Pc::serve(theirs, |_| None);
    let cancel = go_on();
    let s = tokio::spawn({
        let (s, c) = (Session::new(desk.client(Options::default()), ours), cancel.clone());
        async move { s.start(&c, Duration::from_secs(9), false).await }
    });
    pc.expect(typ::START).await;
    cancel.cancel();
    assert!(matches!(soon(s).await.unwrap(), Err(Error::Canceled)));
    pc.expect(typ::END).await;

    // Given up while the supporter chose the mode: nothing is requested.
    let (ours, theirs) = channels().await;
    let mut pc = Pc::serve(theirs, |_| None);
    let r = Session::new(desk.client(Options::default()), ours).start(&cancel, Duration::from_secs(9), false).await;
    assert!(matches!(r, Err(Error::Canceled)));
    assert!(soon(pc.ch.send(b"{}")).await.is_err() || pc.quiet());
}

/// Whatever goes wrong with asking is a no.
#[tokio::test]
async fn asking_fails_closed() {
    use crate::approval::{Approval, Approver, CannotAsk, PermanentRequest};
    struct Broken;
    #[async_trait::async_trait]
    impl Approver for Broken {
        async fn choose_mode(&self) -> anyhow::Result<Mode> {
            anyhow::bail!("no screen")
        }
        async fn approve(&self, _: &Approval) -> anyhow::Result<bool> {
            anyhow::bail!("no screen")
        }
        async fn confirm_permanent(&self, _: &PermanentRequest) -> anyhow::Result<bool> {
            anyhow::bail!("no screen")
        }
    }
    struct NoScreen;
    #[async_trait::async_trait]
    impl Approver for NoScreen {
        async fn choose_mode(&self) -> anyhow::Result<Mode> {
            Err(CannotAsk("no screen; do this".into()).into())
        }
        async fn approve(&self, _: &Approval) -> anyhow::Result<bool> {
            Err(CannotAsk("no screen; do this".into()).into())
        }
        async fn confirm_permanent(&self, _: &PermanentRequest) -> anyhow::Result<bool> {
            Err(CannotAsk("no screen; do this".into()).into())
        }
    }
    let desk = Desk::new(Human::new(Mode::Auto, true));
    for approver in [None, Some(Arc::new(Broken) as Arc<dyn Approver>)] {
        let c = crate::Client::new(Options { approver, files: desk.files.clone(), ..Default::default() });
        let (ours, theirs) = channels().await;
        let mut pc = Pc::serve(theirs, helpful());
        let s = Session::new(c, ours).start(&go_on(), Duration::from_secs(5), false).await.unwrap();
        assert_eq!(s.hello().mode, Mode::Supervised);
        assert!(matches!(s.run(&go_on(), "Restart-Service x", LIMIT, "").await, Err(Error::ApprovalDeclined)));
        pc.expect(typ::RUN).await;
        assert!(matches!(s.request_permanent(&go_on(), "Office", "").await, Err(Error::NotConfirmed)));
        assert!(pc.quiet() && s.warning().is_none());
    }

    // If nothing can be asked at all, everybody is told why.
    let c = crate::Client::new(Options {
        approver: Some(Arc::new(NoScreen)),
        audit: Some(Box::new(desk.log.clone())),
        files: desk.files.clone(),
        ..Default::default()
    });
    let (ours, theirs) = channels().await;
    let mut pc = Pc::serve(theirs, helpful());
    let s = Session::new(c, ours).start(&go_on(), Duration::from_secs(5), false).await.unwrap();
    assert_eq!(s.hello().mode, Mode::Supervised);
    let w = s.warning().unwrap();
    assert!(w.contains("every change is refused") && w.ends_with("no screen; do this"), "{w}");
    s.run(&go_on(), "Get-Date", LIMIT, "").await.unwrap();
    let cannot = |e: Error| assert!(matches!(&e, Error::CannotAsk(why) if why == "no screen; do this"), "{e}");
    cannot(s.run(&go_on(), "Restart-Service x", LIMIT, "").await.unwrap_err());
    cannot(s.write_file(&go_on(), r"C:\x", b"", "").await.unwrap_err());
    cannot(s.request_permanent(&go_on(), "Office", "").await.unwrap_err());
    for want in [typ::RUN, typ::RUN, typ::WRITE_FILE] {
        pc.expect(want).await;
    }
    assert!(pc.quiet());
    let last = desk.log.lines("run").pop().unwrap();
    assert_eq!((&last["approval"], &last["exit_code"]), (&json!("declined"), &json!(null)));
}

#[tokio::test]
async fn approval_of_a_script() {
    let desk = Desk::new(Human::new(Mode::Supervised, true));
    let (_m, s, mut pc) = desk.session(helpful()).await;
    let r = s.run(&go_on(), "Get-Date", LIMIT, "what time is it").await.unwrap();
    assert_eq!((r.stdout.as_str(), r.exit_code), ("ran Get-Date", 3));
    assert!(desk.human.asked.lock().unwrap().is_empty());
    let run: proto::Run = pc.expect(typ::RUN).await.parse().unwrap();
    assert_eq!((run.timeout_sec, run.note.as_str(), run.approved_sha256.as_str()), (2, "what time is it", ""));

    s.run(&go_on(), "Restart-Service x", LIMIT, "Drucker").await.unwrap();
    let asked = desk.human.asked.lock().unwrap().pop().unwrap();
    assert_eq!(
        (asked.session_id.as_str(), asked.computer.as_str(), asked.body.as_str()),
        ("s1", "OMA-PC", "Restart-Service x")
    );
    assert_eq!((asked.reason.as_str(), asked.note.as_str()), ("restarts a service", "Drucker"));
    let (first, second) = (pc.next().await, pc.next().await);
    assert_ne!(first.id, second.id);
    assert_eq!(second.parse::<proto::Run>().unwrap().approved_sha256, proto::script_hash("Restart-Service x"));

    *desk.human.yes.lock().unwrap() = false;
    assert!(matches!(s.run(&go_on(), "Restart-Service y", LIMIT, "").await, Err(Error::ApprovalDeclined)));
    pc.expect(typ::RUN).await;
    assert!(pc.quiet(), "a declined script is not sent again");
    let runs = desk.log.lines("run");
    let field = |k: &str| runs.iter().map(|r| r[k].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>();
    assert_eq!(field("approval"), ["not_needed", "given", "declined"]);
    assert_eq!(field("error"), ["-", "-", "the supporter did not approve this change"]);
}

/// A script in the wrong language is refused before anything is sent and
/// anybody is asked, for both kinds of PC and for one from the future.
#[tokio::test]
async fn scripts_in_the_wrong_language() {
    let shells = [Shell::PowerShell, Shell::Bash, Shell::Unknown];
    for pc_shell in shells {
        let desk = Desk::new(Human::new(Mode::Supervised, true));
        let (_m, s, mut pc) = desk.session(helpful_on(hello_of(pc_shell))).await;
        pc.expect(typ::START).await;
        for shell in shells {
            let r = s.run_in(&go_on(), shell, "Restart x", LIMIT, "").await;
            if shell == pc_shell && shell != Shell::Unknown {
                assert_eq!(r.unwrap().stdout, "ran Restart x");
                let asked = desk.human.asked.lock().unwrap().pop().unwrap();
                assert_eq!(asked.shell, shell);
                for approved in [String::new(), proto::script_hash("Restart x")] {
                    let run: proto::Run = pc.expect(typ::RUN).await.parse().unwrap();
                    assert_eq!((run.shell, run.approved_sha256), (shell, approved));
                }
            } else {
                assert!(matches!(r, Err(Error::WrongShell { pc }) if pc == pc_shell));
            }
            assert!(pc.quiet() && desk.human.asked.lock().unwrap().is_empty());
        }
        // Whoever types it knows the PC; an unknown one runs nothing.
        assert_eq!(s.run(&go_on(), "x", LIMIT, "").await.is_ok(), pc_shell != Shell::Unknown);
        let runs = desk.log.lines("run");
        assert_eq!(runs.len(), 4, "every one is recorded");
        assert_eq!((&runs[0]["shell"], &runs[1]["shell"]), (&json!(null), &json!("bash")));
    }
}

/// The PC says no as well, if the supporter's side got it wrong.
#[tokio::test]
async fn the_pc_refuses_too() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let mut answers = helpful_on(hello_of(Shell::Bash));
    let (_m, s, _pc) = desk
        .session(move |e| match e.typ.as_str() {
            typ::START => Some((typ::HELLO, json!(Hello { mode: Mode::Auto, ..hello_of(Shell::PowerShell) }))),
            _ => answers(e),
        })
        .await;
    let e = s.run(&go_on(), "Get-Date", LIMIT, "").await.unwrap_err();
    assert_eq!(e.to_string(), format!("helper: {}", proto::ERR_WRONG_SHELL));
}

#[tokio::test]
async fn approval_of_a_file_on_linux() {
    let desk = Desk::new(Human::new(Mode::Supervised, true));
    let (_m, s, mut pc) = desk.session(helpful_on(hello_of(Shell::Bash))).await;
    let path = r"/home/oma/a\b/../hosts.txt";
    s.write_file(&go_on(), path, b"x\n", "").await.unwrap();
    let a = desk.human.asked.lock().unwrap().pop().unwrap();
    assert_eq!((a.path.as_str(), a.shell, a.computer.as_str()), (path, Shell::Bash, "oma-linux"));
    pc.expect(typ::WRITE_FILE).await;
    let sent: proto::WriteFile = pc.expect(typ::WRITE_FILE).await.parse().unwrap();
    assert_eq!((sent.path.as_str(), sent.approved_sha256), (path, proto::write_hash(path, b"x\n")));
    assert_eq!(desk.log.lines("write_file")[0]["path"], path);
}

#[tokio::test]
async fn approval_of_a_file() {
    let desk = Desk::new(Human::new(Mode::Supervised, true));
    let (_m, s, mut pc) = desk.session(helpful()).await;
    let path = r"C:\x\..\hosts.txt";
    let w = s.write_file(&go_on(), path, "127.0.0.1 ü".as_bytes(), "Hosts").await.unwrap();
    assert_eq!((w.path.as_str(), w.bytes), (path, 12));
    let a = desk.human.asked.lock().unwrap().pop().unwrap();
    assert_eq!(
        (a.path.as_str(), a.body.as_str(), a.reason.as_str(), a.note.as_str()),
        (path, "Size: 12 bytes\n\n127.0.0.1 ü", "writes a file", "Hosts")
    );
    pc.expect(typ::WRITE_FILE).await;
    let sent: proto::WriteFile = pc.expect(typ::WRITE_FILE).await.parse().unwrap();
    assert_eq!(sent.approved_sha256, proto::write_hash(path, "127.0.0.1 ü".as_bytes()));

    *desk.human.yes.lock().unwrap() = false;
    assert!(matches!(s.write_file(&go_on(), path, b"\xff\xfe\0", "").await, Err(Error::ApprovalDeclined)));
    pc.expect(typ::WRITE_FILE).await;
    // Over the helper's limit: nothing is sent and nobody is asked.
    let big = vec![0; (2 << 20) + 1];
    let e = s.write_file(&go_on(), path, &big, "").await.unwrap_err();
    assert_eq!(e.to_string(), "data is 2097153 bytes; write_file writes at most 2 MiB (2097152 bytes)");
    assert!(pc.quiet() && desk.human.asked.lock().unwrap().len() == 1);

    // A request too large for one message is an error for that request only.
    let e = s.run(&go_on(), &"x".repeat(5 << 20), LIMIT, "").await.unwrap_err();
    assert_eq!(e.to_string(), "run request too large to send (a message carries at most 4194304 bytes)");
    s.run(&go_on(), "Get-Date", LIMIT, "").await.unwrap();
    let writes = desk.log.lines("write_file");
    assert_eq!(writes.iter().map(|w| w["bytes"].as_i64().unwrap()).collect::<Vec<_>>(), [12, 3, 2097153]);
}

/// The question closes when the session ends or the call is given up; a yes
/// that comes too late runs nothing.
#[tokio::test]
async fn open_questions_close() {
    let desk = Desk::new(Human::new(Mode::Supervised, true).away());
    let (m, s, mut pc) = desk.session(helpful()).await;
    let mut feed = m.feed().subscribe();
    let mut closings =
        std::mem::replace(&mut *desk.human.closings.lock().unwrap(), tokio::sync::mpsc::unbounded_channel().1);
    let cancel = go_on();
    let run = |c: nh_core::CancellationToken| {
        let s = s.clone();
        tokio::spawn(async move { s.run(&c, "Restart-Service x", LIMIT, "").await })
    };
    let r = run(cancel.clone());
    until(&mut feed, "waiting for approval").await;
    cancel.cancel();
    assert!(matches!(soon(r).await.unwrap(), Err(Error::ApprovalDeclined)));
    soon(closings.recv()).await.unwrap();
    pc.expect(typ::RUN).await;
    assert!(pc.quiet());

    let r = run(go_on());
    until(&mut feed, "waiting for approval").await;
    pc.send(typ::END, "", json!({"reason": "idle"})).await;
    assert_eq!(soon(r).await.unwrap().unwrap_err().to_string(), "session ended: idle");
    soon(closings.recv()).await.unwrap();
    assert_eq!(until(&mut feed, "ended (idle)").await.last().map(|e| e.ended), Some(true));
    assert!(matches!(s.run(&go_on(), "x", LIMIT, "").await, Err(Error::SessionEnded { reason }) if reason == "idle"));
}

#[tokio::test]
async fn files_screen_and_system() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (_m, s, mut pc) = desk.session(helpful()).await;
    let f = s.read_file(&go_on(), r"C:\a.txt", 1, 2, "n").await.unwrap();
    assert_eq!((f.data.as_slice(), f.size, f.eof), (&b"hi"[..], 9, false));
    let sent: proto::ReadFile = pc.expect(typ::READ_FILE).await.parse().unwrap();
    assert_eq!((sent.path.as_str(), sent.offset, sent.max_bytes, sent.note.as_str()), (r"C:\a.txt", 1, 2, "n"));
    assert_eq!(s.list_dir(&go_on(), r"C:\", "").await.unwrap().entries[0].name, "Users");
    assert!(matches!(s.screenshot(&go_on(), "").await, Err(Error::ScreenViewOff)));
    assert!(s.ask_screen_view(&go_on(), "").await.unwrap());
    assert_eq!(s.system_info(&go_on(), "").await.unwrap().get(), r#"{"os":"Windows 11"}"#);
    s.write_file(&go_on(), r"C:\b.txt", b"x", "").await.unwrap();
    assert!(desk.human.asked.lock().unwrap().is_empty(), "Auto asks nobody");
}

/// The exact form of the lines: other programs may read them.
#[tokio::test]
async fn audit_lines() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (_m, s, _pc) = desk.session(helpful()).await;
    s.run(&go_on(), "Get-Date", LIMIT, "").await.unwrap();
    s.read_file(&go_on(), r"C:\a.txt", 0, 0, "").await.unwrap();
    s.screenshot(&go_on(), "").await.unwrap_err();
    s.stop_current().await.unwrap();
    s.set_supervised(&go_on()).await.unwrap();
    let mut lines = vec![];
    for l in desk.log.text().lines() {
        let (time, rest) = l.strip_prefix(r#"{"time":""#).unwrap().split_once('"').unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(time).is_ok() && !time.contains('.'), "{time}");
        lines.push(rest.to_string());
    }
    let start = r#","session":"s1","computer":"OMA-PC","mode":"auto","#;
    assert_eq!(
        lines,
        [
            format!(
                r#"{start}"op":"run","approval":"not_needed","script":"Get-Date","exit_code":3,"timed_out":false}}"#
            ),
            format!(r#"{start}"op":"read_file","path":"C:\\a.txt","bytes":2,"approval":"not_needed"}}"#),
            format!(r#"{start}"op":"screenshot","approval":"not_needed","error":"screen view is off"}}"#),
            format!(r#"{start}"op":"stop","outcome":"nothing to stop"}}"#),
            format!(r#"{start}"op":"set_mode","outcome":"now supervised"}}"#).replace("auto", "supervised"),
        ]
    );
    s.end().await.unwrap();
    s.run(&go_on(), "x", LIMIT, "").await.unwrap_err();
    let last = desk.log.lines("run").pop().unwrap();
    assert_eq!(last["error"], "session ended: ended by supporter");
    assert_eq!((&last["approval"], &last["exit_code"], &last["timed_out"]), (&json!(""), &json!(null), &json!(false)));
}

#[tokio::test]
async fn stopping_a_request() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (m, s, mut pc) = desk.session(helpful()).await;
    m.stop_current("s1").await.unwrap();
    let mut feed = m.feed().subscribe();
    until(&mut feed, "nothing to stop").await;
    let r = tokio::spawn({
        let s = s.clone();
        async move { s.run(&go_on(), "slow", LIMIT, "").await }
    });
    let run = in_flight(&m, &mut pc).await;
    m.stop_current("s1").await.unwrap();
    assert_eq!(pc.expect(typ::CANCEL).await.id, run.id);
    pc.send(typ::ERROR, &run.id, json!({"message": proto::ERR_STOPPED})).await;
    assert!(matches!(soon(r).await.unwrap(), Err(Error::Stopped)));
    let got = until(&mut feed, "stopped").await;
    assert_eq!(got.iter().map(|e| e.outcome.as_str()).collect::<Vec<_>>(), ["running", "stop sent", "stopped"]);
    let stops = desk.log.lines("stop");
    assert_eq!(
        (&stops[0]["outcome"], &stops[1]["outcome"], &stops[1]["request"]),
        (&json!("nothing to stop"), &json!("stop sent"), &json!(run.id))
    );
    assert_eq!(s.run(&go_on(), "Get-Date", LIMIT, "").await.unwrap().stdout, "ran Get-Date");
    assert!(matches!(m.stop_current("s9").await, Err(Error::UnknownSession(_))));
}

/// The PC is told of a call the agent gave up, and the next request waits
/// until the PC is done with it.
#[tokio::test]
async fn a_call_given_up() {
    for cancels in [true, false] {
        let desk = Desk::new(Human::new(Mode::Auto, true));
        let mut answers = helpful();
        let caps: Vec<&str> = ALL_CAPS.into_iter().filter(|c| cancels || *c != cap::CANCEL).collect();
        let hello = hello(Some(&caps));
        let (m, s, mut pc) = desk.session(move |e| hello(e).or_else(|| answers(e))).await;
        let cancel = go_on();
        let run = |c: nh_core::CancellationToken, script: &'static str| {
            let s = s.clone();
            tokio::spawn(async move { s.run(&c, script, LIMIT, "").await })
        };
        let first = run(cancel.clone(), "slow");
        let sent = in_flight(&m, &mut pc).await;
        cancel.cancel();
        assert!(matches!(soon(first).await.unwrap(), Err(Error::Canceled)));
        if cancels {
            assert_eq!(pc.expect(typ::CANCEL).await.id, sent.id);
            until(&mut m.feed().subscribe(), "cancel sent (call given up)").await;
            assert_eq!(desk.log.lines("cancel")[0]["request"], sent.id.as_str());
        } else {
            assert!(matches!(m.stop_current("s1").await, Err(Error::TooOld(cap::CANCEL))));
            assert!(desk.log.lines("cancel").is_empty());
        }
        let second = run(go_on(), "Get-Date");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(pc.quiet(), "the next request waits");
        pc.send(typ::RESULT, &sent.id, json!({"stdout": "late"})).await;
        assert_eq!(soon(second).await.unwrap().unwrap().stdout, "ran Get-Date");
    }
}

/// A call that waits for its turn can be given up as well.
#[tokio::test]
async fn requests_take_turns() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (m, s, mut pc) = desk.session(helpful()).await;
    let run = |c: nh_core::CancellationToken, script: &'static str| {
        let s = s.clone();
        tokio::spawn(async move { s.run(&c, script, LIMIT, "").await })
    };
    let first = run(go_on(), "slow");
    let sent = in_flight(&m, &mut pc).await;
    let cancel = go_on();
    let given_up = run(cancel.clone(), "Get-Service");
    let waiting = run(go_on(), "Get-Date");
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.cancel();
    assert!(matches!(soon(given_up).await.unwrap(), Err(Error::Canceled)));
    assert!(pc.quiet());
    pc.send(typ::ERROR, &sent.id, json!({"message": "busy"})).await;
    assert_eq!(soon(first).await.unwrap().unwrap_err().to_string(), "helper: busy");
    assert_eq!(soon(waiting).await.unwrap().unwrap().stdout, "ran Get-Date");
}

#[tokio::test]
async fn switching_to_supervised() {
    let desk = Desk::new(Human::new(Mode::Auto, false));
    let (m, s, mut pc) = desk.session(helpful()).await;
    let mut feed = m.feed().subscribe();
    // A failed switch changes nothing.
    let gone = go_on();
    gone.cancel();
    assert!(matches!(m.set_supervised(&gone, "s1").await, Err(Error::Canceled)));
    assert_eq!((s.hello().mode, &desk.log.lines("set_mode")[0]["error"]), (Mode::Auto, &json!("context canceled")));

    // A request in flight keeps the mode it started in.
    let r = tokio::spawn({
        let s = s.clone();
        async move { s.run(&go_on(), "slow", LIMIT, "").await }
    });
    let run = in_flight(&m, &mut pc).await;
    m.set_supervised(&go_on(), "s1").await.unwrap();
    pc.expect(typ::SET_MODE).await;
    assert_eq!(m.list()[0].mode, Mode::Supervised);
    pc.send(typ::RESULT, &run.id, json!({})).await;
    soon(r).await.unwrap().unwrap();
    assert_eq!(until(&mut feed, "ok").await.last().unwrap().mode, Mode::Auto);
    assert_eq!(
        (&desk.log.lines("run")[0]["mode"], &desk.log.lines("set_mode")[1]["mode"]),
        (&json!("auto"), &json!("supervised"))
    );

    assert!(matches!(s.run(&go_on(), "Restart-Service x", LIMIT, "").await, Err(Error::ApprovalDeclined)));
    s.set_supervised(&go_on()).await.unwrap();
    until(&mut feed, "already supervised").await;
    assert_eq!(desk.log.lines("set_mode")[2]["outcome"], "already supervised");
}

/// Nothing is sent to a helper that does not list the capability; switching
/// it to Supervised ends the session.
#[tokio::test]
async fn old_helpers() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (_m, s, mut pc) = desk.session(hello(Some(&["some_future_feature"]))).await;
    let c = go_on();
    let too_old = |e: Error, cap: &str| assert!(matches!(e, Error::TooOld(c) if c == cap), "{cap}: {e}");
    too_old(s.read_file(&c, "x", 0, 0, "").await.unwrap_err(), cap::FILES);
    too_old(s.list_dir(&c, "x", "").await.unwrap_err(), cap::FILES);
    too_old(s.write_file(&c, "x", b"", "").await.unwrap_err(), cap::FILES);
    too_old(s.screenshot(&c, "").await.unwrap_err(), cap::SCREENSHOT);
    too_old(s.ask_screen_view(&c, "").await.unwrap_err(), cap::SCREENSHOT);
    too_old(s.system_info(&c, "").await.unwrap_err(), cap::SYSTEM_INFO);
    too_old(s.stop_current().await.unwrap_err(), cap::CANCEL);
    too_old(s.request_permanent(&c, "Office", "").await.unwrap_err(), cap::PERMANENT_SETUP);
    assert!(desk.human.confirmed.lock().unwrap().is_empty());
    let e = s.set_supervised(&c).await.unwrap_err();
    assert!(matches!(e, Error::TooOldSoEnded) && e.to_string().contains("switching to Supervised"), "{e}");
    pc.expect(typ::END).await;
    assert!(s.has_ended());

    // One from before capabilities has all but permanent access.
    let hello = hello(None);
    let mut answers = helpful();
    let (_m, s, mut pc) = desk.session(move |e| hello(e).or_else(|| answers(e))).await;
    s.read_file(&c, "x", 0, 0, "").await.unwrap();
    s.set_supervised(&c).await.unwrap();
    too_old(s.request_permanent(&c, "Office", "").await.unwrap_err(), cap::PERMANENT_SETUP);
    pc.expect(typ::READ_FILE).await;
    pc.expect(typ::SET_MODE).await;
    assert!(pc.quiet());
}

#[tokio::test]
async fn the_feed_and_ending() {
    let desk = Desk::new(Human::new(Mode::Supervised, false));
    let (m, s, mut pc) = desk.session(helpful()).await;
    let mut live = m.feed().subscribe();
    s.list_dir(&go_on(), r"C:\", "").await.unwrap();
    s.run(&go_on(), "Restart-Service x", LIMIT, "").await.unwrap_err();
    m.end("s1").await.unwrap();
    let want = [
        ("connect", "", "connected (supervised)"),
        ("list_dir", r"C:\", "running"),
        ("list_dir", r"C:\", "ok"),
        ("run", "Restart-Service x", "running"),
        ("run", "Restart-Service x", "waiting for approval"),
        ("run", "Restart-Service x", "declined"),
        ("end", "", "ended (ended by supporter)"),
    ];
    for feed in [&mut live, &mut m.feed().subscribe()] {
        let got = until(feed, "ended (ended by supporter)").await;
        assert_eq!(got.iter().map(|e| (e.op, e.detail.as_str(), e.outcome.as_str())).collect::<Vec<_>>(), want);
        assert!(got.iter().all(|e| e.session_id == "s1" && e.computer == "OMA-PC" && e.mode == Mode::Supervised));
        assert_eq!(got.iter().filter(|e| e.ended).count(), 1);
    }
    pc.expect(typ::LIST_DIR).await;
    pc.expect(typ::RUN).await;
    assert_eq!(pc.expect(typ::END).await.parse::<proto::End>().unwrap().reason, "ended by supporter");
    s.end().await.unwrap(); // again: nothing
    assert!(matches!(m.get("s1"), Err(Error::UnknownSession(_))));
    assert!(matches!(m.end("s1").await, Err(Error::UnknownSession(_))));
}

#[tokio::test]
async fn a_lost_connection() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let (m, s, pc) = desk.session(helpful()).await;
    let r = tokio::spawn({
        let s = s.clone();
        async move { s.run(&go_on(), "slow", LIMIT, "").await }
    });
    until(&mut m.feed().subscribe(), "running").await;
    pc.ch.close().await;
    assert_eq!(soon(r).await.unwrap().unwrap_err().to_string(), "session ended: connection lost");
    // The manager says why, once, and forgets it.
    assert!(matches!(m.get("s1"), Err(Error::SessionEnded { reason }) if reason == "connection lost"));
    assert!(matches!(m.get("s1"), Err(Error::UnknownSession(_))));

    let (m, s, pc) = desk.session(helpful()).await;
    pc.send(typ::END, "", json!({"reason": "time limit"})).await;
    soon(s.done().cancelled()).await;
    assert!(m.list().is_empty());
    let (m, s, _pc) = desk.session(helpful()).await;
    s.end().await.unwrap();
    assert!(matches!(m.end("s1").await, Err(Error::SessionEnded { .. })));
}
