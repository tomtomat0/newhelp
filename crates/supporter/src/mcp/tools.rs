//! What each tool does.

use super::{compact, text};
use crate::{approval::one_line, client::Session, error::Result, manager::Manager};
use base64::{
    alphabet,
    engine::general_purpose::{GeneralPurpose, PAD, STANDARD},
    Engine,
};
use chrono::{DateTime, SecondsFormat, Utc};
use nh_core::{code, gojson, proto::Shell, CancellationToken};
use serde::{de, de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::{sync::Arc, time::Duration};

const DEFAULT_TIMEOUT: i64 = 120;
const MAX_TIMEOUT: i64 = 3600;
/// How much read_file returns when the agent gives no max_bytes: enough for
/// most text files, small enough not to fill the agent's context by accident.
/// It may ask for up to 1 MiB.
const DEFAULT_READ_BYTES: i64 = 64 << 10;

/// Does not mind bits left over in the last character.
const LENIENT: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, PAD.with_decode_allow_trailing_bits(true));

/// What a call came to: content for the agent and the same in the tool's
/// output schema.
#[derive(Debug, Default)]
pub struct Outcome {
    pub content: Vec<Value>,
    pub structured: Option<Value>,
    pub is_error: bool,
}

impl Outcome {
    /// The arguments are not what the tool takes.
    pub fn invalid(msg: String) -> Outcome {
        Outcome { content: vec![text_content(msg)], structured: None, is_error: true }
    }

    pub fn into_result(self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("content".into(), self.content.into());
        if let Some(s) = self.structured {
            m.insert("structuredContent".into(), s);
        }
        if self.is_error {
            m.insert("isError".into(), true.into());
        }
        m
    }
}

fn text_content(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

/// A result; `out` is what the output schema describes.
fn done(text: impl Into<String>, out: impl Serialize) -> Outcome {
    Outcome { content: vec![text_content(text)], structured: serde_json::to_value(out).ok(), is_error: false }
}

/// An error; it carries an empty `T`, since the output schema asks for one.
fn failed<T: Serialize + Default>(text: impl Into<String>) -> Outcome {
    Outcome { is_error: true, ..done(text, T::default()) }
}

/// A whole number, which JSON may write as 30.0.
fn int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let n = serde_json::Number::deserialize(d)?;
    let from_float = || n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e18).map(|f| f as i64);
    n.as_i64().or_else(from_float).ok_or_else(|| de::Error::custom(format!("{n} is out of range")))
}

#[derive(Deserialize)]
struct ConnectIn {
    code: String,
}

#[derive(Serialize)]
struct ConsoleUserOut {
    name: String,
    sid: String,
    profile: String,
}

#[derive(Default, Serialize)]
struct ConnectOut {
    session: String,
    computer: String,
    user: String,
    os_version: String,
    /// See [`text::shell`]; "" without a session.
    shell: &'static str,
    lang: String,
    mode: String,
    // Permanent sessions only.
    permanent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    console_user: Option<ConsoleUserOut>,
    locked: bool,
    idle_sec: i64,
    screen_away: bool,
    /// The helper's version, "" if unknown.
    version: String,
    /// The capabilities it has.
    caps: Option<Vec<&'static str>>,
}

#[derive(Deserialize)]
struct PermanentIn {
    session: String,
    pc_name: String,
    #[serde(default)]
    note: String,
}

#[derive(Default, Serialize)]
struct PermanentOut {
    id: String,
    name: String,
    screen_away: bool,
}

#[derive(Serialize)]
struct DeviceOut {
    id: String,
    name: String,
    online: bool,
    #[serde(skip_serializing_if = "gojson::is_default")]
    lan: bool,
    #[serde(with = "gojson::time", skip_serializing_if = "Option::is_none")]
    last_seen: Option<DateTime<Utc>>,
    registered: bool,
    #[serde(skip_serializing_if = "gojson::is_default")]
    relay_only: bool,
}

#[derive(Default, Serialize)]
struct DevicesOut {
    devices: Option<Vec<DeviceOut>>,
}

#[derive(Serialize)]
struct NearbyPc {
    computer: String,
    code_start: String,
}

#[derive(Default, Serialize)]
struct NearbyOut {
    pcs: Vec<NearbyPc>,
}

#[derive(Serialize)]
struct SessionOut {
    id: String,
    computer: String,
    user: String,
    shell: &'static str,
    mode: String,
    started: String,
}

#[derive(Serialize)]
struct SessionsOut {
    sessions: Vec<SessionOut>,
}

#[derive(Deserialize)]
struct RunIn {
    session: String,
    script: String,
    #[serde(default, deserialize_with = "int")]
    timeout_sec: i64,
    #[serde(default)]
    note: String,
}

#[derive(Default, Serialize)]
struct RunOut {
    stdout: String,
    stderr: String,
    exit_code: i64,
    truncated: bool,
    timed_out: bool,
    duration_ms: i64,
}

#[derive(Deserialize)]
struct ReadFileIn {
    session: String,
    path: String,
    #[serde(default, deserialize_with = "int")]
    offset: i64,
    #[serde(default, deserialize_with = "int")]
    max_bytes: i64,
    #[serde(default)]
    note: String,
}

#[derive(Default, Serialize)]
struct ReadFileOut {
    path: String,
    size: i64,
    offset: i64,
    bytes: usize,
    eof: bool,
    encoding: &'static str,
    content: String,
}

#[derive(Deserialize)]
struct ListDirIn {
    session: String,
    path: String,
    #[serde(default)]
    note: String,
}

#[derive(Serialize)]
struct EntryOut {
    name: String,
    dir: bool,
    size: i64,
    #[serde(with = "gojson::time")]
    modified: Option<DateTime<Utc>>,
}

#[derive(Default, Serialize)]
struct ListDirOut {
    path: String,
    entries: Option<Vec<EntryOut>>,
    truncated: bool,
}

#[derive(Deserialize)]
struct WriteFileIn {
    session: String,
    path: String,
    content: String,
    #[serde(default)]
    encoding: String,
    #[serde(default)]
    note: String,
}

#[derive(Default, Serialize)]
struct WriteFileOut {
    path: String,
    bytes: i64,
}

/// The tools that take only a session and a note.
#[derive(Deserialize)]
struct SessionIn {
    session: String,
    #[serde(default)]
    note: String,
}

#[derive(Default, Serialize)]
struct ScreenViewOut {
    screen_view: bool,
}

/// Has nothing in it.
#[derive(Default, Serialize)]
struct Empty {}

/// Calls the tool `name` with arguments that fit its input schema. `cancel`
/// means that the agent gave up on the call.
pub async fn call(m: &Arc<Manager>, cancel: &CancellationToken, name: &str, args: Map<String, Value>) -> Outcome {
    let call = Call { m, cancel };
    match name {
        "connect" => with(args, |a| call.connect(a)).await,
        "request_permanent_access" => with(args, |a| call.permanent(a)).await,
        "list_devices" => call.list_devices().await,
        "list_nearby" => call.list_nearby().await,
        "list_sessions" => call.list_sessions(),
        "run_powershell" => with(args, |a| call.run(Shell::PowerShell, a)).await,
        "run_shell" => with(args, |a| call.run(Shell::Bash, a)).await,
        "read_file" => with(args, |a| call.read_file(a)).await,
        "list_dir" => with(args, |a| call.list_dir(a)).await,
        "write_file" => with(args, |a| call.write_file(a)).await,
        "screenshot" => with(args, |a| call.screenshot(a)).await,
        "system_info" => with(args, |a| call.system_info(a)).await,
        "request_screen_view" => with(args, |a| call.request_screen_view(a)).await,
        "end_session" => with(args, |a| call.end_session(a)).await,
        _ => Outcome::invalid(format!("unknown tool {name:?}")),
    }
}

async fn with<T: DeserializeOwned, F: std::future::Future<Output = Outcome>>(
    args: Map<String, Value>,
    f: impl FnOnce(T) -> F,
) -> Outcome {
    match T::deserialize(Value::Object(args)) {
        Ok(a) => f(a).await,
        Err(e) => Outcome::invalid(e.to_string()),
    }
}

/// `$e`, or returns its error as the tool's, with an empty `$out`.
macro_rules! ok {
    ($e:expr, $out:ty) => {
        match $e {
            Ok(v) => v,
            Err(e) => return failed::<$out>(text::session_err(&e)),
        }
    };
}

#[derive(Clone, Copy)]
struct Call<'a> {
    m: &'a Arc<Manager>,
    cancel: &'a CancellationToken,
}

impl Call<'_> {
    fn session(self, id: &str) -> Result<Arc<Session>> {
        self.m.get(id)
    }

    async fn connect(self, a: ConnectIn) -> Outcome {
        let (id, h) = match self.m.connect(self.cancel, &a.code).await {
            Ok(r) => r,
            Err(e) => {
                let device = code::parse_code(&a.code).is_err().then(|| a.code.trim());
                return failed::<ConnectOut>(text::connect_err(&e, device));
            }
        };
        let (about, version) = text::helper_version(&h.version);
        let mut msg = format!(
            "Connected as {id} to {} (user {}) in {} mode. {} {} {about}",
            h.computer,
            h.user,
            h.mode,
            text::scripts(h.shell),
            text::language(&h.lang)
        );
        if h.permanent {
            msg = format!("{msg} {}", text::permanent_session(&h));
        }
        if let Some(w) = self.m.get(&id).ok().and_then(|s| s.warning()) {
            msg = format!("{msg} Tell the human supporter: {w}.");
        }
        let caps = text::helper_caps(&h);
        let out = ConnectOut {
            session: id,
            mode: h.mode.to_string(),
            permanent: h.permanent,
            console_user: h.console_user.map(|u| ConsoleUserOut { name: u.name, sid: u.sid, profile: u.profile }),
            locked: h.locked,
            idle_sec: h.idle_sec,
            screen_away: h.screen_away,
            version,
            caps: Some(caps).filter(|c| !c.is_empty()),
            computer: h.computer,
            user: h.user,
            os_version: h.os_version,
            shell: text::shell(h.shell),
            lang: h.lang,
        };
        done(msg, out)
    }

    async fn permanent(self, a: PermanentIn) -> Outcome {
        let r = self.m.request_permanent(self.cancel, &a.session, &a.pc_name, &a.note).await;
        match (text::permanent_result(&r, self.m.has_relay()), r) {
            (Ok(msg), Ok(p)) => {
                done(msg, PermanentOut { id: p.device.id, name: p.device.name, screen_away: p.screen_away })
            }
            (Ok(msg) | Err(msg), _) => failed::<PermanentOut>(msg),
        }
    }

    async fn list_devices(self) -> Outcome {
        let (infos, relay) = match self.m.devices(self.cancel).await {
            Ok(r) => r,
            Err(e) => return failed::<DevicesOut>(e.to_string()),
        };
        let mut lines: Vec<_> = infos.iter().map(|i| i.line(&relay)).collect();
        if lines.is_empty() {
            lines.push("No PCs with permanent access.".into());
        }
        lines.extend(relay.problem().map(|p| format!("Note: {p}.")));
        let out = infos.into_iter().map(|i| DeviceOut {
            online: i.online || i.lan,
            lan: i.lan,
            id: i.id,
            name: i.name,
            last_seen: i.last_seen,
            registered: i.registered,
            relay_only: i.relay_only,
        });
        done(lines.join("\n"), DevicesOut { devices: Some(out.collect()) })
    }

    async fn list_nearby(self) -> Outcome {
        let found = ok!(self.m.nearby(self.cancel).await, NearbyOut);
        let line = |n: &nh_core::lan::Nearby| format!("{}  code starts with {}", one_line(&n.computer), n.channel);
        let mut lines: Vec<_> = found.iter().map(line).collect();
        lines.push(match lines.len() {
            0 => "No PC in this local network waits with a code. The helpee starts NewHelp to get one; a PC in another network does not show up here.".into(),
            _ => "The helpee must read out the whole code; names in this list are only claims.".into(),
        });
        let pcs = found.into_iter().map(|n| NearbyPc { computer: n.computer, code_start: n.channel }).collect();
        done(lines.join("\n"), NearbyOut { pcs })
    }

    fn list_sessions(self) -> Outcome {
        let sessions: Vec<_> = self
            .m
            .list()
            .into_iter()
            .map(|i| SessionOut {
                id: i.id,
                computer: i.computer,
                user: i.user,
                shell: text::shell(i.shell),
                mode: i.mode.to_string(),
                started: i.started.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            })
            .collect();
        let mut lines = vec![format!("{} open session(s).", sessions.len())];
        lines.extend(sessions.iter().map(|s| format!("{}  {}  {}  {}", s.id, one_line(&s.computer), s.shell, s.mode)));
        done(lines.join("\n"), SessionsOut { sessions })
    }

    async fn run(self, shell: Shell, a: RunIn) -> Outcome {
        let s = ok!(self.session(&a.session), RunOut);
        // No deadline here: an approval can wait for the human.
        let r = ok!(s.run_in(self.cancel, shell, &a.script, clamp_timeout(a.timeout_sec), &a.note).await, RunOut);
        let msg = format!(
            "Exit code {} ({} ms).\n--- stdout ---\n{}\n--- stderr ---\n{}",
            r.exit_code, r.duration_ms, r.stdout, r.stderr
        );
        let out = RunOut {
            stdout: r.stdout,
            stderr: r.stderr,
            exit_code: r.exit_code,
            truncated: r.truncated,
            timed_out: r.timed_out,
            duration_ms: r.duration_ms,
        };
        done(msg, out)
    }

    async fn read_file(self, a: ReadFileIn) -> Outcome {
        let s = ok!(self.session(&a.session), ReadFileOut);
        let max = if a.max_bytes <= 0 { DEFAULT_READ_BYTES } else { a.max_bytes };
        let f = ok!(s.read_file(self.cancel, &a.path, a.offset, max, &a.note).await, ReadFileOut);
        let (encoding, content) = text::file_content(&f.data);
        let next = f.offset.saturating_add(f.data.len() as i64);
        let more = if f.eof { "end of file.".into() } else { format!("more follows: next offset {next}.") };
        let status = format!("Bytes {} to {next} of {} ({encoding}); {more}", f.offset, f.size);
        let out = ReadFileOut {
            path: f.path,
            size: f.size,
            offset: f.offset,
            bytes: f.data.len(),
            eof: f.eof,
            encoding,
            content: content.clone(),
        };
        let mut r = done(content, out);
        r.content.push(text_content(status));
        r
    }

    async fn list_dir(self, a: ListDirIn) -> Outcome {
        let s = ok!(self.session(&a.session), ListDirOut);
        let d = ok!(s.list_dir(self.cancel, &a.path, &a.note).await, ListDirOut);
        let mut lines: Vec<String> = vec![];
        for e in &d.entries {
            let modified =
                e.modified.map_or(gojson::ZERO_TIME.into(), |t| t.to_rfc3339_opts(SecondsFormat::Secs, true));
            lines.push(format!("{}  {}  {modified}  {}", if e.dir { "D" } else { "F" }, e.size, e.name));
        }
        if lines.is_empty() {
            lines.push("(empty)".into());
        }
        if d.truncated {
            lines.push("(truncated)".into());
        }
        let entries =
            d.entries.into_iter().map(|e| EntryOut { name: e.name, dir: e.dir, size: e.size, modified: e.modified });
        done(lines.join("\n"), ListDirOut { path: d.path, entries: Some(entries.collect()), truncated: d.truncated })
    }

    async fn write_file(self, a: WriteFileIn) -> Outcome {
        let data = match a.encoding.to_lowercase().as_str() {
            "" | "utf-8" | "utf8" => a.content.into_bytes(),
            // Line breaks are fine.
            "base64" => match LENIENT.decode(a.content.replace(['\r', '\n'], "")) {
                Ok(b) => b,
                Err(e) => return failed::<WriteFileOut>(format!("content is not valid base64: {e}")),
            },
            _ => return failed::<WriteFileOut>(format!("Unknown encoding {:?}: use utf-8 or base64.", a.encoding)),
        };
        let s = ok!(self.session(&a.session), WriteFileOut);
        // No deadline here: an approval can wait for the human.
        let w = ok!(s.write_file(self.cancel, &a.path, &data, &a.note).await, WriteFileOut);
        done(format!("Wrote {} bytes to {}.", w.bytes, w.path), WriteFileOut { path: w.path, bytes: w.bytes })
    }

    async fn screenshot(self, a: SessionIn) -> Outcome {
        let shot = async { self.session(&a.session)?.screenshot(self.cancel, &a.note).await };
        match shot.await {
            Err(e) => Outcome::invalid(text::session_err(&e)),
            Ok(i) => Outcome {
                content: vec![
                    json!({"type": "image", "data": STANDARD.encode(&i.data), "mimeType": i.mime}),
                    text_content(format!("{}×{} screenshot", i.width, i.height)),
                ],
                ..Default::default()
            },
        }
    }

    async fn system_info(self, a: SessionIn) -> Outcome {
        let s = ok!(self.session(&a.session), Empty);
        let info = ok!(s.system_info(self.cancel, &a.note).await, Empty);
        match compact(&info) {
            Some(v @ Value::Object(_)) => done(info.get(), v),
            _ => failed::<Empty>("The helper sent system information that is not a JSON object."),
        }
    }

    async fn request_screen_view(self, a: SessionIn) -> Outcome {
        let s = ok!(self.session(&a.session), ScreenViewOut);
        let on = ok!(s.ask_screen_view(self.cancel, &a.note).await, ScreenViewOut);
        let msg =
            if on { "Screen view is on: you can take screenshots." } else { "The helpee did not allow screen view." };
        done(msg, ScreenViewOut { screen_view: on })
    }

    async fn end_session(self, a: SessionIn) -> Outcome {
        ok!(self.m.end(&a.session).await, Empty);
        done(format!("Session {} ended.", a.session), Empty {})
    }
}

/// The agent's timeout_sec: 120 s if unset, at most one hour.
fn clamp_timeout(sec: i64) -> Duration {
    Duration::from_secs(match sec {
        ..=0 => DEFAULT_TIMEOUT,
        s => s.min(MAX_TIMEOUT),
    } as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for (sec, want) in [(0, 120), (-5, 120), (1, 1), (3600, 3600), (3601, 3600), (i64::MAX, 3600)] {
            assert_eq!(clamp_timeout(sec), Duration::from_secs(want));
        }
        let run = |v: Value| {
            RunIn::deserialize(json!({"session": "s1", "script": "x", "timeout_sec": v})).map(|r| r.timeout_sec)
        };
        assert_eq!(run(json!(30.0)).unwrap(), 30);
        assert_eq!(run(json!(30)).unwrap(), 30);
        assert!(run(json!(1e30)).is_err());
    }
}
