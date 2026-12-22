//! Summaries of sessions the client may have missed: kept in summaries.json
//! until they have read them.

use super::*;
use nh_core::{
    i18n::tf,
    link::{typ, Summary},
};
use nh_platform::device::JsonStoreExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use session::Permanent;
use std::collections::HashSet;

const SUMMARIES: &str = "summaries.json";
/// Pending sessions; the oldest is dropped.
const MAX_SUMMARIES: usize = 20;

/// summaries.json.
#[derive(Serialize)]
struct File {
    v: i64,
    pending: Vec<Summary>,
}

/// The file as it is read: the version says whether the rest can be.
#[derive(Deserialize)]
struct Stored {
    #[serde(default)]
    v: i64,
    #[serde(default)]
    pending: Option<Box<RawValue>>,
}

/// Changes not in summaries.json yet: a write failed, or the file could not be
/// read and is kept as it is.
#[derive(Default)]
pub(super) struct Unwritten {
    added: Vec<Summary>,
    removed: HashSet<String>,
}

impl Unwritten {
    /// The file's pending list with these changes, the oldest first and at most
    /// [`MAX_SUMMARIES`].
    fn merged(&self, pending: Vec<Summary>) -> Vec<Summary> {
        let mut seen = HashSet::new();
        let mut all: Vec<_> = pending
            .into_iter()
            .chain(self.added.iter().cloned())
            .filter(|s| !self.removed.contains(&s.id) && seen.insert(s.id.clone()))
            .collect();
        all.drain(..all.len().saturating_sub(MAX_SUMMARIES));
        all
    }
}

impl Service {
    /// Runs after a session: keeps its summary if the client may have missed it
    /// and tells the parts that the session is over.
    pub(super) async fn session_over(self: &Arc<Self>, session: &Arc<Permanent>) {
        let summary = {
            let mut c = session.course();
            let Some((start, started)) = c.start else { return }; // never connected
            let (end, ended) = *c.end.get_or_insert_with(|| ((self.d.now)(), tokio::time::Instant::now()));
            // "Wasn't there": unless an unlocked session part in the console
            // session was connected for at least 75 % of it and at its end.
            let was_there = c.present_at_end && c.present_for * 4 >= (ended - started) * 3;
            let mut lines: Vec<_> = c.lines.iter().cloned().collect();
            if let Some(first) = lines.first_mut().filter(|_| c.dropped > 0) {
                *first = tf(&session.lang, "log_dropped", &[&(c.dropped + 1)]);
            }
            (!was_there).then(|| Summary { id: new_id(), start, end, supporter: session.supporter.clone(), lines })
        };
        if let Some(summary) = summary {
            self.blocking(|s| s.add_summary(summary)).await;
        }
        self.broadcast_status();
        self.offer_summary().await;
    }

    /// Reads summaries.json; none there is an empty list. Any other failure, or
    /// a version this service does not know, is an error: the file is then left
    /// as it is, never overwritten with less.
    fn load_summaries(&self) -> device::Result<Vec<Summary>> {
        let stored: Stored = match self.d.summaries.load_json(SUMMARIES) {
            Err(device::Error::NoState) => return Ok(vec![]),
            r => r?,
        };
        if stored.v != 1 {
            return Err(device::Error::Invalid(format!("{SUMMARIES} has version {}, want 1", stored.v)));
        }
        let pending = stored.pending.as_ref().map(|p| serde_json::from_str::<Option<Vec<Summary>>>(p.get()));
        let pending = pending.transpose().map_err(|e| device::Error::Invalid(format!("{SUMMARIES}: {e}")))?;
        Ok(pending.flatten().unwrap_or_default())
    }

    /// Writes the changes not written yet, if there are any. A failure keeps
    /// them in memory for the next try.
    pub(super) fn flush_summaries(&self) {
        self.flush(&mut self.files());
    }

    fn flush(&self, u: &mut Unwritten) {
        if u.added.is_empty() && u.removed.is_empty() {
            return;
        }
        let (n, result) =
            (u.added.len(), self.load_summaries().map(|pending| File { v: 1, pending: u.merged(pending) }));
        match result {
            Err(e) => self.diag(format!("service: not writing {SUMMARIES}, keeping {n} summaries in memory: {e:#}")),
            Ok(f) => match self.d.summaries.save_json(SUMMARIES, &f) {
                Err(e) => self.diag(format!("service: writing {SUMMARIES}, keeping {n} summaries in memory: {e:#}")),
                Ok(()) => *u = Unwritten::default(),
            },
        }
    }

    fn add_summary(&self, summary: Summary) {
        let mut u = self.files();
        u.added.push(summary);
        let over = u.added.len().saturating_sub(MAX_SUMMARIES);
        u.added.drain(..over);
        self.flush(&mut u);
    }

    /// Drops the summary the client has read.
    fn remove_summary(&self, id: String) {
        let mut u = self.files();
        u.removed.insert(id);
        self.flush(&mut u);
    }

    /// The oldest pending summary, from the file and memory.
    fn oldest_summary(&self) -> Option<Summary> {
        let u = self.files();
        // Without the file, the ones in memory are still shown.
        u.merged(self.load_summaries().unwrap_or_default()).into_iter().next()
    }

    /// Shows the oldest pending summary on the unlocked console's part, one at
    /// a time; once the client clicks OK it is removed and the next one shown.
    pub(super) async fn offer_summary(self: &Arc<Self>) {
        let Some(mut offer) = self.next_summary().await else { return };
        let s = self.clone();
        tokio::spawn(async move {
            loop {
                let (part, summary, running) = &offer;
                let reply = running.run_until_cancelled(part.request(typ::SUMMARY, Some(summary))).await;
                let read = matches!(reply, Some(Ok(env)) if env.typ == typ::ACK);
                if read {
                    let id = summary.id.clone();
                    s.blocking(|s| s.remove_summary(id)).await;
                }
                s.state().showing = false;
                if !read {
                    return;
                }
                match s.next_summary().await {
                    Some(next) => offer = next,
                    None => return,
                }
            }
        });
    }

    /// What to show next and where, unless a summary is on screen already. From
    /// then on one is.
    async fn next_summary(self: &Arc<Self>) -> Option<(Arc<Part>, Summary, CancellationToken)> {
        let part = self.unlocked_console_part()?;
        let running = {
            let mut s = self.state();
            if s.showing || s.closed {
                return None;
            }
            let running = s.running.clone()?;
            s.showing = true;
            running
        };
        let summary = self.blocking(|s| s.oldest_summary()).await;
        if summary.is_none() {
            self.state().showing = false;
        }
        Some((part, summary?, running))
    }
}

fn new_id() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}
