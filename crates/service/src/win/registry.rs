//! The published names of the session pipes.

use crate::pipe_names::{valid_pipe_name, PipeDirectory, PipeError};
use anyhow::{Context, Result};
use nh_platform::winutil::{check, wide, RegKey, Root, SecurityDescriptor};
use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Security::{
        Authorization::{SetNamedSecurityInfoW, SE_REGISTRY_KEY},
        GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    },
    System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE},
};

/// The access of the directory's key: full control for SYSTEM and
/// Administrators, read for Users.
pub(super) const PIPES_KEY_SDDL: &str = "D:P(A;OICI;KA;;;SY)(A;OICI;KA;;;BA)(A;OICI;KR;;;BU)";

/// The [`PipeDirectory`] in the registry: one text value per session, named by
/// its ID, under `HKEY_LOCAL_MACHINE\SOFTWARE\NewHelp\Pipes`. Publishing makes
/// the key with [`PIPES_KEY_SDDL`] (and sets that again on a key that is
/// there); clearing deletes the key, and its parent if that is then empty.
pub struct RegistryPipes {
    pub(super) root: Root,
    pub(super) path: String,
    pub(super) sddl: String,
}

impl Default for RegistryPipes {
    fn default() -> Self {
        RegistryPipes { root: Root::LocalMachine, path: r"SOFTWARE\NewHelp\Pipes".into(), sddl: PIPES_KEY_SDDL.into() }
    }
}

fn exists<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

fn win32(err: u32) -> io::Result<()> {
    match err {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

impl RegistryPipes {
    fn set_access(&self) -> io::Result<()> {
        let sd = SecurityDescriptor::parse(&self.sddl)?;
        let (mut present, mut dacl, mut defaulted) = (0, null_mut(), 0);
        // SAFETY: sd is a valid descriptor; the rest are places for the results.
        check(unsafe { GetSecurityDescriptorDacl(sd.as_ptr(), &mut present, &mut dacl, &mut defaulted) })?;
        let root = match self.root {
            Root::LocalMachine => "MACHINE",
            Root::CurrentUser => "CURRENT_USER",
        };
        let name = wide(format!(r"{root}\{}", self.path))?;
        let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        // SAFETY: name is NUL-terminated; dacl points into sd, which lives on.
        win32(unsafe {
            SetNamedSecurityInfoW(name.as_ptr(), SE_REGISTRY_KEY, what, null_mut(), null_mut(), dacl, null_mut())
        })
    }
}

impl PipeDirectory for RegistryPipes {
    fn publish(&self, session: u32, name: &str) -> Result<()> {
        let key = RegKey::create(self.root, &self.path, KEY_SET_VALUE | KEY_QUERY_VALUE).context("pipe directory")?;
        // Each time: the key's access is what makes the name trustworthy.
        self.set_access().context("pipe directory access")?;
        Ok(key.set_string(&session.to_string(), name)?)
    }

    fn unpublish(&self, session: u32, name: &str) -> Result<()> {
        let Some(key) = exists(RegKey::open(self.root, &self.path, KEY_SET_VALUE | KEY_QUERY_VALUE))? else {
            return Ok(());
        };
        let value = session.to_string();
        if exists(key.get_string(&value))?.as_deref() != Some(name) {
            return Ok(());
        }
        let root = match self.root {
            Root::LocalMachine => HKEY_LOCAL_MACHINE,
            Root::CurrentUser => HKEY_CURRENT_USER,
        };
        let (path, value) = (wide(&self.path)?, wide(value)?);
        // SAFETY: both names are NUL-terminated.
        Ok(win32(unsafe { RegDeleteKeyValueW(root, path.as_ptr(), value.as_ptr()) })?)
    }

    fn clear(&self) -> Result<()> {
        exists(RegKey::delete(self.root, &self.path))?;
        if let Some((parent, _)) = self.path.rsplit_once('\\') {
            let _ = RegKey::delete(self.root, parent); // fails while it holds other keys: fine
        }
        Ok(())
    }

    fn lookup(&self, session: u32) -> Result<String, PipeError> {
        let name = exists(RegKey::open(self.root, &self.path, KEY_QUERY_VALUE))
            .and_then(|key| key.map_or(Ok(None), |key| exists(key.get_string(&session.to_string()))))
            .context("pipe directory")?
            .ok_or(PipeError::NoPipe)?;
        if !valid_pipe_name(session, &name) {
            return Err(anyhow::anyhow!("pipe directory: {name:?} is not a pipe name of session {session}").into());
        }
        Ok(name)
    }
}
