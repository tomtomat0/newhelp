//! The activity log's folder and files on Linux.

use super::{Config, LogError, LOG_NAME};
use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags, Stat},
    io::Errno,
};
use std::{fs::File, io, os::fd::OwnedFd};

impl From<Errno> for LogError {
    fn from(_: Errno) -> Self {
        LogError::Io
    }
}

/// The log's folder, held open without following a link.
pub struct Dir(OwnedFd);

/// Every user may read the log, but only its owner change it.
const DIR_MODE: Mode = Mode::from_raw_mode(0o755);
const FILE_MODE: Mode = Mode::from_raw_mode(0o644);

fn file_type(s: &Stat) -> FileType {
    FileType::from_raw_mode(s.st_mode)
}

impl Dir {
    pub fn open(c: &Config) -> Result<Dir, LogError> {
        match fs::mkdir(&c.dir, DIR_MODE) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let dir = match fs::open(&c.dir, flags, Mode::empty()) {
            // A link, or no folder.
            Err(Errno::LOOP | Errno::NOTDIR | Errno::MLINK) => return Err(LogError::Unsafe),
            r => r?,
        };
        let info = fs::fstat(&dir)?;
        if info.st_uid != c.owner {
            return Err(LogError::Unsafe);
        }
        if Mode::from_raw_mode(info.st_mode) != DIR_MODE {
            fs::fchmod(&dir, DIR_MODE)?;
        }
        Ok(Dir(dir))
    }

    /// Opens activity.log to append to it, making it if it is not there, and
    /// returns its size. It must be a plain file with one name and the right
    /// owner; it is looked at first, as opening a pipe or device may do harm.
    pub fn open_log(&self, c: &Config) -> Result<(File, u64), LogError> {
        let is_plain = |s: &Stat| file_type(s) == FileType::RegularFile && s.st_uid == c.owner && s.st_nlink == 1;
        match fs::statat(&self.0, LOG_NAME, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(info) if !is_plain(&info) => return Err(LogError::Unsafe),
            Ok(_) | Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NOFOLLOW;
        let flags = flags | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let f = match fs::openat(&self.0, LOG_NAME, flags, FILE_MODE) {
            Err(Errno::LOOP | Errno::MLINK) => return Err(LogError::Unsafe),
            r => r?,
        };
        let info = fs::fstat(&f)?;
        if !is_plain(&info) {
            return Err(LogError::Unsafe);
        }
        // Whatever the umask, or an earlier owner of this PC, made of it.
        if Mode::from_raw_mode(info.st_mode) != FILE_MODE {
            fs::fchmod(&f, FILE_MODE)?;
        }
        Ok((f.into(), info.st_size as u64))
    }

    /// Fails if `name` is there and a symbolic link.
    pub fn check_not_link(&self, name: &str) -> Result<(), LogError> {
        match fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(info) if file_type(&info) == FileType::Symlink => Err(LogError::Unsafe),
            Ok(_) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Renames activity.log, replacing a file of that name.
    pub fn rename(&self, _: &File, name: &str) -> io::Result<()> {
        Ok(fs::renameat(&self.0, LOG_NAME, &self.0, name)?)
    }
}
