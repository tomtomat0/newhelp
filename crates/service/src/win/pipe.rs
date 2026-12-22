//! The named pipe between the service and the session part: one per session,
//! byte mode, frames of [`nh_core::link::MAX_FRAME`] at most.
//!
//! The service accepts a client only if the client process is in the session
//! and runs the installed helper.exe ([`check_client`]); the part accepts the
//! server only if it is the NewHelp service's process ([`dial_pipe`]). The
//! first instance is made as such, so the service never joins a pipe someone
//! else made; if that fails, the session's pipe gets a new name (after 30 s).
//! Only SYSTEM may add instances.

use super::{process_session, wide_result};
use crate::{
    pipe_names::{PipeError, PipeNames},
    service::PART_GRACE,
};
use async_trait::async_trait;
use nh_core::{
    link::MAX_FRAME,
    transport::{ConnError, DynConn, MsgConn, StreamConn},
    CancellationToken,
};
use nh_platform::winutil::{check, SecurityDescriptor};
use nh_session::LogFn;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    time::{sleep, Instant},
};
use tokio_util::task::{task_tracker::TaskTrackerToken, TaskTracker};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

/// How long the service waits after it could not make the pipe.
const PIPE_RETRY: Duration = Duration::from_secs(30);
/// The pipe's buffer size each way.
const PIPE_BUFFER: u32 = 64 << 10;
/// How often [`dial_pipe`] tries again while the pipe is not there or all its
/// instances are busy.
const DIAL_RETRY: Duration = Duration::from_millis(100);

/// The pipe's access: full control for SYSTEM; read and write for the session's
/// user (FILE_GENERIC_READ and FILE_GENERIC_WRITE without
/// FILE_CREATE_PIPE_INSTANCE, so the user can't add instances of the service's
/// pipe); nobody else.
pub fn pipe_sddl(user_sid: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;0x12019b;;;{user_sid})")
}

/// Who may connect to a session's pipe: a process in `session` running the
/// program `image` (the installed helper.exe).
pub(super) struct ClientCheck {
    pub session: u32,
    pub image: String,
}

pub(super) struct PipeOpts {
    /// The wait before trying again to make the pipe.
    pub retry: Duration,
    /// On stop, connections get this long to close.
    pub close_wait: Duration,
    pub diag: Option<LogFn>,
}

impl PipeOpts {
    pub fn new(diag: Option<LogFn>) -> PipeOpts {
        PipeOpts { retry: PIPE_RETRY, close_wait: PART_GRACE, diag }
    }
}

/// An instance of a served pipe. The count goes before the handle: a count of
/// none may only be wrong in that the pipe still exists, never in that it could
/// be someone else's by now.
struct Instance {
    _count: Arc<()>,
    pipe: NamedPipeServer,
}

impl Instance {
    /// Makes an instance of the pipe, for local clients only. With `first` it
    /// fails if the pipe exists already.
    fn create(name: &str, sd: &SecurityDescriptor, first: bool, count: &Arc<()>) -> io::Result<Instance> {
        let mut attributes = sd.attributes();
        let mut o = ServerOptions::new();
        o.first_pipe_instance(first)
            .reject_remote_clients(true)
            .in_buffer_size(PIPE_BUFFER)
            .out_buffer_size(PIPE_BUFFER);
        // SAFETY: attributes and the descriptor it points at outlive the call.
        let pipe = unsafe { o.create_with_security_attributes_raw(name, (&raw mut attributes).cast()) }?;
        Ok(Instance { _count: count.clone(), pipe })
    }
}

impl AsyncRead for Instance {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_read(cx, buf)
    }
}

impl AsyncWrite for Instance {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.pipe).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

/// A connection over a pipe whose handle goes when it is closed: only then does
/// the other end see it.
struct PipeConn<S> {
    open: Mutex<Option<Arc<Open<S>>>>,
}

struct Open<S> {
    stream: StreamConn<S>,
    /// Lets [`serve_pipes`] wait for the end of the connection.
    _live: Option<TaskTrackerToken>,
}

impl<S: AsyncRead + AsyncWrite + Send + 'static> PipeConn<S> {
    fn new(stream: S, live: Option<TaskTrackerToken>) -> Arc<PipeConn<S>> {
        let open = Open { stream: StreamConn::new(stream, MAX_FRAME), _live: live };
        Arc::new(PipeConn { open: Mutex::new(Some(Arc::new(open))) })
    }

    fn open(&self) -> Result<Arc<Open<S>>, ConnError> {
        self.open.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or(ConnError::Closed)
    }
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Send + 'static> MsgConn for PipeConn<S> {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        self.open()?.stream.read().await
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        self.open()?.stream.write(b).await
    }

    async fn close(&self) {
        if let Ok(open) = self.open() {
            open.stream.close().await; // ends the reads and writes, which hold the pipe
            self.open.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

/// Serves the pipe named by `names` until `cancel` ends: there is always one
/// instance listening, and each client that passes `who` is handed to `serve`.
/// The receiver owns the connection and must close it, also when `cancel` ends;
/// this returns once every connection is closed (closing those still open
/// [`PipeOpts::close_wait`] after `cancel` ended). It fails at once for a bad
/// `sddl`.
pub(super) async fn serve_pipes(
    cancel: &CancellationToken,
    names: &dyn PipeNames,
    sddl: &str,
    who: &ClientCheck,
    opts: &PipeOpts,
    serve: impl Fn(DynConn),
) -> io::Result<()> {
    let sd = SecurityDescriptor::parse(sddl)?;
    let live = TaskTracker::new();
    let mut conns: Vec<Weak<PipeConn<Instance>>> = Vec::new();
    let mut name = names.first();
    cancel
        .run_until_cancelled(listen(&mut name, names, &sd, who, opts, |instance| {
            let conn = PipeConn::new(instance, Some(live.token()));
            conns.retain(|c| c.strong_count() > 0);
            conns.push(Arc::downgrade(&conn));
            serve(conn);
        }))
        .await;

    live.close();
    if tokio::time::timeout(opts.close_wait, live.wait()).await.is_err() {
        for conn in conns.iter().filter_map(Weak::upgrade) {
            conn.close().await;
        }
        live.wait().await;
    }
    names.gone(&name);
    Ok(())
}

/// Hands each accepted client to `accepted`, for ever.
async fn listen(
    name: &mut String,
    names: &dyn PipeNames,
    sd: &SecurityDescriptor,
    who: &ClientCheck,
    opts: &PipeOpts,
    mut accepted: impl FnMut(Instance),
) {
    let diag = |problem: String| {
        if let Some(diag) = &opts.diag {
            diag(&problem);
        }
    };
    // The instances we have, listening or connected, hold a clone each.
    let count = Arc::new(());
    let mut next = None;
    loop {
        let instance = match next.take() {
            Some(instance) => instance,
            None => {
                let first = Arc::strong_count(&count) == 1;
                match Instance::create(name, sd, first, &count) {
                    Ok(instance) => {
                        if first {
                            names.ready(name);
                        }
                        instance
                    }
                    Err(e) => {
                        diag(format!("pipe {name}: {e}; trying again in {} s", opts.retry.as_secs_f32()));
                        sleep(opts.retry).await;
                        if first {
                            // Never join an instance someone else made.
                            *name = names.taken(name);
                        }
                        continue;
                    }
                }
            }
        };
        if instance.pipe.connect().await.is_err() {
            drop(instance); // the client went away again
            sleep(Duration::from_millis(10)).await;
            continue;
        }
        // Keep one instance listening before this one is handed on.
        next = Instance::create(name, sd, false, &count).ok();
        match check_client(instance.pipe.as_raw_handle(), who) {
            Ok(()) => accepted(instance),
            Err(e) => diag(format!("pipe {name}: refused a client: {e:#}")),
        }
    }
}

/// Fails unless the client of the connected instance `pipe` is a process in
/// session `who.session` running `who.image`.
fn check_client(pipe: HANDLE, who: &ClientCheck) -> anyhow::Result<()> {
    use anyhow::Context;
    let mut pid = 0;
    // SAFETY: pipe is open, pid the place for the result.
    check(unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }).context("client process")?;
    let session = process_session(pid).with_context(|| format!("session of process {pid}"))?;
    if session != who.session {
        anyhow::bail!("process {pid} is in session {session}, not {}: not the session part", who.session);
    }
    let image = process_image(pid).with_context(|| format!("program of process {pid}"))?;
    if !same_path(&image, &who.image) {
        anyhow::bail!("process {pid} runs {image}, not {}: not the session part", who.image);
    }
    Ok(())
}

/// The full path of the program process `pid` runs.
fn process_image(pid: u32) -> io::Result<String> {
    // SAFETY: no pointers are passed.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: h was just opened and nobody else closes it.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    // SAFETY: h is open, and the buffer has the length n says.
    wide_result(32768, |buf, n| unsafe { QueryFullProcessImageNameW(h.as_raw_handle(), 0, buf, n) })
}

/// Whether `a` and `b` name the same path, ignoring case as Windows does.
fn same_path(a: &str, b: &str) -> bool {
    let parts =
        |p: &str| Path::new(p).components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
    parts(a) == parts(b)
}

/// Connects to the pipe `name`, waiting up to `wait` while it is not there or
/// all its instances are busy, and returns the connection only if the pipe's
/// server is the process `server_pid` names ([`super::service_pid`]). Otherwise
/// it is closed at once, with nothing sent ([`PipeError::WrongServer`]). The
/// server may only identify the client, not act as it.
pub async fn dial_pipe(
    name: &str,
    server_pid: impl Fn() -> Result<u32, PipeError>,
    wait: Duration,
) -> Result<DynConn, PipeError> {
    let end = Instant::now() + wait;
    let pipe = loop {
        match ClientOptions::new().security_qos_flags(SECURITY_IDENTIFICATION).open(name) {
            Ok(pipe) => break pipe,
            Err(e) if [ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY].map(|c| Some(c as i32)).contains(&e.raw_os_error()) => {}
            Err(e) => return Err(anyhow::Error::new(e).context(format!("open {name}")).into()),
        }
        if Instant::now() + DIAL_RETRY > end {
            return Err(PipeError::TimedOut);
        }
        sleep(DIAL_RETRY).await;
    };
    let mut is = 0;
    // SAFETY: pipe is open, `is` the place for the result.
    check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut is) })
        .map_err(|e| anyhow::Error::new(e).context("pipe server process"))?;
    let want = server_pid()?;
    if is != want {
        return Err(PipeError::WrongServer { is, want });
    }
    Ok(PipeConn::new(pipe, None))
}
