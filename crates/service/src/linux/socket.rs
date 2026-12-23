//! The Unix socket between the service and the session part: one per session,
//! frames of [`nh_core::link::MAX_FRAME`] at most.
//!
//! The sockets lie in [`DIR`], which only root can change, so nobody can put
//! something of their own where the service or the part expects one, and the
//! name can be fixed. A socket belongs to the session's user and only they (and
//! root) may connect. The service accepts a client only if it runs as that user
//! and is the installed program ([`check_client`]); the part accepts the server
//! only if it runs as root ([`dial_pipe`]).

use crate::{
    pipe_conn::PipeConn,
    pipe_names::{PipeDirectory, PipeError, PipeNames},
    service::PART_GRACE,
};
use anyhow::{bail, Context, Result};
use nh_core::{
    transport::{DynConn, MsgConn},
    CancellationToken,
};
use nh_session::LogFn;
use std::{
    ffi::OsString,
    fs::{self, Permissions},
    io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{lchown, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    time::{sleep, Instant},
};
use tokio_util::task::TaskTracker;

/// Where the service makes the sockets.
pub(super) const DIR: &str = "/run/newhelp";
/// How long the service waits after it could not make the socket.
const RETRY: Duration = Duration::from_secs(30);
/// How often [`dial_pipe`] tries again while the socket is not there.
const DIAL_RETRY: Duration = Duration::from_millis(100);
/// How often refused clients are reported at most.
const REFUSED_EVERY: Duration = Duration::from_secs(60);
/// The most connections of one session at a time: it takes one, and one more
/// for turning off.
const MAX_CONNS: usize = 16;

fn socket_name(session: u32) -> String {
    format!("{DIR}/{session}.sock")
}

/// Whether `name` is the socket of `session`.
pub fn valid_pipe_name(session: u32, name: &str) -> bool {
    name == socket_name(session)
}

/// The sockets in [`DIR`]. A socket that is there is served, so publishing one
/// takes nothing.
#[derive(Default)]
pub struct SessionPipes(());

impl PipeDirectory for SessionPipes {
    fn new_name(&self, session: u32) -> String {
        socket_name(session)
    }

    fn publish(&self, _: u32, _: &str) -> Result<()> {
        Ok(())
    }

    fn unpublish(&self, _: u32, _: &str) -> Result<()> {
        Ok(())
    }

    /// Removes what a service that did not stop cleanly left.
    fn clear(&self) -> Result<()> {
        let sockets = match fs::read_dir(DIR) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            r => r.context(DIR)?,
        };
        for socket in sockets.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "sock")) {
            remove(&socket.path())?;
        }
        Ok(())
    }

    fn lookup(&self, session: u32) -> Result<String, PipeError> {
        let name = socket_name(session);
        match fs::symlink_metadata(&name) {
            Ok(m) if m.file_type().is_socket() => Ok(name),
            Ok(_) => Err(anyhow::anyhow!("{name} is not a socket").into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(PipeError::NoPipe),
            Err(e) => Err(anyhow::Error::new(e).context(name).into()),
        }
    }
}

/// The first session with a socket of the user `uid`.
pub(super) fn session_of_user(dir: &Path, uid: u32) -> Option<u32> {
    let theirs = |e: fs::DirEntry| {
        let name = e.file_name();
        let session = name.to_str()?.strip_suffix(".sock")?.parse().ok()?;
        e.metadata().is_ok_and(|m| m.uid() == uid && m.file_type().is_socket()).then_some(session)
    };
    fs::read_dir(dir).ok()?.flatten().filter_map(theirs).min()
}

fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Which file a program is, whatever it is called where.
type FileId = (u64, u64);

fn file_id(path: &Path) -> io::Result<FileId> {
    fs::metadata(path).map(|m| (m.dev(), m.ino()))
}

/// The installed program, which this process runs too.
pub(super) struct Program {
    pub path: PathBuf,
    /// The file this process runs. An update puts another one in its place, and
    /// parts of either may be there until the service restarts.
    pub own: FileId,
}

impl Program {
    pub fn installed() -> io::Result<Program> {
        // Replaced already: Linux then says so after the path.
        let exe = fs::read_link("/proc/self/exe")?;
        let path = exe.as_os_str().as_bytes().strip_suffix(b" (deleted)").map(|p| OsString::from_vec(p.into()));
        Ok(Program { path: path.map_or(exe, PathBuf::from), own: file_id(Path::new("/proc/self/exe"))? })
    }

    /// Fails unless process `pid` runs it. The files are compared, not their
    /// paths: a user can have a file of their own at any path, for their own
    /// processes.
    fn check(&self, pid: i32) -> Result<()> {
        let exe = PathBuf::from(format!("/proc/{pid}/exe"));
        let id = file_id(&exe).with_context(|| format!("program of process {pid}"))?;
        if id == self.own || file_id(&self.path).is_ok_and(|installed| installed == id) {
            return Ok(());
        }
        let path = fs::read_link(&exe).unwrap_or_default();
        bail!("process {pid} runs {}, not {}: not the session part", path.display(), self.path.display())
    }
}

/// Who may connect to a session's socket: the user, with the installed program.
pub(super) struct ClientCheck {
    pub uid: u32,
    pub program: Arc<Program>,
}

pub(super) struct PipeOpts {
    /// The wait before trying again to make the socket.
    pub retry: Duration,
    /// On stop, connections get this long to close.
    pub close_wait: Duration,
    pub diag: Option<LogFn>,
}

impl PipeOpts {
    pub fn new(diag: Option<LogFn>) -> PipeOpts {
        PipeOpts { retry: RETRY, close_wait: PART_GRACE, diag }
    }
}

/// Makes the folder of the sockets, or checks that nobody but this process's
/// user can change the one that is there.
fn make_dir(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o755).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e).context(dir.display().to_string()),
        _ => {}
    }
    let m = fs::symlink_metadata(dir)?;
    let own = rustix::process::geteuid().as_raw();
    if !m.is_dir() || m.uid() != own {
        bail!("{} is not a folder of the service", dir.display());
    }
    // Everyone may look into it, whatever the umask was.
    Ok(fs::set_permissions(dir, Permissions::from_mode(0o755))?)
}

/// Makes the socket `path`, for the user `uid` only.
fn bind(path: &Path, uid: u32) -> Result<UnixListener> {
    make_dir(path.parent().context("no folder")?)?;
    remove(path)?;
    let listener = UnixListener::bind(path)?;
    // Until it is the user's, nobody but root may connect. No link is
    // followed: only root can change the folder.
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    lchown(path, Some(uid), None)?;
    Ok(listener)
}

/// Serves the socket named by `names` until `cancel` ends; each client that
/// passes `who` is handed to `serve`. The receiver owns the connection and must
/// close it, also when `cancel` ends; this returns once every connection is
/// closed (closing those still open [`PipeOpts::close_wait`] after `cancel`
/// ended) and the socket is gone.
pub(super) async fn serve_pipes(
    cancel: &CancellationToken,
    names: &dyn PipeNames,
    who: &ClientCheck,
    opts: &PipeOpts,
    serve: impl Fn(DynConn),
) {
    let live = TaskTracker::new();
    let mut conns: Vec<Weak<PipeConn<UnixStream>>> = Vec::new();
    let mut name = names.first();
    cancel
        .run_until_cancelled(listen(&mut name, names, who, opts, &live, |stream| {
            let conn = PipeConn::new(stream, Some(live.token()));
            conns.retain(|c| c.strong_count() > 0);
            conns.push(Arc::downgrade(&conn));
            serve(conn);
        }))
        .await;
    let _ = remove(Path::new(&name)); // no new clients

    live.close();
    if tokio::time::timeout(opts.close_wait, live.wait()).await.is_err() {
        for conn in conns.iter().filter_map(Weak::upgrade) {
            conn.close().await;
        }
        live.wait().await;
    }
    names.gone(&name);
}

/// Hands each accepted client to `accepted`, for ever.
async fn listen(
    name: &mut String,
    names: &dyn PipeNames,
    who: &ClientCheck,
    opts: &PipeOpts,
    live: &TaskTracker,
    mut accepted: impl FnMut(UnixStream),
) {
    let diag = |problem: String| {
        if let Some(diag) = &opts.diag {
            diag(&problem);
        }
    };
    let listener = loop {
        match bind(Path::new(name), who.uid) {
            Ok(listener) => break listener,
            Err(e) => {
                diag(format!("socket {name}: {e:#}; trying again in {} s", opts.retry.as_secs_f32()));
                sleep(opts.retry).await;
                *name = names.taken(name);
            }
        }
    };
    names.ready(name);
    let mut told: Option<Instant> = None;
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(_) => {
                sleep(DIAL_RETRY).await; // out of files, for example
                continue;
            }
        };
        let checked = match live.len() {
            MAX_CONNS.. => Err(anyhow::anyhow!("too many connections")),
            _ => check_client(&stream, who),
        };
        match checked {
            Ok(()) => accepted(stream),
            // The user could go on for ever: that must not fill the log.
            Err(e) if told.is_none_or(|t| t.elapsed() >= REFUSED_EVERY) => {
                told = Some(Instant::now());
                diag(format!("socket {name}: refused a client: {e:#}"));
            }
            Err(_) => {}
        }
    }
}

/// Fails unless the client is a process of `who.uid` running `who.program`.
fn check_client(stream: &UnixStream, who: &ClientCheck) -> Result<()> {
    let peer = stream.peer_cred().context("client process")?;
    let pid = peer.pid().filter(|pid| *pid > 0).context("client process")?;
    if peer.uid() != who.uid {
        bail!("process {pid} runs as user {}, not {}: not the session part", peer.uid(), who.uid);
    }
    who.program.check(pid)
}

/// Connects to the socket `name`, waiting up to `wait` while it is not there,
/// and returns the connection only if the server runs as root. Otherwise it is
/// closed at once, with nothing sent ([`PipeError::WrongServer`], with the
/// process that `server_pid` names ([`super::service_pid`]) as the right one).
pub async fn dial_pipe(
    name: &str,
    server_pid: impl Fn() -> Result<u32, PipeError>,
    wait: Duration,
) -> Result<DynConn, PipeError> {
    dial(name, 0, server_pid, wait).await
}

pub(super) async fn dial(
    name: &str,
    server_uid: u32,
    server_pid: impl Fn() -> Result<u32, PipeError>,
    wait: Duration,
) -> Result<DynConn, PipeError> {
    use io::ErrorKind::{ConnectionRefused, NotFound, PermissionDenied, WouldBlock};
    let end = Instant::now() + wait;
    let stream = loop {
        let e = match UnixStream::connect(name).await {
            Ok(stream) => break stream,
            Err(e) => e,
        };
        // Not made yet, left by a service that is gone, not the user's yet, or
        // too many clients at once.
        let kind = e.kind();
        if !matches!(kind, NotFound | ConnectionRefused | PermissionDenied | WouldBlock) {
            return Err(anyhow::Error::new(e).context(format!("open {name}")).into());
        }
        if Instant::now() + DIAL_RETRY > end {
            return Err(match kind {
                PermissionDenied => anyhow::Error::new(e).context(format!("open {name}")).into(),
                _ => PipeError::TimedOut,
            });
        }
        sleep(DIAL_RETRY).await;
    };
    let peer = stream.peer_cred().map_err(|e| anyhow::Error::new(e).context("server process"))?;
    if peer.uid() != server_uid {
        let is = peer.pid().and_then(|pid| u32::try_from(pid).ok()).unwrap_or_default();
        return Err(PipeError::WrongServer { is, want: server_pid()? });
    }
    Ok(PipeConn::new(stream, None))
}
