//! Running scripts, in PowerShell on Windows and in bash on Linux: with the
//! rights of this process, without a window, with a time limit and a cap on
//! the output. Everything a script starts is ended when it ends, except for
//! daemons on a Linux PC without systemd (see `linux.rs`).

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use nh_core::{proto::Shell, CancellationToken};
use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    task::JoinHandle,
    time::{timeout, Instant},
};

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
mod scratch;

#[cfg(not(windows))]
pub use linux::BashExecutor;
#[cfg(not(windows))]
use linux::Job;

/// Runs the scripts of this PC, which are in [`Shell::HERE`].
#[cfg(windows)]
pub type ScriptExecutor = PowerShellExecutor;
/// Runs the scripts of this PC, which are in [`Shell::HERE`].
#[cfg(not(windows))]
pub type ScriptExecutor = BashExecutor;

/// How long the output of a script that has ended may stay open, on Linux:
/// what another process holds on to (a service that was handed it, say) must
/// not keep the answer waiting. On Windows it is always closed with the job.
const OUTPUT_GRACE: Duration = if cfg!(windows) { Duration::MAX } else { Duration::from_secs(3) };

/// The outcome of running a script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    /// -1 if it was ended from outside.
    pub exit_code: i64,
    /// Output was left out because it was over the cap.
    pub truncated: bool,
    pub timed_out: bool,
    pub duration: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// The cancellation token ended the run.
    #[error("run stopped")]
    Stopped,
    #[error("{0}: {1}")]
    Io(&'static str, io::Error),
}

/// Runs scripts.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Runs `script`. A non-zero exit code is not an error. When `timeout`
    /// passes, the script and every process it started are ended and the
    /// result has `timed_out` set; when `cancel` is cancelled first, or the
    /// future is dropped, they are ended too.
    async fn run(&self, cancel: &CancellationToken, script: &str, timeout: Duration) -> Result<ExecResult, ExecError>;

    /// [`Executor::run`] for a script that was found to only read, and that
    /// nobody was asked about.
    async fn run_read_only(
        &self,
        cancel: &CancellationToken,
        script: &str,
        timeout: Duration,
    ) -> Result<ExecResult, ExecError> {
        self.run(cancel, script, timeout).await
    }
}

/// Runs before every script: no progress records (they would reach stderr as
/// CLIXML) and UTF-8 output whatever the system code page. Text piped to
/// programs is UTF-8 without a byte order mark, which they would read as part
/// of their input.
const SCRIPT_PREFIX: &str = "$ProgressPreference='SilentlyContinue';[Console]::OutputEncoding=[Text.Encoding]::UTF8;$OutputEncoding=New-Object Text.UTF8Encoding $false;";

/// The arguments every PowerShell run starts with.
const PS_ARGS: [&str; 4] = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"];

/// The -Command every script runs with, whatever its length: after
/// [`SCRIPT_PREFIX`] it reads the script from stdin as base64 of its UTF-8
/// bytes (so no quoting or code page can change it) and dot-sources it like a
/// script file. The script never touches the disk, where an unelevated process
/// could swap it before the elevated PowerShell reads it. Stdin is at its end
/// afterwards, so a script that reads stdin sees end of input.
fn run_command() -> String {
    format!("{SCRIPT_PREFIX}.([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([Console]::In.ReadToEnd()))))")
}

/// A -Command argument that runs `script` after [`SCRIPT_PREFIX`]. The script
/// travels as base64 of UTF-8, so no quoting can change it, and is dot-sourced
/// like a script file. Not -EncodedCommand: with it, Windows PowerShell writes
/// errors to stderr as CLIXML whatever -OutputFormat says. It is for short
/// scripts of the helper's own; scripts to run go through stdin.
pub(crate) fn ps_command(script: &str) -> String {
    format!(
        "{SCRIPT_PREFIX}.([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'))))",
        STANDARD.encode(script)
    )
}

/// Runs scripts with Windows PowerShell.
pub struct PowerShellExecutor {
    max_output: usize,
    /// Another PowerShell, for tests.
    pub(crate) exe: Option<PathBuf>,
}

impl PowerShellExecutor {
    /// Stdout and stderr are each cut to `max_output` bytes (1 MiB if 0).
    pub fn new(max_output: usize) -> PowerShellExecutor {
        PowerShellExecutor { max_output: if max_output == 0 { 1 << 20 } else { max_output }, exe: None }
    }
}

#[async_trait]
impl Executor for PowerShellExecutor {
    async fn run(&self, cancel: &CancellationToken, script: &str, timeout: Duration) -> Result<ExecResult, ExecError> {
        let p = Program::powershell(self.exe.clone(), run_command(), STANDARD.encode(script).into_bytes())?;
        p.run(cancel, timeout, self.max_output).await
    }
}

/// Windows PowerShell's full path, so that PATH cannot replace it.
#[cfg(windows)]
fn powershell_path() -> io::Result<PathBuf> {
    Ok(crate::host::system_directory()?.join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

#[cfg(not(windows))]
fn powershell_path() -> io::Result<PathBuf> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "scripts run on Windows only"))
}

/// A program to run to its end.
pub(crate) struct Program {
    /// Which shell it is, for errors.
    pub shell: Shell,
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    /// Whether it gets this process's environment.
    pub inherit_env: bool,
    /// Set on top of that, replacing a variable of the same name (whatever its
    /// case, on Windows).
    pub env: Vec<(&'static str, OsString)>,
    /// The folder it starts in; this process's if `None`.
    pub dir: Option<PathBuf>,
    /// The null device if `None`.
    pub stdin: Option<Vec<u8>>,
    /// On Linux: daemons it has started stay when it ends by itself.
    pub keep_daemons: bool,
}

impl Program {
    /// PowerShell (`exe`, or Windows PowerShell) running `command`.
    pub fn powershell(exe: Option<PathBuf>, command: String, stdin: Vec<u8>) -> Result<Program, ExecError> {
        let exe = exe.map_or_else(powershell_path, Ok).map_err(|e| ExecError::Io("find PowerShell", e))?;
        let args = PS_ARGS.into_iter().chain(["-Command", &command]).map(OsString::from).collect();
        Ok(Program {
            shell: Shell::PowerShell,
            exe,
            args,
            inherit_env: true,
            env: vec![],
            dir: None,
            stdin: Some(stdin),
            keep_daemons: false,
        })
    }

    /// What failed to start, for an error.
    fn starting(shell: Shell) -> &'static str {
        match shell {
            Shell::Bash => "start bash",
            _ => "start PowerShell",
        }
    }

    /// Runs the program in a [`Job`] that is closed, ending every process in
    /// it, when the program ends, the time is up, `cancel` is cancelled or this
    /// future is dropped. Each output stream is cut to `max_output` bytes.
    pub async fn run(
        self,
        cancel: &CancellationToken,
        limit: Duration,
        max_output: usize,
    ) -> Result<ExecResult, ExecError> {
        if cancel.is_cancelled() {
            return Err(ExecError::Stopped);
        }
        // Starting a process can take a while (virus scanners look at it).
        let shell = self.shell;
        let started = tokio::task::spawn_blocking(move || self.start()).await;
        let (job, mut process, start) =
            started.map_err(|e| ExecError::Io(Program::starting(shell), io::Error::other(e)))??;

        let child = process.child();
        // The program's exit is told apart from the end of its output:
        // processes it started may hold the pipes open until the job is closed.
        let stdout = Reader::new(child.stdout.take(), max_output);
        let stderr = Reader::new(child.stderr.take(), max_output);

        let status = tokio::select! {
            biased;
            s = timeout(limit, child.wait()) => Some(s),
            _ = cancel.cancelled() => None,
        };
        let ended = !matches!(status, Some(Ok(_)));
        drop(job);
        let status = match status {
            Some(Ok(s)) => s,
            _ => child.wait().await,
        };
        let duration = start.elapsed();
        let (stdout, stderr) = (stdout.finish().await, stderr.finish().await);
        if ended && cancel.is_cancelled() {
            return Err(ExecError::Stopped);
        }
        let status = status.map_err(|e| ExecError::Io("wait for the script", e))?;
        Ok(ExecResult {
            stdout: stdout.0,
            stderr: stderr.0,
            exit_code: if ended { -1 } else { exit_code(status) },
            truncated: stdout.1 || stderr.1,
            timed_out: ended,
            duration,
        })
    }

    fn start(self) -> Result<(Job, Process, Instant), ExecError> {
        let job = Job::new().map_err(|e| ExecError::Io("create job object", e))?;
        let starting = Program::starting(self.shell);
        let mut cmd = Command::new(self.exe);
        if !self.inherit_env {
            cmd.env_clear();
        }
        cmd.args(self.args).envs(self.env);
        if let Some(dir) = self.dir {
            cmd.current_dir(dir);
        }
        cmd.stdin(if self.stdin.is_some() { Stdio::piped() } else { Stdio::null() });
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Elsewhere the job's end must not be cut short.
        cmd.kill_on_drop(cfg!(windows));
        job.prepare(&mut cmd, self.keep_daemons);
        let start = Instant::now();
        let mut process = Process(Some(cmd.spawn().map_err(|e| ExecError::Io(starting, e))?));
        let child = process.child();
        if let Some(job) = job.adopt(child).map_err(|e| ExecError::Io("run the script in its job", e))? {
            if let (Some(mut pipe), Some(data)) = (child.stdin.take(), self.stdin) {
                tokio::spawn(async move {
                    // Fails if the program exits without reading it.
                    let _ = pipe.write_all(&data).await;
                    let _ = pipe.shutdown().await;
                });
            }
            return Ok((job, process, start));
        }
        Err(ExecError::Io(starting, io::Error::other("it has no process ID")))
    }
}

/// The exit code as Windows has it, unsigned; -1 if there is none.
fn exit_code(s: std::process::ExitStatus) -> i64 {
    let code = s.code();
    if cfg!(windows) {
        code.map_or(-1, |c| i64::from(c as u32))
    } else {
        code.map_or(-1, i64::from)
    }
}

/// A program that was started. On Linux it is waited for even if this is
/// dropped first, so that no zombie is left of it.
struct Process(Option<Child>);

impl Process {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("there until it is dropped")
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let (Some(mut child), Ok(rt)) = (self.0.take(), tokio::runtime::Handle::try_current()) else { return };
        if cfg!(not(windows)) && child.id().is_some() {
            rt.spawn(async move { child.wait().await });
        }
    }
}

/// Reads one output stream in the background.
struct Reader {
    task: JoinHandle<()>,
    read: Arc<Mutex<Capped>>,
}

impl Reader {
    fn new(r: Option<impl AsyncRead + Unpin + Send + 'static>, max: usize) -> Reader {
        let read = Arc::new(Mutex::new(Capped { max, ..Default::default() }));
        let to = read.clone();
        let task = tokio::spawn(async move {
            if let Some(r) = r {
                read_capped(r, &to).await;
            }
        });
        Reader { task, read }
    }

    /// What was read up to the stream's end, or in [`OUTPUT_GRACE`], and
    /// whether anything was left out.
    async fn finish(mut self) -> (String, bool) {
        let _ = timeout(OUTPUT_GRACE, &mut self.task).await;
        std::mem::take(&mut *self.read.lock().unwrap_or_else(|e| e.into_inner())).text()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The start of an output stream.
#[derive(Default)]
struct Capped {
    /// The most bytes to keep.
    max: usize,
    out: Vec<u8>,
    truncated: bool,
}

impl Capped {
    fn add(&mut self, data: &[u8]) {
        let keep = data.len().min(self.max - self.out.len());
        self.out.extend_from_slice(&data[..keep]);
        self.truncated |= keep < data.len();
    }

    /// The text, cut back to a whole UTF-8 character, and whether anything was
    /// left out.
    fn text(mut self) -> (String, bool) {
        if self.truncated {
            trim_partial_char(&mut self.out);
        }
        (String::from_utf8_lossy(&self.out).into_owned(), self.truncated)
    }
}

/// Reads `r` to its end into `to`.
async fn read_capped(mut r: impl AsyncRead + Unpin, to: &Mutex<Capped>) {
    let mut buf = vec![0; 32 << 10];
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        to.lock().unwrap_or_else(|e| e.into_inner()).add(&buf[..n]);
    }
}

/// Drops an incomplete UTF-8 sequence at the end of `b`.
fn trim_partial_char(b: &mut Vec<u8>) {
    let tail = b.len().saturating_sub(4);
    for i in (tail..b.len()).rev() {
        if b[i] & 0xC0 != 0x80 {
            // The last character starts here.
            if std::str::from_utf8(&b[i..]).is_err_and(|e| e.error_len().is_none()) {
                b.truncate(i);
            }
            return;
        }
    }
}

/// A job object that ends its processes when it is dropped.
#[cfg(windows)]
struct Job(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Job {
    fn new() -> io::Result<Job> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: no security attributes and no name; the handle is checked and owned.
        let job = unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(h)
        };
        // SAFETY: plain data, all zero is valid.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the pointer and size describe `info`.
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Job(job))
    }

    /// No window, and suspended until it is in the job, so that it cannot
    /// start a process outside it.
    fn prepare(&self, cmd: &mut Command, _keep_daemons: bool) {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }

    /// Puts the suspended process in the job and starts its thread. On an
    /// error the caller's `child` is killed as it is dropped.
    fn adopt(self, child: &Child) -> io::Result<Option<Job>> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        let (Some(process), Some(pid)) = (child.raw_handle(), child.id()) else { return Ok(None) };
        // SAFETY: both handles are open for the whole call.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        resume_process(pid)?;
        Ok(Some(self))
    }
}

/// Resumes the threads of the suspended process `pid` (a new process has just
/// one).
#[cfg(windows)]
fn resume_process(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
            },
            Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
        },
    };
    // SAFETY: the handle is checked and owned.
    let snap = unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(h)
    };
    // SAFETY: plain data, all zero is valid.
    let mut te: THREADENTRY32 = unsafe { std::mem::zeroed() };
    te.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0;
    // SAFETY: `te` has its size set and outlives the calls.
    let mut more = unsafe { Thread32First(snap.as_raw_handle(), &mut te) };
    while more != 0 {
        if te.th32OwnerProcessID == pid {
            // SAFETY: the handle is checked and owned.
            let thread = unsafe {
                let h = OpenThread(THREAD_SUSPEND_RESUME, 0, te.th32ThreadID);
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                OwnedHandle::from_raw_handle(h)
            };
            // SAFETY: the thread handle is open.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed += 1;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snap.as_raw_handle(), &mut te) };
    }
    if resumed == 0 {
        return Err(io::Error::other("no thread found"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::powershell;

    /// A program made of this test binary (see [`child`]), which stands in for
    /// PowerShell.
    fn program(what: &'static str, stdin: Option<&[u8]>) -> Program {
        let args = ["--exact", "exec::tests::child", "--nocapture", "--quiet"].map(OsString::from).into();
        Program {
            shell: Shell::PowerShell,
            exe: std::env::current_exe().unwrap(),
            args,
            inherit_env: true,
            env: vec![(CHILD, what.into())],
            dir: None,
            stdin: stdin.map(Vec::from),
            keep_daemons: false,
        }
    }

    const CHILD: &str = "NH_TEST_CHILD";
    const SECOND: Duration = Duration::from_secs(1);

    /// What [`program`] runs: nothing in a normal test run.
    #[test]
    fn child() {
        use std::io::{Read, Write};
        let Ok(what) = std::env::var(CHILD) else { return };
        let (mut out, mut err) = (io::stdout(), io::stderr());
        match &*what {
            "echo" => {
                let mut s = String::new();
                io::stdin().read_to_string(&mut s).unwrap();
                write!(out, "<{s}>").unwrap();
                write!(err, "[ä]").unwrap();
                std::process::exit(7);
            }
            "ignore stdin" => std::process::exit(0),
            "env" => write!(
                out,
                "<{}>",
                std::env::vars()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("nh_test_var"))
                    .map(|(_, v)| v)
                    .collect::<String>()
            )
            .unwrap(),
            "flood" => {
                out.write_all("ä".repeat(3 << 20).as_bytes()).unwrap();
                err.write_all(&[b'x'; 100]).unwrap();
            }
            // Starts a process that holds the pipes open, says which, and
            // waits ("tree") or exits.
            "tree" | "orphan" => {
                let args = ["--exact", "exec::tests::child", "--nocapture"];
                #[allow(clippy::zombie_processes)] // the job is to end it
                let c = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(args)
                    .env(CHILD, "sleep")
                    .spawn()
                    .unwrap();
                write!(out, "<pid={}>", c.id()).unwrap();
                out.flush().unwrap();
                if what == "tree" {
                    std::thread::sleep(60 * SECOND);
                }
            }
            "sleep" => std::thread::sleep(60 * SECOND),
            _ => unreachable!(),
        }
        std::process::exit(0);
    }

    /// The part of the child's output that is its own, not the test runner's.
    fn own(s: &str) -> &str {
        s.split_once('<').and_then(|(_, s)| s.rsplit_once('>')).map_or(s, |(s, _)| s)
    }

    async fn assert_child_ended(out: &str) {
        let pid: u32 = own(out).strip_prefix("pid=").unwrap_or_else(|| panic!("{out:?}")).parse().unwrap();
        for _ in 0..100 {
            if !running(pid) {
                return;
            }
            tokio::time::sleep(SECOND / 50).await;
        }
        panic!("process {pid} is still running");
    }

    #[cfg(unix)]
    fn running(pid: u32) -> bool {
        // One that nobody has waited for yet has ended too.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| !s.rsplit(')').next().unwrap_or_default().trim_start().starts_with('Z'))
    }

    #[cfg(windows)]
    fn running(pid: u32) -> bool {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: the handle is checked and owned, `code` the place for the result.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let h = OwnedHandle::from_raw_handle(h);
            let mut code = 0;
            GetExitCodeProcess(h.as_raw_handle(), &mut code) != 0 && code == 259
        }
    }

    #[tokio::test]
    async fn pipes_and_exit_code() {
        let go = CancellationToken::new();
        let r = program("echo", Some("größe".as_bytes())).run(&go, 30 * SECOND, 1 << 20).await.unwrap();
        assert_eq!((own(&r.stdout), r.exit_code, r.timed_out, r.truncated), ("größe", 7, false, false));
        assert!(r.stderr.contains("[ä]") && r.duration > Duration::ZERO);
        // No stdin: at its end at once. One that is not read holds nothing up.
        let r = program("echo", None).run(&go, 30 * SECOND, 1 << 20).await.unwrap();
        assert_eq!(own(&r.stdout), "");
        let r = program("ignore stdin", Some(&vec![b'x'; 8 << 20])).run(&go, 30 * SECOND, 1 << 20).await.unwrap();
        assert_eq!((r.exit_code, r.timed_out), (0, false));

        let mut p = program("env", None);
        p.env.push(("NH_TEST_VAR", "ours".into()));
        assert_eq!(own(&p.run(&go, 30 * SECOND, 1 << 20).await.unwrap().stdout), "ours");

        let p = Program { exe: "/no/such/program".into(), ..program("echo", None) };
        assert!(p.run(&go, SECOND, 100).await.unwrap_err().to_string().starts_with("start PowerShell: "));
    }

    #[tokio::test]
    async fn output_is_capped() {
        let r = program("flood", None).run(&CancellationToken::new(), 30 * SECOND, 100_000).await.unwrap();
        assert!(r.truncated && r.exit_code == 0 && !r.stdout.contains('\u{fffd}'));
        assert!((99_999..=100_000).contains(&r.stdout.len()), "{}", r.stdout.len());
        assert!(r.stderr.contains(&"x".repeat(100)));
    }

    async fn read(data: &[u8], max: usize) -> (String, bool) {
        let to = Mutex::new(Capped { max, ..Default::default() });
        read_capped(data, &to).await;
        to.into_inner().unwrap().text()
    }

    #[tokio::test]
    async fn read_capped_at_characters() {
        for (data, max, want) in
            [("abc", 3, "abc"), ("abcd", 3, "abc"), ("xää", 4, "xä"), ("x😀", 4, "x"), ("x😀y", 5, "x😀"), ("ä", 0, "")]
        {
            let (got, cut) = read(data.as_bytes(), max).await;
            assert_eq!((&*got, cut), (want, data.len() > max));
        }
        // What is no UTF-8 at all is replaced, not dropped.
        assert_eq!(read(&b"a\xffb"[..], 10).await.0, "a\u{fffd}b");
        assert_eq!(read(&b"a\xff\xff\xff"[..], 3).await.0, "a\u{fffd}\u{fffd}");
    }

    #[tokio::test]
    async fn everything_started_is_ended() {
        let go = CancellationToken::new();
        // The program is done; what it left behind ends and holds nothing up.
        let start = Instant::now();
        let r = program("orphan", None).run(&go, 50 * SECOND, 1 << 20).await.unwrap();
        assert!(!r.timed_out && r.exit_code == 0 && start.elapsed() < 40 * SECOND);
        assert_child_ended(&r.stdout).await;

        let r = program("tree", None).run(&go, 8 * SECOND, 1 << 20).await.unwrap();
        assert!(r.timed_out && r.exit_code == -1 && start.elapsed() < 50 * SECOND, "{r:?}");
        assert_child_ended(&r.stdout).await;
    }

    #[tokio::test]
    async fn stopping() {
        let start = Instant::now();
        let go = CancellationToken::new();
        let (r, ()) = tokio::join!(program("tree", None).run(&go, 50 * SECOND, 1 << 20), async {
            tokio::time::sleep(2 * SECOND).await;
            go.cancel();
        });
        assert!(matches!(r, Err(ExecError::Stopped)) && start.elapsed() < 40 * SECOND);
        assert!(matches!(program("sleep", None).run(&go, SECOND, 100).await, Err(ExecError::Stopped)));
    }

    // --- With a real PowerShell, if there is one ---

    #[tokio::test]
    async fn powershell_scripts() {
        let Some(p) = powershell().await else { return };
        let mut e = PowerShellExecutor::new(0);
        e.exe = p.exe;
        let go = CancellationToken::new();
        let nl = if cfg!(windows) { "\r\n" } else { "\n" };
        let umlauts = "Größe ä ö ü ß € ".repeat(400);
        // Longer than any command line.
        let padding = format!("# {}\n", "a".repeat(12_000));
        for (script, want) in [
            ("Write-Output 'Gerät für Größe'", "Gerät für Größe"),
            ("param([string]$Name = 'Welt')\nWrite-Output \"Hallo $Name\"", "Hallo Welt"),
            ("Write-Output \"[$PSCommandPath][$PSScriptRoot]\"", "[][]"),
            ("$in = [Console]::In.ReadToEnd(); Write-Output \"stdin=$($in.Length)\"", "stdin=0"),
            (&*format!("Write-Output '{umlauts}'"), &umlauts),
            ("$x = 5; function f { $x }; Write-Output (f)", "5"),
        ] {
            // A long comment changes nothing (it may follow param).
            let long = if script.starts_with("param") {
                script.replacen('\n', &format!("\n{padding}"), 1)
            } else {
                format!("{padding}{script}")
            };
            for script in [script, &long] {
                let r = e.run(&go, script, 60 * SECOND).await.unwrap();
                assert_eq!((&*r.stdout, &*r.stderr, r.exit_code), (&*format!("{want}{nl}"), "", 0));
            }
        }
        for (script, code) in [("exit 3", 3), (&*format!("{padding}exit 7"), 7)] {
            assert_eq!(e.run(&go, script, 60 * SECOND).await.unwrap().exit_code, code);
        }
        let r = e.run(&go, "Write-Error boom", 60 * SECOND).await.unwrap();
        assert!(r.stderr.contains("boom") && !r.stderr.contains("CLIXML"), "{r:?}");
        let r = e.run(&go, "Write-Output (", 60 * SECOND).await.unwrap();
        assert!(r.exit_code != 0 && !r.stderr.is_empty() && r.stdout.is_empty(), "{r:?}");
        #[cfg(windows)]
        assert_eq!(e.run(&go, r#"'hi' | findstr /n "^""#, 60 * SECOND).await.unwrap().stdout, "1:hi\r\n");
    }
}
