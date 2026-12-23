//! Small helpers for Linux: starting the system's own tools, asking about
//! processes and writing files that are never half there.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rustix::fs::{fchmod, Mode};

/// Where programs are looked for: never in the PATH of the environment, which
/// may be a user's while this process has root's rights.
pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The most a tool may write before the rest is dropped.
const MAX_OUTPUT: u64 = 4 << 20;

/// The system's tools (systemctl, firewall-cmd, …), which run without a shell,
/// with a clean environment and the usual access for the files they make, in
/// English and with a time limit.
#[derive(Clone, Debug)]
pub struct Tools {
    dirs: Vec<PathBuf>,
}

/// What a tool said.
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Default for Tools {
    fn default() -> Self {
        Self::new()
    }
}

impl Tools {
    /// The tools in [`PATH`].
    pub fn new() -> Tools {
        Tools { dirs: std::env::split_paths(PATH).collect() }
    }

    /// Only the tools in `dir`, for tests.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Tools {
        Tools { dirs: vec![dir.into()] }
    }

    /// The file of the tool `name`, `None` if the PC doesn't have it.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        self.dirs
            .iter()
            .map(|d| d.join(name))
            .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
    }

    /// Runs `name` and waits up to `timeout` for its end (then it is killed,
    /// an error). A failure exit status is not an error here.
    pub fn run<S: AsRef<OsStr>>(&self, name: &str, args: &[S], timeout: Duration) -> Result<Output> {
        let file = self.find(name).ok_or_else(|| anyhow!("{name} is not on this PC"))?;
        let mut cmd = Command::new(&file);
        cmd.args(args)
            .env_clear()
            .env("PATH", PATH)
            .env("LC_ALL", "C.UTF-8")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: umask(2) may be called between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::umask(Mode::from_raw_mode(0o022));
                Ok(())
            });
        }
        let mut child = retry_busy(|| cmd.spawn()).with_context(|| format!("start {}", file.display()))?;
        let (stdout, stderr) = (read_all(child.stdout.take()), read_all(child.stderr.take()));
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{name} did not end within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // Something the tool left running may keep its output open.
        let text = |rx: mpsc::Receiver<Vec<u8>>| {
            String::from_utf8_lossy(&rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()).into_owned()
        };
        Ok(Output { status, stdout: text(stdout), stderr: text(stderr) })
    }

    /// [`Tools::run`] where a failure exit status is an error with what the
    /// tool said; returns its standard output.
    pub fn run_ok<S: AsRef<OsStr>>(&self, name: &str, args: &[S], timeout: Duration) -> Result<String> {
        let out = self.run(name, args, timeout)?;
        if !out.status.success() {
            let said = if out.stderr.trim().is_empty() { &out.stdout } else { &out.stderr };
            bail!("{name}: {}: {}", out.status, said.split_whitespace().take(60).collect::<Vec<_>>().join(" "));
        }
        Ok(out.stdout)
    }
}

fn read_all(from: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(mut from) = from {
            let _ = from.by_ref().take(MAX_OUTPUT).read_to_end(&mut b);
            let _ = tx.send(b);
            let _ = io::copy(&mut from, &mut io::sink()); // it must not get stuck on a full pipe
        }
    });
    rx
}

/// Starts a program that may just have been written: while another thread of
/// this process is between fork and exec, its child still has the file open
/// for writing, and Linux refuses to run it.
pub fn retry_busy<T>(mut start: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 50;
    loop {
        match start() {
            Err(e) if tries > 0 && e.kind() == io::ErrorKind::ExecutableFileBusy => tries -= 1,
            r => return r,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// When the process `pid` started, in clock ticks since the PC did; `None` if
/// it does not run (any more). With the ID it tells a process from a later one
/// with the same ID.
pub fn process_started(pid: u32) -> io::Result<Option<u64>> {
    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        // ESRCH: it ended while it was read.
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(3) => return Ok(None),
        stat => stat?,
    };
    parse_stat(&stat).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("/proc/{pid}/stat")))
}

/// The start time in a /proc/PID/stat; `Some(None)` for a process that has
/// ended and only waits for its parent to notice.
fn parse_stat(stat: &[u8]) -> Option<Option<u64>> {
    // The name, in parentheses, can have anything in it.
    let end = stat.iter().rposition(|b| *b == b')')?;
    let rest = std::str::from_utf8(&stat[end + 1..]).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return Some(None);
    }
    Some(Some(fields.nth(18)?.parse().ok()?)) // the 22nd of all
}

/// Whether systemd runs this PC, as sd_booted(3) finds out.
pub fn systemd_runs() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

/// Replaces the file `path` with what `from` has, with the access `mode`: it is
/// written to a temp file beside it, which is flushed and renamed over it, so
/// `path` is always the whole old or the whole new file, also after a power
/// loss. A link at `path` is replaced, not followed.
pub fn write_file(path: &Path, from: &mut dyn Read, mode: u32) -> Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("{} is not a file", path.display());
    };
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{:016x}.tmp", rand::random::<u64>()));
    let tmp = dir.join(tmp_name);
    let mut write = || -> io::Result<()> {
        let mut to = File::options().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let done = io::copy(from, &mut to).and_then(|_| {
            to.flush()?;
            fchmod(to.as_fd(), Mode::from_raw_mode(mode))?; // whatever the umask is
            to.sync_all()
        });
        drop(to);
        done.and_then(|()| fs::rename(&tmp, path)).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    };
    write().with_context(|| format!("write {}", path.display()))?;
    sync_dir(dir);
    Ok(())
}

/// Makes a rename in `dir` last through a power loss, if the file system can.
pub fn sync_dir(dir: &Path) {
    let _ = File::open(dir).and_then(|d| d.sync_all());
}

/// Makes `dir` and what is missing above it, readable by everybody whatever
/// the umask is.
pub fn make_dirs(dir: &Path) -> Result<()> {
    if fs::metadata(dir).is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        make_dirs(parent)?;
    }
    match fs::create_dir(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e).with_context(|| format!("make {}", dir.display())),
        Err(_) => {
            ensure!(dir.is_dir(), "{} is not a folder", dir.display());
            Ok(())
        }
        Ok(()) => {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
                .with_context(|| format!("make {}", dir.display()))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    /// A tool `name` in `dir` that is this shell script.
    pub fn fake_tool(dir: &Path, name: &str, script: &str) {
        write_file(&dir.join(name), &mut format!("#!/bin/sh\n{script}\n").as_bytes(), 0o755).unwrap();
    }

    #[test]
    fn runs_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let tools = Tools::in_dir(tmp.path());
        fake_tool(tmp.path(), "tool", r#"echo "$1|$2|$PATH|$LC_ALL|$HOME"; pwd; umask; echo oh  no >&2; exit $3"#);
        let second = Duration::from_secs(20);
        let out = tools.run_ok("tool", &["a b", "$x", "0"], second).unwrap();
        assert_eq!(out, format!("a b|$x|{PATH}|C.UTF-8|\n/\n0022\n"));
        let e = tools.run_ok("tool", &["", "", "3"], second).unwrap_err();
        assert!(e.to_string().ends_with(": oh no"), "{e}");
        assert_eq!(tools.run("tool", &["", "", "3"], second).unwrap().status.code(), Some(3));
        assert!(tools.run("missing", &[""], second).unwrap_err().to_string().contains("not on this PC"));

        fake_tool(tmp.path(), "slow", "exec sleep 60");
        let start = Instant::now();
        assert!(tools.run("slow", &[""], Duration::from_millis(200)).is_err());
        assert!(start.elapsed() < Duration::from_secs(30));
        // More than a pipe holds.
        fake_tool(
            tmp.path(),
            "loud",
            "i=0; while [ $i -lt 3000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done",
        );
        assert_eq!(tools.run_ok("loud", &[""], second).unwrap().len(), 3000 * 41);
        assert!(Tools::new().find("sh").is_some());
    }

    #[test]
    fn processes() {
        let me = std::process::id();
        assert_eq!(process_started(me).unwrap(), process_started(me).unwrap());
        assert!(process_started(me).unwrap().is_some());
        assert_eq!(process_started(u32::MAX - 3).unwrap(), None);
        let stat = |name: &str, state: &str| {
            format!("7 ({name}) {state} 1 7 7 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 98765 1000 5 1844\n").into_bytes()
        };
        assert_eq!(parse_stat(&stat("a) S 1 (b", "S")), Some(Some(98765)));
        assert_eq!(parse_stat(&stat("x", "Z")), Some(None));
        assert_eq!(parse_stat(b"7 (x) S 1 2"), None);
        // One that has ended but whose parent has not looked yet.
        let mut child = Command::new("/bin/true").spawn().unwrap();
        while process_started(child.id()).unwrap().is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
        child.wait().unwrap();
    }

    #[test]
    fn files_are_replaced_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a/b");
        make_dirs(&dir).unwrap();
        make_dirs(&dir).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o755);
        let (f, other) = (dir.join("f"), tmp.path().join("other"));
        fs::write(&other, "other").unwrap();
        symlink(&other, &f).unwrap();
        write_file(&f, &mut &b"one"[..], 0o644).unwrap();
        write_file(&f, &mut &b"two"[..], 0o755).unwrap();
        assert_eq!((fs::read(&f).unwrap(), fs::read(&other).unwrap()), (b"two".to_vec(), b"other".to_vec()));
        assert_eq!(fs::symlink_metadata(&f).unwrap().permissions().mode(), 0o100755);
        assert!(write_file(&dir, &mut &b"x"[..], 0o644).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "temp files left");
        assert!(make_dirs(&other.join("x")).is_err());
    }
}
