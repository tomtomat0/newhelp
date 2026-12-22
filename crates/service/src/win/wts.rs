//! The Windows sessions and their users.
//!
//! A session counts as interactive only while it is active with a user logged
//! on: a disconnected session (fast user switching, a closed remote desktop)
//! shows its desktop nowhere, so nobody is at the PC through it, and it is
//! locked as far as the service is concerned. Its part, started while it was
//! active, keeps running (the user is still logged on and sees the tray again
//! on reconnecting); a session found disconnected at start gets its part when
//! it connects.

use super::{owned_handle, wide_result};
use crate::deps::Sessions;
use anyhow::{bail, Context, Result};
use nh_core::proto::ConsoleUser;
use nh_platform::winutil::{check, sid_to_string, wide, RegKey, Root};
use std::{
    collections::HashMap,
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::{GetTokenInformation, LookupAccountSidW, TokenUser, PSID, TOKEN_USER},
    System::{
        Environment::ExpandEnvironmentStringsW,
        Registry::KEY_QUERY_VALUE,
        RemoteDesktop::{
            WTSActive, WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
            WTSQueryUserToken, WTSSessionInfoEx, WTSINFOEXW, WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SERVER_HANDLE,
            WTS_SESSIONSTATE_UNLOCK, WTS_SESSION_INFOW,
        },
    },
};

/// What the service needs to know of a session.
pub(super) struct SessionInfo {
    pub state: WTS_CONNECTSTATE_CLASS,
    /// Also if Windows does not know: not someone at the PC.
    pub locked: bool,
    /// Empty if nobody is logged on.
    pub user: String,
}

impl SessionInfo {
    fn interactive(&self) -> bool {
        self.state == WTSActive && !self.user.is_empty()
    }
}

/// Memory that WTS allocated.
struct WtsMemory<T>(*mut T);

impl<T> Drop for WtsMemory<T> {
    fn drop(&mut self) {
        // SAFETY: allocated by WTS (or null) and freed once.
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

/// Asks about session `id` (any user may, for any session).
pub(super) fn session_info(id: u32) -> Result<SessionInfo> {
    let (mut buf, mut n) = (WtsMemory::<WTSINFOEXW>(null_mut()), 0);
    // SAFETY: buf and n are the places for the results.
    check(unsafe {
        WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, id, WTSSessionInfoEx, (&raw mut buf.0).cast(), &mut n)
    })
    .with_context(|| format!("session {id}"))?;
    if buf.0.is_null() || (n as usize) < std::mem::size_of::<WTSINFOEXW>() {
        bail!("session {id}: unexpected information of {n} bytes");
    }
    // SAFETY: buf holds a whole WTSINFOEXW; level 1 says which part of the
    // union is there.
    let info = unsafe {
        if (*buf.0).Level != 1 {
            bail!("session {id}: unexpected information of level {}", (*buf.0).Level);
        }
        (*buf.0).Data.WTSInfoExLevel1
    };
    let user = info.UserName;
    let end = user.iter().position(|c| *c == 0).unwrap_or(user.len());
    Ok(SessionInfo {
        state: info.SessionState,
        locked: info.SessionFlags != WTS_SESSIONSTATE_UNLOCK as i32,
        user: String::from_utf16_lossy(&user[..end]),
    })
}

/// The user's token of session `id`; it takes SYSTEM.
pub(super) fn user_token(id: u32) -> io::Result<OwnedHandle> {
    // SAFETY: h is the place for the result.
    owned_handle(|h| unsafe { WTSQueryUserToken(id, h) })
}

/// The PC's sessions. [`Sessions::user`] needs SYSTEM; the rest works for any
/// user.
#[derive(Default)]
pub struct WtsSessions {
    /// By SID: name and profile are looked up once.
    users: Mutex<HashMap<String, ConsoleUser>>,
}

impl Sessions for WtsSessions {
    fn interactive(&self) -> Vec<u32> {
        let (mut list, mut n) = (WtsMemory::<WTS_SESSION_INFOW>(null_mut()), 0);
        // SAFETY: list and n are the places for the results.
        let ok = unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list.0, &mut n) };
        if ok == 0 || list.0.is_null() {
            return vec![];
        }
        // SAFETY: list holds n entries.
        let all = unsafe { std::slice::from_raw_parts(list.0, n as usize) };
        let active = all.iter().filter(|s| s.State == WTSActive).map(|s| s.SessionId);
        active.filter(|id| session_info(*id).is_ok_and(|i| i.interactive())).collect()
    }

    fn console(&self) -> Option<u32> {
        // SAFETY: it only returns a number.
        let id = unsafe { WTSGetActiveConsoleSessionId() };
        // All ones: the console is being attached or detached.
        (id != u32::MAX && session_info(id).is_ok_and(|i| i.interactive())).then_some(id)
    }

    fn locked(&self, id: u32) -> bool {
        !session_info(id).is_ok_and(|i| i.state == WTSActive && !i.locked)
    }

    fn user(&self, id: u32) -> Result<ConsoleUser> {
        let what = || format!("user of session {id}");
        let token = user_token(id).with_context(what)?;
        let user = TokenOwner::of(token.as_raw_handle()).with_context(what)?;
        let sid = user.sid().with_context(what)?;
        let users = || self.users.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = users().get(&sid) {
            return Ok(u.clone());
        }
        // The account lookup may ask a domain controller: once per user.
        let u = user.console_user().with_context(what)?;
        users().insert(sid, u.clone());
        Ok(u)
    }
}

/// The user a token belongs to.
pub(super) struct TokenOwner(Vec<u64>);

impl TokenOwner {
    pub fn of(token: HANDLE) -> io::Result<TokenOwner> {
        let mut buf = vec![0u64; 32]; // a TOKEN_USER with its SID has at most 88 bytes
        let mut n = 0;
        // SAFETY: buf has the size given and is aligned.
        check(unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), 8 * buf.len() as u32, &mut n) })?;
        Ok(TokenOwner(buf))
    }

    fn psid(&self) -> PSID {
        // SAFETY: the buffer starts with a TOKEN_USER.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    pub fn sid(&self) -> io::Result<String> {
        // SAFETY: the SID lies in the buffer.
        unsafe { sid_to_string(self.psid()) }
    }

    /// `DOMAIN\name`, SID and profile folder (from the profile list, so it is
    /// right also for a user whose profile isn't loaded in this process).
    pub fn console_user(&self) -> Result<ConsoleUser> {
        let sid = self.sid()?;
        let name = self.account().unwrap_or_default();
        let profile = match profile_path(&sid) {
            Err(e) if name.is_empty() => return Err(e.context(format!("profile of {sid}"))),
            r => r.unwrap_or_default(),
        };
        Ok(ConsoleUser { name, sid, profile })
    }

    fn account(&self) -> io::Result<String> {
        let (mut domain, mut domain_len, mut kind) = ([0u16; 256], 256, 0);
        // SAFETY: the buffers have the lengths given.
        let name = wide_result(256, |buf, n| unsafe {
            LookupAccountSidW(null(), self.psid(), buf, n, domain.as_mut_ptr(), &mut domain_len, &mut kind)
        })?;
        match String::from_utf16_lossy(&domain[..domain_len as usize]) {
            d if d.is_empty() => Ok(name),
            d => Ok(format!(r"{d}\{name}")),
        }
    }
}

fn profile_path(sid: &str) -> Result<String> {
    let key = RegKey::open(
        Root::LocalMachine,
        &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"),
        KEY_QUERY_VALUE,
    )?;
    let path = key.get_string("ProfileImagePath")?;
    if path.is_empty() {
        bail!("empty");
    }
    let (source, mut buf) = (wide(&path)?, vec![0u16; 32768]);
    // SAFETY: source is NUL-terminated, buf has the length given.
    let n = unsafe { ExpandEnvironmentStringsW(source.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    match n {
        1.. if n <= buf.len() => Ok(String::from_utf16_lossy(&buf[..n - 1])), // n counts the NUL
        _ => Ok(path),
    }
}

/// An environment block for a user.
pub(super) struct Environment(pub *mut c_void);

impl Environment {
    pub fn of(token: HANDLE) -> io::Result<Environment> {
        let mut env = null_mut();
        // SAFETY: token is open, env the place for the result.
        check(unsafe { windows_sys::Win32::System::Environment::CreateEnvironmentBlock(&mut env, token, 0) })?;
        Ok(Environment(env))
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: made by CreateEnvironmentBlock and destroyed once.
        unsafe { windows_sys::Win32::System::Environment::DestroyEnvironmentBlock(self.0) };
    }
}
