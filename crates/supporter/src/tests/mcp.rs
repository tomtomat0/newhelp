use super::*;
use crate::testing::*;
use nh_core::proto::{typ, Mode, Shell};
use serde_json::json;

/// A client of the server.
struct Agent {
    to: UnboundedSender<Vec<u8>>,
    from: UnboundedReceiver<String>,
    server: tokio::task::JoinHandle<Result<()>>,
    stop: CancellationToken,
    id: u64,
}

impl Agent {
    /// Not initialized yet.
    fn raw(m: Arc<Manager>) -> Agent {
        let (to, input) = mpsc::unbounded_channel();
        let (output, from) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let server = tokio::spawn(serve(m, input, output, stop.clone()));
        Agent { to, from, server, stop, id: 0 }
    }

    async fn new(m: Arc<Manager>) -> Agent {
        let mut a = Agent::raw(m);
        a.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
        )
        .await;
        a.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        a
    }

    fn send(&self, v: Value) {
        self.to.send(v.to_string().into_bytes()).unwrap();
    }

    async fn next(&mut self) -> Value {
        let l = soon(self.from.recv()).await.unwrap();
        assert!(!l.contains('\n'), "{l}");
        serde_json::from_str(&l).unwrap()
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let mut msg = json!({"jsonrpc": "2.0", "id": self.id, "method": method});
        if !params.is_null() {
            msg["params"] = params;
        }
        self.send(msg);
        let r = self.next().await;
        assert_eq!((&r["jsonrpc"], &r["id"]), (&json!("2.0"), &json!(self.id)), "{r}");
        r
    }

    /// Whether it is an error, the text and the structured content.
    async fn call(&mut self, tool: &str, args: Value) -> (bool, String, Value) {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args})).await;
        let r = &r["result"];
        let texts: Vec<_> = r["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).collect();
        (r["isError"] == true, texts.join("|"), r["structuredContent"].clone())
    }
}

fn error(r: &Value) -> (i64, &str) {
    (r["error"]["code"].as_i64().unwrap(), r["error"]["message"].as_str().unwrap())
}

fn desk(mode: Mode, yes: bool) -> Desk {
    Desk::new(Human::new(mode, yes))
}

#[tokio::test]
async fn protocol() {
    let mut a = Agent::raw(desk(Mode::Auto, true).manager(Default::default()));
    let r = a.request("tools/list", json!(null)).await;
    assert_eq!(error(&r), (0, "method \"tools/list\" is invalid during session initialization"));
    assert_eq!(error(&a.request("server/discover", json!({})).await).0, -32601);
    let hello =
        |v: &str| json!({"protocolVersion": v, "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}});
    let r = a.request("initialize", hello("2025-03-26")).await;
    assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(r["result"]["serverInfo"], json!({"name": "newhelp", "version": VERSION}));
    assert!(r["result"]["capabilities"]["tools"].is_object());
    let instructions = r["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("run_shell with bash") && instructions.contains(r"C:\Users\oma"), "{instructions}");
    assert!(a.request("initialize", hello("2025-03-26")).await["error"].is_object());
    a.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!(a.request("ping", json!(null)).await["result"], json!({}));
    assert_eq!(a.request("resources/list", json!({})).await["result"]["resources"], json!([]));
    assert_eq!(a.request("prompts/list", json!({})).await["result"]["prompts"], json!([]));
    for (method, params, code, msg) in [
        ("nope/list", json!({}), -32601, "method not found: \"nope/list\""),
        ("server/discover", json!({}), -32601, "method not found: \"server/discover\""),
        ("tools/list", json!({"cursor": "x"}), -32602, "invalid params"),
        ("tools/call", json!({"name": "nope"}), -32602, "unknown tool \"nope\""),
        ("tools/call", json!(null), -32600, "invalid request: missing required \"params\""),
        (
            "notifications/initialized",
            json!({}),
            -32600,
            "invalid request: unexpected id for \"notifications/initialized\"",
        ),
    ] {
        assert_eq!(error(&a.request(method, params).await), (code, msg));
    }
    a.to.send(b"garbage".to_vec()).unwrap();
    assert_eq!(error(&a.next().await).0, -32700);
    a.send(json!([]));
    assert_eq!(error(&a.next().await).0, -32600);
    a.send(json!({"jsonrpc": "2.0", "method": "notifications/nope"}));
    a.to.send(b" \r\n".to_vec()).unwrap();
    a.send(json!({"jsonrpc": "2.0", "id": "abc", "method": "ping"}));
    assert_eq!(a.next().await, json!({"jsonrpc": "2.0", "id": "abc", "result": {}}));
    drop(a.to);
    soon(a.server).await.unwrap().unwrap();

    let mut a = Agent::raw(desk(Mode::Auto, true).manager(Default::default()));
    assert_eq!(a.request("initialize", hello("1999-01-01")).await["result"]["protocolVersion"], "2025-11-25");
    a.stop.cancel();
    assert!(matches!(soon(a.server).await.unwrap(), Err(Error::Canceled)));
}

/// The versions that have arrays of messages get one array of answers, once all
/// are there; the others refuse it.
#[tokio::test]
async fn batches() {
    let desk = desk(Mode::Auto, true);
    let (m, _s, mut pc) = desk.session(helpful()).await;
    let mut a = Agent::raw(m);
    let ping = |id: u64| json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
    a.send(json!([ping(1)]));
    assert_eq!(error(&a.next().await), (-32600, "invalid request: not a single message"));
    a.request("initialize", json!({"protocolVersion": "2025-03-26", "capabilities": {}})).await;
    let done = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    a.send(json!([done, done]));
    let call = |id: u64, script: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_powershell", "arguments": {"session": "s1", "script": script}}});
    a.send(json!([ping(7), call(8, "slow"), 5, done, ping(9)]));
    let run = pc.expect(typ::RUN).await;
    // Other messages do not wait for it.
    assert_eq!(a.request("ping", json!(null)).await["result"], json!({}));
    pc.send(typ::RESULT, &run.id, json!({"stdout": "late"})).await;
    let r = a.next().await;
    let ids: Vec<_> = r.as_array().unwrap().iter().map(|r| r["id"].clone()).collect();
    assert_eq!(ids, [json!(7), json!(null), json!(9), json!(8)]);
    assert_eq!(r[3]["result"]["structuredContent"]["stdout"], "late");

    let mut a = Agent::new(desk.manager(Default::default())).await;
    a.send(json!([ping(1)]));
    assert_eq!(error(&a.next().await).0, -32600);
}

/// A call whose text is not all Unicode runs, with U+FFFD in its place; a
/// message that can't be read is answered under its own ID if it has one.
#[tokio::test]
async fn text_that_is_not_unicode() {
    let desk = desk(Mode::Auto, true);
    let (m, _s, mut pc) = desk.session(helpful()).await;
    let mut a = Agent::new(m).await;
    let mut line = br#"{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{"name":"run_powershell","arguments":{"session":"s1","script":"\\ud83d \ud83d \ud83d\ude00 \ude00\ud83d\n "#.to_vec();
    line.extend(b"\\ud83d\\\"\xff\"}}}");
    a.to.send(line).unwrap();
    assert_eq!(a.next().await["id"], 50);
    let run: nh_core::proto::Run = pc.expect(typ::RUN).await.parse().unwrap();
    assert_eq!(run.script, "\\ud83d \u{fffd} 😀 \u{fffd}\u{fffd}\n \u{fffd}\"\u{fffd}");

    a.to.send(br#"{"jsonrpc":"2.0","id":"x","method":"ping","params":{"n":1e999}}"#.to_vec()).unwrap();
    let r = a.next().await;
    assert_eq!((&r["id"], error(&r).0), (&json!("x"), -32700));
    for bad in [
        &br#"{"id":1,"a":"\u12"}"#[..],
        br#"{"id":1,"a":"\"#,
        "{\"id\":1,\"\\ü".as_bytes(),
        br#"{"id":1,"a":"\ud83d\ud8"#,
    ] {
        a.to.send(bad.to_vec()).unwrap();
        assert_eq!(error(&a.next().await).0, -32700);
    }
}

/// Every request says its version; there is no initialize.
#[tokio::test]
async fn protocol_without_a_session() {
    let mut a = Agent::raw(desk(Mode::Auto, true).manager(Default::default()));
    let with = |v: &str| json!({"_meta": {meta::VERSION: v, meta::CLIENT_CAPS: {}}});
    let r = a.request("server/discover", with(REQUEST_VERSION)).await["result"].take();
    assert_eq!((&r["resultType"], &r["supportedVersions"][0]), (&json!("complete"), &json!(REQUEST_VERSION)));
    assert_eq!(r["_meta"][meta::SERVER]["name"], "newhelp");
    assert!(r["instructions"].as_str().unwrap().contains("run_shell"));
    let r = a.request("tools/list", with(REQUEST_VERSION)).await["result"].take();
    assert!(
        r["resultType"] == "complete"
            && r["_meta"][meta::SERVER]["name"] == "newhelp"
            && r["tools"].as_array().unwrap().len() == 14
    );
    let mut call = with(REQUEST_VERSION);
    call["name"] = "list_sessions".into();
    let r = a.request("tools/call", call).await["result"].take();
    assert_eq!((&r["structuredContent"], &r["resultType"]), (&json!({"sessions": []}), &json!("complete")));
    assert_eq!(error(&a.request("ping", with(REQUEST_VERSION)).await), (-32601, "method not found: \"ping\""));
    let r = a.request("tools/list", with("2027-01-01")).await;
    assert_eq!(error(&r), (-32022, "unsupported protocol version"));
    assert_eq!(
        (&r["error"]["data"]["requested"], &r["error"]["data"]["supported"][1]),
        (&json!("2027-01-01"), &json!("2025-11-25"))
    );
    let r = a.request("tools/list", json!({"_meta": {meta::VERSION: REQUEST_VERSION}})).await;
    assert_eq!(error(&r).0, -32602);

    let mut listen = with(REQUEST_VERSION);
    listen["notifications"] = json!({"toolsListChanged": true});
    a.send(json!({"jsonrpc": "2.0", "id": 77, "method": "subscriptions/listen", "params": listen}));
    let r = a.next().await;
    assert_eq!(
        (&r["method"], &r["params"]["_meta"][meta::SUBSCRIPTION]),
        (&json!("notifications/subscriptions/acknowledged"), &json!(77))
    );
    a.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 77}}));
    let r = a.next().await;
    assert_eq!((&r["id"], &r["result"]["_meta"][meta::SUBSCRIPTION]), (&json!(77), &json!(77)));
}

#[tokio::test]
async fn tools_and_arguments() {
    let mut a = Agent::new(desk(Mode::Auto, true).manager(Default::default())).await;
    let r = a.request("tools/list", json!(null)).await;
    let tools = r["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "connect",
            "end_session",
            "list_devices",
            "list_dir",
            "list_nearby",
            "list_sessions",
            "read_file",
            "request_permanent_access",
            "request_screen_view",
            "run_powershell",
            "run_shell",
            "screenshot",
            "system_info",
            "write_file"
        ]
    );
    // The agent must not get what is the human's.
    let text = r.to_string().to_lowercase();
    assert!(
        !names.iter().any(|n| n.contains("remove") || n.contains("mode") || n.contains("stop") || n.contains("update")),
        "{names:?}"
    );
    assert!(text.contains("the human supporter chooses supervised or auto mode"));

    for (tool, args, want) in [
        ("connect", json!({}), r#"required: missing properties: ["code"]"#),
        ("connect", json!(null), r#"required: missing properties: ["code"]"#),
        ("connect", json!({"code": 5}), r#"validating /properties/code: type: 5 has type "integer", want "string""#),
        ("connect", json!({"code": "x", "extra": 1}), r#"unexpected additional properties ["extra"]"#),
        ("list_sessions", json!({"a": 1}), r#"unexpected additional properties ["a"]"#),
        ("run_shell", json!({"note": "x"}), r#"required: missing properties: ["session" "script"]"#),
        ("run_powershell", json!({"note": "x"}), r#"required: missing properties: ["session" "script"]"#),
        (
            "run_powershell",
            json!({"session": "s1", "script": "x", "timeout_sec": 1.5}),
            r#"validating /properties/timeout_sec: type: 1.5 has type "number", want "integer""#,
        ),
        (
            "run_powershell",
            json!({"script": "x", "timeout_sec": "a"}),
            r#"validating /properties/timeout_sec: type: a has type "string", want "integer""#,
        ),
    ] {
        let (is_err, text, structured) = a.call(tool, args).await;
        assert_eq!(
            (is_err, text, structured),
            (true, format!("validating \"arguments\": validating root: {want}"), json!(null))
        );
    }
    let empty = json!({"session": "", "computer": "", "user": "", "os_version": "", "shell": "", "lang": "", "mode": "", "permanent": false,
        "locked": false, "idle_sec": 0, "screen_away": false, "version": "", "caps": null});
    assert_eq!(a.call("connect", json!({"code": "1234"})).await, (true, "code must be 8 digits".into(), empty.clone()));
    assert_eq!(
        a.call("connect", json!({"code": " Müller "})).await,
        (true, "Unknown PC \"Müller\". Known: none.".into(), empty)
    );
    assert_eq!(a.call("list_sessions", json!({})).await, (false, "0 open session(s).".into(), json!({"sessions": []})));
    assert_eq!(
        a.call("list_devices", json!({})).await,
        (false, "No PCs with permanent access.".into(), json!({"devices": []}))
    );
    assert_eq!(
        a.call("list_nearby", json!({})).await,
        (true, "the local network is switched off (--no-lan)".into(), json!({"pcs": []}))
    );
    for (tool, args, structured) in [
        (
            "run_powershell",
            json!({"session": "s1", "script": "x", "timeout_sec": 30.0}),
            json!({"stdout": "", "stderr": "", "exit_code": 0, "truncated": false, "timed_out": false, "duration_ms": 0}),
        ),
        (
            "read_file",
            json!({"session": "s1", "path": "x"}),
            json!({"path": "", "size": 0, "offset": 0, "bytes": 0, "eof": false, "encoding": "", "content": ""}),
        ),
        ("list_dir", json!({"session": "s1", "path": "x"}), json!({"path": "", "entries": null, "truncated": false})),
        (
            "write_file",
            json!({"session": "s1", "path": "x", "content": "QU\nJD", "encoding": "Base64"}),
            json!({"path": "", "bytes": 0}),
        ),
        ("screenshot", json!({"session": "s1"}), json!(null)),
        ("system_info", json!({"session": "s1"}), json!({})),
        ("request_screen_view", json!({"session": "s1"}), json!({"screen_view": false})),
        (
            "request_permanent_access",
            json!({"session": "s1", "pc_name": "x"}),
            json!({"id": "", "name": "", "screen_away": false}),
        ),
        ("end_session", json!({"session": "s1"}), json!({})),
    ] {
        assert_eq!(a.call(tool, args).await, (true, "Unknown session s1.".into(), structured), "{tool}");
    }
    let write =
        |content: &str, encoding: &str| json!({"session": "s1", "path": "p", "content": content, "encoding": encoding});
    assert!(a.call("write_file", write("!!", "base64")).await.1.starts_with("content is not valid base64: "));
    assert_eq!(a.call("write_file", write("x", "latin1")).await.1, "Unknown encoding \"latin1\": use utf-8 or base64.");
}

#[tokio::test]
async fn a_session() {
    let desk = desk(Mode::Supervised, true);
    let (m, _s, mut pc) = desk.session(helpful()).await;
    let mut a = Agent::new(m).await;
    let s = |more: Value| {
        let mut v = json!({"session": "s1"});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let (e, text, out) = a.call("run_powershell", s(json!({"script": "Get-Date", "note": "Zeit"}))).await;
    assert_eq!((e, text.as_str()), (false, "Exit code 3 (42 ms).\n--- stdout ---\nran Get-Date\n--- stderr ---\nwarn"));
    assert_eq!(
        out,
        json!({"stdout": "ran Get-Date", "stderr": "warn", "exit_code": 3, "truncated": false, "timed_out": false, "duration_ms": 42})
    );
    let run: nh_core::proto::Run = pc.expect(typ::RUN).await.parse().unwrap();
    assert_eq!((run.timeout_sec, run.note.as_str()), (120, "Zeit"));

    let (_, text, out) = a.call("read_file", s(json!({"path": r"C:\a.txt", "offset": 1}))).await;
    assert_eq!(text, "hi|Bytes 1 to 3 of 9 (utf-8); more follows: next offset 3.");
    assert_eq!(
        out,
        json!({"path": r"C:\a.txt", "size": 9, "offset": 1, "bytes": 2, "eof": false, "encoding": "utf-8", "content": "hi"})
    );
    assert_eq!(pc.expect(typ::READ_FILE).await.parse::<nh_core::proto::ReadFile>().unwrap().max_bytes, 65536);
    let (_, text, out) = a.call("list_dir", s(json!({"path": r"C:\"}))).await;
    assert_eq!(text, "D  0  2026-12-01T09:00:00Z  Users\n(truncated)");
    assert_eq!(
        out["entries"][0],
        json!({"name": "Users", "dir": true, "size": 0, "modified": "2026-12-01T09:00:00.500Z"})
    );
    let (_, text, out) = a.call("write_file", s(json!({"path": "p", "content": "AAE=", "encoding": "base64"}))).await;
    assert_eq!((text.as_str(), out), ("Wrote 2 bytes to p.", json!({"path": "p", "bytes": 2})));
    assert_eq!(
        a.call("screenshot", s(json!({}))).await,
        (true, "Screen view is off. Ask the helpee with request_screen_view.".into(), json!(null))
    );
    assert_eq!(
        a.call("request_screen_view", s(json!({}))).await,
        (false, "Screen view is on: you can take screenshots.".into(), json!({"screen_view": true}))
    );
    assert_eq!(
        a.call("system_info", s(json!({}))).await,
        (false, r#"{"os":"Windows 11"}"#.into(), json!({"os": "Windows 11"}))
    );
    let (_, text, out) = a.call("list_sessions", json!({})).await;
    assert_eq!(
        (text.as_str(), &out["sessions"][0]["id"], &out["sessions"][0]["mode"], &out["sessions"][0]["shell"]),
        (
            "1 open session(s).\ns1  OMA-PC  powershell  supervised",
            &json!("s1"),
            &json!("supervised"),
            &json!("powershell")
        )
    );

    *desk.human.yes.lock().unwrap() = false;
    let (e, text, _) = a.call("run_powershell", s(json!({"script": "Restart-Service x"}))).await;
    assert_eq!((e, text.as_str()), (true, "The supporter declined this change."));
    let (e, text, _) = a.call("request_permanent_access", s(json!({"pc_name": "Office"}))).await;
    assert_eq!((e, text.as_str()), (true, "The supporter did not confirm permanent access."));
    assert_eq!(a.call("end_session", s(json!({}))).await, (false, "Session s1 ended.".into(), json!({})));
    assert_eq!(a.call("end_session", s(json!({}))).await.1, "Unknown session s1.");
}

/// Each kind of PC has its tool; the other one names it, and nothing reaches
/// the PC or the supporter.
#[tokio::test]
async fn the_tool_for_the_pc() {
    let args = |script: &str| json!({"session": "s1", "script": script, "note": "Druck"});
    for (shell, right, wrong, name, script, wants) in [
        (
            Shell::Bash,
            "run_shell",
            "run_powershell",
            "bash",
            "systemctl restart cups",
            "This is a Linux PC: it runs bash, not PowerShell. Use run_shell,",
        ),
        (
            Shell::PowerShell,
            "run_powershell",
            "run_shell",
            "powershell",
            "Restart-Service Spooler",
            "This is a Windows PC: it runs PowerShell, not bash. Use run_powershell,",
        ),
    ] {
        let desk = desk(Mode::Supervised, true);
        let (m, _s, mut pc) = desk.session(helpful_on(hello_of(shell))).await;
        pc.expect(typ::START).await;
        let mut a = Agent::new(m).await;
        let (e, text, out) = a.call(wrong, args(script)).await;
        assert!(e && text.starts_with(wants), "{text}");
        assert_eq!(out["stdout"], "");
        assert!(pc.quiet() && desk.human.asked.lock().unwrap().is_empty());
        let (e, text, _) = a.call(right, args(script)).await;
        assert!(!e && text.contains(&format!("ran {script}")), "{text}");
        assert_eq!(desk.human.asked.lock().unwrap().len(), 1);
        let run: nh_core::proto::Run = pc.expect(typ::RUN).await.parse().unwrap();
        assert_eq!((run.shell, run.timeout_sec, run.note.as_str()), (shell, 120, "Druck"));
        assert_eq!(a.call("list_sessions", json!({})).await.2["sessions"][0]["shell"], name);
    }

    let desk = desk(Mode::Supervised, true);
    let (m, _s, mut pc) = desk.session(helpful_on(hello_of(Shell::Unknown))).await;
    pc.expect(typ::START).await;
    let mut a = Agent::new(m).await;
    for tool in ["run_powershell", "run_shell"] {
        let (e, text, _) = a.call(tool, args("x")).await;
        assert!(e && text.contains("update the supporter"), "{text}");
    }
    assert!(pc.quiet());
    assert_eq!(a.call("list_sessions", json!({})).await.2["sessions"][0]["shell"], "unknown");
}

/// The agent learns from connect which PC it is and which tool to use.
#[tokio::test]
async fn connecting_says_the_shell() {
    use nh_core::lan::{Host, Offer};
    for (shell, name, says) in [
        (Shell::Bash, "bash", "It is a Linux PC: use run_shell"),
        (Shell::PowerShell, "powershell", "It is a Windows PC: use run_powershell."),
        (Shell::Unknown, "unknown", "update the supporter"),
    ] {
        let port = std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
        let host = Host::start("oma-linux", port).await.unwrap();
        let mut offered = host.offer(Offer::Code { channel: "4829".into() });
        tokio::spawn(async move {
            let ch = helper_side(offered.next().await.conn).await.unwrap();
            drop(Pc::serve(ch, helpful_on(hello_of(shell))));
        });
        let desk = desk(Mode::Auto, true);
        let mut a =
            Agent::new(desk.manager(crate::Options { lan_port: Some(port), name: "Tom".into(), ..Default::default() }))
                .await;
        let (e, text, out) = a.call("connect", json!({"code": "48295678"})).await;
        assert!(!e && text.contains(says) && text.contains("Logged in: oma"), "{text}");
        assert_eq!(text.contains("SYSTEM"), shell == Shell::PowerShell, "{text}");
        assert_eq!((&out["shell"], &out["computer"]), (&json!(name), &json!(hello_of(shell).computer)));
    }
}

#[tokio::test]
async fn screenshots() {
    let mut answers = helpful();
    let (m, ..) = desk(Mode::Auto, true)
        .session(move |e| match e.typ.as_str() {
            typ::SCREENSHOT => {
                Some((typ::IMAGE, json!({"mime": "image/jpeg", "data": "/9j/2Q==", "width": 640, "height": 480})))
            }
            typ::SYSTEM_INFO => Some((typ::SYS_INFO, json!({"info": [1]}))),
            _ => answers(e),
        })
        .await;
    let mut a = Agent::new(m).await;
    let r = a.request("tools/call", json!({"name": "screenshot", "arguments": {"session": "s1"}})).await;
    assert_eq!(
        r["result"],
        json!({"content": [{"type": "image", "data": "/9j/2Q==", "mimeType": "image/jpeg"}, {"type": "text", "text": "640×480 screenshot"}]})
    );
    let (e, text, _) = a.call("system_info", json!({"session": "s1"})).await;
    assert_eq!((e, text.as_str()), (true, "The helper sent system information that is not a JSON object."));
}

/// Calls run side by side; one the agent gives up is cancelled at the PC and
/// still answered. When the client goes, everything in flight is given up.
#[tokio::test]
async fn giving_up_calls() {
    let desk = desk(Mode::Auto, true);
    let (m, _s, mut pc) = desk.session(helpful()).await;
    let mut a = Agent::new(m).await;
    let slow = |id: u64| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_powershell", "arguments": {"session": "s1", "script": "slow"}}});
    a.send(slow(50));
    let run = pc.expect(typ::RUN).await;
    assert!(a.call("list_sessions", json!({})).await.1.starts_with("1 open session(s)."));
    a.send(slow(50));
    assert_eq!(error(&a.next().await), (-32600, "invalid request: the id is in use"));
    a.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 50}}));
    let r = a.next().await;
    assert_eq!(
        (&r["id"], &r["result"]["isError"], &r["result"]["content"][0]["text"]),
        (&json!(50), &json!(true), &json!("context canceled"))
    );
    assert_eq!(pc.expect(typ::CANCEL).await.id, run.id);
    pc.send(typ::ERROR, &run.id, json!({"message": "stopped by the supporter"})).await;

    a.send(slow(51));
    let run = pc.expect(typ::RUN).await;
    drop(a.to);
    soon(a.server).await.unwrap().unwrap();
    assert_eq!(pc.expect(typ::CANCEL).await.id, run.id);
    assert_eq!(desk.log.lines("run").len(), 2);
}
