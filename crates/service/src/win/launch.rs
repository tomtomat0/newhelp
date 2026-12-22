//! Starting the session part in a user's session.

use super::{
    owned_handle,
    wts::{user_token, Environment},
};
use crate::{
    deps::{Launcher, Proc},
    pipe_names::{valid_pipe_name, PipeTable},
};
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use nh_core::CancellationToken;
use nh_platform::winutil::{check, wide};
use std::{
    ffi::OsString,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    ptr::null,
    sync::{Arc, Mutex},
};
use windows_sys::Win32::{
    Security::{DuplicateTokenEx, SecurityImpersonation, TokenPrimary},
    System::{
        SystemServices::MAXIMUM_ALLOWED,
        Threading::{
            CreateProcessAsUserW, TerminateProcess, WaitForSingleObject, CREATE_DEFAULT_ERROR_MODE,
            CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
        },
    },
};

/// Starts `"exe" agent --pipe NAME`, NAME being the session's pipe (no name
/// yet: it fails and the service tries again), in a session as its logged-on
/// user (not elevated: Windows gives the filtered token of an administrator) on
/// the interactive desktop, with the user's own environment, in exe's folder.
/// It needs SYSTEM.
pub struct UserLauncher {
    /// The installed helper.exe, in the program folder that only
    /// administrators can change.
    pub exe: PathBuf,
    pub names: Arc<PipeTable>,
}

/// The part's command line. A pipe name has no spaces or quotes
/// ([`valid_pipe_name`]), so it needs no quoting.
pub(super) fn part_command_line(exe: &std::path::Path, pipe: &str) -> OsString {
    let mut line = OsString::from("\"");
    line.push(exe);
    line.push("\" agent --pipe ");
    line.push(pipe);
    line
}

impl Launcher for UserLauncher {
    fn launch(&self, session: u32) -> Result<Arc<dyn Proc>> {
        let Some(pipe) = self.names.name(session).filter(|n| valid_pipe_name(session, n)) else {
            bail!("no pipe for session {session} yet");
        };
        let user = user_token(session).with_context(|| format!("user token of session {session}"))?;
        // SAFETY: user is open, h the place for the result.
        let token = owned_handle(|h| unsafe {
            DuplicateTokenEx(user.as_raw_handle(), MAXIMUM_ALLOWED, null(), SecurityImpersonation, TokenPrimary, h)
        })
        .with_context(|| format!("duplicate the token of session {session}"))?;
        let env =
            Environment::of(token.as_raw_handle()).with_context(|| format!("environment of session {session}"))?;

        let (app, mut line) = (wide(&self.exe)?, wide(part_command_line(&self.exe, &pipe))?);
        let dir = self.exe.parent().map(wide).transpose()?;
        let mut desktop = wide(r"winsta0\default")?;
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: every text is NUL-terminated and, like env, outlives the call.
        // No handles are inherited; the program is named, not looked up.
        check(unsafe {
            CreateProcessAsUserW(
                token.as_raw_handle(),
                app.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_UNICODE_ENVIRONMENT | CREATE_DEFAULT_ERROR_MODE,
                env.0,
                dir.as_ref().map_or(null(), |d| d.as_ptr()),
                &si,
                &mut pi,
            )
        })
        .with_context(|| format!("start the session part in session {session}"))?;
        // SAFETY: both are new handles that nobody else closes.
        let (process, _thread) =
            unsafe { (OwnedHandle::from_raw_handle(pi.hProcess), OwnedHandle::from_raw_handle(pi.hThread)) };
        Ok(UserProc::watch(process)?)
    }
}

/// A started session part.
pub(super) struct UserProc {
    /// `None` once it has ended.
    process: Mutex<Option<OwnedHandle>>,
    ended: CancellationToken,
}

impl UserProc {
    /// Waits for the process on a thread of its own, and lets go of its handle
    /// then. If that thread can't be started, the process is ended.
    pub fn watch(process: OwnedHandle) -> std::io::Result<Arc<UserProc>> {
        let raw = process.as_raw_handle() as usize;
        let p = Arc::new(UserProc { process: Mutex::new(Some(process)), ended: CancellationToken::new() });
        let watched = p.clone();
        let thread = std::thread::Builder::new().name("session part".into()).spawn(move || {
            // SAFETY: only this thread lets go of the handle, below.
            unsafe { WaitForSingleObject(raw as _, INFINITE) };
            watched.process.lock().unwrap_or_else(|e| e.into_inner()).take();
            watched.ended.cancel();
        });
        if let Err(e) = thread {
            p.kill();
            return Err(e);
        }
        Ok(p)
    }
}

#[async_trait]
impl Proc for UserProc {
    async fn wait(&self) {
        self.ended.cancelled().await;
    }

    fn kill(&self) {
        if let Some(process) = &*self.process.lock().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: process is open. It fails if the process is ending
            // already.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        }
    }
}
