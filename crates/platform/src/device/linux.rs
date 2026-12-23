//! Files in a folder other users could tamper with: the folder is opened once,
//! checked and held, and files are opened relative to it, never following a
//! link. Used for the data folder; the activity log can use it too.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use rustix::fs::{
    fchmod, fstat, mkdir, open, openat, renameat, statat, unlinkat, AtFlags, FileType, Mode, OFlags, Stat,
};
use rustix::io::Errno;

use super::{Error, Result};

const MAX_FILE_SIZE: u64 = 8 << 20;

/// The data folder's mode.
const DIR_MODE: u32 = 0o755;
/// The mode of the files in it.
const FILE_MODE: u32 = 0o600;
/// Write access for anybody but the owner. An access list (setfacl) that gives
/// it to someone shows in the group's bits.
const OTHERS_WRITE: u32 = 0o022;

fn permissions(st: &Stat) -> u32 {
    st.st_mode & 0o7777
}

fn owned(st: &Stat, trusted: &dyn Fn(&str) -> bool) -> bool {
    trusted(&st.st_uid.to_string()) && permissions(st) & OTHERS_WRITE == 0
}

/// Makes `dir` (mode 0755) if `create` is set and it is not there, and opens
/// it without following a link, returning the descriptor to use it through.
/// The folder must be a real folder (not a link) owned by a trusted owner (a
/// user ID as text) that nobody else may write to, or [`Error::Unsafe`] is
/// returned; with `create` it is then made readable for everybody. Without
/// `create` a missing folder is an I/O error of kind `NotFound`.
pub fn open_trusted_dir(dir: &Path, create: bool, trusted: &dyn Fn(&str) -> bool) -> Result<OwnedFd> {
    if create {
        match mkdir(dir, Mode::from_raw_mode(DIR_MODE)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => {
                return Err(io::Error::new(io::Error::from(e).kind(), format!("make {}: {e}", dir.display())).into())
            }
        }
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match open(dir, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{}: not found", dir.display())).into())
        }
        Err(e) => return Err(Error::Unsafe(format!("open {}: {e}", dir.display()))), // can't check it: don't use it
    };
    let st = fstat(&fd).map_err(io::Error::from)?;
    if !owned(&st, trusted) {
        return Err(Error::Unsafe(dir.display().to_string()));
    }
    if create && permissions(&st) != DIR_MODE {
        // The umask of whoever made it, say.
        fchmod(&fd, Mode::from_raw_mode(DIR_MODE))
            .map_err(|e| Error::Invalid(format!("set access of {}: {e}", dir.display())))?;
    }
    Ok(fd)
}

/// Opens `name` in the folder `dir`, never following a link ([`Error::Unsafe`]
/// if it is one) and never waiting (for the other end of a pipe, say). A file
/// made with `flags` gets the mode 0600.
pub fn open_rel(dir: &impl AsFd, name: &str, flags: OFlags) -> Result<OwnedFd> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    openat(dir, name, flags, Mode::from_raw_mode(FILE_MODE)).map_err(|e| match e {
        // A link; a folder opened for writing; a socket.
        Errno::LOOP | Errno::ISDIR | Errno::NXIO => Error::Unsafe(name.to_string()),
        e => io::Error::new(io::Error::from(e).kind(), format!("{name}: {e}")).into(),
    })
}

/// [`Error::Unsafe`] unless the open file `f` is a plain file with one name
/// and a trusted owner that nobody else may write to.
pub fn check_plain_file(f: &impl AsFd, name: &str, trusted: &dyn Fn(&str) -> bool) -> Result<Stat> {
    let st = fstat(f).map_err(io::Error::from)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 || !owned(&st, trusted) {
        return Err(Error::Unsafe(name.to_string()));
    }
    Ok(st)
}

/// Whether `name` in `dir` is the file that `st` is of.
pub fn is_named(dir: &impl AsFd, name: &str, st: &Stat) -> bool {
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|now| (now.st_dev, now.st_ino) == (st.st_dev, st.st_ino))
}

/// The data folder held open and checked.
pub(super) struct StoreDir(OwnedFd);

impl StoreDir {
    /// `_sddl` is what Windows needs.
    pub fn open(dir: &Path, _sddl: &str, create: bool, trusted: &dyn Fn(&str) -> bool) -> Result<StoreDir> {
        open_trusted_dir(dir, create, trusted).map(StoreDir)
    }

    /// An I/O error of kind `NotFound` if `name` is not there, and
    /// [`Error::Unsafe`] if it is a link, has the wrong owner or may be
    /// written by others.
    pub fn read_file(&self, name: &str, trusted: &dyn Fn(&str) -> bool) -> Result<Vec<u8>> {
        let f = open_rel(&self.0, name, OFlags::RDONLY)?;
        check_plain_file(&f, name, trusted)?;
        let mut buf = Vec::new();
        File::from(f).take(MAX_FILE_SIZE + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_FILE_SIZE {
            return Err(Error::Invalid(format!("{name} is too large")));
        }
        Ok(buf)
    }

    /// Replaces `name` with `data`: a temp file, flushed, then renamed over
    /// `name`.
    pub fn write_file(&self, name: &str, data: &[u8], _sddl: &str) -> Result<()> {
        let tmp = format!("{name}.{:016x}.tmp", rand::random::<u64>());
        let mut f = File::from(open_rel(&self.0, &tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?);
        let done =
            f.write_all(data).and_then(|()| f.sync_all()).and_then(|()| Ok(renameat(&self.0, &tmp, &self.0, name)?));
        if done.is_err() {
            let _ = unlinkat(&self.0, &tmp, AtFlags::empty());
        }
        done?;
        let _ = rustix::fs::fsync(&self.0); // so that the rename lasts, too
        Ok(())
    }

    /// Deletes `name`; not there is not an error.
    pub fn remove(&self, name: &str) -> Result<()> {
        match unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(io::Error::from(e).into()),
        }
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
