//! Files in a folder other users could tamper with: the folder is opened once,
//! checked and held, and files are opened relative to its handle, never
//! following a link. Used for the data folder and the activity log.

use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileDispositionInformation, FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_CREATE,
    FILE_DISPOSITION_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION,
    FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION, NTCREATEFILE_CREATE_OPTIONS,
};
use windows_sys::Win32::Foundation::{
    LocalFree, RtlNtStatusToDosError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE,
    INVALID_HANDLE_VALUE, NTSTATUS, OBJ_CASE_INSENSITIVE, STATUS_FILE_IS_A_DIRECTORY, STATUS_OBJECT_NAME_INVALID,
    STATUS_OBJECT_NAME_NOT_FOUND, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    SetKernelObjectSecurity, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE,
    FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_WRITE_DATA, OPEN_EXISTING, READ_CONTROL,
    SYNCHRONIZE, WRITE_DAC,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::{Error, Result};
use crate::winutil::{check, sid_to_string, wide, SecurityDescriptor};

const MAX_FILE_SIZE: u64 = 8 << 20;

/// The NTSTATUS a native call failed with; converts to the matching
/// [`io::Error`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtError(pub NTSTATUS);

impl NtError {
    fn check(status: NTSTATUS) -> Result<(), NtError> {
        if status < 0 {
            Err(NtError(status))
        } else {
            Ok(())
        }
    }
}

impl From<NtError> for io::Error {
    fn from(e: NtError) -> Self {
        // SAFETY: takes any status.
        io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(e.0) } as i32)
    }
}

impl std::fmt::Display for NtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        io::Error::from(*self).fmt(f)
    }
}

impl std::error::Error for NtError {}

impl From<NtError> for Error {
    fn from(e: NtError) -> Self {
        Error::Io(e.into())
    }
}

/// Makes `dir` with `sddl` as its access if `create` is set and it is not
/// there, and opens it without following links, returning the handle to hold
/// for as long as the folder is used. The handle does not share delete access,
/// so the folder cannot be renamed, deleted or swapped for a junction while it
/// is held. The folder must be a real folder (not a junction or link) owned by
/// a trusted owner, or [`Error::Unsafe`] is returned; with `create` its access
/// is then (re)set to `sddl` on the folder alone (not passed on to what is in
/// it, which could be links). All checks are made on the held handle. Without
/// `create` a missing folder is an I/O error of kind `NotFound`.
pub fn open_trusted_dir(dir: &Path, sddl: &str, create: bool, trusted: &dyn Fn(&str) -> bool) -> Result<OwnedHandle> {
    let path = wide(dir)?;
    let mut access = READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | FILE_TRAVERSE | SYNCHRONIZE;
    let mut sd = None;
    if create {
        let new = SecurityDescriptor::parse(sddl)?;
        // SAFETY: path is NUL-terminated and the attributes point at new.
        if let Err(e) = check(unsafe { CreateDirectoryW(path.as_ptr(), &new.attributes()) }) {
            if e.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                return Err(e.into());
            }
        }
        access |= WRITE_DAC;
        sd = Some(new);
    }
    // SAFETY: path is NUL-terminated. No FILE_SHARE_DELETE: the folder stays
    // where it is.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error().map(|c| c as u32), Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)) {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{}: {e}", dir.display())).into());
        }
        return Err(Error::Unsafe(format!("open {}: {e}", dir.display()))); // can't check it: don't use it
    }
    // SAFETY: a new handle nobody else owns.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let real_folder = file_information(&h).is_ok_and(|i| {
        i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && i.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
    });
    if !real_folder || !owner_trusted(&h, trusted) {
        return Err(Error::Unsafe(dir.display().to_string()));
    }
    if let Some(sd) = sd {
        // SetKernelObjectSecurity, unlike SetSecurityInfo, does not pass the
        // new access on to what is in the folder.
        // SAFETY: h and sd are valid.
        check(unsafe {
            SetKernelObjectSecurity(
                h.as_raw_handle(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                sd.as_ptr(),
            )
        })
        .map_err(|e| Error::Invalid(format!("set access of {}: {e}", dir.display())))?;
    }
    Ok(h)
}

fn file_information(h: &impl AsRawHandle) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: h is open and info the place for the answer.
    check(unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) })?;
    Ok(info)
}

/// Whether the open file or folder `h` is owned by an owner `trusted` accepts.
pub fn owner_trusted(h: &impl AsRawHandle, trusted: &dyn Fn(&str) -> bool) -> bool {
    let (mut owner, mut sd) = (null_mut(), null_mut());
    // SAFETY: h is open; owner points into sd, which is ours to free.
    unsafe {
        let err = GetSecurityInfo(
            h.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        );
        if err != 0 {
            return false;
        }
        let sid = if owner.is_null() { None } else { sid_to_string(owner).ok() };
        LocalFree(sd);
        sid.is_some_and(|sid| trusted(&sid))
    }
}

/// Opens `name` in the folder `dir` (a held handle), never following a reparse
/// point: a junction or symbolic link is opened as itself. `sd` is the access
/// a new file gets.
pub fn open_rel(
    dir: &impl AsRawHandle,
    name: &str,
    access: u32,
    share: FILE_SHARE_MODE,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
    sd: Option<&SecurityDescriptor>,
) -> Result<OwnedHandle, NtError> {
    let mut w: Vec<u16> = name.encode_utf16().collect();
    let bytes = match u16::try_from(2 * w.len()) {
        Ok(n) if !w.contains(&0) => n,
        _ => return Err(NtError(STATUS_OBJECT_NAME_INVALID)),
    };
    let us = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: w.as_mut_ptr() };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &us,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: sd.map_or(null(), |sd| sd.as_ptr() as *const _),
        SecurityQualityOfService: null(),
    };
    let mut h: HANDLE = null_mut();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: everything oa points at outlives the call.
    NtError::check(unsafe {
        NtCreateFile(
            &mut h,
            access | SYNCHRONIZE,
            &oa,
            &mut iosb,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            null(),
            0,
        )
    })?;
    // SAFETY: a new handle nobody else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

/// [`Error::Unsafe`] unless the open file `h` is a plain file with one name
/// and a trusted owner.
pub fn check_plain_file(
    h: &impl AsRawHandle,
    name: &str,
    trusted: &dyn Fn(&str) -> bool,
) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let info = file_information(h)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
        || info.nNumberOfLinks != 1
        || !owner_trusted(h, trusted)
    {
        return Err(Error::Unsafe(name.to_string()));
    }
    Ok(info)
}

/// Renames the open file `f` (opened with DELETE access) to `name` in the
/// folder `dir` (relative to its handle, so the path is not looked up again),
/// replacing a file of that name; a reparse point of that name is replaced as
/// itself, not followed. It calls NtSetInformationFile: kernel32's
/// SetFileInformationByHandle would take a bare name as relative to the
/// current directory.
pub fn rename_into(f: &impl AsRawHandle, dir: &impl AsRawHandle, name: &str) -> io::Result<()> {
    let w: Vec<u16> = name.encode_utf16().collect();
    if w.contains(&0) || w.len() > 255 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad file name"));
    }
    let len = (offset_of!(FILE_RENAME_INFORMATION, FileName) + 2 * w.len()).max(size_of::<FILE_RENAME_INFORMATION>());
    let mut buf = vec![0u64; len.div_ceil(8)]; // aligned like the structure
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: buf has room for the structure with the whole name.
    unsafe {
        (*info).Anonymous.ReplaceIfExists = true;
        (*info).RootDirectory = dir.as_raw_handle();
        (*info).FileNameLength = 2 * w.len() as u32;
        std::ptr::copy_nonoverlapping(w.as_ptr(), (&raw mut (*info).FileName).cast(), w.len());
        NtError::check(NtSetInformationFile(
            f.as_raw_handle(),
            &mut iosb,
            info.cast(),
            len as u32,
            FileRenameInformation,
        ))?;
    }
    Ok(())
}

/// Deletes the open file `h` (opened with DELETE access) when it is closed.
pub fn mark_delete(h: &impl AsRawHandle) -> Result<(), NtError> {
    let info = FILE_DISPOSITION_INFORMATION { DeleteFile: true };
    let len = size_of::<FILE_DISPOSITION_INFORMATION>() as u32;
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: info is the structure that goes with the class.
    NtError::check(unsafe {
        NtSetInformationFile(h.as_raw_handle(), &mut iosb, (&raw const info).cast(), len, FileDispositionInformation)
    })
}

/// Deletes `name` in the held folder `dir`, a link as itself.
pub fn remove_rel(dir: &impl AsRawHandle, name: &str) -> Result<(), NtError> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    mark_delete(&open_rel(dir, name, DELETE | FILE_READ_ATTRIBUTES, share, FILE_OPEN, 0, None)?)
}

/// The data folder held open and checked.
pub(super) struct StoreDir(OwnedHandle);

impl StoreDir {
    pub fn open(dir: &Path, sddl: &str, create: bool, trusted: &dyn Fn(&str) -> bool) -> Result<StoreDir> {
        open_trusted_dir(dir, sddl, create, trusted).map(StoreDir)
    }

    /// An I/O error of kind `NotFound` if `name` is not there, and
    /// [`Error::Unsafe`] if it is a link or has the wrong owner.
    pub fn read_file(&self, name: &str, trusted: &dyn Fn(&str) -> bool) -> Result<Vec<u8>> {
        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let h =
            open_rel(&self.0, name, access, share, FILE_OPEN, FILE_NON_DIRECTORY_FILE, None).map_err(|e| {
                match e.0 {
                    STATUS_OBJECT_NAME_NOT_FOUND => {
                        Error::Io(io::Error::new(io::ErrorKind::NotFound, format!("{name}: {e}")))
                    }
                    STATUS_FILE_IS_A_DIRECTORY => Error::Unsafe(name.to_string()),
                    _ => e.into(),
                }
            })?;
        let info = check_plain_file(&h, name, trusted)?;
        let size = u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow);
        if size > MAX_FILE_SIZE {
            return Err(Error::Invalid(format!("{name} is too large")));
        }
        let mut buf = vec![0; size as usize];
        File::from(h).read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Replaces `name` with `data`: a temp file made with `sddl`, flushed, then
    /// renamed over `name`.
    pub fn write_file(&self, name: &str, data: &[u8], sddl: &str) -> Result<()> {
        let sd = SecurityDescriptor::parse(sddl)?;
        let tmp = format!("{name}.{:016x}.tmp", rand::random::<u64>());
        let access = FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | DELETE;
        let mut f = File::from(open_rel(&self.0, &tmp, access, 0, FILE_CREATE, FILE_NON_DIRECTORY_FILE, Some(&sd))?);
        let done = f.write_all(data).and_then(|()| f.sync_all()).and_then(|()| rename_into(&f, &self.0, name));
        if done.is_err() {
            let _ = mark_delete(&f);
        }
        Ok(done?)
    }

    /// Deletes `name`; not there is not an error.
    pub fn remove(&self, name: &str) -> Result<()> {
        match remove_rel(&self.0, name) {
            Err(NtError(STATUS_OBJECT_NAME_NOT_FOUND)) => Ok(()),
            r => Ok(r?),
        }
    }
}

#[cfg(test)]
#[path = "win_tests.rs"]
pub(crate) mod tests;
