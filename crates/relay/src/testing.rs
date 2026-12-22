//! A relay on a local port, for tests of what talks to one.

use crate::{listen, Accounts, Devices, Moment, Options, Server};
use chrono::{DateTime, TimeDelta, Utc};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// A running relay with one supporter account, "Tom". It stops when dropped.
pub struct TestRelay {
    /// `http://127.0.0.1:PORT`
    pub url: String,
    /// The token of account "Tom".
    pub token: String,
    pub server: Arc<Server>,
}

impl TestRelay {
    /// Starts one with a device registry (in memory). Must be called in a
    /// tokio runtime.
    pub fn start() -> TestRelay {
        TestRelay::with(Options { devices: Some(Arc::new(Devices::in_memory())), ..Default::default() })
    }

    pub fn with(opts: Options) -> TestRelay {
        let accounts = Accounts::in_memory();
        let token = accounts.add("Tom").expect("a new account");
        let server = Server::new(accounts, opts);
        let l = listen("127.0.0.1:0").expect("a free port");
        let url = format!("http://{}", l.local_addr().expect("its address"));
        let s = server.clone();
        tokio::spawn(async move { s.serve(l, None).await });
        TestRelay { url, token, server }
    }

    /// Stops it and drops every connection.
    pub fn stop(&self) {
        self.server.shutdown();
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A clock for [`Options::now`] that moves only when told to.
#[derive(Clone)]
pub struct TestClock(Arc<Mutex<Moment>>);

impl TestClock {
    pub fn new(wall: DateTime<Utc>) -> TestClock {
        TestClock(Arc::new(Mutex::new(Moment { wall, mono: Instant::now() })))
    }

    pub fn now(&self) -> Moment {
        *self.0.lock().unwrap()
    }

    pub fn advance(&self, d: Duration) {
        let mut m = self.0.lock().unwrap();
        m.wall += TimeDelta::from_std(d).expect("a short time");
        m.mono += d;
    }

    /// For [`Options::now`].
    pub fn source(&self) -> Arc<dyn Fn() -> Moment + Send + Sync> {
        let c = self.clone();
        Arc::new(move || c.now())
    }
}
