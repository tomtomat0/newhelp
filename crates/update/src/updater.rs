//! The service's side of updates.

use crate::{
    client::{decide, Client},
    clock::Clock,
    files::file_matches,
    latest::{download_any, latest, Found},
    manifest::{Manifest, HELPER_HERE},
    system::Files,
    LogFn, UpdateError,
};
use anyhow::{anyhow, Context};
use chrono::{DateTime, TimeDelta, Utc};
use ed25519_dalek::VerifyingKey;
use nh_core::{
    gojson, i18n,
    version::{self, V},
};
use nh_platform::device::{self, JsonStore, JsonStoreExt, Lock};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Display,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// How long after the service starts it checks first.
pub const FIRST_CHECK: Duration = Duration::from_secs(2 * 60);
/// The time between checks after that.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// The next check after one that found a session running.
pub const BUSY_RETRY: Duration = Duration::from_secs(10 * 60);
/// How long the new version has to confirm.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(2 * 60);
/// The longest the watchdog waits while the relay is down, before it restores
/// the old version without blaming the new one.
pub const MAX_BLAME_WAIT: Duration = Duration::from_secs(30 * 60);
/// On a PC without a relay, the service confirms itself after it has run for
/// this long.
pub const HEALTHY_AFTER: Duration = Duration::from_secs(30);
/// Added to [`MAX_BLAME_WAIT`]: a swap started this long ago that never
/// confirmed or ended has a dead watchdog. A live one is done well before
/// (tests::watchdog_within_check_guard: about 35 minutes at worst).
pub(crate) const UNCONFIRMED_GRACE: Duration = Duration::from_secs(10 * 60);

/// The swap's state, in the protected data folder.
pub const STATE_FILE: &str = "update.json";
// In the program folder (Program Files or /opt/newhelp/bin, whose access a
// standard user can't change). The comments here and in the watchdog use the
// Windows names; on Linux it is helper, helper.new, helper.old and so on.
pub(crate) const EXE: &str = if cfg!(windows) { "helper.exe" } else { "helper" };
pub(crate) const NEW: &str = if cfg!(windows) { "helper.new.exe" } else { "helper.new" };
pub(crate) const OLD: &str = if cfg!(windows) { "helper.old.exe" } else { "helper.old" };
pub(crate) const BAD: &str = if cfg!(windows) { "helper.bad.exe" } else { "helper.bad" };
pub(crate) const TMP: &str = if cfg!(windows) { "helper.exe.tmp" } else { "helper.tmp" };

/// update.json: the swap under way, and the version not to try again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pending {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// Without `to`: when a swap started that came to nothing.
    #[serde(with = "gojson::time", skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    /// The new file's, from the verified manifest; the watchdog checks
    /// helper.new.exe against both again before the swap.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    #[serde(skip_serializing_if = "gojson::is_default")]
    pub size: u64,
    #[serde(skip_serializing_if = "gojson::is_default")]
    pub confirmed: bool,
    /// The version that failed last: it and everything older is not installed
    /// ([`decide`]).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skip: String,
    /// `failed` and `restored` are set by the watchdog when it put the old
    /// version back because the new one did not confirm; the restored service
    /// writes the activity log line and clears them.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub failed: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub restored: String,
}

impl Pending {
    /// Only the version not to try again.
    pub(crate) fn skipping(skip: &str) -> Pending {
        Pending { skip: skip.into(), ..Default::default() }
    }

    /// Whether this is a swap still under way at `now`: started, not
    /// confirmed, not ended by the watchdog, and recent enough that its
    /// watchdog may still be waiting.
    fn active(&self, now: DateTime<Utc>) -> bool {
        let limit = TimeDelta::from_std(MAX_BLAME_WAIT + UNCONFIRMED_GRACE).unwrap_or(TimeDelta::MAX);
        !self.to.is_empty() && !self.confirmed && self.started.is_some_and(|t| now - t < limit)
    }

    /// After this swap has come to nothing (it could not be done, or the relay
    /// did not answer) and it is not the version's fault.
    pub(crate) fn undone(&self) -> Pending {
        Pending { started: self.started, ..Pending::skipping(&self.skip) }
    }

    /// Whether a swap came to nothing recently. It would again, so it waits for
    /// a later check.
    fn waits(&self, now: DateTime<Utc>) -> bool {
        let age = self.started.and_then(|t| (now - t).to_std().ok());
        self.to.is_empty() && age.is_some_and(|age| age < CHECK_INTERVAL)
    }
}

/// What [`Updater::check`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing newer (or no key).
    NoUpdate,
    /// A newer one was downloaded, but a session runs.
    Busy,
    /// The watchdog runs; the service must exit now.
    Applied,
}

/// Writes the version Apps & features shows.
pub type SetVersion = Box<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;

/// Starts the watchdog from the program at the path.
pub type StartWatchdog = Box<dyn Fn(&Path) -> anyhow::Result<()> + Send + Sync>;

/// What an [`Updater`] works with.
pub struct UpdaterDeps {
    /// Asked first (see [`crate::github`]); `None`: not asked.
    pub github: Option<Client>,
    /// The relay, asked after GitHub; the newer version wins. `None`: this PC
    /// has no relay. No relay will then answer as the sign that this version
    /// works, so [`Updater::run_loop`] confirms after [`HEALTHY_AFTER`].
    pub relay: Option<Client>,
    /// The built-in release key ([`crate::release_key`]); `None`: no updates.
    pub key: Option<VerifyingKey>,
    pub current: V,
    /// Holds helper.exe and gets helper.new.exe and helper.old.exe.
    pub program_dir: PathBuf,
    pub files: Arc<dyn Files>,
    /// Keeps update.json.
    pub state: Arc<dyn JsonStore>,
    /// The session lock.
    pub lock: Arc<dyn Lock>,
    /// Starts `<old exe> update-watch` on its own ([`crate::start_watchdog`]).
    pub start_watchdog: StartWatchdog,
    /// Writes the Apps & features version after the new version confirmed.
    pub set_display_version: Option<SetVersion>,
    /// Gets the client's activity log lines, in `lang`.
    pub activity: LogFn,
    /// Gets the updater's own problems (never the client's log).
    pub log: LogFn,
    pub lang: String,
    pub clock: Arc<dyn Clock>,
}

/// The service's side of updates: it checks GitHub and the relay on a
/// schedule, downloads and verifies a newer version and hands the swap to the
/// watchdog, then the service exits. Clones are the same updater.
#[derive(Clone)]
pub struct Updater {
    d: Arc<UpdaterDeps>,
    /// Guards update.json; true: nothing more for [`Updater::confirm`] to do
    /// in this process.
    reported: Arc<Mutex<bool>>,
}

impl Updater {
    pub fn new(d: UpdaterDeps) -> Updater {
        Updater { d: Arc::new(d), reported: Default::default() }
    }

    fn lock(&self) -> MutexGuard<'_, bool> {
        self.reported.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, line: String) {
        (self.d.log)(&line)
    }

    fn activity(&self, key: &str, args: &[&dyn Display]) {
        (self.d.activity)(&i18n::tf(&self.d.lang, key, args))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.d.program_dir.join(name)
    }

    /// Checks [`FIRST_CHECK`] after it starts and then every
    /// [`CHECK_INTERVAL`] ([`BUSY_RETRY`] after a busy one) until `cancel`
    /// ends. After an applied update it calls `exit` (the service stops) and
    /// returns. Without a release key it only reports, and on a PC without a
    /// relay confirms, the version that runs.
    pub async fn run_loop(&self, cancel: &CancellationToken, exit: impl FnOnce()) {
        self.report();
        let mut wait = FIRST_CHECK;
        if self.d.relay.is_none() {
            loop {
                if !self.sleep(cancel, HEALTHY_AFTER).await {
                    return;
                }
                wait = wait.saturating_sub(HEALTHY_AFTER);
                if self.confirm() {
                    break;
                }
            }
        }
        if self.d.key.is_none() {
            return;
        }
        loop {
            if !self.sleep(cancel, wait).await {
                return;
            }
            wait = match self.check(cancel).await {
                Ok(Outcome::Applied) => return exit(),
                Ok(Outcome::Busy) => BUSY_RETRY,
                Ok(Outcome::NoUpdate) => CHECK_INTERVAL,
                Err(e) => {
                    if !cancel.is_cancelled() {
                        self.log(format!("update check: {e}"));
                    }
                    CHECK_INTERVAL
                }
            }
        }
    }

    /// False if cancelled first.
    async fn sleep(&self, cancel: &CancellationToken, d: Duration) -> bool {
        cancel.run_until_cancelled(self.d.clock.sleep(d)).await.is_some() && !cancel.is_cancelled()
    }

    /// Missing is the default [`Pending`]. The lock is held.
    fn load(&self) -> anyhow::Result<Pending> {
        match self.d.state.load_json(STATE_FILE) {
            Err(device::Error::NoState) => Ok(Pending::default()),
            r => r.with_context(|| format!("update: read {STATE_FILE}")),
        }
    }

    fn save(&self, p: &Pending) -> anyhow::Result<()> {
        self.d.state.save_json(STATE_FILE, p).with_context(|| format!("update: write {STATE_FILE}"))
    }

    /// Looks for a newer version once: manifest, signature, [`decide`] (with
    /// the skipped version), download to helper.new.exe (kept from a busy
    /// check if it still matches), then, holding the session lock, it copies
    /// helper.exe to helper.old.exe, saves update.json and starts the
    /// watchdog (`Applied`: the lock stays held until the process ends).
    /// `Busy` if a session runs (the downloaded file is kept). On any other
    /// error before the watchdog runs, helper.new.exe is removed and the lock
    /// released. `cancel` stops it up to the end of the download.
    pub async fn check(&self, cancel: &CancellationToken) -> Result<Outcome, UpdateError> {
        let Some(m) = cancel.run_until_cancelled(self.fetch()).await.ok_or_else(|| anyhow!("update: cancelled"))??
        else {
            return Ok(Outcome::NoUpdate);
        };
        let u = self.clone();
        Ok(tokio::task::spawn_blocking(move || u.apply(&m)).await.context("update")??)
    }

    /// The first half of [`Updater::check`]: helper.new.exe is the returned
    /// version. `None`: nothing to install.
    async fn fetch(&self) -> Result<Option<Manifest>, UpdateError> {
        let Some(key) = &self.d.key else { return Ok(None) };
        let sources: Vec<Client> = self.d.github.iter().chain(&self.d.relay).cloned().collect();
        let found = latest(&sources, key, HELPER_HERE, &self.d.log).await?;
        let p = {
            let _guard = self.lock();
            self.load()?
        };
        let now = self.d.clock.now();
        if p.active(now) || p.waits(now) {
            return Ok(None); // while a swap is under way, its watchdog decides
        }
        if !decide(&found[0].manifest, self.d.current, &p.skip) {
            return Ok(None);
        }
        self.download(&found).await.map(Some)
    }

    /// Puts the newest found version's file at helper.new.exe: a file there
    /// already that matches (from a busy check) is kept, anything else there
    /// is removed and the file downloaded.
    async fn download(&self, found: &[Found]) -> Result<Manifest, UpdateError> {
        let (m, dst, files) = (found[0].manifest.clone(), self.path(NEW), self.d.files.clone());
        let to = dst.clone();
        let kept = tokio::task::spawn_blocking(move || {
            if files.exists(&to) {
                if file_matches(&to, &m.sha256, m.size).is_ok() {
                    return Ok(Some(m));
                }
                files.remove(&to).with_context(|| format!("update: remove the old {NEW}"))?;
            }
            anyhow::Ok(None)
        });
        match kept.await.context("update")?? {
            Some(m) => Ok(m),
            None => download_any(found, &dst).await,
        }
    }

    /// The second half of [`Updater::check`]. It blocks.
    fn apply(&self, m: &Manifest) -> anyhow::Result<Outcome> {
        let d = &*self.d;
        let new = self.path(NEW);
        let clean = |e: anyhow::Error| {
            let _ = d.files.remove(&new);
            e
        };
        let Some(held) = d.lock.try_lock().context("update: session lock").map_err(clean)? else {
            return Ok(Outcome::Busy); // keep the verified file for the retry
        };
        let old = self.path(OLD);
        d.files.copy(&self.path(EXE), &old).context("update: keep the old version").map_err(clean)?;
        let _guard = self.lock();
        // Read again: a confirm may have written since.
        let skip = self.load().map_err(clean)?.skip;
        let next = Pending {
            from: d.current.to_string(),
            to: m.version.clone(),
            started: Some(d.clock.now()),
            sha256: m.sha256.clone(),
            size: m.size,
            skip: skip.clone(),
            ..Default::default()
        };
        self.save(&next).map_err(clean)?;
        if let Err(e) = (d.start_watchdog)(&old) {
            if let Err(e) = self.save(&Pending::skipping(&skip)) {
                self.log(format!("{e:#}"));
            }
            return Err(clean(e.context("update: start the watchdog")));
        }
        std::mem::forget(held); // until the process ends
        Ok(Outcome::Applied)
    }

    /// To be called whenever the relay answered: this version works. If it is
    /// the version a swap was waiting for, update.json says so (the watchdog
    /// stops waiting), the activity log gets "Updated NewHelp to X" once, and
    /// the Apps & features version is brought up to date. False if that could
    /// not be saved and has to be tried again.
    pub fn confirm(&self) -> bool {
        let mut reported = self.lock();
        if *reported {
            return true;
        }
        let mut p = match self.load() {
            Ok(p) => p,
            Err(e) => {
                self.log(format!("{e:#}"));
                return false;
            }
        };
        if !self.report_failed(&mut p) {
            return false;
        }
        if p.confirmed || version::parse(&p.to) != Ok(self.d.current) {
            *reported = true; // nothing for this process to confirm
            return true;
        }
        p.confirmed = true;
        if let Err(e) = self.save(&p) {
            self.log(format!("{e:#}"));
            return false;
        }
        *reported = true;
        let v = self.d.current.to_string();
        self.activity("act_updated", &[&v]);
        if let Some(Err(e)) = self.d.set_display_version.as_ref().map(|set| set(&v)) {
            self.log(format!("update: Apps & features version: {e:#}"));
        }
        true
    }

    /// Writes the activity log line for a version the watchdog took back, if
    /// this is the restored version.
    fn report(&self) {
        let _guard = self.lock();
        if let Ok(mut p) = self.load() {
            self.report_failed(&mut p);
        }
    }

    /// Logs "Update to X failed; NewHelp Y was restored" once if `p` says the
    /// watchdog restored this version, clearing `failed` and `restored`. False
    /// if `p` could not be saved. The lock is held.
    fn report_failed(&self, p: &mut Pending) -> bool {
        if p.failed.is_empty() || version::parse(&p.restored) != Ok(self.d.current) {
            return true;
        }
        let failed = std::mem::take(&mut p.failed);
        p.restored.clear();
        if let Err(e) = self.save(p) {
            self.log(format!("{e:#}"));
            return false;
        }
        self.activity("act_update_failed", &[&failed, &self.d.current]);
        true
    }
}
