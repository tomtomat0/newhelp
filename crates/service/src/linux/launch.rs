//! Starting the session part in a user's session.
//!
//! The part runs as the user and with nothing more than they have: their
//! groups, no capabilities, no files or keys of the service, a session and
//! priority of its own. How to reach their desktop (the display, the session
//! bus) is only known to the programs that run on it, so it is read from the
//! environment of one of them. That decides nothing but the environment of
//! the part, which is theirs anyway.

use super::{
    logind::{Logind, Session, Snapshot},
    session_of_cgroup,
    users::{self, Passwd, SAFE_PATH},
};
use crate::{
    deps::{Launcher, Proc},
    linux::valid_pipe_name,
    pipe_names::PipeTable,
};
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use nh_core::CancellationToken;
use rustix::{
    fs::{Mode, OFlags},
    process::{Gid, Pid, Signal, Uid, WaitId, WaitIdOptions},
    thread::{CapabilitySet, CapabilitySets},
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

/// Starts `exe agent --pipe NAME`, NAME being the session's socket (no name
/// yet: it fails and the service tries again), as the session's user on their
/// desktop. While there is no desktop yet (the session has just begun) it fails
/// too. It needs root.
pub struct UserLauncher {
    /// The installed program, which only root can change.
    pub exe: PathBuf,
    pub names: Arc<PipeTable>,
}

/// What the part gets from a program on the desktop.
const FROM_DESKTOP: [&str; 10] = [
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_CURRENT_DESKTOP",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_MESSAGES",
];
/// The most of a program's environment that is looked at.
const MAX_ENVIRON: u64 = 1 << 20;
/// The longest value that is taken.
const MAX_VALUE: usize = 4096;

pub(super) type Vars = HashMap<&'static str, OsString>;

/// A user's program that may be on the desktop.
#[derive(Debug, Default)]
pub(super) struct Candidate {
    /// logind's name of the session it runs in, `None` if it belongs to all of
    /// the user's sessions (started by their service manager).
    pub session: Option<String>,
    pub vars: Vars,
}

/// The wanted variables in a /proc/PID/environ, and the session it names.
pub(super) fn parse_environ(environ: &[u8]) -> (Vars, Option<String>) {
    let (mut vars, mut session) = (Vars::new(), None);
    for entry in environ.split(|b| *b == 0) {
        let Some(eq) = entry.iter().position(|b| *b == b'=') else { continue };
        let (name, value) = (&entry[..eq], &entry[eq + 1..]);
        if value.is_empty() || value.len() > MAX_VALUE {
            continue;
        }
        if name == b"XDG_SESSION_ID" {
            session = String::from_utf8(value.into()).ok();
        } else if let Some(name) = FROM_DESKTOP.iter().find(|n| n.as_bytes() == name) {
            vars.entry(name).or_insert_with(|| OsString::from_vec(value.into()));
        }
    }
    (vars, session)
}

/// What to give the part of session `s`: the variables of the program that
/// knows most of its desktop. `None` if none knows a display.
///
/// A program of another session is never asked. One that belongs to all of the
/// user's sessions is only if this is their only one (`alone`), or if it names
/// the display that logind has for this session.
pub(super) fn desktop(s: &Session, alone: bool, candidates: Vec<Candidate>) -> Option<Vars> {
    let score = |c: &Candidate| {
        let display = c.vars.get("DISPLAY")?;
        let same_display = !s.display.is_empty() && *display == *s.display;
        let own = match &c.session {
            Some(id) if *id == s.id => true,
            Some(_) => return None,
            None if alone || same_display => false,
            None => return None,
        };
        let has = |name| c.vars.contains_key(name);
        // A display that is not of this PC is one forwarded by SSH.
        let local = display.as_bytes().starts_with(b":");
        let wayland = has("WAYLAND_DISPLAY") == s.wayland;
        Some((same_display, local, own, wayland, has("XAUTHORITY"), has("DBUS_SESSION_BUS_ADDRESS")))
    };
    let scored = candidates.into_iter().filter_map(|c| Some((score(&c)?, c)));
    // The first of equals: the oldest program, most likely of the desktop itself.
    let best = scored.reduce(|best, c| if c.0 > best.0 { c } else { best });
    best.map(|(_, c)| c.vars)
}

/// Whether /proc/PID/status says that a process is `uid` in every respect.
pub(super) fn runs_as(status: &str, uid: u32) -> bool {
    let ids = status.lines().find_map(|l| l.strip_prefix("Uid:"));
    ids.is_some_and(|ids| ids.split_whitespace().count() == 4 && ids.split_whitespace().all(|i| i.parse() == Ok(uid)))
}

/// The processes of user `uid`, by age (as far as their numbers tell).
fn candidates(uid: u32) -> Vec<Candidate> {
    let numbers = fs::read_dir("/proc").into_iter().flatten().flatten();
    let mut pids: Vec<u32> = numbers.filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
    pids.sort_unstable();
    let read = |pid: u32| {
        let status = fs::read(format!("/proc/{pid}/status")).ok()?;
        if !runs_as(&String::from_utf8_lossy(&status), uid) {
            return None;
        }
        let mut environ = vec![];
        File::open(format!("/proc/{pid}/environ")).ok()?.take(MAX_ENVIRON).read_to_end(&mut environ).ok()?;
        let (vars, named) = parse_environ(&environ);
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
        Some(Candidate { session: session_of_cgroup(&cgroup).or(named), vars })
    };
    pids.into_iter().filter_map(read).collect()
}

/// The part's whole environment.
fn environment(s: &Session, user: &Passwd, mut desktop: Vars) -> Vec<(&'static str, OsString)> {
    let run = format!("/run/user/{}", user.uid);
    let theirs = |path: &str| fs::symlink_metadata(path).is_ok_and(|m| m.uid() == user.uid);
    if !desktop.contains_key("XDG_RUNTIME_DIR") && theirs(&run) {
        desktop.insert("XDG_RUNTIME_DIR", run.clone().into());
    }
    let bus = format!("{run}/bus");
    if !desktop.contains_key("DBUS_SESSION_BUS_ADDRESS") && theirs(&bus) {
        desktop.insert("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}").into());
    }
    let mut env: Vec<(&str, OsString)> = vec![
        ("PATH", SAFE_PATH.into()),
        ("HOME", user.home.clone().into()),
        ("USER", user.name.clone().into()),
        ("LOGNAME", user.name.clone().into()),
        ("SHELL", user.shell.clone().into()),
        ("XDG_SESSION_ID", s.id.clone().into()),
        ("XDG_SESSION_CLASS", "user".into()),
        ("XDG_SESSION_TYPE", if s.wayland { "wayland" } else { "x11" }.into()),
    ];
    env.extend(desktop);
    env
}

/// Whether `s` is the only graphical session of its user.
fn alone(all: &Snapshot, s: &Session) -> bool {
    all.values().filter(|o| o.uid == s.uid).count() == 1
}

impl Launcher for UserLauncher {
    fn launch(&self, session: u32) -> Result<Arc<dyn Proc>> {
        let Some(pipe) = self.names.name(session).filter(|n| valid_pipe_name(session, n)) else {
            bail!("no socket for session {session} yet");
        };
        let logind = Logind::get();
        let Some((s, alone)) = logind.with(|all| all.get(&session).map(|s| (s.clone(), alone(all, s)))).flatten()
        else {
            bail!("nobody is logged on in session {session}");
        };
        let user = logind.account(s.uid).with_context(|| format!("no account of user {}", s.uid))?;
        let Some(desktop) = desktop(&s, alone, candidates(s.uid)) else {
            bail!("session {session} has no display yet");
        };
        let mut part = Command::new(&self.exe);
        part.args(["agent", "--pipe", &pipe]).env_clear().envs(environment(&s, &user, desktop));
        as_user(&mut part, &user)?;
        let child = part.spawn().with_context(|| format!("start the session part in session {session}"))?;
        Ok(UserProc::watch(child)?)
    }
}

/// Makes `command` run as `user` with nothing left of this process's rights.
pub(super) fn as_user(command: &mut Command, user: &Passwd) -> Result<()> {
    if [user.uid, user.gid].contains(&u32::MAX) {
        bail!("{} has no valid user or group number", user.name);
    }
    let (uid, gid) = (Uid::from_raw(user.uid), Gid::from_raw(user.gid));
    let groups: Vec<_> = users::groups(user).into_iter().filter(|g| *g != u32::MAX).map(Gid::from_raw).collect();
    command.current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: drop_rights only makes system calls and allocates nothing, so it
    // may run between fork and exec.
    unsafe { command.pre_exec(move || drop_rights(uid, gid, &groups)) };
    Ok(())
}

/// Turns the calling, freshly forked process into one of the user. It must
/// neither allocate nor lock.
fn drop_rights(uid: Uid, gid: Gid, groups: &[Gid]) -> io::Result<()> {
    rustix::process::setsid()?;
    // What the service was given for itself: the part starts as any program.
    rustix::process::setpriority_process(None, 0)?;
    // Without /proc it can't be written; it is no right.
    if let Ok(f) = rustix::fs::open(c"/proc/self/oom_score_adj", OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty()) {
        let _ = rustix::io::write(&f, b"0");
    }
    rustix::process::umask(Mode::from_raw_mode(0o077));

    // This process has one thread, so these are for all of it.
    rustix::thread::set_thread_groups(groups)?;
    rustix::thread::set_thread_res_gid(gid, gid, gid)?;
    rustix::thread::set_thread_res_uid(uid, uid, uid)?;
    if !uid.is_root() {
        let none = CapabilitySet::empty();
        rustix::thread::clear_ambient_capability_set()?;
        rustix::thread::set_capabilities(None, CapabilitySets { effective: none, permitted: none, inheritable: none })?;
        // It must not be able to go back.
        if rustix::thread::set_thread_res_uid(Uid::ROOT, Uid::ROOT, Uid::ROOT).is_ok() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    // SAFETY: keyctl takes no pointer that is not null here. It gives the
    // process a new, empty session keyring instead of the service's; a kernel
    // without keyrings has none to leave behind.
    let joined = unsafe { libc::syscall(libc::SYS_keyctl, libc::KEYCTL_JOIN_SESSION_KEYRING, 0usize, 0, 0, 0) };
    if joined < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ENOSYS) {
        return Err(io::Error::last_os_error());
    }
    close_on_exec()
}

/// Makes every file but the standard ones close when the program starts.
fn close_on_exec() -> io::Result<()> {
    // SAFETY: it takes only numbers and closes nothing now.
    if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) } == 0 {
        return Ok(());
    }
    // Linux before 5.11. No file can have a higher number than the limit, unless
    // it was lowered since, which the service does not do.
    let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile).current.unwrap_or(1 << 20);
    for fd in 3..limit.min(1 << 20) as i32 {
        // SAFETY: it takes only numbers; one that is no open file does nothing.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(())
}

/// A started session part.
pub(super) struct UserProc {
    /// `None` once it has ended.
    child: Mutex<Option<Child>>,
    ended: CancellationToken,
}

impl UserProc {
    /// Waits for the process on a thread of its own. If that thread can't be
    /// started, the process is ended.
    pub fn watch(child: Child) -> io::Result<Arc<UserProc>> {
        let pid = Pid::from_child(&child);
        let p = Arc::new(UserProc { child: Mutex::new(Some(child)), ended: CancellationToken::new() });
        let watched = p.clone();
        let thread = std::thread::Builder::new().name("session part".into()).spawn(move || {
            // Its number stays its own until it is collected, under the lock.
            let end = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
            while let Err(rustix::io::Errno::INTR) = rustix::process::waitid(WaitId::Pid(pid), end) {}
            if let Some(mut child) = watched.child().take() {
                let _ = child.wait();
            }
            watched.ended.cancel();
        });
        if let Err(e) = thread {
            p.kill();
            if let Some(mut child) = p.child().take() {
                let _ = child.wait();
            }
            return Err(e);
        }
        Ok(p)
    }

    fn child(&self) -> std::sync::MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl Proc for UserProc {
    async fn wait(&self) {
        self.ended.cancelled().await;
    }

    /// Ends it with what it has started.
    fn kill(&self) {
        if let Some(child) = &*self.child() {
            // It leads a process group of its own, except in tests.
            let pid = Pid::from_child(child);
            let _ = rustix::process::kill_process_group(pid, Signal::KILL);
            let _ = rustix::process::kill_process(pid, Signal::KILL);
        }
    }
}
