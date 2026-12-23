//! The supporter's sessions as tools for an AI agent: an MCP server on
//! stdin and stdout, one JSON-RPC message a line. The agent has no tool for
//! what only the human supporter decides: approvals, the mode, stopping a
//! command, removing PCs, updates.

mod schema;
mod text;
mod tools;

use crate::{
    error::{Error, Result},
    manager::Manager,
};
use nh_core::{version::VERSION, CancellationToken};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Map, Value};
use std::{
    collections::HashMap,
    io::{BufRead, Read, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinSet,
};

/// The versions in which a client says hello first (`initialize`), the newest
/// first.
const SESSION_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Those of them in which a client may send several messages as one array.
const BATCH_VERSIONS: [&str; 2] = ["2025-03-26", "2024-11-05"];
/// The version in which every request says its version and the client's
/// capabilities.
const REQUEST_VERSION: &str = "2026-07-28";

/// The longest message read; a write_file of 2 MiB fits in base64 and in
/// escaped text.
const MAX_LINE: u64 = 32 << 20;
/// How long the calls in flight have to finish once the client is gone.
const DRAIN: Duration = Duration::from_secs(5);

/// What works after `initialize`.
const METHODS: [&str; 6] =
    ["logging/setLevel", "tools/list", "tools/call", "resources/list", "resources/templates/list", "prompts/list"];

mod code {
    pub const PARSE: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const NO_METHOD: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const VERSION: i32 = -32022;
    pub const NOT_INITIALIZED: i32 = 0;
}

mod meta {
    pub const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
    pub const CLIENT_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
    pub const SERVER: &str = "io.modelcontextprotocol/serverInfo";
    pub const SUBSCRIPTION: &str = "io.modelcontextprotocol/subscriptionId";
}

/// Runs the server on stdin and stdout until stdin ends, or `stop` is
/// cancelled ([`Error::Canceled`]).
pub async fn run_stdio(m: Arc<Manager>, stop: CancellationToken) -> Result<()> {
    let (lines_in, input) = mpsc::unbounded_channel();
    // Its own thread: a read from stdin can't be given up.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let mut line = vec![];
            match stdin.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && (line.ends_with(b"\n") || (n as u64) < MAX_LINE) => {}
                Ok(0) => return,
                Ok(_) => return eprintln!("supporter: a message on stdin is too long"),
                Err(e) => return eprintln!("supporter: read stdin: {e}"),
            }
            if lines_in.send(line).is_err() {
                return;
            }
        }
    });
    let (output, mut lines_out) = mpsc::unbounded_channel::<String>();
    let writer = std::thread::spawn(move || {
        let mut stdout = std::io::stdout().lock();
        while let Some(mut line) = lines_out.blocking_recv() {
            line.push('\n');
            if stdout.write_all(line.as_bytes()).and_then(|_| stdout.flush()).is_err() {
                return;
            }
        }
    });
    let r = serve(m, input, output, stop).await;
    // Everything is sent, unless the client does not read any more.
    let _ = tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || writer.join())).await;
    r
}

/// Serves the client that sends `input`, a message each, and gets `output`.
/// Returns once `input` has ended, or with [`Error::Canceled`] once `stop` is
/// cancelled; the calls in flight are given up.
pub async fn serve(
    m: Arc<Manager>,
    mut input: UnboundedReceiver<Vec<u8>>,
    output: UnboundedSender<String>,
    stop: CancellationToken,
) -> Result<()> {
    let mut s =
        Server { manager: m, output, calls: Arc::default(), tasks: JoinSet::new(), initialized: false, batches: false };
    let r = loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break Err(Error::Canceled),
            line = input.recv() => match line {
                Some(line) => s.message(&line),
                None => break Ok(()),
            },
            Some(_) = s.tasks.join_next() => {}
        }
    };
    for c in s.calls.lock().unwrap().values() {
        c.cancel();
    }
    let _ = tokio::time::timeout(DRAIN, async { while s.tasks.join_next().await.is_some() {} }).await;
    r
}

struct Server {
    manager: Arc<Manager>,
    output: UnboundedSender<String>,
    /// The calls in flight by their request ID, as JSON.
    calls: Arc<Mutex<HashMap<String, CancellationToken>>>,
    tasks: JoinSet<()>,
    initialized: bool,
    /// The session's version is one of [`BATCH_VERSIONS`].
    batches: bool,
}

type RpcError = (i32, String, Option<Value>);

fn invalid(code: i32, msg: impl Into<String>) -> RpcError {
    (code, msg.into(), None)
}

fn no_method(method: &str) -> RpcError {
    invalid(code::NO_METHOD, format!("method not found: {method:?}"))
}

/// The answers to the requests that came in one array. They go out as one
/// array too, once each request is answered: when the last [`Reply`] is gone.
struct Batch {
    output: UnboundedSender<String>,
    answers: Mutex<Vec<String>>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let answers = self.answers.lock().unwrap();
        if !answers.is_empty() {
            let _ = self.output.send(format!("[{}]", answers.join(",")));
        }
    }
}

/// How to answer one request.
#[derive(Clone)]
struct Reply {
    output: UnboundedSender<String>,
    /// If the request came in an array.
    batch: Option<Arc<Batch>>,
    id: Value,
    /// Of [`REQUEST_VERSION`]: a result says what it is and who sent it.
    per_request: bool,
}

fn server_info() -> Value {
    json!({"name": "newhelp", "version": VERSION})
}

impl Reply {
    fn put(&self, msg: String) {
        match &self.batch {
            Some(b) => b.answers.lock().unwrap().push(msg),
            None => drop(self.output.send(msg)),
        }
    }

    fn send(&self, r: Result<Map<String, Value>, RpcError>) {
        let msg = match r {
            Ok(mut result) => {
                if self.per_request {
                    result.insert("resultType".into(), "complete".into());
                    let meta = result.entry("_meta").or_insert_with(|| json!({}));
                    meta[meta::SERVER] = server_info();
                }
                json!({"jsonrpc": "2.0", "id": self.id, "result": result}).to_string()
            }
            Err((code, message, data)) => {
                let mut e = json!({"code": code, "message": message});
                if let Some(d) = data {
                    e["data"] = d;
                }
                json!({"jsonrpc": "2.0", "id": self.id, "error": e}).to_string()
            }
        };
        self.put(msg);
    }

    /// The list of tools goes out as it is written in the file.
    fn send_tools(&self) {
        let mut tools = String::with_capacity(schema::TOOLS.len());
        // One line: no text in the file holds a line break.
        schema::TOOLS.lines().for_each(|l| tools.push_str(l.trim()));
        let more = if self.per_request {
            format!("\"resultType\":\"complete\",\"_meta\":{},", json!({meta::SERVER: server_info()}))
        } else {
            String::new()
        };
        self.put(format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{{{more}"ttlMs":0,"cacheScope":"public","tools":{tools}}}}}"#,
            self.id
        ));
    }
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `line` as JSON. Text in it that is not Unicode, such as half an emoji where
/// the client cut a string in two, does not make the message unreadable: U+FFFD
/// takes its place. The other result is the error and the message's ID, if at
/// least that is readable.
fn parse(line: &[u8]) -> Result<Value, (serde_json::Error, Value)> {
    #[derive(Deserialize)]
    struct Id {
        id: Value,
    }
    serde_json::from_slice(line).or_else(|_| {
        let line = mend(&String::from_utf8_lossy(line));
        serde_json::from_str(&line).map_err(|e| {
            let id = serde_json::from_str::<Id>(&line).map(|m| m.id).ok();
            (e, id.filter(|id| id.is_string() || id.is_number()).unwrap_or_default())
        })
    })
}

/// Replaces the escapes of surrogates that are not in a pair.
fn mend(json: &str) -> String {
    /// The code unit of the \uXXXX that `s` starts with.
    fn unit(s: &str) -> Option<u16> {
        let hex = s.strip_prefix("\\u")?.get(..4)?;
        u16::from_str_radix(hex, 16).ok().filter(|_| !hex.starts_with('+'))
    }
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (keep, len) = match unit(rest) {
            Some(0xd800..=0xdbff) if unit(&rest[6..]).is_some_and(|u| (0xdc00..=0xdfff).contains(&u)) => (true, 12),
            Some(0xd800..=0xdfff) => (false, 6),
            Some(_) => (true, 6),
            // The backslash and the character it escapes.
            None => (true, 1 + rest[1..].chars().next().map_or(0, char::len_utf8)),
        };
        out.push_str(if keep { &rest[..len] } else { "\\ufffd" });
        rest = &rest[len..];
    }
    out + rest
}

impl Server {
    /// Handles what is on one line: a message, or an array of messages in the
    /// versions that have that.
    fn message(&mut self, line: &[u8]) {
        if line.trim_ascii().is_empty() {
            return;
        }
        let mut reply = Reply { output: self.output.clone(), batch: None, id: Value::Null, per_request: false };
        match parse(line) {
            Ok(Value::Array(msgs)) if self.batches && !msgs.is_empty() => {
                reply.batch = Some(Arc::new(Batch { output: self.output.clone(), answers: Mutex::default() }));
                for msg in msgs {
                    self.single(msg, reply.clone());
                }
            }
            Ok(msg) => self.single(msg, reply),
            Err((e, id)) => {
                reply.id = id;
                reply.send(Err(invalid(code::PARSE, format!("parse error: {e}"))));
            }
        }
    }

    /// Handles one message. Only tool calls take time; they run on their own.
    fn single(&mut self, msg: Value, mut reply: Reply) {
        let Value::Object(mut msg) = msg else {
            return reply.send(Err(invalid(code::INVALID_REQUEST, "invalid request: not a single message")));
        };
        let id = msg.remove("id").filter(|id| !id.is_null());
        let params = msg.remove("params");
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // An answer: this server asks nothing.
            if let (Some(id), false) = (id, msg.contains_key("result") || msg.contains_key("error")) {
                reply.id = id;
                reply.send(Err(invalid(code::INVALID_REQUEST, "invalid request: no method")));
            }
            return;
        };
        let Some(id) = id else { return self.notification(method, &params.unwrap_or_default()) };
        let version_ok = msg.get("jsonrpc").is_some_and(|v| v == "2.0");
        if !(id.is_string() || id.is_number()) || !version_ok {
            reply.id = id;
            return reply.send(Err(invalid(
                code::INVALID_REQUEST,
                "invalid request: it needs \"jsonrpc\": \"2.0\" and a string or number as \"id\"",
            )));
        }
        reply.id = id;
        if let Err(e) = self.request(method, params, &mut reply) {
            reply.send(Err(e));
        }
    }

    fn notification(&mut self, method: &str, params: &Value) {
        if method == "notifications/cancelled" {
            if let Some(c) =
                params.get("requestId").and_then(|id| self.calls.lock().unwrap().get(&id.to_string()).cloned())
            {
                c.cancel();
            }
        }
    }

    /// Answers a request, or starts the call that will.
    fn request(&mut self, method: &str, params: Option<Value>, reply: &mut Reply) -> Result<(), RpcError> {
        let no_params = params.is_none();
        let mut params = match params {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m,
            Some(_) => return Err(invalid(code::INVALID_PARAMS, "invalid params")),
        };
        if let Some(m) = params.get("_meta").and_then(Value::as_object).filter(|m| m.contains_key(meta::VERSION)) {
            if m[meta::VERSION] != REQUEST_VERSION {
                let supported: Vec<_> = std::iter::once(REQUEST_VERSION).chain(SESSION_VERSIONS).collect();
                return Err((
                    code::VERSION,
                    "unsupported protocol version".into(),
                    Some(json!({"supported": supported, "requested": m[meta::VERSION]})),
                ));
            }
            if !m.get(meta::CLIENT_CAPS).is_some_and(Value::is_object) {
                return Err(invalid(
                    code::INVALID_PARAMS,
                    format!("missing or invalid _meta field {:?}", meta::CLIENT_CAPS),
                ));
            }
            reply.per_request = true;
            self.initialized = true;
        }
        let capabilities = || json!({"logging": {}, "tools": {"listChanged": true}});
        if method.starts_with("notifications/") {
            return Err(invalid(code::INVALID_REQUEST, format!("invalid request: unexpected id for {method:?}")));
        }
        match (method, reply.per_request) {
            ("initialize", false) => {
                if self.initialized {
                    return Err(invalid(code::INVALID_REQUEST, "duplicate \"initialize\" received"));
                }
                let Some(asked) = params.get("protocolVersion").and_then(Value::as_str) else {
                    return Err(invalid(code::INVALID_PARAMS, "invalid params: no protocolVersion"));
                };
                self.initialized = true;
                let version = SESSION_VERSIONS.into_iter().find(|v| *v == asked).unwrap_or(SESSION_VERSIONS[0]);
                self.batches = BATCH_VERSIONS.contains(&version);
                reply.send(Ok(object(
                    json!({"protocolVersion": version, "capabilities": capabilities(), "serverInfo": server_info(), "instructions": text::INSTRUCTIONS}),
                )));
                return Ok(());
            }
            ("ping", false) => {
                reply.send(Ok(Map::new()));
                return Ok(());
            }
            // An unknown method is reported as such: that is how a client
            // finds out which versions there are.
            (m, false) if !self.initialized && METHODS.contains(&m) => {
                return Err(invalid(
                    code::NOT_INITIALIZED,
                    format!("method {method:?} is invalid during session initialization"),
                ));
            }
            ("logging/setLevel", false) => reply.send(Ok(Map::new())),
            ("server/discover", true) => {
                let versions: Vec<_> = std::iter::once(REQUEST_VERSION).chain(SESSION_VERSIONS).collect();
                reply.send(Ok(object(json!({"ttlMs": 0, "cacheScope": "public", "supportedVersions": versions, "capabilities": capabilities(), "instructions": text::INSTRUCTIONS}))));
            }
            ("subscriptions/listen", true) => self.listen(params.remove("notifications"), reply.clone()),
            ("tools/list" | "resources/list" | "resources/templates/list" | "prompts/list", _) => {
                // Everything is on the first page.
                if params.get("cursor").is_some_and(|c| !c.is_null() && c != "") {
                    return Err(invalid(code::INVALID_PARAMS, "invalid params"));
                }
                match method {
                    "tools/list" => reply.send_tools(),
                    m => {
                        let key = match m {
                            "resources/list" => "resources",
                            "prompts/list" => "prompts",
                            _ => "resourceTemplates",
                        };
                        reply.send(Ok(object(json!({"ttlMs": 0, "cacheScope": "public", key: []}))));
                    }
                }
            }
            ("tools/call", _) if no_params => {
                return Err(invalid(code::INVALID_REQUEST, "invalid request: missing required \"params\""))
            }
            ("tools/call", _) => return self.call(params, reply.clone()),
            _ => return Err(no_method(method)),
        }
        Ok(())
    }

    /// Starts a tool call. Its cancellation answers it too.
    fn call(&mut self, mut params: Map<String, Value>, reply: Reply) -> Result<(), RpcError> {
        let Some(name) = params.get("name").and_then(Value::as_str).map(String::from) else {
            return Err(invalid(code::INVALID_PARAMS, "invalid params: no tool name"));
        };
        let Some(schema) = schema::input(&name) else {
            return Err(invalid(code::INVALID_PARAMS, format!("unknown tool {name:?}")));
        };
        let args = match params.remove("arguments") {
            None | Some(Value::Null) => Ok(Map::new()),
            Some(Value::Object(a)) => Ok(a),
            Some(_) => Err("validating \"arguments\": they are not an object".to_string()),
        };
        let args = args.and_then(|a| schema::check(schema, &a).map(|_| a));
        let cancel = self.enter(&reply.id)?;
        let (m, calls) = (self.manager.clone(), self.calls.clone());
        self.tasks.spawn(async move {
            let r = match args {
                Ok(args) => tools::call(&m, &cancel, &name, args).await,
                Err(e) => tools::Outcome::invalid(e),
            };
            calls.lock().unwrap().remove(&reply.id.to_string());
            reply.send(Ok(r.into_result()));
        });
        Ok(())
    }

    /// Remembers a request that can be cancelled.
    fn enter(&self, id: &Value) -> Result<CancellationToken, RpcError> {
        use std::collections::hash_map::Entry;
        match self.calls.lock().unwrap().entry(id.to_string()) {
            Entry::Occupied(_) => Err(invalid(code::INVALID_REQUEST, "invalid request: the id is in use")),
            Entry::Vacant(e) => Ok(e.insert(CancellationToken::new()).clone()),
        }
    }

    /// A subscription to changes: it is acknowledged and answered once it is
    /// cancelled. Nothing it could tell about ever changes.
    fn listen(&mut self, wanted: Option<Value>, reply: Reply) {
        let cancel = match self.enter(&reply.id) {
            Ok(c) => c,
            Err(e) => return reply.send(Err(e)),
        };
        let about = json!({meta::SUBSCRIPTION: reply.id});
        let tools = wanted.is_some_and(|w| w["toolsListChanged"] == true);
        let agreed = if tools { json!({"toolsListChanged": true}) } else { json!({}) };
        let ack = json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged", "params": {"_meta": about, "notifications": agreed}});
        let _ = self.output.send(ack.to_string());
        let calls = self.calls.clone();
        self.tasks.spawn(async move {
            cancel.cancelled().await;
            calls.lock().unwrap().remove(&reply.id.to_string());
            reply.send(Ok(object(json!({"_meta": about}))));
        });
    }
}

/// `v` as JSON on one line.
fn compact(v: &RawValue) -> Option<Value> {
    serde_json::from_str(v.get()).ok()
}

#[cfg(test)]
#[path = "../tests/mcp.rs"]
mod tests;
