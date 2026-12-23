//! Bash scripts, and ending everything one has started.
//!
//! A process group or session is not enough for that: a daemon leaves both.
//! Between this process and the program sits a small supervising process,
//! made by a second fork, that is the reaper of all their orphans
//! (PR_SET_CHILD_SUBREAPER): whatever the program starts, however it detaches
//! itself, stays below it. When the program has ended, or this process says so
//! or is gone (a pipe tells), it kills all that is left below it, waits for it
//! and passes the exit status on. This process itself is no subreaper: its
//! other children keep their own ways, and it could not tell their orphans
//! from a script's. A cgroup would need root, cgroup v2 and systemd's consent.
//!
//! What a script asks another service to start (systemctl, at) is not its
//! own and stays, as on Windows. A script with root's rights could end the
//! supervisor; bash itself then ends too.

use super::{scratch::Scratch, ExecError, ExecResult, Executor, Program};
use crate::host;
use async_trait::async_trait;
use nh_core::{proto::Shell, CancellationToken};
use std::{
    ffi::OsString,
    io,
    mem::zeroed,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    ptr::null_mut,
    time::Duration,
};
use tokio::process::{Child, Command};

/// The shell every script runs with.
const BASH: &str = "/bin/bash";

/// What bash runs: it reads the whole script from stdin, which is at its end
/// afterwards, and evaluates it. The script never touches the disk and is not
/// among the arguments, which every user can see.
const RUN_COMMAND: &str = r#"__nh=$(</dev/stdin) && eval "unset -v __nh; $__nh""#;

/// Runs scripts with bash: in /, with a clean environment ([`host::clean_env`])
/// and without start-up files.
pub struct BashExecutor {
    max_output: usize,
}

impl BashExecutor {
    /// Stdout and stderr are each cut to `max_output` bytes (1 MiB if 0).
    pub fn new(max_output: usize) -> BashExecutor {
        BashExecutor { max_output: if max_output == 0 { 1 << 20 } else { max_output } }
    }

    /// Runs `script` with `more` in its environment.
    async fn run_with(
        &self,
        cancel: &CancellationToken,
        script: &str,
        timeout: Duration,
        more: Option<(&'static str, OsString)>,
    ) -> Result<ExecResult, ExecError> {
        let error = |kind, text: &str| Err(ExecError::Io("start bash", io::Error::new(kind, text)));
        if script.contains('\0') {
            // Bash would leave it out: not the script that was approved.
            return error(io::ErrorKind::InvalidInput, "the script contains a NUL character");
        }
        if !Path::new(BASH).exists() {
            return error(io::ErrorKind::NotFound, "/bin/bash is not on this PC; it has to be installed first");
        }
        let env = tokio::task::spawn_blocking(|| host::clean_env(&host::own_account())).await;
        let mut env = env.map_err(|e| ExecError::Io("start bash", io::Error::other(e)))?;
        env.extend(more);
        let p = Program {
            shell: Shell::Bash,
            exe: BASH.into(),
            args: ["--noprofile", "--norc", "-c", RUN_COMMAND, "bash"].map(OsString::from).into(),
            inherit_env: false,
            env,
            dir: Some(PathBuf::from("/")),
            stdin: Some(script.into()),
        };
        p.run(cancel, timeout, self.max_output).await
    }
}

#[async_trait]
impl Executor for BashExecutor {
    async fn run(&self, cancel: &CancellationToken, script: &str, timeout: Duration) -> Result<ExecResult, ExecError> {
        self.run_with(cancel, script, timeout, None).await
    }

    /// Its temporary files have a folder of their own, see [`Scratch`].
    async fn run_read_only(
        &self,
        cancel: &CancellationToken,
        script: &str,
        timeout: Duration,
    ) -> Result<ExecResult, ExecError> {
        let scratch = Scratch::new();
        tokio::select! {
            r = self.run_with(cancel, script, timeout, Some(("TMPDIR", scratch.path()))) => r,
            () = scratch.full() => {
                let text = "it wrote too many temporary files; let it sort less at a time";
                Err(ExecError::Io("the script was stopped", io::Error::other(text)))
            }
        }
    }
}

/// Holds the supervising process: when this is dropped (or this process ends),
/// everything below it is killed.
pub(super) struct Job {
    /// The writing end of a pipe whose end the supervisor waits for.
    _hold: OwnedFd,
    /// The supervisor's end, until it has its own copy.
    leash: Option<OwnedFd>,
}

impl Job {
    pub fn new() -> io::Result<Job> {
        let (leash, hold) = io::pipe()?;
        Ok(Job { _hold: hold.into(), leash: Some(leash.into()) })
    }

    pub fn prepare(&self, cmd: &mut Command) {
        let leash = self.leash.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        // SAFETY: after the fork `supervise` makes system calls only.
        unsafe { cmd.pre_exec(move || supervise(leash)) };
    }

    pub fn adopt(mut self, child: &Child) -> io::Result<Option<Job>> {
        self.leash = None;
        Ok(child.id().is_some().then_some(self))
    }
}

/// How long the supervisor tries to end what is left: something it may not
/// kill (a program with more rights than it) must not hold it for ever.
const END_LIMIT_SECS: i64 = 5;

/// Turns the process that was forked to run the program into the supervisor
/// and returns in a new child of it, which goes on to run the program.
///
/// Like everything it calls, it runs between fork and exec in a copy of a
/// process with threads, so it must not allocate, lock or panic.
fn supervise(leash: RawFd) -> io::Result<()> {
    // SAFETY: system calls whose pointers are to local variables.
    unsafe {
        // No handler of the parent's may run in the supervisor.
        let (mut all, mut none) = (zeroed(), zeroed());
        libc::sigfillset(&mut all);
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &all, null_mut());
        for signal in 1..32 {
            libc::signal(signal, libc::SIG_DFL);
        }
        libc::setsid(); // away from the terminal and its signals
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        match libc::fork() {
            -1 => Err(io::Error::last_os_error()),
            0 => {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
                libc::setsid();
                libc::umask(0o022);
                libc::sigprocmask(libc::SIG_SETMASK, &none, null_mut());
                Ok(())
            }
            program => watch(program, leash),
        }
    }
}

/// The supervisor: waits for `program`, reaping whatever else ends, kills what
/// is left and exits with the program's status.
///
/// # Safety
/// Only for a process just forked that has all signals blocked.
unsafe fn watch(program: libc::pid_t, leash: RawFd) -> ! {
    libc::prctl(libc::PR_SET_NAME, c"newhelp-run".as_ptr(), 0, 0, 0);
    // The program's pipes among them, whose ends others wait for.
    close_all_but(leash);
    let mut chld = zeroed();
    libc::sigemptyset(&mut chld);
    libc::sigaddset(&mut chld, libc::SIGCHLD);
    let children = libc::signalfd(-1, &chld, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);

    let mut result = None;
    loop {
        let mut status = 0;
        match libc::waitpid(-1, &mut status, libc::WNOHANG) {
            pid if pid == program => {
                result = Some(status);
                break;
            }
            pid if pid > 0 => continue,
            _ => {}
        }
        let event = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut events = [event(leash), event(children)];
        // Without a signalfd it looks for ended children now and then.
        let wait = if children < 0 { 50 } else { -1 };
        libc::poll(events.as_mut_ptr(), 2, wait);
        if events[0].revents != 0 {
            break;
        }
        let mut info = [0u8; size_of::<libc::signalfd_siginfo>()];
        while children >= 0 && libc::read(children, info.as_mut_ptr().cast(), info.len()) > 0 {}
    }

    end_children();
    match result {
        Some(status) if libc::WIFEXITED(status) => libc::_exit(libc::WEXITSTATUS(status)),
        // It was ended from outside, and so is this.
        _ => {
            libc::kill(libc::getpid(), libc::SIGKILL);
            libc::_exit(1)
        }
    }
}

/// Kills the children of this process and, as they become its own, theirs,
/// until there are none.
///
/// # Safety
/// As for [`watch`].
unsafe fn end_children() {
    let now = || {
        let mut t: libc::timespec = zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        t.tv_sec
    };
    let start = now();
    loop {
        loop {
            match libc::waitpid(-1, null_mut(), libc::WNOHANG) {
                -1 => return, // no children
                0 => break,
                _ => {}
            }
        }
        kill_children();
        if now() - start > END_LIMIT_SECS {
            return;
        }
        let pause = libc::timespec { tv_sec: 0, tv_nsec: 1_000_000 };
        libc::nanosleep(&pause, null_mut());
    }
}

/// Kills every process whose parent this one is, according to /proc.
///
/// # Safety
/// As for [`watch`].
unsafe fn kill_children() {
    let own = libc::getpid();
    let proc = libc::open(c"/proc".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC);
    if proc < 0 {
        return;
    }
    #[repr(align(8))]
    struct Entries([u8; 4096]);
    let mut buf = Entries([0; 4096]);
    loop {
        let n = libc::syscall(libc::SYS_getdents64, proc, buf.0.as_mut_ptr(), buf.0.len());
        let Ok(n @ 1..) = usize::try_from(n) else { break };
        let mut entries = buf.0.get(..n).unwrap_or_default();
        // Each: inode (8 bytes), offset (8), length (2), type (1), name, NUL.
        while let Some(&[low, high]) = entries.get(16..18) {
            let (entry, rest) = entries.split_at(entries.len().min(usize::from(u16::from_ne_bytes([low, high]))));
            if entry.is_empty() {
                break;
            }
            entries = rest;
            let name = entry.get(19..).unwrap_or_default();
            let Some(pid) = number(name) else { continue };
            if parent(proc, name) == Some(own) {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
    libc::close(proc);
}

/// The number at the start of `b`, up to a NUL or a space.
fn number(b: &[u8]) -> Option<libc::pid_t> {
    let mut n: libc::pid_t = 0;
    for (i, c) in b.iter().enumerate() {
        match c {
            b'0'..=b'9' => n = n.checked_mul(10)?.checked_add(libc::pid_t::from(c - b'0'))?,
            0 | b' ' if i > 0 => return Some(n),
            _ => return None,
        }
    }
    None
}

/// The parent of the process whose folder in `proc` is `name`, a string of
/// digits that ends with a NUL.
///
/// # Safety
/// As for [`watch`].
unsafe fn parent(proc: RawFd, name: &[u8]) -> Option<libc::pid_t> {
    let mut path = [0u8; 32];
    let digits = name.iter().position(|b| *b == 0)?;
    let file = b"/stat\0";
    path.get_mut(..digits)?.copy_from_slice(&name[..digits]);
    path.get_mut(digits..digits + file.len())?.copy_from_slice(file);
    let f = libc::openat(proc, path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
    if f < 0 {
        return None;
    }
    let mut stat = [0u8; 512];
    let n = libc::read(f, stat.as_mut_ptr().cast(), stat.len());
    libc::close(f);
    // "1 (name) S 2 …": the name may contain anything, the rest no ")".
    let stat = stat.get(..usize::try_from(n).ok()?)?;
    let end = stat.iter().rposition(|b| *b == b')')?;
    number(stat.get(end + 4..)?)
}

/// Closes every file descriptor but `keep`.
///
/// # Safety
/// As for [`watch`].
unsafe fn close_all_but(keep: RawFd) {
    let close = |from: RawFd, to: libc::c_uint| {
        // Of Linux 5.9; what it did not close is closed one by one.
        if libc::syscall(libc::SYS_close_range, from, to, 0) != 0 {
            let mut limit: libc::rlimit = zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
            let end = limit.rlim_cur.min(1 << 16).min(u64::from(to) + 1);
            for fd in from..RawFd::try_from(end).unwrap_or(1024) {
                libc::close(fd);
            }
        }
    };
    if keep > 0 {
        close(0, keep as libc::c_uint - 1);
    }
    close(keep + 1, libc::c_uint::MAX);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Instant};

    const SECOND: Duration = Duration::from_secs(1);

    async fn run(script: &str) -> ExecResult {
        BashExecutor::new(0).run(&CancellationToken::new(), script, 60 * SECOND).await.unwrap()
    }

    /// The processes that have `mark` among their arguments and are not over.
    fn marked(mark: &str) -> Vec<String> {
        let list = fs::read_dir("/proc").unwrap().flatten();
        list.filter_map(|p| {
            let args = fs::read(p.path().join("cmdline")).ok()?;
            let args = String::from_utf8_lossy(&args).replace('\0', " ");
            (args.contains(mark) && args.starts_with("sleep")).then_some(args)
        })
        .collect()
    }

    /// A script that starts processes in every way it can think of, all with
    /// `mark` among their arguments, and then says "ready".
    fn escape(mark: &str) -> String {
        format!(
            "sleep 300.{mark} &
             setsid sleep 301.{mark} &
             setsid --fork sleep 302.{mark}
             (setsid bash -c 'sleep 303.{mark} & sleep 304.{mark} & disown -a' >/dev/null 2>&1 </dev/null &)
             nohup setsid setsid bash -c '(trap \"\" TERM HUP INT; exec sleep 305.{mark}) &' >/dev/null 2>&1
             sleep 0.3
             echo ready\n"
        )
    }

    /// The children of this process that are over and not waited for.
    fn zombies() -> usize {
        let own = std::process::id().to_string();
        let list = fs::read_dir("/proc").unwrap().flatten();
        list.filter(|p| {
            let stat = fs::read_to_string(p.path().join("stat")).unwrap_or_default();
            let mut fields = stat.rsplit(") ").next().unwrap_or_default().split(' ');
            fields.next() == Some("Z") && fields.next() == Some(&own)
        })
        .count()
    }

    async fn soon(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < 10 * SECOND, "{what}");
            tokio::time::sleep(SECOND / 50).await;
        }
    }

    #[tokio::test]
    async fn scripts() {
        for (script, stdout, stderr, code) in [
            ("echo 'Größe ß €'", "Größe ß €\n", "", 0),
            ("exit 3", "", "", 3),
            ("echo a; false", "a\n", "", 1),
            ("printf '%s|' \"$0\" $# \"$-\" \"${__nh-unset}\"", "bash|0|hBc|unset|", "", 0),
            ("read -r x; echo \"rc=$? [$x]\"; cat", "rc=1 []\n", "", 0),
            ("f() { echo \"$1\"; }\nf 'a  b'\ncat <<X\n$(f c)\nX\n", "a  b\nc\n", "", 0),
            ("# only this", "", "", 0),
            ("", "", "", 0),
            ("pwd; umask", "/\n0022\n", "", 0),
            ("x='a\\b\n\nc'; echo \"$x\"", "a\\b\n\nc\n", "", 0),
            ("shopt -q login_shell; echo $?; echo ${BASH_ENV-no} ${ENV-no}", "1\nno no\n", "", 0),
            ("exec 5<&0; exit 9", "", "", 9),
            ("kill -9 $$", "", "", -1),
        ] {
            let r = run(script).await;
            assert_eq!((&*r.stdout, &*r.stderr, r.exit_code), (stdout, stderr, code), "{script}");
        }
        let r = run("echo a\n\nnosuchcommand\necho b").await;
        assert_eq!((&*r.stdout, r.exit_code), ("a\nb\n", 0));
        assert!(r.stderr.contains("line 3") && r.stderr.contains("nosuchcommand"), "{}", r.stderr);
        // Nothing of a script with a syntax error in its first command runs.
        let r = run("if true; then echo a").await;
        assert!(r.stdout.is_empty() && r.exit_code != 0 && r.stderr.contains("syntax error"), "{r:?}");
        let long = format!("#{}\necho end", "x".repeat(3 << 20));
        assert_eq!(run(&long).await.stdout, "end\n");
        let no = BashExecutor::new(0).run(&CancellationToken::new(), "echo a\0b", SECOND).await;
        assert!(no.unwrap_err().to_string().contains("NUL"));
    }

    #[tokio::test]
    async fn environment() {
        std::env::set_var("NH_TEST_LEAK", "secret");
        let account = host::own_account();
        let r = run("env -0 | sort -z | tr '\\0' '\\n'").await;
        let names: Vec<&str> = r.stdout.lines().filter_map(|l| Some(l.split_once('=')?.0)).collect();
        let known = [
            "HOME",
            "LANG",
            "LOGNAME",
            "OLDPWD",
            "PATH",
            "PWD",
            "SHELL",
            "SHLVL",
            "TERM",
            "USER",
            "XDG_RUNTIME_DIR",
            "_",
        ];
        assert!(names.iter().all(|n| known.contains(n)), "{names:?}");
        assert!(r.stdout.contains(&format!("HOME={}\n", account.home.display())), "{r:?}");
        assert!(r.stdout.contains(&format!("PATH={}\n", host::PATH)));
        // No file of this process's reaches a script.
        let r = run("ls /proc/self/fd | wc -l; grep -E 'SigIgn|SigBlk' /proc/self/status").await;
        let lines: Vec<&str> = r.stdout.lines().collect();
        assert_eq!(lines[0], "4", "{r:?}");
        assert!(lines[1..].iter().all(|l| l.ends_with("\t0000000000000000")), "{r:?}");
    }

    #[tokio::test]
    async fn everything_started_is_ended() {
        let mark = format!("1{}", std::process::id());
        let r = run(&escape(&mark)).await;
        assert_eq!((&*r.stdout, r.exit_code, r.timed_out), ("ready\n", 0, false), "{r:?}");
        assert!(r.duration < 20 * SECOND, "{r:?}");
        assert_eq!(marked(&mark), Vec::<String>::new());

        // When it takes too long.
        let mark = format!("2{}", std::process::id());
        let script = escape(&mark) + "sleep 60";
        let r = BashExecutor::new(0).run(&CancellationToken::new(), &script, 2 * SECOND).await.unwrap();
        assert_eq!((&*r.stdout, r.exit_code, r.timed_out), ("ready\n", -1, true), "{r:?}");
        assert_eq!(marked(&mark), Vec::<String>::new());
        soon("a zombie is left", || zombies() == 0).await;
    }

    #[tokio::test]
    async fn stopped_or_dropped() {
        for (n, how) in ["cancelled", "dropped"].into_iter().enumerate() {
            let mark = format!("{}{}", n + 3, std::process::id());
            let script = escape(&mark) + "sleep 60";
            let go = CancellationToken::new();
            let run = async { BashExecutor::new(0).run(&go, &script, 60 * SECOND).await };
            let started = async {
                soon("it does not start", || marked(&mark).len() >= 6).await;
                if how == "cancelled" {
                    go.cancel();
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                r = run => assert!(matches!(r, Err(ExecError::Stopped)), "{r:?}"),
                () = started => {}
            }
            soon(how, || marked(&mark).is_empty()).await;
            soon("a zombie is left", || zombies() == 0).await;
        }
    }

    /// This process's other children are its own.
    #[tokio::test]
    async fn other_children_are_left_alone() {
        let mut other = std::process::Command::new("sleep").arg("300").spawn().unwrap();
        assert_eq!(run("sleep 0.1 & echo a").await.stdout, "a\n");
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn process_numbers() {
        assert_eq!(number(b"123\0x"), Some(123));
        assert_eq!(number(b"7 "), Some(7));
        for bad in [&b"self\0"[..], b"", b"\0", b"12", b"12a\0", b"99999999999\0", b"-1\0"] {
            assert_eq!(number(bad), None, "{bad:?}");
        }
    }
}
