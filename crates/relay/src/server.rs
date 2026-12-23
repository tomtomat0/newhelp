//! The relay's state, and the endpoints that pair a one-time helper with a
//! supporter.

use crate::{
    device_server::{DevSession, DeviceConn},
    devices::Devices,
    ws::{self, code, Gone, Kind, Ws},
    Accounts,
};
use axum::{
    extract::{Extension, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
    routing::get,
    Router,
};
use chrono::{DateTime, Utc};
use nh_core::{
    relay_client::{close_code, ControlMsg},
    transport::MAX_MESSAGE,
    CancellationToken,
};
use rand::Rng;
use std::{
    collections::{hash_map::Entry, HashMap, VecDeque},
    net::IpAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use tokio::time::{interval_at, MissedTickBehavior};

const NUM_CHANNELS: usize = 10_000; // 4 digits

/// A point in time: `wall` is what is stored and shown, `mono` measures how
/// long something took, whatever happens to the PC's clock.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub wall: DateTime<Utc>,
    pub mono: Instant,
}

impl Moment {
    pub fn now() -> Moment {
        Moment { wall: Utc::now(), mono: Instant::now() }
    }
}

#[derive(Clone)]
pub struct Options {
    /// How long an unclaimed channel lives.
    pub code_ttl: Duration,
    /// Per client IP.
    pub supporter_attempts_per_minute: usize,
    pub now: Arc<dyn Fn() -> Moment + Send + Sync>,
    /// Every connected helper and supporter is pinged this often, and the
    /// channel ended if a ping is not answered within `ping_timeout`, so a
    /// peer whose network silently went away does not keep the session open.
    pub ping_interval: Duration,
    pub ping_timeout: Duration,
    /// The registry of permanent-access devices. `None`: the device
    /// endpoints answer 404.
    pub devices: Option<Arc<Devices>>,
    /// How long a supporter waits for the device to open its session socket.
    pub device_answer_timeout: Duration,
    /// How long that socket's token is valid.
    pub session_token_ttl: Duration,
    /// Reports non-fatal problems.
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
    /// The folder with manifest.json and helper.exe that `/v1/update/manifest`
    /// and `/v1/update/helper.exe` serve, and with manifest-linux.json and
    /// helper-linux-amd64, which have their own names there. `None`: all
    /// answer 404.
    pub updates_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            code_ttl: Duration::from_secs(10 * 60),
            supporter_attempts_per_minute: 20,
            now: Arc::new(Moment::now),
            ping_interval: Duration::from_secs(15),
            ping_timeout: Duration::from_secs(10),
            devices: None,
            device_answer_timeout: Duration::from_secs(30),
            session_token_ttl: Duration::from_secs(30),
            log: Arc::new(|s| eprintln!("{} {s}", chrono::Local::now().format("%Y/%m/%d %H:%M:%S"))),
            updates_dir: None,
        }
    }
}

/// When each client IP last tried, within the last minute.
type Attempts = HashMap<IpAddr, VecDeque<Instant>>;

/// The relay. [`Server::serve`] runs it.
pub struct Server {
    pub(crate) accounts: Accounts,
    pub(crate) opts: Options,
    pub(crate) stop: CancellationToken,
    state: Mutex<Shared>,
}

#[derive(Default)]
pub(crate) struct Shared {
    channels: HashMap<String, Arc<Channel>>,
    attempts: Attempts,
    pub(crate) dev_attempts: Attempts,
    /// Online devices by ID.
    pub(crate) dev_conns: HashMap<String, Arc<DeviceConn>>,
    /// Session tokens not yet used.
    pub(crate) tokens: HashMap<String, Arc<DevSession>>,
    /// Device ID → its pending or joined session.
    pub(crate) dev_busy: HashMap<String, Arc<DevSession>>,
}

/// One helper waiting for, or connected to, a supporter.
pub(crate) struct Channel {
    num: String,
    created: Instant,
    pub(crate) helper: Arc<Ws>,
    /// Set once, with the server's state locked: whoever sets it has claimed
    /// the channel.
    supporter: std::sync::OnceLock<Arc<Ws>>,
    /// Cancelled once both sides have been told they are paired.
    pub(crate) ready: CancellationToken,
    /// Cancelled when the session ends.
    pub(crate) done: CancellationToken,
    ended: AtomicBool,
    born: Instant,
    /// When data last moved through, in nanoseconds after `born`; 0: never.
    progress: AtomicU64,
}

impl Channel {
    pub(crate) fn new(num: String, now: Moment, helper: Arc<Ws>, supporter: Option<Arc<Ws>>) -> Arc<Channel> {
        Arc::new(Channel {
            num,
            created: now.mono,
            helper,
            supporter: supporter.map(Into::into).unwrap_or_default(),
            ready: CancellationToken::new(),
            done: CancellationToken::new(),
            ended: AtomicBool::new(false),
            born: Instant::now(),
            progress: AtomicU64::new(0),
        })
    }

    fn clock(&self) -> u64 {
        self.born.elapsed().as_nanos() as u64 + 1
    }

    fn progressed(&self) {
        self.progress.store(self.clock(), SeqCst);
    }

    /// Waits until both sides are paired; false if the session ended.
    pub(crate) async fn wait_ready(&self) -> bool {
        tokio::select! {
            biased;
            _ = self.ready.cancelled() => true,
            _ = self.done.cancelled() => false,
        }
    }

    /// Reads one message from `src` and writes it to `dst`. Each part read or
    /// written counts as progress, so a large message on a slow link is not
    /// taken for a dead connection.
    pub(crate) async fn forward(&self, src: &Ws, dst: &Ws) -> Result<(), Gone> {
        let mut b = Vec::new();
        while src.chunk(&mut b).await? {
            self.progressed();
        }
        dst.write_binary(&b, || self.progressed()).await
    }

    /// Forwards what `src` sends to `dst` until the session ends.
    pub(crate) async fn forward_all(&self, src: &Ws, dst: &Ws) -> Result<(), Gone> {
        loop {
            binary(src, src.next().await?).await?;
            self.forward(src, dst).await?;
        }
    }
}

/// Closes `c` if its message is not a binary one.
pub(crate) async fn binary(c: &Ws, kind: Kind) -> Result<(), Gone> {
    if kind == Kind::Binary {
        return Ok(());
    }
    c.close(code::UNSUPPORTED_DATA, "binary frames only").await;
    Err(Gone)
}

pub(crate) async fn write_msg(c: &Ws, m: &ControlMsg) -> Result<(), Gone> {
    c.write_text(&serde_json::to_string(m).map_err(|_| Gone)?).await
}

/// The TCP peer's address. X-Forwarded-For is deliberately ignored.
#[derive(Clone, Copy)]
pub(crate) struct ClientIp(pub IpAddr);

impl Server {
    /// A relay that authenticates supporters against `accounts`.
    pub fn new(accounts: Accounts, opts: Options) -> Arc<Server> {
        Arc::new(Server { accounts, opts, stop: CancellationToken::new(), state: Mutex::default() })
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    /// Stops [`Server::serve`] and drops every connection without a word.
    pub fn shutdown(&self) {
        self.stop.cancel();
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Shared> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn router(self: &Arc<Self>) -> Router {
        let mut r = Router::new().route("/v1/helper", get(helper)).route("/v1/supporter", get(supporter));
        if self.opts.devices.is_some() {
            r = crate::device_server::routes(r);
        }
        if let Some(dir) = &self.opts.updates_dir {
            r = crate::update_files::routes(r, dir);
        }
        r.fallback(async || not_found()).with_state(self.clone())
    }

    /// Registers `helper` under a random unused channel number; `None` if
    /// all are in use.
    fn allocate(&self, helper: Arc<Ws>) -> Option<Arc<Channel>> {
        let now = (self.opts.now)();
        let mut s = self.lock();
        if s.channels.len() >= NUM_CHANNELS {
            return None;
        }
        loop {
            let num = format!("{:04}", rand::rng().random_range(0..NUM_CHANNELS));
            if let Entry::Vacant(e) = s.channels.entry(num.clone()) {
                return Some(e.insert(Channel::new(num, now, helper, None)).clone());
            }
        }
    }

    /// Marks channel `num` as taken by `supporter`. `Err` if it is unknown,
    /// already claimed or expired; in the last case it has the expired
    /// channel, which the caller must end.
    fn claim(&self, num: &str, supporter: &Arc<Ws>) -> Result<Arc<Channel>, Option<Arc<Channel>>> {
        let now = (self.opts.now)().mono;
        let mut s = self.lock();
        let ch = s.channels.get(num).filter(|c| c.supporter.get().is_none()).cloned().ok_or(None)?;
        if now.saturating_duration_since(ch.created) >= self.opts.code_ttl {
            s.channels.remove(num);
            return Err(Some(ch));
        }
        let _ = ch.supporter.set(supporter.clone());
        Ok(ch)
    }

    fn drop_channel(s: &mut Shared, ch: &Arc<Channel>) {
        if s.channels.get(&ch.num).is_some_and(|c| Arc::ptr_eq(c, ch)) {
            s.channels.remove(&ch.num);
        }
    }

    /// Ends `ch` as "not found" unless a supporter has claimed it.
    async fn expire(&self, ch: &Arc<Channel>) {
        {
            let mut s = self.lock();
            if ch.supporter.get().is_some() {
                return;
            }
            Self::drop_channel(&mut s, ch);
        }
        ch.helper.close(close_code::NOT_FOUND, "channel expired").await;
    }

    /// Frees `ch` and closes both connections normally, those that are still
    /// open.
    pub(crate) async fn end(&self, ch: &Arc<Channel>) {
        if ch.ended.swap(true, SeqCst) {
            return;
        }
        ch.done.cancel();
        Self::drop_channel(&mut self.lock(), ch);
        tokio::join!(ch.helper.close(code::NORMAL, ""), async {
            if let Some(s) = ch.supporter.get() {
                s.close(code::NORMAL, "").await;
            }
        });
    }

    /// Pings `c` until `ch` ends. If a ping is not answered in time and no
    /// data moved through `ch` meanwhile, `c` is dropped and `ch` ended. A
    /// peer answers pings only while it reads (helper and supporter always
    /// do), and its pong may wait behind a large message on a slow link, so
    /// data still arriving counts as alive too.
    pub(crate) fn keep_alive(self: &Arc<Self>, ch: &Arc<Channel>, c: &Arc<Ws>) {
        let (srv, ch, c) = (self.clone(), ch.clone(), c.clone());
        tokio::spawn(async move {
            let mut t = interval_at(tokio::time::Instant::now() + srv.opts.ping_interval, srv.opts.ping_interval);
            t.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ch.done.cancelled() => return,
                    _ = t.tick() => {}
                }
                let start = ch.clock();
                if !c.ping(srv.opts.ping_timeout).await && ch.progress.load(SeqCst) < start {
                    c.close_now().await; // no close handshake with a peer that does not answer
                    return srv.end(&ch).await;
                }
            }
        });
    }

    /// Records a supporter's attempt from `ip`; false if it is over the
    /// limit.
    pub(crate) fn allow_attempt(&self, ip: IpAddr) -> bool {
        allow(&mut self.lock().attempts, ip, self.opts.supporter_attempts_per_minute, (self.opts.now)().mono)
    }

    pub(crate) fn allow_device_attempt(&self, ip: IpAddr, limit: usize) -> bool {
        allow(&mut self.lock().dev_attempts, ip, limit, (self.opts.now)().mono)
    }

    async fn serve_helper(self: Arc<Self>, c: Arc<Ws>) {
        let Some(ch) = self.allocate(c.clone()) else {
            return c.close(code::TRY_AGAIN_LATER, "no free channel").await;
        };
        // `claim` also checks the time, so a channel is never claimable
        // for longer either way.
        let expiry = tokio::spawn({
            let (srv, ch) = (self.clone(), ch.clone());
            async move {
                tokio::time::sleep(srv.opts.code_ttl).await;
                srv.expire(&ch).await;
            }
        });
        let _ = self.helper_to_supporter(&ch, &c).await;
        self.end(&ch).await;
        expiry.abort();
    }

    async fn helper_to_supporter(self: &Arc<Self>, ch: &Arc<Channel>, c: &Arc<Ws>) -> Result<(), Gone> {
        write_msg(c, &ControlMsg { typ: "channel".into(), channel: ch.num.clone(), ..Default::default() }).await?;
        self.keep_alive(ch, c);
        // Reading from the start also notices a helper that leaves before
        // anyone claims its channel.
        loop {
            let kind = c.next().await?;
            let Some(sup) = ch.supporter.get() else {
                c.close(code::POLICY_VIOLATION, "not paired yet").await;
                return Err(Gone);
            };
            binary(c, kind).await?;
            if !ch.wait_ready().await {
                return Err(Gone);
            }
            ch.forward(c, sup).await?;
        }
    }

    async fn serve_supporter(self: Arc<Self>, c: Arc<Ws>, ip: IpAddr, token: String, num: String) {
        if !self.allow_attempt(ip) {
            return c.close(close_code::RATE_LIMITED, "rate limited").await;
        }
        let Some(name) = self.accounts.verify(&token) else {
            return c.close(close_code::BAD_TOKEN, "bad token").await;
        };
        let ch = match self.claim(&num, &c) {
            Ok(ch) => ch,
            Err(expired) => {
                c.close(close_code::NOT_FOUND, "no such channel").await;
                if let Some(ch) = expired {
                    self.expire(&ch).await;
                }
                return;
            }
        };
        let _ = self.supporter_to_helper(&ch, &c, name).await;
        self.end(&ch).await;
    }

    async fn supporter_to_helper(self: &Arc<Self>, ch: &Arc<Channel>, c: &Arc<Ws>, name: String) -> Result<(), Gone> {
        // The supporter is told first: once the helper hears "paired" it may
        // send, and that must reach the supporter after its own "paired".
        write_msg(c, &ControlMsg { typ: "paired".into(), ..Default::default() }).await?;
        write_msg(&ch.helper, &ControlMsg { typ: "paired".into(), supporter: name, ..Default::default() }).await?;
        ch.ready.cancel();
        self.keep_alive(ch, c);
        ch.forward_all(c, &ch.helper).await
    }
}

fn allow(m: &mut Attempts, ip: IpAddr, limit: usize, now: Instant) -> bool {
    let old = |t: &Instant| now.saturating_duration_since(*t) >= Duration::from_secs(60);
    m.retain(|_, ts| !ts.back().is_none_or(old)); // so the map stays small
    let recent = m.entry(ip).or_default();
    while recent.front().is_some_and(old) {
        recent.pop_front();
    }
    let ok = recent.len() < limit;
    if ok {
        recent.push_back(now);
    }
    ok
}

pub(crate) fn not_found() -> Response {
    ws::error(StatusCode::NOT_FOUND, "404 page not found")
}

pub(crate) fn bearer_token(h: &HeaderMap) -> String {
    let v = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
    match v.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("Bearer") => token.trim().into(),
        _ => String::new(),
    }
}

/// The first value of the query parameter `key`.
pub(crate) fn query(req: &Request, key: &str) -> Option<String> {
    url::form_urlencoded::parse(req.uri().query()?.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into())
}

async fn helper(State(srv): State<Arc<Server>>, req: Request) -> Response {
    let stop = srv.stop.clone();
    ws::accept(req, MAX_MESSAGE, &stop, |c| srv.serve_helper(c))
}

async fn supporter(
    State(srv): State<Arc<Server>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    req: Request,
) -> Response {
    let (stop, token) = (srv.stop.clone(), bearer_token(req.headers()));
    if let Some(id) = query(&req, "device") {
        let Some(devices) = srv.opts.devices.clone() else { return not_found() };
        return ws::accept(req, MAX_MESSAGE, &stop, move |c| srv.serve_supporter_device(devices, c, ip, token, id));
    }
    let num = query(&req, "channel").unwrap_or_default();
    ws::accept(req, MAX_MESSAGE, &stop, move |c| srv.serve_supporter(c, ip, token, num))
}

#[cfg(test)]
impl Server {
    pub(crate) fn channel_count(&self) -> usize {
        self.lock().channels.len()
    }

    pub(crate) fn has_attempts(&self, ip: &str) -> bool {
        self.lock().attempts.contains_key(&ip.parse().unwrap())
    }
}
