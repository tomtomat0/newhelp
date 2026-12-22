//! Fakes for tests, of this crate and of those that use it. [`FakeFiles`]
//! works on real files (in a test's temp folder); it, [`FakeScm`] and
//! `nh_platform::testing::MemStore::with_log` record their calls in the log of
//! one `FakeSystem`, files and paths by their base name ("Copy helper.exe
//! helper.old.exe").

use crate::{Clock, Files, Scm};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use nh_platform::{install::ServiceState, testing::FakeSystem};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

/// How often each method still fails.
#[derive(Default)]
struct Failures(Mutex<HashMap<&'static str, u32>>);

impl Failures {
    fn set(&self, method: &'static str, times: u32) {
        self.0.lock().unwrap().insert(method, times);
    }
    fn next(&self, method: &str) -> Result<()> {
        match self.0.lock().unwrap().get_mut(method) {
            Some(n) if *n > 0 => {
                *n -= 1;
                Err(anyhow!("fake: {method} fails"))
            }
            _ => Ok(()),
        }
    }
}

/// [`Files`] on real files.
pub struct FakeFiles {
    log: Arc<FakeSystem>,
    failures: Failures,
}

impl FakeFiles {
    pub fn new(log: Arc<FakeSystem>) -> FakeFiles {
        FakeFiles { log, failures: Default::default() }
    }

    /// Makes the next `times` calls of `method` ("Copy", "Replace", "Remove")
    /// fail.
    pub fn fail(&self, method: &'static str, times: u32) {
        self.failures.set(method, times);
    }

    fn record(&self, method: &str, paths: &[&Path]) -> Result<()> {
        let mut call = method.to_string();
        for p in paths {
            call += &format!(" {}", p.file_name().unwrap_or_default().display());
        }
        self.log.record(call);
        self.failures.next(method)
    }
}

impl Files for FakeFiles {
    fn copy(&self, from: &Path, to: &Path) -> Result<()> {
        self.record("Copy", &[from, to])?;
        fs::write(to, fs::read(from)?)?;
        Ok(())
    }
    fn replace(&self, from: &Path, to: &Path) -> Result<()> {
        self.record("Replace", &[from, to])?;
        Ok(fs::rename(from, to)?)
    }
    fn remove(&self, p: &Path) -> Result<()> {
        self.record("Remove", &[p])?;
        match fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
    /// Not recorded.
    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }
}

type Hook = Mutex<Option<Box<dyn FnMut() + Send>>>;

/// A fake [`Scm`]. The service runs at first.
pub struct FakeScm {
    log: Arc<FakeSystem>,
    failures: Failures,
    state: Mutex<ServiceState>,
    on_start: Hook,
    on_stop: Hook,
}

impl FakeScm {
    pub fn new(log: Arc<FakeSystem>) -> FakeScm {
        FakeScm {
            log,
            failures: Default::default(),
            state: Mutex::new(ServiceState::Running),
            on_start: Default::default(),
            on_stop: Default::default(),
        }
    }

    /// Makes the next `times` calls of `method` ("Stop", "Start",
    /// "WaitStopped", "Installed") fail.
    pub fn fail(&self, method: &'static str, times: u32) {
        self.failures.set(method, times);
    }

    /// `f` is called after each start that succeeded (the new version
    /// confirming, say).
    pub fn on_start(&self, f: impl FnMut() + Send + 'static) {
        *self.on_start.lock().unwrap() = Some(Box::new(f));
    }

    /// `f` is called at the start of each stop (the service doing something
    /// just before it is stopped).
    pub fn on_stop(&self, f: impl FnMut() + Send + 'static) {
        *self.on_stop.lock().unwrap() = Some(Box::new(f));
    }

    pub fn state(&self) -> ServiceState {
        *self.state.lock().unwrap()
    }

    pub fn set_state(&self, state: ServiceState) {
        *self.state.lock().unwrap() = state;
    }

    fn call(&self, method: &str) -> Result<()> {
        self.log.record(method);
        self.failures.next(method)
    }

    fn stopped(&self) {
        if self.state() == ServiceState::Running {
            self.set_state(ServiceState::Stopped);
        }
    }
}

impl Scm for FakeScm {
    fn stop(&self, _: Duration) -> Result<()> {
        if let Some(f) = &mut *self.on_stop.lock().unwrap() {
            f();
        }
        self.call("Stop")?;
        self.stopped();
        Ok(())
    }
    fn start(&self) -> Result<()> {
        self.call("Start")?;
        if self.state() == ServiceState::Missing {
            return Err(anyhow!("fake: no service"));
        }
        self.set_state(ServiceState::Running);
        if let Some(f) = &mut *self.on_start.lock().unwrap() {
            f();
        }
        Ok(())
    }
    /// The old version ends.
    fn wait_stopped(&self, _: Duration) -> Result<()> {
        self.call("WaitStopped")?;
        self.stopped();
        Ok(())
    }
    /// Not recorded.
    fn installed(&self) -> Result<bool> {
        self.failures.next("Installed")?;
        Ok(self.state() != ServiceState::Missing)
    }
}

type OnSleep = Box<dyn FnMut(Duration, Duration) + Send>;

/// A [`Clock`] on which every sleep is over at once and moves the time.
pub struct FakeClock {
    start: DateTime<Utc>,
    elapsed: Mutex<Duration>,
    on_sleep: Mutex<Option<OnSleep>>,
}

impl FakeClock {
    pub fn new(start: DateTime<Utc>) -> Arc<FakeClock> {
        Arc::new(FakeClock { start, elapsed: Default::default(), on_sleep: Default::default() })
    }

    /// `f` is called at the end of each sleep with the time since the start
    /// and the sleep's length.
    pub fn on_sleep(&self, f: impl FnMut(Duration, Duration) + Send + 'static) {
        *self.on_sleep.lock().unwrap() = Some(Box::new(f));
    }

    pub fn advance(&self, d: Duration) {
        *self.elapsed.lock().unwrap() += d;
    }

    pub fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }
}

#[async_trait]
impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        self.start + self.elapsed()
    }
    fn mono(&self) -> Duration {
        self.elapsed()
    }
    async fn sleep(&self, d: Duration) {
        self.advance(d);
        let t = self.elapsed();
        if let Some(f) = &mut *self.on_sleep.lock().unwrap() {
            f(t, d);
        }
        tokio::task::yield_now().await;
    }
}

/// What a [`FakeSource`] answers: the status, more header lines ("Name:
/// value\r\n", such as a Location) and the body, whose length is sent unless
/// the header lines have one.
#[derive(Clone)]
pub struct Answer(pub u16, pub String, pub Vec<u8>);

impl Answer {
    pub fn ok(body: impl Into<Vec<u8>>) -> Answer {
        Answer(200, String::new(), body.into())
    }
    pub fn status(status: u16) -> Answer {
        Answer(status, String::new(), Vec::new())
    }
}

type Handler = Arc<dyn Fn(&str) -> Answer + Send + Sync>;

/// A small HTTP server that stands in for the relay or GitHub: it answers
/// each request for a path with what its handler says.
pub struct FakeSource {
    /// http://… or https://…, without a slash at the end.
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl FakeSource {
    pub async fn start(
        tls: Option<TlsAcceptor>,
        handler: impl Fn(&str) -> Answer + Send + Sync + 'static,
    ) -> FakeSource {
        let handler: Handler = Arc::new(handler);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let url = if tls.is_some() { format!("https://localhost:{port}") } else { format!("http://127.0.0.1:{port}") };
        let task = tokio::spawn(async move {
            loop {
                let Ok((c, _)) = l.accept().await else { continue };
                let (tls, handler) = (tls.clone(), handler.clone());
                tokio::spawn(async move {
                    let _ = match tls {
                        Some(tls) => match tls.accept(c).await {
                            Ok(c) => answer(c, handler).await,
                            Err(e) => Err(e),
                        },
                        None => answer(c, handler).await,
                    };
                });
            }
        });
        FakeSource { url, task }
    }
}

impl Drop for FakeSource {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer(mut c: impl AsyncReadExt + AsyncWriteExt + Unpin, handler: Handler) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(c.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let Answer(status, mut headers, body) = handler(head.split(' ').nth(1).unwrap_or_default());
    if !headers.contains("Content-Length") {
        headers += &format!("Content-Length: {}\r\n", body.len());
    }
    c.write_all(format!("HTTP/1.1 {status} x\r\nConnection: close\r\n{headers}\r\n").as_bytes()).await?;
    c.write_all(&body).await?;
    c.shutdown().await
}
