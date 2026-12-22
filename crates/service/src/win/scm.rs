//! Asking the service control manager about the service.

use crate::pipe_names::PipeError;
use anyhow::{anyhow, Context};
use nh_platform::{
    install::SERVICE_NAME,
    winutil::{check, wide},
};
use std::{io, ptr::null};
use windows_sys::Win32::{
    Foundation::ERROR_SERVICE_DOES_NOT_EXIST,
    System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT,
        SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS,
    },
};

struct ScHandle(SC_HANDLE);

impl ScHandle {
    fn new(h: SC_HANDLE) -> io::Result<ScHandle> {
        match h.is_null() {
            true => Err(io::Error::last_os_error()),
            false => Ok(ScHandle(h)),
        }
    }
}

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: opened by us and closed once.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// The process ID of the running NewHelp service, for
/// [`dial_pipe`](super::dial_pipe). Any user may ask. It fails with
/// [`PipeError::NoService`] if there is no such service, and with another error
/// if it is not running.
pub fn service_pid() -> Result<u32, PipeError> {
    pid_of(SERVICE_NAME)
}

pub(super) fn pid_of(name: &str) -> Result<u32, PipeError> {
    let wide_name = wide(name).context("service name")?;
    // SAFETY: null names mean this PC and its database.
    let scm = ScHandle::new(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })
        .context("open the service manager")?;
    // SAFETY: scm is open, the name NUL-terminated.
    let service = match ScHandle::new(unsafe { OpenServiceW(scm.0, wide_name.as_ptr(), SERVICE_QUERY_STATUS) }) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => return Err(PipeError::NoService),
        r => r.with_context(|| format!("open {name}"))?,
    };
    let (mut status, mut need) = (SERVICE_STATUS_PROCESS::default(), 0);
    let size = std::mem::size_of_val(&status) as u32;
    // SAFETY: service is open, status has the size given.
    check(unsafe {
        QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, (&raw mut status).cast(), size, &mut need)
    })
    .with_context(|| format!("status of {name}"))?;
    match status.dwProcessId {
        0 => Err(anyhow!("{name} is not running").into()),
        pid => Ok(pid),
    }
}
