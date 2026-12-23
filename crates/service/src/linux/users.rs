//! The accounts of the PC's users.
//!
//! /etc/passwd and /etc/group are read directly (the program is linked
//! statically, so the C library's lookups don't know more); accounts from a
//! directory service come from `getent`, which asks everything the PC is set up
//! to ask.

use std::{
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Where programs that only root can change lie.
pub(super) const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Bounds `getent`: a directory service may be out of reach.
const GETENT_WAIT: Duration = Duration::from_secs(5);
/// The most `getent` output looked at.
const MAX_OUTPUT: u64 = 64 << 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Passwd {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

/// The first account with ID `uid` in the format of /etc/passwd.
pub(super) fn parse_passwd(text: &str, uid: u32) -> Option<Passwd> {
    text.lines().find_map(|line| {
        let f: Vec<_> = line.split(':').collect();
        let &[name, _, id, gid, _, home, shell] = &f[..] else { return None };
        if name.is_empty() || id.parse() != Ok(uid) {
            return None;
        }
        Some(Passwd { name: name.into(), uid, gid: gid.parse().ok()?, home: home.into(), shell: shell.into() })
    })
}

/// The groups `name` is a member of, in the format of /etc/group.
pub(super) fn parse_groups(text: &str, name: &str) -> Vec<u32> {
    let member = |line: &str| {
        let f: Vec<_> = line.split(':').collect();
        let &[_, _, gid, members] = &f[..] else { return None };
        members.split(',').any(|m| m == name).then(|| gid.parse().ok()).flatten()
    };
    text.lines().filter_map(member).collect()
}

fn read(file: &str) -> String {
    std::fs::read(file).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

pub(super) fn account(uid: u32) -> Option<Passwd> {
    parse_passwd(&read("/etc/passwd"), uid).or_else(|| parse_passwd(&getent(uid)?, uid))
}

/// All groups of `user`, the primary one first.
pub(super) fn groups(user: &Passwd) -> Vec<u32> {
    let mut all = parse_groups(&read("/etc/group"), &user.name);
    all.retain(|g| *g != user.gid);
    all.insert(0, user.gid);
    all
}

fn getent(uid: u32) -> Option<String> {
    let mut child = Command::new("/usr/bin/getent")
        .args(["passwd", &uid.to_string()])
        .env_clear()
        .env("PATH", SAFE_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let end = Instant::now() + GETENT_WAIT;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut out = vec![];
    child.stdout.take()?.take(MAX_OUTPUT).read_to_end(&mut out).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}
