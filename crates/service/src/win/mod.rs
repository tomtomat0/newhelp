//! The Windows parts: the session pipes, the logged-on users, starting the
//! session part, and the service under the service control manager.

mod launch;
mod pipe;
mod registry;
mod scm;
mod svc;
#[cfg(test)]
mod tests;
mod wts;

pub use launch::UserLauncher;
pub use pipe::{dial_pipe, pipe_sddl};
pub use registry::RegistryPipes;
pub use scm::service_pid;
pub use svc::{is_windows_service, run_service};
pub use wts::WtsSessions;

use std::{io, ptr::null_mut};
use windows_sys::Win32::System::{RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcessId};

/// The Windows session of a process.
fn process_session(pid: u32) -> io::Result<u32> {
    let mut id = 0;
    // SAFETY: id is the place for the result.
    nh_platform::winutil::check(unsafe { ProcessIdToSessionId(pid, &mut id) })?;
    Ok(id)
}

/// The Windows session this process runs in.
pub fn own_session() -> io::Result<u32> {
    // SAFETY: it only returns a number.
    process_session(unsafe { GetCurrentProcessId() })
}

/// Fills a buffer of UTF-16 units: `get` gets the buffer and its length, and
/// leaves the length of the text (without NUL) there.
fn wide_result(size: u32, get: impl FnOnce(*mut u16, *mut u32) -> windows_sys::core::BOOL) -> io::Result<String> {
    let (mut buf, mut n) = (vec![0u16; size as usize], size);
    nh_platform::winutil::check(get(buf.as_mut_ptr(), &mut n))?;
    Ok(String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]))
}

/// A handle a call returned through `get`, owned.
fn owned_handle(
    get: impl FnOnce(*mut windows_sys::Win32::Foundation::HANDLE) -> windows_sys::core::BOOL,
) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    let mut h = null_mut();
    nh_platform::winutil::check(get(&mut h))?;
    // SAFETY: the call succeeded, so h is a new handle nobody else closes.
    Ok(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(h) })
}
