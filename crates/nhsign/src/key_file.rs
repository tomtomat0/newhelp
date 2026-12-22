//! Writing release.key so that only its owner can read it.

use std::{fs, io, io::Write, path::Path};

/// Creates `path`, which must not exist, readable by the current user only.
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = create(path)?;
    let r = f.write_all(data).and_then(|()| f.sync_all());
    drop(f);
    if r.is_err() {
        let _ = fs::remove_file(path);
    }
    r
}

#[cfg(not(windows))]
fn create(path: &Path) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// The file's access list has the current user alone (no inherited entries, no
/// SYSTEM or administrators): it is created that way, so it is never readable
/// by anyone else, not even briefly.
#[cfg(windows)]
fn create(path: &Path) -> io::Result<fs::File> {
    use nh_platform::winutil::{wide, SecurityDescriptor};
    use std::{
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL},
    };
    let sd = SecurityDescriptor::parse(&format!("D:P(A;;FA;;;{})", user_sid()?))?;
    let (sa, path) = (sd.attributes(), wide(path)?);
    // SAFETY: path is NUL-terminated; it, sa and sd live until the call returns.
    let h = unsafe { CreateFileW(path.as_ptr(), GENERIC_WRITE, 0, &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) }.into())
}

/// The current user's SID as text.
#[cfg(windows)]
pub fn user_sid() -> io::Result<String> {
    use nh_platform::winutil::{check, sid_to_string};
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = null_mut();
    // SAFETY: token is a valid place for the handle.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    // SAFETY: a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // TOKEN_USER and the SID it points at (at most 68 bytes), aligned.
    let mut buf = [0u64; 32];
    let mut n = 0;
    // SAFETY: buf has the size given. On success it holds a TOKEN_USER whose
    // SID is in buf as well.
    unsafe {
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut n,
        ))?;
        sid_to_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}
