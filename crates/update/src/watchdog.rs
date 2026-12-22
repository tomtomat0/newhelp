//! The watchdog, which swaps the program and takes a bad version back.

use crate::{
    client::Client,
    clock::Clock,
    files::file_matches,
    system::{Files, Scm},
    updater::{Pending, BAD, CONFIRM_WINDOW, EXE, MAX_BLAME_WAIT, NEW, OLD, STATE_FILE, TMP},
    LogFn, UpdateError,
};
use anyhow::{anyhow, Context};
use nh_platform::device::{self, JsonStore, JsonStoreExt};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// For the old service to stop after the check.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(60);
/// To stop a new version that did not confirm.
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// update.json is read this often.
pub(crate) const CONFIRM_POLL: Duration = Duration::from_secs(5);
/// More time while the relay is down.
const BLAME_EXTEND: Duration = Duration::from_secs(2 * 60);
/// A replace is tried this often, this far apart.
pub(crate) const REPLACE_TRIES: u32 = 3;
pub(crate) const REPLACE_RETRY: Duration = Duration::from_secs(5);
/// Bounds the watchdog's own manifest request.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// The relay is probed this often while a window runs.
pub(crate) const PROBE_EVERY: Duration = Duration::from_secs(30);
/// How many more [`STOP_WAIT`] periods the watchdog waits for an old service
/// that did not stop in time, so it can start it again once it has (30
/// minutes in all).
const LATE_STOP_TRIES: u32 = 30;
/// The new version's time to confirm after the relay answers the watchdog
/// again following an outage: more than the service's longest reconnect
/// backoff (1 minute) plus its connect.
pub(crate) const RELAY_BACK_WINDOW: Duration = CONFIRM_WINDOW;

/// Does the swap, running from helper.old.exe as `update-watch` after the
/// service exited: it waits for the service to stop, checks helper.new.exe
/// against update.json again, replaces helper.exe with it in one step and
/// starts the service, then waits for the new version to confirm.
///
/// A version that does not confirm within [`CONFIRM_WINDOW`] while the relay
/// answers the watchdog is stopped, kept as helper.bad.exe and replaced by the
/// old one, which is started again and skips that version from now on. While
/// the relay doesn't answer the watchdog either, the new version is not
/// blamed: the wait is extended up to [`MAX_BLAME_WAIT`], then the old version
/// is restored without a skip; when the relay answers again, the new version
/// gets a fresh window to reconnect before it can be blamed. A confirmation
/// that arrives during the probe or just before the stop is honoured.
///
/// Every failure leaves the old helper.exe in place (or puts it back) and the
/// service started, except after a turn-off deleted the service.
///
/// It has a process of its own: its file and service calls block the thread.
pub struct Watchdog {
    /// For the probe: does the relay answer? `None`: the PC has no relay, so
    /// the new version has only itself to blame if it does not confirm.
    pub relay: Option<Client>,
    pub files: Arc<dyn Files>,
    pub scm: Arc<dyn Scm>,
    /// Keeps update.json.
    pub state: Arc<dyn JsonStore>,
    pub program_dir: PathBuf,
    /// Gets what the watchdog did and its problems (the Application event
    /// log; never the client's activity log).
    pub log: LogFn,
    pub clock: Arc<dyn Clock>,
}

enum Waited {
    Confirmed,
    /// It did not confirm, and it is its own fault.
    Blamed,
    /// It did not confirm, but the relay did not answer.
    NotBlamed,
}

impl Watchdog {
    fn log(&self, line: String) {
        (self.log)(&line)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.program_dir.join(name)
    }

    fn load(&self) -> device::Result<Pending> {
        self.state.load_json(STATE_FILE)
    }

    fn save(&self, p: &Pending) {
        if let Err(e) = self.state.save_json(STATE_FILE, p) {
            self.log(format!("update: write {STATE_FILE}: {e}"));
        }
    }

    fn start_again(&self) {
        if let Err(e) = self.scm.start() {
            self.log(format!("update: start the service again: {e:#}"));
        }
    }

    /// Does the swap described in update.json. It is Ok when the new version
    /// confirmed or the old one was put back as planned, and an error when the
    /// swap could not be done (the old version is still in place and started)
    /// or something could not be undone.
    pub async fn run(&self) -> Result<(), UpdateError> {
        let p = match self.load() {
            Err(device::Error::NoState) => return Err(UpdateError::NoSwap),
            Ok(p) if p.to.is_empty() || p.confirmed => return Err(UpdateError::NoSwap),
            r => r.with_context(|| format!("update: read {STATE_FILE}"))?,
        };
        let (exe, new) = (self.path(EXE), self.path(NEW));
        if let Err(e) = self.scm.wait_stopped(STOP_WAIT) {
            // Nothing is replaced: the old version stays in place, and
            // update.json is left (the updater tries again once the swap is
            // old enough). An old service that is still stopping would stay
            // down after it stopped, so wait on and start it once it has.
            let e = e.context(format!("update: the service did not stop within {STOP_WAIT:?}"));
            self.log(format!("{e:#}"));
            self.start_when_stopped();
            return Err(e.into());
        }

        // Until the replace, the old helper.exe is in place: any failure ends
        // with it started again and the update forgotten (not skipped).
        if let Err(e) = self.swap(&p, &new, &exe).await {
            let _ = self.files.remove(&new);
            self.save(&Pending::skipping(&p.skip));
            self.start_again();
            let e = e.context(format!("update to {} not done", p.to));
            self.log(format!("{e:#}"));
            return Err(e.into());
        }

        let started = self.clock.mono();
        if let Err(e) = self.scm.start() {
            self.log(format!("update: the new version {} did not start: {e:#}", p.to));
            return self.rollback(&p, true).await;
        }
        match self.wait_confirm(&p, started).await {
            Waited::Confirmed => {
                self.log(format!("update: NewHelp {} runs (was {})", p.to, p.from));
                Ok(())
            }
            Waited::Blamed => self.rollback(&p, true).await,
            Waited::NotBlamed => self.rollback(&p, false).await,
        }
    }

    async fn swap(&self, p: &Pending, new: &Path, exe: &Path) -> anyhow::Result<()> {
        if !self.files.exists(&self.path(OLD)) {
            return Err(anyhow!("the old version was not kept"));
        }
        file_matches(new, &p.sha256, p.size)?;
        self.replace(new, exe).await.with_context(|| format!("replace {EXE}"))
    }

    /// Waits up to [`LATE_STOP_TRIES`] more [`STOP_WAIT`] periods for the
    /// service to stop and then starts it (the old version, still in place). A
    /// service that never stops is running, so a start is tried at the end
    /// anyway (running is not an error).
    fn start_when_stopped(&self) {
        for _ in 0..LATE_STOP_TRIES {
            if self.scm.wait_stopped(STOP_WAIT).is_ok() {
                break;
            }
        }
        self.start_again();
    }

    /// Whether update.json says `p`'s version confirmed.
    fn confirmed(&self, p: &Pending) -> bool {
        self.load().is_ok_and(|cur| cur.confirmed && cur.to == p.to)
    }

    /// [`Files::replace`], tried [`REPLACE_TRIES`] times.
    async fn replace(&self, from: &Path, to: &Path) -> anyhow::Result<()> {
        let mut tries = 1;
        loop {
            match self.files.replace(from, to) {
                Err(_) if tries < REPLACE_TRIES => self.clock.sleep(REPLACE_RETRY).await,
                r => return r,
            }
            tries += 1;
        }
    }

    /// Waits for `p`'s version to confirm. If it doesn't within
    /// [`CONFIRM_WINDOW`] of `started`, it is blamed if the relay answers the
    /// watchdog; while it doesn't, the wait goes on in [`BLAME_EXTEND`] steps
    /// up to [`MAX_BLAME_WAIT`].
    ///
    /// The new version is blamed only when the relay has answered the watchdog
    /// for a whole window: the watchdog probes the relay right after the start
    /// and every [`PROBE_EVERY`] while a window runs, and once any probe has
    /// failed, a relay that answers again gives the new version (which may be
    /// waiting out its reconnect backoff) a fresh [`RELAY_BACK_WINDOW`] first.
    /// So an outage that ends before the window does still never blames it. A
    /// fresh window is given only before [`MAX_BLAME_WAIT`]: the hard limit
    /// always wins, so a relay that fails probes inside every window but
    /// answers at each window's end ends the wait by `MAX_BLAME_WAIT` +
    /// `RELAY_BACK_WINDOW` (plus a probe and a poll), restoring the old
    /// version without blame.
    async fn wait_confirm(&self, p: &Pending, started: Duration) -> Waited {
        let (mut deadline, hard) = (started + CONFIRM_WINDOW, started + MAX_BLAME_WAIT);
        let mut relay_down = false;
        let mut last_probe = None; // none yet: probe at once
        loop {
            if self.confirmed(p) {
                return Waited::Confirmed;
            }
            let now = self.clock.mono();
            if now < deadline {
                if last_probe.is_none_or(|t| now - t >= PROBE_EVERY) {
                    last_probe = Some(now);
                    relay_down |= !self.probe(relay_down).await;
                    if self.confirmed(p) {
                        return Waited::Confirmed; // while the probe ran
                    }
                }
                self.clock.sleep(CONFIRM_POLL).await;
                continue;
            }
            let up = self.probe(relay_down).await;
            if self.confirmed(p) {
                return Waited::Confirmed; // while the probe ran
            }
            let now = self.clock.mono();
            last_probe = Some(now);
            if up && !relay_down {
                // A whole window with the relay answering every probe.
                return Waited::Blamed;
            }
            if now >= hard {
                // The relay failed a probe in this window (or answers not at
                // all), so the new version had no fair window.
                return Waited::NotBlamed;
            }
            if up {
                self.log(format!(
                    "update: the relay answers again; NewHelp {} gets {RELAY_BACK_WINDOW:?} more to reconnect",
                    p.to
                ));
                relay_down = false;
                deadline = now + RELAY_BACK_WINDOW;
            } else {
                relay_down = true;
                deadline = hard.min(now + BLAME_EXTEND);
            }
            self.clock.sleep(CONFIRM_POLL).await;
        }
    }

    /// Whether the relay answers ([`Client::reachable`]). A failure is logged
    /// when the relay was answering, so a long outage is not logged each time.
    async fn probe(&self, was_down: bool) -> bool {
        let Some(relay) = &self.relay else { return true };
        let r = tokio::time::timeout(PROBE_TIMEOUT, relay.reachable()).await;
        let r = r.unwrap_or_else(|_| Err(anyhow!("no answer in {PROBE_TIMEOUT:?}").into()));
        if let (Err(e), false) = (&r, was_down) {
            self.log(format!("update: the relay does not answer either: {e}"));
        }
        r.is_ok()
    }

    /// Stops the new version and puts helper.old.exe back as helper.exe.
    /// `blame` keeps the new one as helper.bad.exe and skips its version from
    /// now on. A service that is gone (turned off meanwhile) gets the old file
    /// back but is not started, and nothing is skipped.
    async fn rollback(&self, p: &Pending, blame: bool) -> Result<(), UpdateError> {
        let (exe, tmp) = (self.path(EXE), self.path(TMP));
        let installed = self.scm.installed().unwrap_or_else(|e| {
            self.log(format!("update: is the service there: {e:#}"));
            true
        });
        let blame = blame && installed;
        if let Err(e) = self.scm.stop(STOP_TIMEOUT) {
            self.log(format!("update: stop the new version: {e:#}"));
        }
        if self.confirmed(p) {
            // It confirmed after all, just before it was stopped (it has
            // logged the update and set the Apps & features version): keep it
            // and start it again.
            self.log(format!("update: NewHelp {} confirmed just before it was stopped; it stays", p.to));
            if installed {
                self.start_again();
            }
            return Ok(());
        }
        if blame {
            if let Err(e) = self.files.copy(&exe, &self.path(BAD)) {
                self.log(format!("update: keep {BAD}: {e:#}"));
            }
        }
        let mut restored = self.files.copy(&self.path(OLD), &tmp);
        if restored.is_ok() {
            restored = self.replace(&tmp, &exe).await;
            if restored.is_err() {
                let _ = self.files.remove(&tmp);
            }
        }
        if let Err(e) = restored {
            // The new version stays: started, it may still confirm
            // (update.json is left as it is for that).
            let e = e.context(format!("update: NewHelp {} could not be restored", p.from));
            self.log(format!("{e:#}"));
            if installed {
                self.start_again();
            }
            return Err(e.into());
        }
        let mut next = Pending::skipping(if blame { &p.to } else { &p.skip });
        if blame {
            (next.failed, next.restored) = (p.to.clone(), p.from.clone());
        }
        self.save(&next);
        let Pending { from, to, .. } = p;
        if !installed {
            self.log(format!(
                "update: the service was removed meanwhile; NewHelp {from} is back in place, not started"
            ));
            return Ok(());
        }
        self.log(if blame {
            format!("update: NewHelp {to} did not confirm within {CONFIRM_WINDOW:?}; {from} was restored and {to} will not be tried again")
        } else {
            format!("update: the relay did not answer for {MAX_BLAME_WAIT:?}; NewHelp {from} was restored, {to} may be tried again")
        });
        self.start_again();
        Ok(())
    }
}
