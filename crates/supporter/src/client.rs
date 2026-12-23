//! Connecting to PCs, and one session's life: the mode, the reader, stopping
//! the current request, ending. The requests themselves are in
//! [`crate::requests`].

use crate::{
    approval::{Approver, CannotAsk},
    config::Files,
    devices::{Device, DeviceList},
    error::{Error, Result},
    feed::{op, outcome, Feed},
    keys,
};
use ed25519_dalek::SigningKey;
use futures_util::{stream::FuturesUnordered, StreamExt};
use nh_core::{
    code,
    lan::{self, Finder},
    proto::{self, cap, typ, Envelope, Mode},
    relay_client::{self as relay, within, RelayError},
    secure::{self, Channel, Role, SecureError},
    transport::DynConn,
    CancellationToken,
};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::Write,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    sync::{oneshot, Semaphore},
    time::timeout,
};

/// How long the relay has to connect to a helper, and to a PC with permanent
/// access, which itself has 30 s to answer the relay.
const RELAY_TIMEOUT: Duration = Duration::from_secs(30);
const RELAY_DEVICE_TIMEOUT: Duration = Duration::from_secs(45);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
/// In the local network the PC answers at once, or it is not the PC.
const LAN_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to look for a PC in the local network when a relay comes next, and
/// when there is none.
const LAN_FIND: Duration = Duration::from_secs(2);
const LAN_FIND_ONLY: Duration = Duration::from_secs(6);
/// How long to look which PCs there are.
const LAN_LIST: Duration = Duration::from_secs(3);
/// Anyone in the network can answer a search: dial this many answers, and the
/// next one already when one takes this long.
const LAN_TRIES: usize = 8;
const LAN_NEXT: Duration = Duration::from_millis(1500);

const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const END_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the helpee has to allow the session.
const HELLO_TIMEOUT: Duration = Duration::from_secs(120);
/// The same for a PC with permanent access, whose Allow prompt (when it asks
/// at all) waits 120 s.
const DEVICE_HELLO_TIMEOUT: Duration = Duration::from_secs(150);

pub(crate) const ENDED_BY_SUPPORTER: &str = "ended by supporter";
pub(crate) const CONNECTION_LOST: &str = "connection lost";

/// The supporter's account on a relay.
#[derive(Clone, Debug)]
pub struct Relay {
    pub url: String,
    pub token: String,
}

/// How to connect. The default reaches nothing.
#[derive(Default)]
pub struct Options {
    /// `None`: only the local network.
    pub relay: Option<Relay>,
    /// The UDP port to look for PCs in the local network ([`lan::port`]);
    /// `None` switches the local network off.
    pub lan_port: Option<u16>,
    /// What the supporter is called in the local network, where nobody
    /// vouches for it.
    pub name: String,
    /// Asks the human supporter; `None` means Supervised and every change
    /// declined.
    pub approver: Option<Arc<dyn Approver>>,
    /// Receives one JSON line per request.
    pub audit: Option<Box<dyn Write + Send>>,
    /// The key and the paired PCs. They are read again for every use, so
    /// what another process imports or changes counts at once.
    pub files: Files,
}

/// Connects to PCs in the local network and through a relay.
pub struct Client {
    pub(crate) relay: Option<Relay>,
    lan_port: Option<u16>,
    name: String,
    pub(crate) approver: Option<Arc<dyn Approver>>,
    audit: Option<Mutex<Box<dyn Write + Send>>>,
    files: Files,
    /// The codes tried in the local network. The PC forgets its code with the
    /// first try, so whoever answers for one of them again is not the PC but
    /// may be after another guess at the code.
    tried: Mutex<HashSet<String>>,
    pub(crate) feed: Arc<Feed>,
}

/// What the search in the local network came to, when it did not connect.
enum Missed {
    /// Nobody answered.
    Nobody,
    Failed(Error),
}

/// Runs `f` unless `cancel` comes first.
pub(crate) async fn or_canceled<T>(cancel: &CancellationToken, f: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Canceled),
        r = f => r,
    }
}

/// Runs file work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Other(e.to_string()))?
}

impl Client {
    pub fn new(o: Options) -> Arc<Client> {
        Arc::new(Client {
            relay: o.relay.filter(|r| !r.url.is_empty()),
            lan_port: o.lan_port,
            name: o.name,
            approver: o.approver,
            audit: o.audit.map(Mutex::new),
            files: o.files,
            tried: Mutex::default(),
            feed: Arc::default(),
        })
    }

    pub(crate) fn api(&self) -> Option<relay::Api> {
        self.relay.as_ref().map(|r| relay::Api::new(&r.url, &r.token))
    }

    /// Looks which PCs are in the local network, if that is on.
    pub(crate) fn finder(&self) -> Option<Finder> {
        self.lan_port.map(|port| Finder { port, timeout: LAN_LIST })
    }

    /// Looks for one PC there, to connect to it.
    fn finder_of_one(&self) -> Option<Finder> {
        let timeout = if self.relay.is_some() { LAN_FIND } else { LAN_FIND_ONLY };
        self.finder().map(|f| Finder { timeout, ..f })
    }

    pub(crate) fn devices(&self) -> DeviceList {
        DeviceList::new(&self.files)
    }

    pub(crate) async fn key(&self) -> Result<SigningKey> {
        let files = self.files.clone();
        blocking(move || keys::load_or_create(&files).map_err(|e| Error::other("supporter key", e))).await
    }

    /// Writes `v` as one line of the audit log, if there is one.
    pub(crate) fn write_audit(&self, v: &impl Serialize) {
        if let (Some(w), Ok(mut b)) = (&self.audit, serde_json::to_vec(v)) {
            b.push(b'\n');
            let _ = w.lock().unwrap().write_all(&b);
        }
    }

    /// Pairs with the helper showing `code`, in the local network or else
    /// through the relay, asks the supporter for the session mode and requests
    /// the session. [`Error::Denied`] if the helpee refuses.
    ///
    /// Every handshake lets the other end check one guess at the code's secret
    /// half, whether it then admits a wrong guess or just hangs up. So there
    /// is one in the local network for each code, however many answer for it
    /// and however often this is called, and one through the relay.
    pub async fn connect(self: &Arc<Self>, cancel: &CancellationToken, code: &str) -> Result<Arc<Session>> {
        let (channel, secret) = code::parse_code(code)?;
        let (ch, impostor) = or_canceled(cancel, self.reach_code(&channel, &secret)).await?;
        // The session's reader starts now: it answers the relay's keepalive
        // pings while the supporter chooses the mode.
        let s = Session::new(self.clone(), ch).start(cancel, HELLO_TIMEOUT, false).await?;
        if let Some(ip) = impostor {
            let _ = s.impostor.set(ip);
        }
        Ok(s)
    }

    /// The channel to the PC and who answered for the code in the local
    /// network without proving to know it.
    async fn reach_code(&self, channel: &str, secret: &str) -> Result<(Channel, Option<IpAddr>)> {
        let code = format!("{channel}{secret}");
        let missed = match self.finder_of_one() {
            None => None,
            Some(_) if self.tried.lock().unwrap().contains(&code) => Some(Missed::Failed(Error::CodeUsed)),
            Some(f) => {
                let found = f.code(channel).await;
                let dial = |addr: SocketAddr| async move {
                    Ok((addr.ip(), lan::dial_code(addr, channel, &self.name).await.map_err(Error::Lan)?))
                };
                match first(found, dial, |_| false).await {
                    // Another call was faster.
                    Ok(_) if !self.tried.lock().unwrap().insert(code) => Some(Missed::Failed(Error::CodeUsed)),
                    // The handshake counts even if it is given up.
                    Ok((ip, conn)) => match pair(conn, secret, LAN_HANDSHAKE_TIMEOUT).await {
                        Ok(ch) => return Ok((ch, None)),
                        Err(e) => Some(Missed::Failed(Error::NotThePc { ip, cause: Box::new(e) })),
                    },
                    Err(m) => Some(m),
                }
            }
        };
        let Some(r) = &self.relay else {
            return Err(missed.map_or(Error::NoWayToConnect, |m| m.or(Error::CodeNotInLan)));
        };
        let through_relay = async {
            let conn = within(RELAY_TIMEOUT, relay::dial_supporter(&r.url, &r.token, channel)).await?;
            pair(conn, secret, HANDSHAKE_TIMEOUT).await
        };
        match through_relay.await {
            Err(e) if !matches!(e, Error::Relay(RelayError::BadToken | RelayError::RateLimited)) => match missed {
                // What answered in the local network matters more to the person
                // than that the relay did not get to the PC either.
                Some(Missed::Failed(m @ Error::NotThePc { .. })) => Err(m),
                _ => Err(e),
            },
            Err(e) => Err(e),
            Ok(ch) => match missed {
                Some(Missed::Failed(Error::NotThePc { ip, .. })) => Ok((ch, Some(ip))),
                _ => Ok((ch, None)),
            },
        }
    }

    /// Connects to the paired PC `d`, in the local network or else through the
    /// relay. Nothing is asked or sent before the PC has proved the key stored
    /// at pairing (and this supporter its own): a mismatch is
    /// [`SecureError::PeerKey`]. Then it goes on as [`Client::connect`].
    /// [`Error::PcBusy`] if someone else is connected to the PC,
    /// [`Error::PcRefused`] if the PC closes the connection before the session
    /// starts, [`Error::Denied`] if the person at the PC does not allow it.
    pub async fn connect_device(self: &Arc<Self>, cancel: &CancellationToken, d: &Device) -> Result<Arc<Session>> {
        let ch = or_canceled(cancel, self.reach_device(d)).await?;
        Session::new(self.clone(), ch).start(cancel, DEVICE_HELLO_TIMEOUT, true).await
    }

    async fn reach_device(&self, d: &Device) -> Result<Channel> {
        let id = d.id_bytes()?;
        let peer = d.key().ok_or_else(|| Error::Other(format!("the device list has no valid key for {:?}", d.name)))?;
        let key = self.key().await?;
        let shake = |conn: DynConn, limit| {
            let (key, peer) = (&key, &peer);
            async move {
                let r = timeout(limit, secure::pinned_handshake(conn.clone(), Role::Supporter, id, key, peer)).await;
                finish(conn, r, Error::DeviceHandshake)
            }
        };
        let wrong_key = |e: &Error| matches!(e, Error::DeviceHandshake(SecureError::PeerKey));
        let missed = match self.finder_of_one() {
            None => None,
            Some(f) => {
                let found = f.device(&d.id).await;
                let dial = |addr| async move {
                    let conn = lan::dial_device(addr, &d.id).await.map_err(Error::Lan)?;
                    shake(conn, LAN_HANDSHAKE_TIMEOUT).await
                };
                match first(found, dial, wrong_key).await {
                    Ok(ch) => return Ok(ch),
                    Err(m) => Some(m),
                }
            }
        };
        let Some(r) = &self.relay else {
            return Err(missed.map_or(Error::NoWayToConnect, |m| m.or(Error::DeviceNotInLan(d.name.clone()))));
        };
        match within(RELAY_DEVICE_TIMEOUT, relay::dial_supporter_device(&r.url, &r.token, &d.id)).await {
            Ok(conn) => shake(conn, HANDSHAKE_TIMEOUT).await,
            Err(e) => match missed {
                Some(Missed::Failed(m))
                    if wrong_key(&m)
                        && matches!(e, RelayError::NoSuchDevice | RelayError::DeviceOffline | RelayError::Conn(_)) =>
                {
                    Err(m)
                }
                _ => Err(e.into()),
            },
        }
    }
}

impl Missed {
    fn or(self, nobody: Error) -> Error {
        match self {
            Missed::Nobody => nobody,
            Missed::Failed(e) => e,
        }
    }
}

/// Authenticates with the code's secret half.
async fn pair(conn: DynConn, secret: &str, limit: Duration) -> Result<Channel> {
    let r = timeout(limit, secure::handshake(conn.clone(), Role::Supporter, secret)).await;
    finish(conn, r, Error::Pairing)
}

/// The channel of a finished handshake; after a failed one `conn` is closed.
fn finish(
    conn: DynConn,
    r: Result<Result<Channel, SecureError>, tokio::time::error::Elapsed>,
    err: fn(SecureError) -> Error,
) -> Result<Channel> {
    let e = match r {
        Ok(Ok(ch)) => return Ok(ch),
        Ok(Err(e)) => err(e),
        Err(_) => Error::HandshakeTimeout,
    };
    tokio::spawn(async move { conn.close().await });
    Err(e)
}

/// Tries the addresses until one works. One that takes long does not hold up
/// the next. If none works, the error is one that `telling` picks, or else the
/// last. One address of each PC comes first, so that a PC that answers with many
/// ports does not crowd out the others.
async fn first<T, F: Future<Output = Result<T>>>(
    found: Vec<SocketAddr>,
    dial: impl Fn(SocketAddr) -> F,
    telling: impl Fn(&Error) -> bool,
) -> Result<T, Missed> {
    let mut seen = HashMap::<IpAddr, usize>::new();
    let mut found: Vec<_> = found
        .into_iter()
        .map(|addr| {
            let n = seen.entry(addr.ip()).or_default();
            *n += 1;
            (*n, addr)
        })
        .collect();
    found.sort_by_key(|(n, _)| *n);
    let mut left = found.into_iter().map(|(_, addr)| addr).take(LAN_TRIES);
    let mut tries = FuturesUnordered::new();
    let mut error: Option<Error> = None;
    loop {
        tries.extend(left.next().map(&dial));
        let r = tokio::select! {
            r = tries.next() => match r {
                Some(r) => r,
                None => return Err(error.map_or(Missed::Nobody, Missed::Failed)),
            },
            _ = tokio::time::sleep(LAN_NEXT), if left.len() > 0 => continue,
        };
        match r {
            Ok(t) => return Ok(t),
            Err(e) if error.as_ref().is_some_and(&telling) && !telling(&e) => {}
            Err(e) => error = Some(e),
        }
    }
}

/// A connected session with one PC.
pub struct Session {
    pub(crate) client: Arc<Client>,
    ch: Arc<Channel>,
    /// Set by the manager before the session is shared; for approvals, the
    /// feed and the audit log.
    pub(crate) id: OnceLock<String>,
    /// Who answered for the code in the local network without proving to know it,
    /// before the PC was reached through the relay.
    impostor: OnceLock<IpAddr>,
    /// Why the human supporter could not be asked for the mode.
    cannot_ask: OnceLock<String>,
    hello: Mutex<proto::Hello>,
    /// Holds one request at a time.
    pub(crate) busy: Arc<Semaphore>,
    state: Mutex<State>,
    /// The session has ended.
    done: CancellationToken,
    /// The reader has stopped.
    reader_done: CancellationToken,
}

#[derive(Default)]
struct State {
    last_id: u64,
    waiters: HashMap<String, oneshot::Sender<Envelope>>,
    /// The ID of the request in flight.
    current: Option<String>,
    /// [`Session::end`] has been called.
    ending: bool,
    /// Why the session ended.
    reason: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session({})", self.id())
    }
}

impl Session {
    pub(crate) fn new(client: Arc<Client>, ch: Channel) -> Arc<Session> {
        let s = Arc::new(Session {
            client,
            ch: Arc::new(ch),
            id: OnceLock::new(),
            impostor: OnceLock::new(),
            cannot_ask: OnceLock::new(),
            hello: Mutex::default(),
            busy: Arc::new(Semaphore::new(1)),
            state: Mutex::default(),
            done: CancellationToken::new(),
            reader_done: CancellationToken::new(),
        });
        tokio::spawn(s.clone().read());
        s
    }

    /// Asks the supporter for the mode, requests the session and waits up to
    /// `wait` for the helper's hello. `device` says it is a PC with permanent
    /// access: one that closes the connection before hello refused it.
    pub(crate) async fn start(
        self: Arc<Self>,
        cancel: &CancellationToken,
        wait: Duration,
        device: bool,
    ) -> Result<Arc<Session>> {
        // The start message has no ID, so the answer comes to "".
        let reply = self.wait("");
        let ended = || match self.end_reason() {
            r if device && r == CONNECTION_LOST => Error::PcRefused,
            reason => Error::SessionEnded { reason },
        };

        let mode = match &self.client.approver {
            None => Mode::Supervised,
            Some(a) => tokio::select! {
                biased;
                _ = self.done.cancelled() => return Err(ended()),
                _ = cancel.cancelled() => Mode::Supervised,
                m = a.choose_mode() => m.unwrap_or_else(|e| {
                    if let Ok(CannotAsk(why)) = e.downcast() {
                        let _ = self.cannot_ask.set(why);
                    }
                    Mode::Supervised
                }),
            },
        };
        if self.has_ended() {
            return Err(ended());
        }
        if cancel.is_cancelled() {
            // No session is requested.
            self.shutdown(ENDED_BY_SUPPORTER);
            self.reader_done.cancelled().await;
            return Err(Error::Canceled);
        }
        if self.send(typ::START, "", &proto::Start { mode }).await.is_err() {
            self.shutdown(CONNECTION_LOST);
            return Err(ended());
        }

        let env = tokio::select! {
            biased;
            Ok(env) = reply => env,
            _ = self.done.cancelled() => return Err(ended()),
            _ = tokio::time::sleep(wait) => {
                self.abort().await;
                return Err(Error::NoAnswer);
            }
            _ = cancel.cancelled() => {
                self.abort().await;
                return Err(Error::Canceled);
            }
        };

        let refused = match env.typ.as_str() {
            typ::HELLO => {
                let hello: proto::Hello = match env.parse() {
                    Ok(h) => h,
                    Err(e) => {
                        self.abort().await;
                        return Err(Error::other("invalid hello", e));
                    }
                };
                if hello.mode != mode {
                    self.abort().await;
                    return Err(Error::Other(format!(
                        "helper started the session in {:?} mode, not {:?}",
                        hello.mode.as_str(),
                        mode.as_str()
                    )));
                }
                *self.hello.lock().unwrap() = hello;
                return Ok(self);
            }
            typ::DENIED => Error::Denied,
            typ::ERROR => match env.error_message().as_str() {
                proto::ERR_PC_BUSY => Error::PcBusy,
                proto::ERR_DATA_FOLDER_UNSAFE => Error::PcDataFolder,
                proto::ERR_SESSION_LOCK => Error::PcSessionLock,
                m => {
                    self.abort().await;
                    return Err(Error::Other(format!("unexpected \"error\" answer to start: {m}")));
                }
            },
            t => {
                self.abort().await;
                return Err(Error::Other(format!("unexpected {t:?} answer to start: {}", env.error_message())));
            }
        };
        self.shutdown("refused");
        self.reader_done.cancelled().await;
        Err(refused)
    }

    /// The one reader for the whole session: it hands replies to whoever waits
    /// for their message ID.
    async fn read(self: Arc<Self>) {
        let _done = self.reader_done.clone().drop_guard();
        loop {
            let b = tokio::select! {
                biased;
                _ = self.done.cancelled() => return,
                r = self.ch.recv() => r,
            };
            let Ok(b) = b else { return self.shutdown(CONNECTION_LOST) };
            let Ok(env) = proto::decode(&b) else { continue };
            if env.typ == typ::END {
                let reason = env.parse::<proto::End>().unwrap_or_default().reason;
                return self.shutdown(if reason.is_empty() { "ended by the helper" } else { &reason });
            }
            let w = self.state.lock().unwrap().waiters.remove(&env.id);
            if let Some(w) = w {
                let _ = w.send(env);
            }
        }
    }

    /// Registers for the reply with message ID `id`.
    pub(crate) fn wait(&self, id: &str) -> oneshot::Receiver<Envelope> {
        let (tx, rx) = oneshot::channel();
        self.state.lock().unwrap().waiters.insert(id.into(), tx);
        rx
    }

    pub(crate) fn forget(&self, id: &str) {
        self.state.lock().unwrap().waiters.remove(id);
    }

    pub(crate) async fn send(&self, typ: &str, id: &str, body: &impl Serialize) -> Result<(), SecureError> {
        self.send_raw(proto::encode(typ, id, body).map_err(|_| SecureError::Protocol("message not encodable"))?).await
    }

    pub(crate) async fn send_empty(&self, typ: &str, id: &str) -> Result<(), SecureError> {
        self.send_raw(proto::encode_empty(typ, id)).await
    }

    /// A send cut short kills the channel, so it goes on in a task of its own
    /// even if this future is dropped.
    async fn send_raw(&self, b: Vec<u8>) -> Result<(), SecureError> {
        let ch = self.ch.clone();
        match tokio::spawn(async move { timeout(SEND_TIMEOUT, ch.send(&b)).await }).await {
            Ok(Ok(r)) => r,
            _ => Err(SecureError::Protocol("sending took too long")),
        }
    }

    /// Marks the session ended and closes the channel. Only the first call has
    /// an effect.
    pub(crate) fn shutdown(&self, reason: &str) {
        {
            let mut st = self.state.lock().unwrap();
            if self.done.is_cancelled() {
                return;
            }
            st.reason = if st.ending { ENDED_BY_SUPPORTER } else { reason }.into();
            self.done.cancel();
        }
        // It may wait for the peer's close frame; nobody else needs to.
        let ch = self.ch.clone();
        tokio::spawn(async move { ch.close().await });
    }

    /// The session's ID, "" outside a [`crate::manager::Manager`].
    pub fn id(&self) -> &str {
        self.id.get().map_or("", String::as_str)
    }

    /// What the human supporter should know: about how the PC was reached, and
    /// that they can't be asked anything, so that every change is refused.
    pub fn warning(&self) -> Option<String> {
        let reached = self
            .impostor
            .get()
            .map(|ip| format!("warning: {ip} in the local network answered for this code but failed to prove it"));
        let ask = self.cannot_ask.get().map(|why| {
            format!("warning: the supporter can't be asked anything, so the session is Supervised and every change is refused: {why}")
        });
        match (reached, ask) {
            (Some(a), Some(b)) => Some(format!("{a}; {b}")),
            (a, b) => a.or(b),
        }
    }

    /// Describes the PC and the session's mode, which [`Session::set_supervised`]
    /// may have changed since the start.
    pub fn hello(&self) -> proto::Hello {
        self.hello.lock().unwrap().clone()
    }

    /// Cancelled once the session has ended.
    pub fn done(&self) -> &CancellationToken {
        &self.done
    }

    pub fn has_ended(&self) -> bool {
        self.done.is_cancelled()
    }

    /// Why the session ended; "" while it has not.
    pub fn end_reason(&self) -> String {
        self.state.lock().unwrap().reason.clone()
    }

    pub(crate) fn ended_err(&self) -> Error {
        Error::SessionEnded { reason: self.end_reason() }
    }

    /// Checks for a capability the helper must list. Every call that needs
    /// one does this before sending anything.
    pub(crate) fn need(&self, cap: &'static str) -> Result<()> {
        if self.hello.lock().unwrap().has(cap) {
            return Ok(());
        }
        Err(Error::TooOld(cap))
    }

    /// A new message ID: "r1", "r2", ….
    pub(crate) fn new_id(&self) -> String {
        let mut st = self.state.lock().unwrap();
        st.last_id += 1;
        format!("r{}", st.last_id)
    }

    pub(crate) fn set_current(&self, id: &str) {
        self.state.lock().unwrap().current = Some(id.into());
    }

    /// The request `id` is not the one in flight any more.
    pub(crate) fn clear_current(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        if st.current.as_deref() == Some(id) {
            st.current = None;
        }
    }

    /// Stops the request in flight, if any: the helper cancels it and answers
    /// it with an error, so its call returns [`Error::Stopped`]. That includes
    /// a request whose call was given up but which the helper still works on.
    /// Each press is recorded in the audit log and the feed. Only the human
    /// supporter stops requests; the agent has no tool for it.
    /// [`Error::TooOld`] if the helper can't stop a request.
    pub async fn stop_current(&self) -> Result<()> {
        if self.has_ended() {
            return Err(self.ended_err());
        }
        let mode = self.hello().mode;
        if let Err(e) = self.need(cap::CANCEL) {
            self.control(op::STOP, "", "", mode, Some(&e));
            return Err(e);
        }
        let current = self.state.lock().unwrap().current.clone();
        let Some(id) = current else {
            self.control(op::STOP, "", outcome::NOTHING_TO_STOP, mode, None);
            return Ok(());
        };
        // The helper ignores a cancel for a request that has finished meanwhile.
        if self.send_empty(typ::CANCEL, &id).await.is_err() {
            self.shutdown(CONNECTION_LOST);
            let e = self.ended_err();
            self.control(op::STOP, &id, "", mode, Some(&e));
            return Err(e);
        }
        self.control(op::STOP, &id, outcome::STOP_SENT, mode, None);
        Ok(())
    }

    /// Switches an Auto session to Supervised: every change after it needs
    /// the supporter's approval (a request already in flight keeps its mode).
    /// There is no way back to Auto, which only the helpee can allow, when the
    /// session starts. Each call is recorded in the audit log, and the feed
    /// shows it unless it failed. Only the human supporter changes the mode;
    /// the agent has no tool for it. An Auto session with a helper that can't
    /// switch fails closed: it is ended ([`Error::TooOldSoEnded`]).
    pub async fn set_supervised(&self, cancel: &CancellationToken) -> Result<()> {
        if self.has_ended() {
            return Err(self.ended_err());
        }
        let mode = self.hello().mode;
        if mode == Mode::Supervised {
            self.control(op::SET_MODE, "", outcome::ALREADY_SUPERVISED, mode, None);
            return Ok(());
        }
        let r = match self.need(cap::SET_MODE) {
            Ok(()) => self.ask_supervised(cancel).await,
            Err(_) => {
                let _ = self.end().await;
                Err(Error::TooOldSoEnded)
            }
        };
        if let Err(e) = r {
            self.control(op::SET_MODE, "", "", mode, Some(&e));
            return Err(e);
        }
        let before = std::mem::replace(&mut self.hello.lock().unwrap().mode, Mode::Supervised);
        // Another call may have got there first.
        let outcome = if before == Mode::Supervised { outcome::ALREADY_SUPERVISED } else { outcome::SUPERVISED };
        self.control(op::SET_MODE, "", outcome, Mode::Supervised, None);
        Ok(())
    }

    async fn ask_supervised(&self, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::Canceled);
        }
        let id = self.new_id();
        let reply = self.wait(&id);
        if self.send(typ::SET_MODE, &id, &proto::SetMode { mode: Mode::Supervised }).await.is_err() {
            self.shutdown(CONNECTION_LOST);
            return Err(self.ended_err());
        }
        let env = tokio::select! {
            biased;
            Ok(env) = reply => env,
            _ = self.done.cancelled() => return Err(self.ended_err()),
            _ = cancel.cancelled() => {
                self.forget(&id);
                return Err(Error::Canceled);
            }
        };
        match env.typ.as_str() {
            typ::MODE_SET => match env.parse::<proto::ModeSet>() {
                Ok(m) if m.mode == Mode::Supervised => Ok(()),
                _ => Err(Error::Other(format!(
                    "unexpected mode_set answer: {}",
                    env.body.as_deref().map_or("", |b| b.get())
                ))),
            },
            typ::ERROR => Err(Error::Helper(env.error_message())),
            t => Err(Error::Other(format!("unexpected {t:?} answer to set_mode"))),
        }
    }

    /// Ends the session, telling the helper, and waits (up to 5 s) for the
    /// helper to close the connection. Ending an ended session does nothing.
    pub async fn end(&self) -> Result<()> {
        if self.has_ended() {
            self.reader_done.cancelled().await;
            return Ok(());
        }
        self.state.lock().unwrap().ending = true;
        let r = timeout(END_TIMEOUT, async {
            self.send(typ::END, "", &proto::End { reason: ENDED_BY_SUPPORTER.into() }).await?;
            // Closing at once could drop the end frame on its way.
            self.done.cancelled().await;
            Ok(())
        })
        .await;
        self.shutdown(ENDED_BY_SUPPORTER);
        self.reader_done.cancelled().await;
        match r {
            Ok(Err(e)) => Err(Error::Other(SecureError::to_string(&e))),
            _ => Ok(()),
        }
    }

    /// Gives up on a session that never got going: tells the helper, without
    /// waiting for it to close (it may still be asking the helpee).
    async fn abort(&self) {
        let _ = self.send(typ::END, "", &proto::End { reason: ENDED_BY_SUPPORTER.into() }).await;
        self.shutdown(ENDED_BY_SUPPORTER);
        self.reader_done.cancelled().await;
    }
}

/// Whoever answers with many ports does not keep the PC from being tried.
#[tokio::test]
async fn one_address_of_each_pc_first() {
    let mut found: Vec<SocketAddr> = (1..=20).map(|port| ([10, 0, 0, 1], port).into()).collect();
    let pc = ([10, 0, 0, 2], 1).into();
    found.push(pc);
    let dialed = Mutex::new(vec![]);
    let dial = |addr| {
        dialed.lock().unwrap().push(addr);
        async move {
            if addr == pc {
                Ok(())
            } else {
                Err(Error::NoAnswer)
            }
        }
    };
    assert!(first(found.clone(), dial, |_| false).await.is_ok());
    assert_eq!(*dialed.lock().unwrap(), [found[0], pc]);
}
