use std::path::PathBuf;

use super::{data_dir, trusted_owners, Result, Trusted, DATA_DIR_SDDL, FILE_SDDL};

const LOCK_NAME: &str = "session.lock";

/// The session lock: only one session may run on the PC at a time.
pub trait Lock: Send + Sync {
    /// Takes the lock if it is free; `None` if it is held. It does not wait.
    /// The lock is let go when the [`Release`] is dropped.
    fn try_lock(&self) -> Result<Option<Release>>;
}

/// A held [`Lock`]; dropping it lets the lock go.
#[must_use = "dropping it lets the lock go"]
pub struct Release(Option<Box<dyn FnOnce() + Send + Sync>>);

impl Release {
    pub fn new(f: impl FnOnce() + Send + Sync + 'static) -> Release {
        Release(Some(Box::new(f)))
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f()
        }
    }
}

/// The [`Lock`] on `session.lock` in `dir`. [`FileLock::new`] has the
/// production values; tests set their own to run without administrator rights.
/// `sddl` and `dir_sddl` mean nothing on Linux.
#[derive(Clone)]
pub struct FileLock {
    pub dir: PathBuf,
    pub sddl: String,
    pub dir_sddl: String,
    pub trusted: Trusted,
}

impl FileLock {
    pub fn new() -> FileLock {
        FileLock { dir: data_dir(), sddl: FILE_SDDL.into(), dir_sddl: DATA_DIR_SDDL.into(), trusted: trusted_owners() }
    }
}

impl Default for FileLock {
    fn default() -> Self {
        Self::new()
    }
}

impl Lock for FileLock {
    /// Locks `session.lock` with flock(2), making the folder and the file as
    /// `FileStore` does. A second `try_lock`, from this process or another,
    /// finds it locked; the lock is also let go when the process dies. Only
    /// root can open the file (0600): anybody else gets an error.
    #[cfg(not(windows))]
    fn try_lock(&self) -> Result<Option<Release>> {
        use super::linux;
        use rustix::fs::{flock, FlockOperation, OFlags};
        use rustix::io::Errno;

        let dir = linux::open_trusted_dir(&self.dir, true, &*self.trusted)?;
        // An uninstall may remove the file while another program opens it: the
        // lock counts only on the file that has the name.
        for _ in 0..100 {
            let file = linux::open_rel(&dir, LOCK_NAME, OFlags::RDWR | OFlags::CREATE)?;
            let ours = linux::check_plain_file(&file, LOCK_NAME, &*self.trusted)?;
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Err(Errno::WOULDBLOCK) => return Ok(None),
                r => r.map_err(std::io::Error::from)?,
            }
            if linux::is_named(&dir, LOCK_NAME, &ours) {
                return Ok(Some(Release::new(move || {
                    // Not only closed: a program that is just being started
                    // has the file open too until it runs.
                    let _ = flock(&file, FlockOperation::Unlock);
                })));
            }
        }
        Err(super::Error::Invalid(format!("{LOCK_NAME} does not stay")))
    }

    /// Opens `session.lock` exclusively (no sharing), making the folder and
    /// the file as `FileStore` does. A second `try_lock`, from this process or
    /// another, finds the file in use; the lock is also let go when the
    /// process dies. The file's access is SYSTEM and Administrators only, so
    /// no one else can take it: they get an error.
    #[cfg(windows)]
    fn try_lock(&self) -> Result<Option<Release>> {
        use super::win;
        use windows_sys::Wdk::Storage::FileSystem::{FILE_NON_DIRECTORY_FILE, FILE_OPEN_IF};
        use windows_sys::Win32::Foundation::STATUS_SHARING_VIOLATION;
        use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_WRITE_DATA, READ_CONTROL};

        let sd = crate::winutil::SecurityDescriptor::parse(&self.sddl)?;
        let dir = win::open_trusted_dir(&self.dir, &self.dir_sddl, true, &*self.trusted)?;
        let access = FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL;
        let file = match win::open_rel(&dir, LOCK_NAME, access, 0, FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE, Some(&sd)) {
            Err(e) if e.0 == STATUS_SHARING_VIOLATION => return Ok(None),
            r => r.map_err(std::io::Error::from)?,
        };
        win::check_plain_file(&file, LOCK_NAME, &*self.trusted)?;
        Ok(Some(Release::new(move || {
            drop(file);
            drop(dir);
        })))
    }
}
