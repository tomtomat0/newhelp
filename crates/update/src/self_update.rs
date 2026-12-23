//! Updating a program in place, without a service or a watchdog.

use crate::{
    client::{decide, Client, Partial},
    files::file_matches,
    latest::{download_any, latest},
    manifest::Manifest,
    updater::CHECK_INTERVAL,
    LogFn, UpdateError,
};
use anyhow::{anyhow, ensure, Context};
use ed25519_dalek::VerifyingKey;
use nh_core::version::V;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// How long a new program may take to say its version.
const TRIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The argument that makes a program exit 0 at once, with no window (the
/// supporter also prints its version): a new program is tried with it before
/// it takes its place.
pub const VERSION_ARG: &str = "version";

/// The names previous programs are kept under on Windows. There are several
/// because one
/// that still runs keeps its file: a supporter started days ago must not block
/// every later update.
#[cfg(windows)]
const OLD_TAGS: [&str; 4] = ["old", "old2", "old3", "old4"];

/// Looks at the new program or its manifest; it may block.
pub type Try = Arc<dyn Fn(&Path) -> anyhow::Result<()> + Send + Sync>;
pub type Ready = Arc<dyn Fn(&Manifest) -> Result<(), UpdateError> + Send + Sync>;

/// Updates the running program in place, for the supporter and for an
/// installed helper with no service (the service has [`crate::Updater`] and
/// its watchdog). Windows lets a running program's file be renamed, so the new
/// one takes its name and is used from the next start on. Linux lets it be
/// replaced in one step, with the same effect.
#[derive(Clone)]
pub struct SelfUpdate {
    pub clients: Vec<Client>,
    /// `None`: no updates.
    pub key: Option<VerifyingKey>,
    pub product: &'static str,
    pub current: V,
    /// The full path of the running program.
    pub exe: PathBuf,
    pub log: LogFn,
    /// Runs the new program once (`None`: `exe version` must exit 0).
    pub try_new: Option<Try>,
    /// If set, asked right before the new program takes its place: the
    /// download may have taken minutes, and `exe` may be newer by now than
    /// this process. [`UpdateError::NotNeeded`] ends the update without an
    /// error.
    pub ready: Option<Ready>,
}

impl SelfUpdate {
    /// `exe` with `tag` in front of its extension: supporter.new.exe.
    fn name(&self, tag: &str) -> PathBuf {
        let mut name = self.exe.file_stem().unwrap_or_default().to_os_string();
        name.push(".");
        name.push(tag);
        if let Some(ext) = self.exe.extension() {
            name.push(".");
            name.push(ext);
        }
        self.exe.with_file_name(name)
    }

    /// Removes the previous programs that no longer run and returns a free
    /// name for the next one.
    #[cfg(windows)]
    fn clear_old(&self) -> anyhow::Result<PathBuf> {
        let mut free = None;
        for p in OLD_TAGS.map(|t| self.name(t)) {
            if remove(&p).is_ok() {
                free = free.or(Some(p));
            }
        }
        free.ok_or_else(|| anyhow!("update: several previous versions of this program still run"))
    }

    /// Puts `new` in the place of the running program.
    #[cfg(windows)]
    fn swap(&self, new: &Path) -> Result<(), UpdateError> {
        let old = self.clear_old()?;
        // Windows has no way to replace a running program's file in one step.
        // If the PC loses power between these two, the program is under its
        // old name.
        fs::rename(&self.exe, &old)?;
        if let Err(e) = fs::rename(new, &self.exe) {
            let mut errors = vec![e.into()];
            errors.extend(fs::rename(&old, &self.exe).err().map(Into::into));
            return Err(UpdateError::Sources(errors));
        }
        Ok(())
    }

    /// Puts `new` in the place of the running program, whose owner it gets:
    /// root may be updating a user's program.
    #[cfg(not(windows))]
    fn swap(&self, new: &Path) -> Result<(), UpdateError> {
        use std::os::unix::fs::MetadataExt;
        let owner = |p: &Path| fs::symlink_metadata(p).map(|m| (m.uid(), m.gid()));
        let old = owner(&self.exe)?;
        if owner(new)? != old {
            std::os::unix::fs::lchown(new, Some(old.0), Some(old.1))?;
        }
        Ok(crate::replace_file(new, &self.exe)?)
    }

    /// An error if this user can't replace the program: it is in a folder that
    /// belongs to someone else, or on a medium that can't be written to.
    #[cfg(not(windows))]
    fn can_swap(&self) -> anyhow::Result<()> {
        use rustix::fs::{accessat, Access, AtFlags, CWD};
        let dir = self.exe.parent().unwrap_or(Path::new("/"));
        accessat(CWD, dir, Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS)
            .map_err(io::Error::from)
            .with_context(|| format!("update: this user can't replace programs in {}", dir.display()))
    }

    /// Installs a newer version if there is one and returns it. If anything
    /// fails, or `cancel` ends it, the program stays as it was.
    pub async fn run(&self, cancel: &CancellationToken) -> Result<Option<String>, UpdateError> {
        cancel.run_until_cancelled(self.update(cancel)).await.unwrap_or_else(|| Err(cancelled()))
    }

    async fn update(&self, cancel: &CancellationToken) -> Result<Option<String>, UpdateError> {
        let Some(key) = &self.key else { return Ok(None) };
        #[cfg(windows)]
        self.clear_old()?;
        let found = latest(&self.clients, key, self.product, &self.log).await?;
        let m = &found[0].manifest;
        if !decide(m, self.current, "") || file_matches(&self.exe, &m.sha256, m.size).is_ok() {
            return Ok(None); // not newer, or another process of this program has done it
        }
        #[cfg(not(windows))]
        self.can_swap()?;
        // Left by an update that was cut short. It can't be trusted to be whole.
        let new = self.name("new");
        remove(&new)?;
        let m = download_any(&found, &new).await?;
        let _new = Partial(Some(&new)); // nothing is there after a successful swap
        let tried = match self.try_new.clone() {
            None => try_version(&new).await,
            Some(f) => {
                let new = new.clone();
                tokio::task::spawn_blocking(move || f(&new)).await.unwrap_or_else(|e| Err(e.into()))
            }
        };
        tried.with_context(|| format!("update: version {} does not start", m.version))?;
        if let Some(ready) = self.ready.clone() {
            let m = m.clone();
            match tokio::task::spawn_blocking(move || ready(&m)).await.context("update")? {
                Err(UpdateError::NotNeeded) => return Ok(None),
                r => r?,
            }
        }
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        self.swap(&new)?;
        Ok(Some(m.version))
    }

    /// Runs [`SelfUpdate::run`] after `first` and then every
    /// [`CHECK_INTERVAL`] until `cancel` ends or a version was installed,
    /// which it returns.
    pub async fn run_loop(&self, cancel: &CancellationToken, first: Duration) -> Option<String> {
        let mut wait = first;
        loop {
            cancel.run_until_cancelled(tokio::time::sleep(wait)).await?;
            match self.run(cancel).await {
                Ok(Some(v)) => return Some(v),
                Ok(None) => {}
                Err(e) => {
                    if !cancel.is_cancelled() {
                        (self.log)(&format!("update check: {e}"));
                    }
                }
            }
            wait = CHECK_INTERVAL;
        }
    }
}

fn cancelled() -> UpdateError {
    anyhow!("update: cancelled").into()
}

/// Removes the file `p`; missing is not an error.
fn remove(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

async fn try_version(exe: &Path) -> anyhow::Result<()> {
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg(VERSION_ARG).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let run = async {
        loop {
            match cmd.status().await {
                // Something this process starts just now still has the file
                // open, for the moment until it runs.
                Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                r => return r,
            }
        }
    };
    let status = tokio::time::timeout(TRIAL_TIMEOUT, run).await.context("it does not end")??;
    ensure!(status.success(), "{status}");
    Ok(())
}
