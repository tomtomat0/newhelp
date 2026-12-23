//! The screen on Linux: X11's root window, or a picture the desktop makes
//! (xdg-desktop-portal) under Wayland, where no program can read the screen.
//!
//! Both need the rights of the user whose desktop it is. With root's rights
//! this program therefore runs itself as that user, `capture`, for each
//! picture ([`capture_role`]).

use super::{scale, NoDesktop, MAX_SIDE};
use crate::host;
use anyhow::{anyhow, bail, Context};
use image::RgbImage;
use std::{
    io::{Read, Write},
    path::Path,
    process::Stdio,
    sync::mpsc,
    thread,
    time::Duration,
};

mod portal;
mod x11;

/// How long the X server may take.
const X11_LIMIT: Duration = Duration::from_secs(20);
/// How long the desktop may take, which may ask the person.
const PORTAL_LIMIT: Duration = Duration::from_secs(60);
/// How long the copy of this program that makes the picture may take: longer
/// than what it waits for.
const ROLE_LIMIT: Duration = Duration::from_secs(75);
/// The most bytes that copy sends: its first line and a picture.
const MAX_ROLE_OUTPUT: u64 = 4096 + 3 * (MAX_SIDE as u64) * (MAX_SIDE as u64);

fn no_desktop(why: impl Into<String>) -> anyhow::Error {
    NoDesktop(why.into()).into()
}

/// Whether an environment variable is there and not empty.
fn has(var: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| !v.is_empty())
}

/// Takes a picture of the whole desktop (every monitor) of the user who sits at
/// the PC. It fails, rather than returning a black picture, when the desktop
/// can't be read (for example while it is locked). The desktop may ask the user
/// first; this waits for the answer for a while.
pub fn capture() -> anyhow::Result<RgbImage> {
    match host::desktop_user() {
        Some(user) => capture_as(&user),
        None => capture_own(),
    }
}

/// The picture of the desktop this process belongs to.
fn capture_own() -> anyhow::Result<RgbImage> {
    let wayland = has("WAYLAND_DISPLAY") || std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland");
    if !wayland && !has("DISPLAY") {
        bail!(no_desktop("there is no desktop here (neither X11 nor Wayland)"));
    }
    let img = match wayland {
        true => portal::capture(PORTAL_LIMIT)?,
        false => {
            // A server that does not answer has no other limit.
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || tx.send(x11::capture()));
            // Its lock screen is a picture like any other.
            if portal::is_locked() {
                bail!(no_desktop("the screen is locked"));
            }
            rx.recv_timeout(X11_LIMIT).map_err(|_| no_desktop("the desktop does not answer"))??
        }
    };
    if img.as_raw().iter().all(|b| *b == 0) {
        bail!(no_desktop("the screen is black (locked or switched off)"));
    }
    Ok(img)
}

/// This program, also if its file was deleted, moved or replaced since it was
/// started, as a download may be.
const THIS_PROGRAM: &str = "/proc/self/exe";

/// Runs this program as `user` to have the picture.
fn capture_as(user: &host::DesktopUser) -> anyhow::Result<RgbImage> {
    // As it sets the user, it is looked up in the new process, which is still
    // this program.
    let mut cmd = host::as_user(user, Path::new(THIS_PROGRAM));
    cmd.arg("capture").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().context("start the program as the signed-in user")?;
    let out = child.stdout.take().context("its output is missing")?;
    let read = thread::spawn(move || {
        let mut data = Vec::new();
        out.take(MAX_ROLE_OUTPUT).read_to_end(&mut data).map(|_| data)
    });
    let ended = host::wait(&mut child, ROLE_LIMIT);
    let data = read.join().map_err(|_| anyhow!("its output could not be read"))??;
    match decode(&data) {
        Err(_) if data.is_empty() && !ended => bail!(no_desktop("the desktop does not answer")),
        r => r?,
    }
}

/// The copy of this program that [`capture`] runs: writes the picture, or why
/// there is none, to stdout and returns the exit code.
pub fn capture_role() -> i32 {
    let out = encode(capture_own().map(|img| scale(img, MAX_SIDE)));
    let written = std::io::stdout().write_all(&out).and_then(|()| std::io::stdout().flush());
    i32::from(written.is_err())
}

/// A line with the picture's size, then its pixels; or one with the error.
fn encode(picture: anyhow::Result<RgbImage>) -> Vec<u8> {
    match picture {
        Ok(img) => {
            let mut out = format!("picture {} {}\n", img.width(), img.height()).into_bytes();
            out.extend_from_slice(img.as_raw());
            out
        }
        Err(e) => {
            let kind = if e.is::<NoDesktop>() { "no-desktop" } else { "error" };
            let why: String = format!("{e:#}").replace(char::is_control, " ").chars().take(500).collect();
            format!("{kind} {why}\n").into_bytes()
        }
    }
}

/// What [`encode`] made. It comes from a process with the user's rights, so it
/// is checked; the inner result is that process's own.
fn decode(data: &[u8]) -> anyhow::Result<anyhow::Result<RgbImage>> {
    let strange = || anyhow!("the program run as the signed-in user gave no picture");
    let end = data.iter().take(4096).position(|b| *b == b'\n').ok_or_else(strange)?;
    let line = std::str::from_utf8(&data[..end])?;
    let (kind, rest) = line.split_once(' ').ok_or_else(strange)?;
    match kind {
        "no-desktop" => Ok(Err(no_desktop(rest))),
        "error" => Ok(Err(anyhow!("{rest}"))),
        "picture" => {
            let (w, h) = rest.split_once(' ').ok_or_else(strange)?;
            let (w, h): (u32, u32) = (w.parse()?, h.parse()?);
            let pixels = &data[end + 1..];
            let sides = 1..=MAX_SIDE;
            if !sides.contains(&w) || !sides.contains(&h) || pixels.len() as u64 != 3 * u64::from(w) * u64::from(h) {
                return Err(strange());
            }
            Ok(Ok(RgbImage::from_raw(w, h, pixels.to_vec()).ok_or_else(strange)?))
        }
        _ => Err(strange()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    /// What [`role_without_its_file`] runs: a copy of these tests whose file is
    /// gone.
    #[test]
    fn child() {
        const CHILD: &str = "NH_TEST_FILE_GONE";
        let Some(file) = std::env::var_os(CHILD) else { return };
        std::fs::remove_file(file).unwrap();
        let user = host::own_account();
        let mut cmd = host::as_user(&user, Path::new(THIS_PROGRAM));
        let out = cmd.args(["--list", "--exact", "no such test"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        print!("<it ran>");
    }

    #[test]
    fn role_without_its_file() {
        if !host::is_elevated() {
            return eprintln!("skipped: only root can start a program as a user");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("helper");
        std::fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        let mut cmd = std::process::Command::new(&file);
        cmd.args(["--exact", "screen::linux::tests::child", "--nocapture"]).env("NH_TEST_FILE_GONE", &file);
        let out = cmd.output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("<it ran>"), "{out:?}");
    }

    #[test]
    fn pictures_between_processes() {
        let img = RgbImage::from_fn(5, 3, |x, y| Rgb([x as u8, y as u8, 10]));
        assert_eq!(decode(&encode(Ok(img.clone()))).unwrap().unwrap(), img);
        let e = decode(&encode(Err(no_desktop("it is\nlocked")))).unwrap().unwrap_err();
        assert!(e.is::<NoDesktop>() && e.to_string() == "it is locked");
        let e = decode(&encode(Err(anyhow!("inner").context("outer")))).unwrap().unwrap_err();
        assert!(!e.is::<NoDesktop>() && e.to_string() == "outer: inner");

        for bad in [
            &b""[..],
            b"\n",
            b"picture\n",
            b"picture 1 1\n",
            b"picture 1 1\nab",
            b"picture 1 1\nabcd",
            b"picture 0 5\n",
            b"picture 4000000000 4000000000\nabc",
            b"picture 1569 1\nabc",
            b"picture -1 -1\nabc",
            b"no newline",
            b"\xff\xff 1\n",
            b"other 1\n",
        ] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
    }
}
