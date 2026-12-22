use std::fs::File;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use windows_sys::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_OPEN};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_WRITE_DATA, READ_CONTROL,
};

use super::win_system::file_hash;
use crate::device::{self, valid_name, win, Trusted};
use crate::winutil::SecurityDescriptor;

/// Puts the program copy that finishes an uninstall in the data folder, the one
/// place outside Program Files whose path has no part a user can write or
/// swap: it runs with administrator rights, so it must not come from %TEMP%,
/// which the user's environment names. [`DataCopy::new`] has the production
/// values; tests set their own to run without administrator rights.
pub struct DataCopy {
    pub dir: PathBuf,
    pub sddl: String,
    pub dir_sddl: String,
    pub trusted: Trusted,
    /// Runs after the copy is written and before it is checked.
    #[cfg(test)]
    pub(super) after_write: fn(&Path),
}

/// A placed copy: no one can change, rename or delete it until this is
/// dropped.
pub struct HeldCopy {
    path: PathBuf,
    _file: File,
    _dir: OwnedHandle,
}

impl HeldCopy {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl DataCopy {
    pub fn new() -> DataCopy {
        DataCopy {
            dir: device::data_dir(),
            sddl: device::FILE_SDDL.into(),
            dir_sddl: device::DATA_DIR_SDDL.into(),
            trusted: device::trusted_owners(),
            #[cfg(test)]
            after_write: |_| {},
        }
    }

    /// Copies `this_exe` into the data folder as `name` (a plain file name,
    /// which must not exist yet) and holds it: the folder is held open so it
    /// can't be renamed or swapped, and the copy is opened for reading with
    /// read sharing only, so no one can change, rename or delete it, after
    /// checking that it is a plain file with `this_exe`'s content (SHA-256).
    /// Start it while holding it. On an error nothing is left behind.
    pub fn place(&self, this_exe: &Path, name: &str) -> Result<HeldCopy> {
        if !valid_name(name) {
            bail!("install: bad file name {name:?}");
        }
        let want = file_hash(this_exe)?;
        let sd = SecurityDescriptor::parse(&self.sddl)?;
        let dir = win::open_trusted_dir(&self.dir, &self.dir_sddl, true, &*self.trusted)?;
        let path = self.dir.join(name);

        // FILE_CREATE: a name that is there (even a link) is an error.
        let access = FILE_WRITE_DATA | FILE_READ_ATTRIBUTES;
        let new = win::open_rel(&dir, name, access, 0, FILE_CREATE, FILE_NON_DIRECTORY_FILE, Some(&sd))
            .with_context(|| format!("install: create {}", path.display()))?;
        match self.fill_and_check(File::from(new), this_exe, &want, &dir, name, &path) {
            Ok(file) => Ok(HeldCopy { path, _file: file, _dir: dir }),
            Err(e) => {
                let _ = win::remove_rel(&dir, name);
                Err(e)
            }
        }
    }

    /// Writes the copy and opens it again to hold it.
    fn fill_and_check(
        &self,
        mut new: File,
        src: &Path,
        want: &[u8; 32],
        dir: &OwnedHandle,
        name: &str,
        path: &Path,
    ) -> Result<File> {
        File::open(src)
            .and_then(|mut f| io::copy(&mut f, &mut new))
            .and_then(|_| new.sync_all())
            .with_context(|| format!("install: write {}", path.display()))?;
        drop(new);
        #[cfg(test)]
        (self.after_write)(path);

        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL;
        let held = win::open_rel(dir, name, access, FILE_SHARE_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE, None)
            .with_context(|| format!("install: open {}", path.display()))?;
        win::check_plain_file(&held, name, &*self.trusted)?;
        let mut held = File::from(held);
        let mut sum = Sha256::new();
        io::copy(&mut held, &mut sum)?;
        if sum.finalize()[..] != want[..] {
            bail!("install: {} is not a copy of this program", path.display());
        }
        Ok(held)
    }
}

impl Default for DataCopy {
    fn default() -> Self {
        Self::new()
    }
}
