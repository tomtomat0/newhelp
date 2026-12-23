//! The audit log: one JSON line for every request and for everything the
//! human supporter does to a session. Everything the log says happened, the
//! feed says too.

use crate::{
    client::Session,
    error::Error,
    feed::{self, FeedEvent},
};
use chrono::{Local, SecondsFormat};
use nh_core::{
    gojson::is_default,
    proto::{Mode, Shell},
};
use serde::Serialize;

/// Ops of requests.
pub(crate) mod op {
    pub const RUN: &str = "run";
    pub const READ_FILE: &str = "read_file";
    pub const LIST_DIR: &str = "list_dir";
    pub const WRITE_FILE: &str = "write_file";
    pub const SCREENSHOT: &str = "screenshot";
    pub const SYSTEM_INFO: &str = "system_info";
    pub const ASK_SCREEN_VIEW: &str = "ask_screen_view";
    pub const PAIR: &str = "pair";
    /// A pairing removing the old ID of the PC it replaced at the relay.
    pub const UNREGISTER_OLD: &str = "unregister_old";
}

/// Values of `approval`; "" for a request that never got going.
pub(crate) mod approval {
    pub const NOT_NEEDED: &str = "not_needed";
    pub const GIVEN: &str = "given";
    pub const DECLINED: &str = "declined";
}

/// One request, as it is recorded once it is over.
#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub op: &'static str,
    /// The mode the request started in, even if the supporter switches to
    /// Supervised meanwhile; `None` if it never got going.
    pub mode: Option<Mode>,
    pub path: String,
    /// The name a pairing gives the PC.
    pub pc_name: String,
    /// Bytes read, written (or asked to be written), or received.
    pub bytes: Option<i64>,
    pub approval: &'static str,
    pub run: Option<RunRecord>,
}

impl Record {
    pub fn new(op: &'static str) -> Record {
        Record { op, mode: None, path: String::new(), pc_name: String::new(), bytes: None, approval: "", run: None }
    }
}

/// The fields a run's line always has, and `shell` when the script is not
/// PowerShell.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct RunRecord {
    pub script: String,
    #[serde(skip_serializing_if = "is_default")]
    pub shell: Shell,
    /// `null` when the script did not run to a result.
    pub exit_code: Option<i64>,
    pub timed_out: bool,
}

#[derive(Serialize)]
struct RequestLine<'a> {
    time: String,
    session: &'a str,
    computer: &'a str,
    mode: Mode,
    op: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    path: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pc_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<i64>,
    approval: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(flatten)]
    run: Option<&'a RunRecord>,
}

/// Something done to a session outside a request: the human supporter
/// switching it to Supervised or pressing Stop, a cancel sent for a call the
/// agent gave up on, a replaced PC's registration removed at the relay, or a
/// warning about how the PC was reached.
#[derive(Default, Serialize)]
pub(crate) struct Control<'a> {
    pub op: &'a str,
    /// The ID of the request Stop or cancel was sent for.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub request: &'a str,
    /// The device ID removed at the relay.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub device: &'a str,
    /// As in the feed; none if it failed.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub outcome: &'a str,
}

#[derive(Serialize)]
struct ControlLine<'a> {
    time: String,
    session: &'a str,
    computer: &'a str,
    mode: Mode,
    #[serde(flatten)]
    control: &'a Control<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn now() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

impl Session {
    /// Records a request's outcome in the feed and the audit log.
    pub(crate) fn audit(&self, rec: &Record, err: Option<&Error>) {
        let hello = self.hello();
        let mode = rec.mode.unwrap_or(hello.mode);
        self.publish(mode, rec.op, feed::request_detail(rec), feed::request_outcome(rec, err), false);
        self.client.write_audit(&RequestLine {
            time: now(),
            session: self.id(),
            computer: &hello.computer,
            mode,
            op: rec.op,
            path: &rec.path,
            pc_name: &rec.pc_name,
            bytes: rec.bytes,
            approval: rec.approval,
            error: err.map(Error::to_string),
            run: rec.run.as_ref(),
        });
    }

    /// Records something done to the session in the audit log and, unless it
    /// failed, the feed.
    pub(crate) fn control(&self, op: &'static str, request: &str, outcome: &str, mode: Mode, err: Option<&Error>) {
        if err.is_none() {
            self.publish(mode, op, "", outcome.into(), false);
        }
        self.write_control(mode, &Control { op, request, outcome, ..Default::default() }, err.map(Error::to_string));
    }

    pub(crate) fn write_control(&self, mode: Mode, control: &Control<'_>, error: Option<String>) {
        let computer = self.hello().computer;
        self.client.write_audit(&ControlLine {
            time: now(),
            session: self.id(),
            computer: &computer,
            mode,
            control,
            error,
        });
    }

    pub(crate) fn publish(&self, mode: Mode, op: &'static str, detail: &str, outcome: String, ended: bool) {
        self.client.feed.publish(FeedEvent {
            time: Local::now(),
            session_id: self.id().into(),
            computer: self.hello().computer,
            op,
            detail: detail.into(),
            outcome,
            mode,
            ended,
        });
    }
}
