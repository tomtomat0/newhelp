//! The session messages exchanged between helper and supporter inside the
//! encrypted channel. The JSON is a stable wire format: helpers and
//! supporters of different versions talk to each other.

use crate::gojson::{self, is_default};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::fmt;

/// The session mode chosen by the supporter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Supervised,
    Auto,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Supervised => "supervised",
            Mode::Auto => "auto",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The language of a script. Absent on the wire means PowerShell: programs
/// that know no other don't say it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    /// Windows PowerShell.
    #[default]
    PowerShell,
    /// Bash, on Linux.
    Bash,
    /// One this program does not know.
    #[serde(other)]
    Unknown,
}

impl Shell {
    /// The one this program's PC runs scripts with.
    pub const HERE: Shell = if cfg!(windows) { Shell::PowerShell } else { Shell::Bash };

    pub fn name(self) -> &'static str {
        match self {
            Shell::PowerShell => "PowerShell",
            Shell::Bash => "bash",
            Shell::Unknown => "an unknown shell",
        }
    }
}

/// Message types carried in [`Envelope::typ`].
pub mod typ {
    pub const START: &str = "start";
    pub const HELLO: &str = "hello";
    pub const DENIED: &str = "denied";
    pub const RUN: &str = "run";
    pub const APPROVAL_REQUIRED: &str = "approval_required";
    pub const RESULT: &str = "result";
    pub const END: &str = "end";
    pub const ERROR: &str = "error";
    pub const READ_FILE: &str = "read_file";
    pub const FILE_DATA: &str = "file_data";
    pub const LIST_DIR: &str = "list_dir";
    pub const DIR_LIST: &str = "dir_list";
    pub const WRITE_FILE: &str = "write_file";
    pub const WRITTEN: &str = "written";
    pub const SCREENSHOT: &str = "screenshot";
    pub const IMAGE: &str = "image";
    pub const SYSTEM_INFO: &str = "system_info";
    pub const SYS_INFO: &str = "sys_info";
    pub const ASK_SCREEN_VIEW: &str = "ask_screen_view";
    pub const SCREEN_VIEW: &str = "screen_view";
    /// Stops the request whose ID is the envelope's ID (no body, no reply of
    /// its own: the request is answered with an error saying [`super::ERR_STOPPED`]).
    pub const CANCEL: &str = "cancel";
    /// (body SetMode) is answered mode_set (body ModeSet) with the same ID.
    pub const SET_MODE: &str = "set_mode";
    pub const MODE_SET: &str = "mode_set";
    /// (body PairRequest) asks the helpee to set up permanent access for the
    /// supporter; answered pair_result (body PairResult) with the same ID.
    pub const PAIR_REQUEST: &str = "pair_request";
    pub const PAIR_RESULT: &str = "pair_result";
}

/// `Error.message` when a screenshot is asked for while the helpee has not
/// switched screen view on.
pub const ERR_SCREEN_VIEW_OFF: &str = "screen view is off";
/// `Error.message` the helper answers a request with when the supporter
/// stopped it with cancel.
pub const ERR_STOPPED: &str = "stopped by the supporter";
/// `Error.message` for a set_mode that asks for any mode but supervised: the
/// helpee allowed the session in its mode, so it may only become stricter.
pub const ERR_ONLY_SUPERVISED: &str = "only supervised can be set";
/// Answers start when another session holds the PC.
pub const ERR_PC_BUSY: &str = "someone else is connected to this PC";
/// Answers start when the PC's session lock could not be taken because the
/// data folder is not safe to use (a link, or not owned by Administrators or
/// SYSTEM); the session is refused (fail closed).
pub const ERR_DATA_FOLDER_UNSAFE: &str =
    r"the NewHelp data folder on this PC is not safe to use: %ProgramData%\NewHelp";
/// Answers start when the session lock failed for another reason.
pub const ERR_SESSION_LOCK: &str = "this PC could not check whether another session is running";
/// Starts the `Error.message` for a script in another language than the PC's.
pub const ERR_WRONG_SHELL: &str = "this PC does not run scripts in that language";
/// Answers a screenshot when nobody is logged in.
pub const ERR_NOBODY_LOGGED_IN: &str = "nobody is logged in";
/// Answers a screenshot when the screen is locked.
pub const ERR_SCREEN_LOCKED: &str = "the screen is locked";
/// Answers ask_screen_view in either case.
pub const ERR_NOBODY_AT_PC: &str = "nobody is at the PC";

/// `End.reason`: the person at the PC ended a permanent session.
pub const REASON_ENDED_AT_PC: &str = "ended at the PC";
/// `End.reason`: the person at the PC turned permanent access off.
pub const REASON_TURNED_OFF: &str = "permanent access turned off";

/// Wraps every session message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "type", default)]
    pub typ: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Box<RawValue>>,
}

impl Envelope {
    /// The body as a `T`; a missing body reads as `null`, then as `{}`.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_str(self.body.as_deref().map_or("{}", RawValue::get))
    }

    /// The message of an error envelope ("" if it has none).
    pub fn error_message(&self) -> String {
        self.parse::<ErrorMsg>().map(|e| e.message).unwrap_or_default()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("proto: {0}")]
    Json(#[from] serde_json::Error),
    #[error("proto: message has no type")]
    NoType,
}

/// Builds a serialized [`Envelope`] with a body.
pub fn encode<T: Serialize + ?Sized>(typ: &str, id: &str, body: &T) -> Result<Vec<u8>, serde_json::Error> {
    let body = serde_json::value::to_raw_value(body)?;
    serde_json::to_vec(&Envelope { typ: typ.into(), id: id.into(), body: Some(body) })
}

/// Builds a serialized [`Envelope`] without a body.
pub fn encode_empty(typ: &str, id: &str) -> Vec<u8> {
    serde_json::to_vec(&Envelope { typ: typ.into(), id: id.into(), body: None }).expect("an envelope of strings")
}

/// Parses a serialized [`Envelope`]. The body is left raw for the caller.
pub fn decode(b: &[u8]) -> Result<Envelope, ProtoError> {
    let env: Envelope = serde_json::from_slice(b)?;
    if env.typ.is_empty() {
        return Err(ProtoError::NoType);
    }
    Ok(env)
}

/// Sent by the supporter to request a session in the given mode.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Start {
    pub mode: Mode,
}

/// Sent by the helper once the helpee has allowed the session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    #[serde(default)]
    pub computer: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub os_version: String,
    #[serde(default)]
    pub lang: String,
    pub mode: Mode,

    /// Set by the service in a permanent session.
    #[serde(default, skip_serializing_if = "is_default")]
    pub permanent: bool,
    /// The user logged in at the PC, `None` when nobody is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_user: Option<ConsoleUser>,
    /// Their screen is locked.
    #[serde(default, skip_serializing_if = "is_default")]
    pub locked: bool,
    /// How long they have not touched the PC (-1 unknown).
    #[serde(default, skip_serializing_if = "is_default")]
    pub idle_sec: i64,
    /// Screen view starts on.
    #[serde(default, skip_serializing_if = "is_default")]
    pub screen_away: bool,

    /// The helper's program version, such as "1.4.0"; "" from a helper before 1.0.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// The features it has (see [`cap`]); see [`Hello::has`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Vec<String>>,
    /// The language of the scripts it runs.
    #[serde(default, skip_serializing_if = "is_default")]
    pub shell: Shell,
}

impl Default for Hello {
    fn default() -> Self {
        Hello {
            computer: String::new(),
            user: String::new(),
            os_version: String::new(),
            lang: String::new(),
            mode: Mode::Supervised,
            permanent: false,
            console_user: None,
            locked: false,
            idle_sec: 0,
            screen_away: false,
            version: String::new(),
            caps: None,
            shell: Shell::PowerShell,
        }
    }
}

/// Capabilities a helper lists in `Hello.caps`: the requests and controls it
/// handles.
pub mod cap {
    pub const CANCEL: &str = "cancel";
    pub const SET_MODE: &str = "set_mode";
    /// read_file, list_dir and write_file.
    pub const FILES: &str = "files";
    /// screenshot and ask_screen_view.
    pub const SCREENSHOT: &str = "screenshot";
    pub const SYSTEM_INFO: &str = "system_info";
    /// pair_request.
    pub const PERMANENT_SETUP: &str = "permanent_setup";
    /// The session is a permanent one.
    pub const PERMANENT: &str = "permanent";
}

/// The capabilities of a helper whose hello lists none: one from before 1.0.
pub const LEGACY_CAPS: &[&str] = &[cap::CANCEL, cap::SET_MODE, cap::FILES, cap::SCREENSHOT, cap::SYSTEM_INFO];

impl Hello {
    /// Whether the helper that sent this has capability `c`: it is in `caps`,
    /// or in [`LEGACY_CAPS`] when `caps` is `None`.
    pub fn has(&self, c: &str) -> bool {
        match &self.caps {
            Some(caps) => caps.iter().any(|x| x == c),
            None => LEGACY_CAPS.contains(&c),
        }
    }
}

/// The user logged in at the PC's console.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleUser {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub sid: String,
    #[serde(default)]
    pub profile: String,
}

/// Asks the helpee to set up permanent access for the supporter under the
/// name `pc_name`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PairRequest {
    #[serde(default)]
    pub pc_name: String,
    /// The supporter's Ed25519 public key (32 bytes).
    #[serde(with = "gojson::b64", default)]
    pub supporter_key: Vec<u8>,
    /// Why, for the helpee.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`PairRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairResult {
    #[serde(default)]
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    /// The PC's Ed25519 public key.
    #[serde(with = "gojson::b64", default, skip_serializing_if = "Vec::is_empty")]
    pub device_key: Vec<u8>,
    /// They allowed screen view in permanent sessions.
    #[serde(default, skip_serializing_if = "is_default")]
    pub screen_away: bool,
}

/// Sent by the helper when the helpee refuses the session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Denied {}

/// Asks the helper to execute a script.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Run {
    #[serde(default)]
    pub script: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub timeout_sec: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub approved_sha256: String,
    /// In plain words what the request is for; the helpee's activity list
    /// shows it. The same holds for `note` in the other requests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// What the script is written in. A PC refuses one in another language
    /// than its [`Hello::shell`], so a supporter that knows only PowerShell
    /// never has its scripts run by bash.
    #[serde(default, skip_serializing_if = "is_default")]
    pub shell: Shell,
}

/// Asks for up to `max_bytes` of a file, starting at `offset`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReadFile {
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub offset: i64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub max_bytes: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`ReadFile`]: `data` starts at `offset` in a file of `size`
/// bytes, and `eof` is set if it reaches the end.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileData {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub offset: i64,
    #[serde(with = "gojson::b64", default)]
    pub data: Vec<u8>,
    #[serde(default)]
    pub eof: bool,
}

/// Asks for the entries of a folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ListDir {
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// One entry of a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub dir: bool,
    #[serde(default)]
    pub size: i64,
    #[serde(with = "gojson::time", default)]
    pub modified: Option<DateTime<Utc>>,
}

/// The reply to [`ListDir`]. `truncated` is set if not every entry fit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirList {
    #[serde(default)]
    pub path: String,
    #[serde(default, deserialize_with = "gojson::null_default")]
    pub entries: Vec<DirEntry>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub truncated: bool,
}

/// Asks the helper to replace a file with `data`. In Supervised mode
/// `approved_sha256` must be [`write_hash`]`(path, data)`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WriteFile {
    #[serde(default)]
    pub path: String,
    #[serde(with = "gojson::b64", default)]
    pub data: Vec<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub approved_sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`WriteFile`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub bytes: i64,
}

/// Asks for a picture of the helpee's screen.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Screenshot {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`Screenshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    #[serde(default)]
    pub mime: String,
    #[serde(with = "gojson::b64", default)]
    pub data: Vec<u8>,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
}

/// Asks for an overview of the helpee's PC.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemInfo {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`SystemInfo`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SysInfo {
    pub info: Box<RawValue>,
}

/// Asks the helpee to switch screen view on.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AskScreenView {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The reply to [`AskScreenView`]: whether screen view is on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenView {
    #[serde(default)]
    pub on: bool,
}

/// Tells the supporter that a [`Run`] needs human approval.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApprovalRequired {
    #[serde(default)]
    pub reason: String,
}

/// The outcome of a [`Run`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub exit_code: i64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub timed_out: bool,
    #[serde(default)]
    pub duration_ms: i64,
}

/// Terminates the session; either side may send it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct End {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Asks the helper to switch the session's mode for every later request. Only
/// Supervised is accepted (Auto → Supervised).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetMode {
    pub mode: Mode,
}

/// The reply to [`SetMode`]: the session's mode now.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModeSet {
    pub mode: Mode,
}

/// Reports a failure handling a message.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ErrorMsg {
    #[serde(default)]
    pub message: String,
}

/// The lowercase hex SHA-256 of the script's UTF-8 bytes.
pub fn script_hash(script: &str) -> String {
    hex::encode(Sha256::digest(script.as_bytes()))
}

/// The lowercase hex SHA-256 of
/// `"write_file\0" + path + "\0" + hex(SHA-256(data))`, which binds an
/// approval to both the file and its new content. The helper checks a run's
/// approved_sha256 only against [`script_hash`] and a write's only against
/// this, so the two never mix.
pub fn write_hash(path: &str, data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b"write_file\0");
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(hex::encode(Sha256::digest(data)).as_bytes());
    hex::encode(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_forms() {
        let b = encode(typ::RUN, "r1", &Run { script: "dir".into(), ..Default::default() }).unwrap();
        assert_eq!(b, br#"{"type":"run","id":"r1","body":{"script":"dir"}}"#);
        assert_eq!(encode_empty(typ::CANCEL, "r1"), br#"{"type":"cancel","id":"r1"}"#);
        assert!(decode(b"{}").is_err());
        assert!(decode(br#"{"type":"start","body":{"mode":"yolo"}}"#).unwrap().parse::<Start>().is_err());
        let h: Hello = decode(
            br#"{"type":"hello","body":{"computer":"PC","user":"u","os_version":"","lang":"de","mode":"auto"}}"#,
        )
        .unwrap()
        .parse()
        .unwrap();
        assert!(h.has(cap::FILES) && !h.has(cap::PERMANENT_SETUP));
        assert_eq!(h.shell, Shell::PowerShell);
    }

    #[test]
    fn shells() {
        let run = |json| decode(json).unwrap().parse::<Run>().unwrap().shell;
        assert_eq!(run(br#"{"type":"run","body":{"script":"ls"}}"#), Shell::PowerShell);
        assert_eq!(run(br#"{"type":"run","body":{"script":"ls","shell":"bash"}}"#), Shell::Bash);
        assert_eq!(run(br#"{"type":"run","body":{"script":"ls","shell":"fish"}}"#), Shell::Unknown);
        let b = encode(typ::RUN, "r1", &Run { script: "ls".into(), shell: Shell::Bash, ..Default::default() }).unwrap();
        assert_eq!(b, br#"{"type":"run","id":"r1","body":{"script":"ls","shell":"bash"}}"#);
    }

    #[test]
    fn hashes() {
        assert_eq!(script_hash(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_ne!(write_hash(r"C:\a", b"x"), write_hash(r"C:\b", b"x"));
        assert_eq!(write_hash(r"C:\a", b"x").len(), 64);
    }
}
