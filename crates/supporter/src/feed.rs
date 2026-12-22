//! The supporter's live feed: what happens in every session, for the human
//! to watch.

use crate::{approval::visible, audit::Record, error::Error};
use chrono::{DateTime, Local};
use nh_core::proto::Mode;
use std::{collections::VecDeque, sync::Mutex};
use tokio::sync::broadcast;

/// Ops of what is not a request (requests use their audit op).
pub mod op {
    pub const CONNECT: &str = "connect";
    /// Something the supporter should know about the connection.
    pub const WARNING: &str = "warning";
    pub const SET_MODE: &str = "set_mode";
    pub const STOP: &str = "stop";
    /// A call the agent gave up on: the helper is told to cancel it.
    pub const CANCEL: &str = "cancel";
    pub const END: &str = "end";
}

pub(crate) mod outcome {
    pub const RUNNING: &str = "running";
    pub const WAITING: &str = "waiting for approval";
    pub const STOP_SENT: &str = "stop sent";
    pub const ALREADY_SUPERVISED: &str = "already supervised";
    pub const OK: &str = "ok";
    pub const DECLINED: &str = "declined";
    pub const STOPPED: &str = "stopped";
    pub const SUPERVISED: &str = "now supervised";
    pub const NOTHING_TO_STOP: &str = "nothing to stop";
    pub const CANCEL_SENT: &str = "cancel sent (call given up)";
    pub const REMOVED: &str = "removed";
}

/// How many events a feed keeps for late subscribers.
pub const BACKLOG: usize = 500;
/// How many events wait for a subscriber before the oldest are dropped: the
/// whole backlog and as many more, in the next power of two.
const BUFFER: usize = 1024;

/// One line of the feed: a request starting ("running"), waiting for the
/// supporter's approval ("waiting for approval") or its outcome ("ok",
/// "exit <n>", "declined", "stopped", "error: <message>"); a session
/// connecting ("connected (<mode>)"), maybe with a "warning: …"; the supporter switching it to Supervised
/// ("now supervised", "already supervised") or pressing Stop ("stop sent",
/// "nothing to stop"); the helper being told to cancel a call the agent gave
/// up on ("cancel sent (call given up)"); or the session ending ("ended
/// (<reason>)", `ended` set).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedEvent {
    pub time: DateTime<Local>,
    pub session_id: String,
    /// The helper's name for the PC; not escaped ([`FeedEvent::line`] does that).
    pub computer: String,
    pub op: &'static str,
    /// The script or path as the agent sent it; not escaped.
    pub detail: String,
    pub outcome: String,
    /// The session's mode when the event happened, for a request the mode it
    /// started in.
    pub mode: Mode,
    /// The session has ended.
    pub ended: bool,
}

/// Fans the events out to subscribers and keeps the last [`BACKLOG`] for
/// those that come later. Publishing never waits: a subscriber that falls too
/// far behind loses the oldest events.
pub struct Feed {
    state: Mutex<(VecDeque<FeedEvent>, broadcast::Sender<FeedEvent>)>,
}

impl Default for Feed {
    fn default() -> Self {
        Feed { state: Mutex::new((VecDeque::new(), broadcast::channel(BUFFER).0)) }
    }
}

impl Feed {
    /// Starts with the backlog, then goes on with every new event.
    pub fn subscribe(&self) -> Subscription {
        let st = self.state.lock().unwrap();
        Subscription { backlog: st.0.clone(), rx: st.1.subscribe(), dropped: 0 }
    }

    pub(crate) fn publish(&self, e: FeedEvent) {
        let mut st = self.state.lock().unwrap();
        if st.0.len() == BACKLOG {
            st.0.pop_front();
        }
        st.0.push_back(e.clone());
        let _ = st.1.send(e); // fails only without subscribers
    }
}

pub struct Subscription {
    backlog: VecDeque<FeedEvent>,
    rx: broadcast::Receiver<FeedEvent>,
    dropped: u64,
}

impl Subscription {
    /// The next event; `None` once the feed is gone. Dropping the future
    /// loses nothing.
    pub async fn next(&mut self) -> Option<FeedEvent> {
        if let Some(e) = self.backlog.pop_front() {
            return Some(e);
        }
        loop {
            match self.rx.recv().await {
                Ok(e) => return Some(e),
                Err(broadcast::error::RecvError::Lagged(n)) => self.dropped += n,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// The next event if there is one already.
    pub fn try_next(&mut self) -> Option<FeedEvent> {
        if let Some(e) = self.backlog.pop_front() {
            return Some(e);
        }
        loop {
            match self.rx.try_recv() {
                Ok(e) => return Some(e),
                Err(broadcast::error::TryRecvError::Lagged(n)) => self.dropped += n,
                Err(_) => return None,
            }
        }
    }

    /// How many events this subscriber has lost by falling behind.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// Limits of a feed line's parts, in characters.
const MAX_DETAIL: usize = 120;
const MAX_COMPUTER: usize = 40;
pub(crate) const MAX_OUTCOME: usize = 100;
/// How much of an error message an outcome keeps.
const MAX_ERROR: usize = 80;

impl FeedEvent {
    /// The event as one line for the feed window, such as
    /// "15:04:05  s1  PC-NAME  run  Get-Service  → ok". Text from the helper
    /// or the agent is escaped, put on one line and cut.
    pub fn line(&self) -> String {
        let mut parts = vec![
            self.time.format("%H:%M:%S").to_string(),
            self.session_id.clone(),
            feed_text(&self.computer, MAX_COMPUTER),
        ];
        // For what is not a request the outcome says it all.
        if ![op::CONNECT, op::WARNING, op::SET_MODE, op::STOP, op::CANCEL, op::END].contains(&self.op) {
            parts.push(self.op.into());
            parts.extend(Some(feed_text(&self.detail, MAX_DETAIL)).filter(|d| !d.is_empty()));
        }
        parts.join("  ") + "  → " + &feed_text(&self.outcome, MAX_OUTCOME)
    }
}

/// `s` escaped and on one line: each line trimmed, blank ones left out, the
/// rest joined with " ⏎ ", and runs of blanks made one space; cut to `n`
/// characters.
pub(crate) fn feed_text(s: &str, n: usize) -> String {
    let lines: Vec<String> = visible(s)
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect();
    cut(&lines.join(" ⏎ "), n)
}

/// `s` cut to `n` characters, the last being "…", if it is longer.
fn cut(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        return s.chars().take(n - 1).chain(['…']).collect();
    }
    s.into()
}

/// The outcome of the request recorded as `rec`.
pub(crate) fn request_outcome(rec: &Record, err: Option<&Error>) -> String {
    match err {
        Some(Error::Stopped) => outcome::STOPPED.into(),
        Some(Error::ApprovalDeclined | Error::NotConfirmed) => outcome::DECLINED.into(),
        Some(e) => {
            let e = e.to_string();
            format!("error: {}", cut(e.split('\n').next().unwrap_or_default(), MAX_ERROR))
        }
        None => match rec.run.as_ref().and_then(|r| r.exit_code) {
            Some(n) if n != 0 => format!("exit {n}"),
            _ => outcome::OK.into(),
        },
    }
}

/// The script, the path, or the name a pairing gives the PC.
pub(crate) fn request_detail(rec: &Record) -> &str {
    match &rec.run {
        Some(r) => &r.script,
        None if !rec.pc_name.is_empty() => &rec.pc_name,
        None => &rec.path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::RunRecord;
    use chrono::TimeZone;

    fn event(op: &'static str, detail: &str, outcome: &str) -> FeedEvent {
        FeedEvent {
            time: Local.with_ymd_and_hms(2026, 11, 25, 9, 7, 3).unwrap(),
            session_id: "s1".into(),
            computer: "OMA-PC".into(),
            op,
            detail: detail.into(),
            outcome: outcome.into(),
            mode: Mode::Auto,
            ended: false,
        }
    }

    #[tokio::test]
    async fn backlog_then_live_and_slow_subscribers() {
        let f = Feed::default();
        for i in 0..600 {
            f.publish(event("run", &i.to_string(), "ok"));
        }
        let mut s = f.subscribe();
        f.publish(event("run", "600", "ok"));
        let mut got = vec![];
        while let Some(e) = s.try_next() {
            got.push(e.detail);
        }
        assert_eq!((got.len(), got[0].as_str(), got[500].as_str()), (501, "100", "600"));
        for i in 0..5000 {
            f.publish(event("run", &i.to_string(), "ok"));
        }
        assert_eq!(s.next().await.unwrap().detail, (5000 - BUFFER).to_string());
        assert_eq!(s.dropped(), (5000 - BUFFER) as u64);
        drop(f);
        while s.try_next().is_some() {}
        assert!(s.next().await.is_none());
    }

    #[test]
    fn lines() {
        let long = "x".repeat(200);
        for (e, want) in [
            (event("run", "Get-Service", "ok"), "09:07:03  s1  OMA-PC  run  Get-Service  → ok".to_string()),
            (
                FeedEvent {
                    computer: "PC\x1b[31m".into(),
                    ..event("run", "Get-Date\r\n\n  Stop-Service\u{202e}X \t   y", "running")
                },
                r"09:07:03  s1  PC\x1b[31m  run  Get-Date ⏎ Stop-Service\u202eX y  → running".into(),
            ),
            (event("run", &long, "exit 1"), format!("09:07:03  s1  OMA-PC  run  {}…  → exit 1", &long[..119])),
            (event("screenshot", "", "ok"), "09:07:03  s1  OMA-PC  screenshot  → ok".into()),
            (event("connect", "", "connected (auto)"), "09:07:03  s1  OMA-PC  → connected (auto)".into()),
            (event("end", "", "ended (idle)"), "09:07:03  s1  OMA-PC  → ended (idle)".into()),
            (
                event("run", "x", "error: bad\x07\nthing"),
                r"09:07:03  s1  OMA-PC  run  x  → error: bad\x07 ⏎ thing".into(),
            ),
        ] {
            assert_eq!(e.line(), want);
        }
    }

    #[test]
    fn outcomes() {
        let run = |exit_code| Record { run: Some(RunRecord { exit_code, ..Default::default() }), ..Record::new("run") };
        for (rec, err, want) in [
            (run(Some(0)), None, "ok".to_string()),
            (run(Some(-1)), None, "exit -1".into()),
            (Record::new("read_file"), None, "ok".into()),
            (run(None), Some(Error::ApprovalDeclined), "declined".into()),
            (run(None), Some(Error::NotConfirmed), "declined".into()),
            (run(None), Some(Error::Stopped), "stopped".into()),
            (run(None), Some(Error::Helper("access denied\nmore".into())), "error: helper: access denied".into()),
            (run(None), Some(Error::Other("e".repeat(300))), format!("error: {}…", "e".repeat(79))),
        ] {
            assert_eq!(request_outcome(&rec, err.as_ref()), want);
        }
    }
}
