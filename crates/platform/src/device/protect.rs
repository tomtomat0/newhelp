use std::sync::Arc;

use super::Result;

/// Wraps secrets so they are unreadable outside this machine (or user).
pub trait Protector: Send + Sync {
    fn protect(&self, secret: &[u8]) -> Result<Vec<u8>>;
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>>;
}

/// Ties secrets to this machine: the service can read them whichever account
/// it runs as, but they do not leave the PC. Any local account can unprotect
/// them, so the file they are in must be protected by its access.
///
/// Linux has nothing like it that is always there: the secret stays as it is,
/// and only the access of the file it is in (0600) protects it.
pub fn machine_dpapi() -> Arc<dyn Protector> {
    Arc::new(Dpapi { machine: true })
}

/// Ties secrets to the current user. On Linux as [`machine_dpapi`]: the file
/// they are in must be readable by the user alone.
pub fn user_dpapi() -> Arc<dyn Protector> {
    Arc::new(Dpapi { machine: false })
}

#[cfg_attr(not(windows), allow(dead_code))]
struct Dpapi {
    machine: bool,
}

/// The secret as it is, see [`machine_dpapi`].
#[cfg(not(windows))]
impl Protector for Dpapi {
    fn protect(&self, secret: &[u8]) -> Result<Vec<u8>> {
        if secret.is_empty() {
            return Err(super::Error::Invalid("nothing to protect or unprotect".into()));
        }
        Ok(secret.to_vec())
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>> {
        self.protect(blob)
    }
}

#[cfg(windows)]
mod dpapi {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::super::Error;
    use super::*;

    fn blob(b: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
        if b.is_empty() {
            return Err(Error::Invalid("nothing to protect or unprotect".into()));
        }
        let len = u32::try_from(b.len()).map_err(|_| Error::Invalid("too much to protect".into()))?;
        Ok(CRYPT_INTEGER_BLOB { cbData: len, pbData: b.as_ptr().cast_mut() }) // only read from
    }

    /// Copies the bytes of a blob DPAPI allocated and frees it.
    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() {
            return Vec::new();
        }
        // SAFETY: a successful call has set out to cbData bytes from
        // LocalAlloc, which are ours to free.
        unsafe {
            let b = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData.cast());
            b
        }
    }

    impl Protector for Dpapi {
        fn protect(&self, secret: &[u8]) -> Result<Vec<u8>> {
            let input = blob(secret)?;
            let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
            let flags = CRYPTPROTECT_UI_FORBIDDEN | if self.machine { CRYPTPROTECT_LOCAL_MACHINE } else { 0 };
            // SAFETY: input points at secret, out is a valid place for the result.
            if unsafe { CryptProtectData(&input, null(), null(), null(), null(), flags, &mut out) } == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(take(out))
        }

        fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>> {
            let input = blob(b)?;
            let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
            // SAFETY: as in protect.
            if unsafe {
                CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(take(out))
        }
    }
}
