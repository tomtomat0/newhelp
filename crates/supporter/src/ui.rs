//! How the human supporter is asked and shown what happens: in windows, or
//! on Linux without a desktop on the terminal.

use crate::{
    approval::{Approval, Approver, PermanentRequest},
    manager::Manager,
    windows_ui,
};
use nh_core::{proto::Mode, CancellationToken};
use std::sync::Arc;

/// Asks the human supporter at this PC.
pub struct DialogApprover;

#[async_trait::async_trait]
impl Approver for DialogApprover {
    async fn choose_mode(&self) -> anyhow::Result<Mode> {
        #[cfg(not(windows))]
        if !windows_ui::available() {
            let q = "NewHelp: Start this session in Supervised mode? Yes = Supervised (recommended), No = Auto [Y/n] ";
            return Ok(if terminal::ask(q.into(), true).await? { Mode::Supervised } else { Mode::Auto });
        }
        windows_ui::choose_mode().await
    }
    async fn approve(&self, a: &Approval) -> anyhow::Result<bool> {
        #[cfg(not(windows))]
        if !windows_ui::available() {
            return terminal::ask(format!("NewHelp: {} [y/N] ", crate::approval::approval_text(a)), false).await;
        }
        windows_ui::approve(a).await
    }
    async fn confirm_permanent(&self, r: &PermanentRequest) -> anyhow::Result<bool> {
        #[cfg(not(windows))]
        if !windows_ui::available() {
            return terminal::ask(format!("NewHelp: {} [y/N] ", crate::approval::permanent_text(r)), false).await;
        }
        windows_ui::confirm_permanent(r).await
    }
}

/// Shows the live feed window until `stop` is cancelled; where there are no
/// windows it returns at once.
pub async fn run_feed_window(m: Arc<Manager>, stop: CancellationToken) -> anyhow::Result<()> {
    if !windows_ui::available() {
        return Ok(());
    }
    windows_ui::run_feed_window(m, stop).await
}

/// On the terminal itself (/dev/tty), so it works even when stdin and stdout
/// carry the MCP protocol.
#[cfg(not(windows))]
mod terminal {
    use crate::approval::CannotAsk;
    use rustix::{
        event::{poll, PollFd, PollFlags, Timespec},
        io::Errno,
        process::getpgrp,
        termios::{tcflush, tcgetattr, tcgetpgrp, LocalModes, QueueSelector},
    };
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Write},
        sync::Mutex,
    };
    use tokio::sync::oneshot;

    /// One question at a time.
    static TERMINAL: Mutex<()> = Mutex::new(());

    /// How often a question looks whether it is still wanted.
    const LOOK: Timespec = Timespec { tv_sec: 0, tv_nsec: 100_000_000 };

    /// Asks on the terminal; [`CannotAsk`] if that can't be done. If the future
    /// is dropped, the question is taken back.
    pub async fn ask(question: String, default: bool) -> anyhow::Result<bool> {
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let _one = TERMINAL.lock();
            if !tx.is_closed() {
                let r = open().map_err(Into::into).and_then(|tty| ask_on(tty, &question, default, || tx.is_closed()));
                let _ = tx.send(r);
            }
        });
        rx.await?
    }

    /// The terminal, if a person can answer there: this program is in its
    /// foreground, and no other one, such as Claude Code, reads it key by key.
    fn open() -> Result<File, CannotAsk> {
        let cannot = |why: &str| {
            CannotAsk(format!(
                "NewHelp cannot open a window (there is no desktop, or DISPLAY is not set), and it cannot ask on the terminal either: {why}. Start Claude Code from a terminal window on the desktop of this PC"
            ))
        };
        let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").map_err(|_| cannot("there is none"))?;
        if tcgetpgrp(&tty) != Ok(getpgrp()) {
            return Err(cannot("this program runs in the background"));
        }
        if !by_line(&tty) {
            return Err(cannot("another program uses it"));
        }
        Ok(tty)
    }

    /// Whether what is typed is shown and comes line by line.
    fn by_line(tty: &File) -> bool {
        tcgetattr(tty).is_ok_and(|t| t.local_modes.contains(LocalModes::ICANON | LocalModes::ECHO))
    }

    fn ask_on(mut tty: File, question: &str, default: bool, given_up: impl Fn() -> bool) -> anyhow::Result<bool> {
        write!(tty, "\n{question}")?;
        // What was typed before the question was there is no answer to it.
        tcflush(&tty, QueueSelector::IFlush)?;
        loop {
            match poll(&mut [PollFd::new(&tty, PollFlags::IN)], Some(&LOOK)) {
                Ok(0) | Err(Errno::INTR) if given_up() => anyhow::bail!("the question was taken back"),
                Ok(0) | Err(Errno::INTR) => {}
                r => {
                    r?;
                    break;
                }
            }
        }
        if !by_line(&tty) {
            anyhow::bail!("another program has taken the terminal");
        }
        let mut line = [0; 4096];
        match tty.read(&mut line)? {
            0 => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            n => Ok(answer(&String::from_utf8_lossy(&line[..n]), default)),
        }
    }

    /// Anything that is neither yes nor no counts as the safe default.
    fn answer(line: &str, default: bool) -> bool {
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default,
        }
    }

    #[test]
    fn answers() {
        for (line, default, want) in [
            ("y\n", false, true),
            (" YES ", false, true),
            ("n", true, false),
            ("No\r\n", true, false),
            ("", true, true),
            ("sure", false, false),
        ] {
            assert_eq!(answer(line, default), want, "{line:?}");
        }
    }

    /// What was typed before the question was there does not answer it, and
    /// neither does what another program is meant to read.
    #[test]
    fn questions_on_a_terminal() {
        use rustix::{
            pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags},
            termios::{tcsetattr, OptionalActions},
        };
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, time::Duration};

        let flags = || OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let mut person = File::from(openpt(flags()).unwrap());
        grantpt(&person).unwrap();
        unlockpt(&person).unwrap();
        let name = ptsname(&person, vec![]).unwrap();
        let no_ctty = rustix::fs::OFlags::NOCTTY.bits() as i32;
        let open = || {
            use std::os::unix::fs::OpenOptionsExt;
            let mut o = OpenOptions::new();
            o.read(true).write(true).custom_flags(no_ctty);
            o.open(OsStr::from_bytes(name.to_bytes())).unwrap()
        };
        let tty = open();
        let seen = |person: &mut File, text: &str| {
            let (mut all, mut b) = (String::new(), [0; 256]);
            while !all.contains(text) {
                let n = person.read(&mut b).unwrap();
                all.push_str(&String::from_utf8_lossy(&b[..n]));
            }
        };
        let ask = |given_up: fn() -> bool| {
            let tty = open();
            std::thread::spawn(move || ask_on(tty, "Do it? ", false, given_up))
        };

        person.write_all(b"y\n").unwrap();
        seen(&mut person, "y"); // the terminal has it
        let r = ask(|| false);
        seen(&mut person, "Do it? ");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!r.is_finished(), "answered by what came before it");
        person.write_all(b"y\n").unwrap();
        assert!(r.join().unwrap().unwrap());

        assert!(ask(|| true).join().unwrap().is_err(), "taken back");
        seen(&mut person, "Do it? ");

        assert!(by_line(&tty));
        let r = ask(|| false);
        seen(&mut person, "Do it? ");
        std::thread::sleep(Duration::from_millis(300));
        let mut mode = tcgetattr(&tty).unwrap();
        mode.make_raw();
        tcsetattr(&tty, OptionalActions::Now, &mode).unwrap();
        assert!(!by_line(&tty));
        person.write_all(b"y").unwrap();
        assert!(r.join().unwrap().is_err(), "a key for the other program");
    }
}
