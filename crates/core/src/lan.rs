//! Finding and connecting PCs in the local network, with no relay, account or
//! setup.
//!
//! The helped PC is the one that listens (it runs with administrator rights
//! and can open the Windows firewall for itself); the supporter only makes
//! outgoing connections.
//!
//! **Finding.** The supporter sends a small JSON question over UDP to port
//! [`PORT`] and the one after it: by broadcast and multicast, and, if that
//! does not find what is wanted, to each address of small networks (some
//! access points drop the first two; and an answer to a packet sent straight
//! to a PC always passes the supporter's firewall). A PC that offers what is
//! asked for answers with its TCP port. Questions name either a code's channel
//! (its first 4 digits, which are not secret) or a hash of a device ID with a
//! fresh nonce, so listening on the network does not reveal which PCs a
//! supporter can reach. The hello of a connection has such a hash too: anyone
//! can answer a question.
//!
//! **Connecting.** Over TCP, a hello from the supporter says what it wants,
//! the PC answers, and from then on both exchange the same end-to-end
//! encrypted messages as through a relay: the code's secret half or the
//! pinned keys authenticate both sides, so nothing found here has to be
//! trusted. The supporter's name in the hello is only a claim, and the
//! helpee is told so.
//!
//! Frames are a 4-byte big-endian length, a kind byte, and data. A message is
//! split into chunks; both sides ping, and a connection silent for
//! [`DEAD_AFTER`] is over.

use crate::{
    textsafe,
    transport::{ConnError, DynConn, MsgConn},
    CancellationToken,
};
use async_trait::async_trait;
use futures_util::{future::join_all, SinkExt, StreamExt};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpListener, TcpStream, UdpSocket,
    },
    sync::{mpsc, Mutex, Notify, Semaphore},
};
use tokio_util::{
    bytes::Bytes,
    codec::{FramedRead, FramedWrite, LengthDelimitedCodec},
};

/// The UDP port of the questions. `NEWHELP_LAN_PORT` overrides it, for tests.
/// The next one serves a second program on the same PC (a one-time helper
/// besides the service): a question sent straight to a PC reaches only one of
/// the programs that share a port.
pub const PORT: u16 = 47821;

/// Where a [`Host`] on Linux listens for connections: on the first of these
/// that is free, or, if none is, on any. The firewalls there are opened for
/// ports, so it must be known which. (Windows opens its firewall for the
/// program: any port will do.)
pub const TCP_PORTS: std::ops::RangeInclusive<u16> = 47823..=47838;

/// The multicast group of the questions (organization-local scope).
pub const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 78, 72);

/// How long a search for a code or a PC takes at most by default.
pub const FIND_TIMEOUT: Duration = Duration::from_millis(2000);

/// The protocol version in every message.
const VERSION: u32 = 1;

const MAX_DATAGRAM: usize = 1400;
const MAX_HELLO: usize = 4096;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PING_EVERY: Duration = Duration::from_secs(10);
/// A connection on which nothing arrived for this long is over.
pub const DEAD_AFTER: Duration = Duration::from_secs(30);
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Connections that have not said yet what they want, at most.
const MAX_PENDING: usize = 16;
/// Open connections from one address, at most: nobody can take all of the
/// places, neither the ones above nor those for the handshakes that follow.
const MAX_PER_ADDRESS: usize = 4;
/// Answers per second, at most: to one address (a search asks about ten
/// times), and to all.
const MAX_ANSWERS_EACH: u32 = 30;
const MAX_ANSWERS: u32 = 300;
/// Device tags in one question, at most (so that it fits a datagram).
const MAX_TAGS: usize = 24;
/// Networks of up to this many addresses are asked one by one.
const MAX_SWEEP: u32 = 1024;
const MAX_NAME: usize = 80;
/// How long the network may fail without a break before a [`Host`] counts as
/// failed.
const FAILED_AFTER: Duration = Duration::from_secs(10);

/// The port in use: [`PORT`] or `NEWHELP_LAN_PORT`.
pub fn port() -> u16 {
    std::env::var("NEWHELP_LAN_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT)
}

/// The two UDP ports in use: a program on a helped PC listens on one of them.
pub fn udp_ports() -> [u16; 2] {
    ports(port())
}

/// The two ports that questions go to.
fn ports(port: u16) -> [u16; 2] {
    [port, port.checked_add(1).unwrap_or(port - 1)]
}

#[derive(Debug, Serialize, Deserialize)]
struct Question {
    nh: u32,
    /// "code", "device" or "nearby".
    ask: String,
    /// Echoed in the answers; also the nonce of the tags.
    id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    channel: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Found {
    nh: u32,
    id: String,
    /// The TCP port.
    port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    channel: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    tag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    computer: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TcpHello {
    nh: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    channel: String,
    /// The [`device_tag`] of the PC, with a nonce of its own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    tag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    nonce: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    supporter: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TcpAnswer {
    ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    error: String,
}

/// Where a [`device_tag`] is used; one from a question is no use in a hello.
const QUESTION: &[u8] = b"nh-lan-device-v1\0";
const HELLO: &[u8] = b"nh-lan-hello-v1\0";

/// What stands for a device ID in a question or a hello with that nonce.
fn device_tag(what: &[u8], nonce: &str, device_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(what);
    h.update(nonce.as_bytes());
    h.update(b"\0");
    h.update(device_id.as_bytes());
    hex::encode(&h.finalize()[..16])
}

fn new_nonce() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// This PC's IPv4 networks: address, prefix length.
fn networks() -> Vec<(Ipv4Addr, u8)> {
    let Ok(ifs) = if_addrs::get_if_addrs() else { return vec![] };
    ifs.into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) if !a.ip.is_unspecified() => Some((a.ip, u32::from(a.netmask).count_ones() as u8)),
            _ => None,
        })
        .collect()
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

fn in_network(ip: Ipv4Addr, (net, prefix): (Ipv4Addr, u8)) -> bool {
    prefix > 0 && (u32::from(ip) ^ u32::from(net)) & mask(prefix) == 0
}

/// Whether `ip` is this PC or in one of the networks it is directly in. Both
/// ends talk to nobody else, whatever a firewall lets through.
fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => local_in(ip, &networks()),
        IpAddr::V6(_) => false,
    }
}

fn local_in(ip: Ipv4Addr, networks: &[(Ipv4Addr, u8)]) -> bool {
    ip.is_loopback() || networks.iter().any(|n| in_network(ip, *n))
}

// ---------------------------------------------------------------- the helped PC

/// A supporter that connected for something offered. Nothing is proved yet:
/// the handshake comes next, and `supporter` is only what they call
/// themselves (printable, at most 80 characters, maybe "").
pub struct Peer {
    pub conn: DynConn,
    pub supporter: String,
    pub addr: SocketAddr,
}

/// What a [`Host`] offers: a code (by its channel) or this PC itself (by its
/// device ID).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Offer {
    Code { channel: String },
    Device { id: String },
}

struct Shared {
    computer: String,
    tcp_port: u16,
    /// With each offer, a number that tells it from an earlier one of the same thing.
    offers: StdMutex<HashMap<Offer, (u64, mpsc::Sender<Peer>)>>,
}

/// Answers questions and accepts connections from the local network until it
/// is dropped. Several may run on one PC (the service and a one-time helper).
pub struct Host {
    shared: Arc<Shared>,
    stop: CancellationToken,
    failed: CancellationToken,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Something a [`Host`] offers, until this is dropped.
pub struct Offered {
    offer: Offer,
    number: u64,
    rx: mpsc::Receiver<Peer>,
    shared: Arc<Shared>,
}

impl Drop for Offered {
    fn drop(&mut self) {
        let mut offers = self.shared.offers.lock().unwrap();
        // The same thing may have been offered anew since.
        if offers.get(&self.offer).is_some_and(|(number, _)| *number == self.number) {
            offers.remove(&self.offer);
        }
    }
}

impl Offered {
    /// The next supporter to connect for it. A code is taken by the first
    /// one, even if they are gone again already (their connection is closed
    /// then): further connections for it are refused.
    pub async fn next(&mut self) -> Peer {
        match self.rx.recv().await {
            Some(p) => p,
            None => std::future::pending().await, // taken before, or offered anew
        }
    }
}

impl Host {
    /// Starts listening. `computer` is the name shown to supporters looking
    /// for nearby PCs that wait with a code. `port` is the UDP port (see
    /// [`port`]). On Windows, allow this program in the firewall first, or
    /// Windows asks the user.
    pub async fn start(computer: &str, port: u16) -> io::Result<Host> {
        let tcp = listen_tcp(if cfg!(windows) { None } else { Some(TCP_PORTS) }).await?;
        let udp = listen_udp(port)?;
        let shared = Arc::new(Shared {
            computer: textsafe::cut(computer, MAX_NAME),
            tcp_port: tcp.local_addr()?.port(),
            offers: StdMutex::default(),
        });
        let (stop, failed) = (CancellationToken::new(), CancellationToken::new());
        let (udp, tcp) = (answer_questions(udp, shared.clone()), accept_connections(tcp, shared.clone()));
        let (stopped, tell) = (stop.clone(), failed.clone().drop_guard());
        tokio::spawn(stopped.run_until_cancelled_owned(async move {
            let _tell = tell;
            tokio::select! {
                _ = udp => {}
                _ = tcp => {}
            }
        }));
        Ok(Host { shared, stop, failed })
    }

    /// Returns once the network has kept failing for a while (sockets can
    /// stop working for good, for example when Windows resets its network):
    /// nobody can connect any more, and a new `Host` is needed.
    pub async fn failed(&self) {
        self.failed.cancelled().await;
    }

    /// Offers `offer` until the result is dropped. Offering the same thing
    /// again replaces the earlier offer.
    pub fn offer(&self, offer: Offer) -> Offered {
        let (tx, rx) = mpsc::channel(4);
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        self.shared.offers.lock().unwrap().insert(offer.clone(), (number, tx));
        Offered { offer, number, rx, shared: self.shared.clone() }
    }
}

/// Listens on the first free port of `ports`, else on any.
async fn listen_tcp(ports: Option<std::ops::RangeInclusive<u16>>) -> io::Result<TcpListener> {
    for port in ports.into_iter().flatten() {
        if let Ok(l) = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            return Ok(l);
        }
    }
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await
}

/// The first program on a PC has the first port; further ones share the
/// second, and with it only what is broadcast.
fn listen_udp(port: u16) -> io::Result<UdpSocket> {
    let bind = |port, shared| {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_reuse_address(shared)?;
        s.set_nonblocking(true)?;
        s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
        UdpSocket::from_std(s.into())
    };
    let [first, second] = ports(port);
    bind(first, false).or_else(|_| bind(second, true))
}

/// Notices a socket that does nothing but fail: when the errors began and when
/// the last one was.
#[derive(Default)]
struct Failing(Option<(Instant, Instant)>);

impl Failing {
    /// Whether the errors, with this one at `now`, have gone on for
    /// [`FAILED_AFTER`].
    fn error(&mut self, now: Instant) -> bool {
        let began = match self.0 {
            Some((began, last)) if now - last < Duration::from_secs(1) => began,
            _ => now,
        };
        self.0 = Some((began, now));
        now - began > FAILED_AFTER
    }

    fn ok(&mut self) {
        self.0 = None;
    }
}

/// Counts the answers of one second.
struct Answers {
    since: Instant,
    each: HashMap<Ipv4Addr, u32>,
    all: u32,
    /// This PC's networks in that second.
    networks: Vec<(Ipv4Addr, u8)>,
}

impl Answers {
    fn new() -> Answers {
        Answers { since: Instant::now(), each: HashMap::new(), all: 0, networks: networks() }
    }

    /// Whether `ip` may have another answer, which then counts. Strangers from
    /// other networks get none and use up nothing.
    fn allow(&mut self, ip: IpAddr) -> bool {
        if self.since.elapsed() >= Duration::from_secs(1) {
            *self = Answers::new();
        }
        let IpAddr::V4(ip) = ip else { return false };
        if self.all >= MAX_ANSWERS || !local_in(ip, &self.networks) {
            return false;
        }
        let n = self.each.entry(ip).or_default();
        if *n >= MAX_ANSWERS_EACH {
            return false;
        }
        *n += 1;
        self.all += 1;
        true
    }
}

/// Runs until the socket has failed for good.
async fn answer_questions(udp: UdpSocket, shared: Arc<Shared>) {
    // For any datagram: Windows reports one that does not fit as an error, and
    // strangers must not be able to make the network look failed.
    let mut buf = vec![0u8; 1 << 16];
    let mut rejoin = tokio::time::interval(Duration::from_secs(30));
    let mut answers = Answers::new();
    let mut failing = Failing::default();
    loop {
        let (n, from) = tokio::select! {
            _ = rejoin.tick() => {
                // Networks come and go; joining twice is an error to ignore.
                for (ip, _) in networks() {
                    let _ = udp.join_multicast_v4(GROUP, ip);
                }
                continue;
            }
            r = udp.recv_from(&mut buf) => match r {
                Ok(x) => x,
                // On Windows a reset is "port unreachable" of an earlier answer.
                Err(e) => {
                    if e.kind() != io::ErrorKind::ConnectionReset && failing.error(Instant::now()) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            },
        };
        failing.ok();
        let Ok(q) = serde_json::from_slice::<Question>(&buf[..n]) else { continue };
        if q.nh != VERSION || q.id.len() > 64 {
            continue;
        }
        let Some(mut a) = shared.answer(&q) else { continue };
        if !answers.allow(from.ip()) {
            continue;
        }
        a.id = q.id;
        let _ = udp.send_to(&serde_json::to_vec(&a).expect("plain strings"), from).await;
    }
}

impl Shared {
    fn answer(&self, q: &Question) -> Option<Found> {
        let offers = self.offers.lock().unwrap();
        let mut a = Found {
            nh: VERSION,
            id: String::new(),
            port: self.tcp_port,
            channel: String::new(),
            tag: String::new(),
            computer: String::new(),
        };
        match q.ask.as_str() {
            "code" => {
                offers.contains_key(&Offer::Code { channel: q.channel.clone() }).then_some(())?;
                a.computer = self.computer.clone();
            }
            "nearby" => {
                // The newest code: the one on the screen.
                let codes = offers.iter().filter_map(|(o, (number, _))| match o {
                    Offer::Code { channel } => Some((number, channel)),
                    Offer::Device { .. } => None,
                });
                a.channel = codes.max()?.1.clone();
                a.computer = self.computer.clone();
            }
            "device" => {
                a.tag = offers.keys().find_map(|o| match o {
                    Offer::Device { id } => Some(device_tag(QUESTION, &q.id, id)).filter(|t| q.tags.contains(t)),
                    Offer::Code { .. } => None,
                })?;
            }
            _ => return None,
        }
        Some(a)
    }
}

/// The open connections of each address.
#[derive(Default)]
struct Places(StdMutex<HashMap<IpAddr, usize>>);

/// One of an address's connections, until this is dropped.
struct Place(Arc<Places>, IpAddr);

impl Places {
    fn take(self: &Arc<Self>, ip: IpAddr) -> Option<Place> {
        let mut open = self.0.lock().unwrap();
        let n = open.entry(ip).or_default();
        if *n >= MAX_PER_ADDRESS {
            return None;
        }
        *n += 1;
        Some(Place(self.clone(), ip))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.0 .0.lock().unwrap();
        if let Some(n) = open.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.1);
            }
        }
    }
}

/// Runs until the listener has failed for good.
async fn accept_connections(tcp: TcpListener, shared: Arc<Shared>) {
    let (pending, places) = (Arc::new(Semaphore::new(MAX_PENDING)), Arc::new(Places::default()));
    let mut failing = Failing::default();
    loop {
        let Ok((s, addr)) = tcp.accept().await else {
            if failing.error(Instant::now()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        failing.ok();
        if !is_local(addr.ip()) {
            continue;
        }
        let Some(place) = places.take(addr.ip()) else { continue };
        let Ok(permit) = pending.clone().try_acquire_owned() else { continue };
        let shared = shared.clone();
        tokio::spawn(async move {
            let _permit = permit;
            greet(LanConn::new(s, MAX_HELLO, Some(place)), addr, shared).await;
        });
    }
}

/// Reads the hello and hands the connection to whoever offers what it asks for.
async fn greet(conn: LanConn, addr: SocketAddr, shared: Arc<Shared>) -> Option<()> {
    let hello = tokio::time::timeout(HELLO_TIMEOUT, conn.read()).await.ok()?.ok()?;
    let hello: TcpHello = serde_json::from_slice(&hello).ok()?;
    if hello.nh != VERSION || hello.nonce.len() > 64 {
        return None;
    }
    let slot = {
        let mut offers = shared.offers.lock().unwrap();
        if hello.tag.is_empty() {
            // The first one takes the code.
            offers.remove(&Offer::Code { channel: hello.channel }).and_then(|(_, tx)| tx.try_reserve_owned().ok())
        } else {
            let asked = |o: &Offer| match o {
                Offer::Device { id } => device_tag(HELLO, &hello.nonce, id) == hello.tag,
                Offer::Code { .. } => false,
            };
            offers.iter().find(|(o, _)| asked(o)).and_then(|(_, (_, tx))| tx.clone().try_reserve_owned().ok())
        }
    };
    let answer = |ok, error: &str| serde_json::to_vec(&TcpAnswer { ok, error: error.into() }).expect("plain strings");
    let Some(slot) = slot else {
        conn.write(&answer(false, "not_found")).await.ok()?;
        conn.close().await;
        return None;
    };
    // From here on the code is used up, and whoever offered it must hear of it
    // even if the supporter is gone: then the handshake fails.
    let _ = tokio::time::timeout(HELLO_TIMEOUT, conn.write(&answer(true, ""))).await;
    conn.max.store(crate::transport::MAX_MESSAGE, std::sync::atomic::Ordering::Relaxed);
    slot.send(Peer { conn: Arc::new(conn), supporter: textsafe::cut(&hello.supporter, MAX_NAME), addr });
    Some(())
}

// ---------------------------------------------------------------- the supporter

#[derive(Debug, thiserror::Error)]
pub enum LanError {
    /// The PC no longer offers what was asked for (the code was just used).
    #[error("the PC in the local network no longer waits with this code")]
    NotOffered,
    #[error("connect in the local network: {0}")]
    Conn(String),
}

/// A PC that waits with a code, for the supporter to recognise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nearby {
    pub computer: String,
    /// The first half of its code.
    pub channel: String,
    pub addr: SocketAddr,
}

/// Looks for PCs in the local network.
#[derive(Clone, Debug)]
pub struct Finder {
    pub port: u16,
    pub timeout: Duration,
}

impl Default for Finder {
    fn default() -> Self {
        Finder { port: port(), timeout: FIND_TIMEOUT }
    }
}

impl Question {
    /// Whether `f` answers it.
    fn fits(&self, f: &Found) -> bool {
        match self.ask.as_str() {
            "device" => self.tags.contains(&f.tag),
            "nearby" => f.channel.len() == 4 && f.channel.bytes().all(|b| b.is_ascii_digit()),
            _ => true,
        }
    }
}

impl Finder {
    /// The PCs waiting with a code on `channel`: usually one, or none after
    /// [`Finder::timeout`]. Anyone in the network can answer, so try each.
    pub async fn code(&self, channel: &str) -> Vec<SocketAddr> {
        let q = Question { ask: "code".into(), channel: channel.into(), ..self.question() };
        self.ask(&q, |found| !found.is_empty()).await.into_iter().map(|(addr, _)| addr).collect()
    }

    /// Where the PC with that device ID may be. Anyone can claim to be it;
    /// the handshake shows.
    pub async fn device(&self, id: &str) -> Vec<SocketAddr> {
        let mut q = Question { ask: "device".into(), ..self.question() };
        q.tags = vec![device_tag(QUESTION, &q.id, id)];
        self.ask(&q, |found| !found.is_empty()).await.into_iter().map(|(addr, _)| addr).collect()
    }

    /// Which of the PCs with these device IDs seem to be in the local network.
    pub async fn devices(&self, ids: &[String]) -> Vec<String> {
        join_all(ids.chunks(MAX_TAGS).map(|ids| async move {
            let mut q = Question { ask: "device".into(), ..self.question() };
            q.tags = ids.iter().map(|id| device_tag(QUESTION, &q.id, id)).collect();
            let all = |found: &[(_, Found)]| q.tags.iter().all(|t| found.iter().any(|(_, f)| f.tag == *t));
            let found = self.ask(&q, all).await;
            ids.iter()
                .zip(&q.tags)
                .filter(|(_, t)| found.iter().any(|(_, f)| f.tag == **t))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        }))
        .await
        .concat()
    }

    /// Every PC in the local network that waits with a code.
    pub async fn nearby(&self) -> Vec<Nearby> {
        let q = Question { ask: "nearby".into(), ..self.question() };
        let mut v: Vec<_> = self
            .ask(&q, |_| false)
            .await
            .into_iter()
            .map(|(addr, f)| Nearby { computer: textsafe::cut(&f.computer, MAX_NAME), channel: f.channel, addr })
            .collect();
        v.sort_by(|a, b| (&a.computer, &a.channel).cmp(&(&b.computer, &b.channel)));
        v.dedup_by(|a, b| (&a.computer, &a.channel, a.addr.port()) == (&b.computer, &b.channel, b.addr.port()));
        v
    }

    fn question(&self) -> Question {
        Question { nh: VERSION, ask: String::new(), id: new_nonce(), channel: String::new(), tags: vec![] }
    }

    /// Asks the network until `enough` answers have come (then a moment
    /// longer, for others) or the timeout.
    async fn ask(&self, q: &Question, enough: impl Fn(&[(SocketAddr, Found)]) -> bool) -> Vec<(SocketAddr, Found)> {
        let msg = Arc::new(serde_json::to_vec(q).expect("plain strings"));
        debug_assert!(msg.len() <= MAX_DATAGRAM);
        let (tx, mut rx) = mpsc::channel::<(SocketAddr, Found)>(64);
        // Set when there is no need to ask the addresses one by one.
        let done = CancellationToken::new();
        let mut nets = networks();
        if !nets.iter().any(|(ip, _)| ip.is_loopback()) {
            nets.push((Ipv4Addr::LOCALHOST, 8));
        }
        let mut tasks = tokio::task::JoinSet::new();
        for net in nets {
            let (msg, tx, port, id, done) = (msg.clone(), tx.clone(), self.port, q.id.clone(), done.clone());
            tasks.spawn(async move {
                if let Ok(s) = ask_socket(net.0) {
                    tokio::join!(send_questions(&s, net, port, &msg, &done), read_answers(&s, &id, &tx));
                }
            });
        }
        drop(tx);

        let mut found: Vec<(SocketAddr, Found)> = Vec::new();
        let mut deadline = tokio::time::Instant::now() + self.timeout;
        while let Ok(Some((addr, f))) = tokio::time::timeout_at(deadline, rx.recv()).await {
            if found.len() < 256 && q.fits(&f) && !found.iter().any(|(a, _)| *a == addr) {
                found.push((addr, f));
                if enough(&found) {
                    done.cancel();
                    deadline = deadline.min(tokio::time::Instant::now() + Duration::from_millis(100));
                }
            }
        }
        found
    }
}

fn ask_socket(ip: Ipv4Addr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddrV4::new(ip, 0).into())?;
    let _ = s.set_broadcast(true);
    let _ = s.set_multicast_if_v4(&ip);
    let _ = s.set_multicast_loop_v4(true); // a helper on this same PC
    let _ = s.set_multicast_ttl_v4(1);
    UdpSocket::from_std(s.into())
}

/// The addresses of the network of `ip` that are asked one by one: all of a
/// small one. Of a larger one `near` asks for the 254 next to `ip`: a Linux
/// firewall lets no answer to a broadcast question through, only those to
/// questions sent straight to a PC.
fn sweep(ip: Ipv4Addr, prefix: u8, near: bool) -> Option<std::ops::Range<u32>> {
    let prefix = if !mask(prefix) < MAX_SWEEP {
        prefix
    } else if near {
        24
    } else {
        return None;
    };
    let net = u32::from(ip) & mask(prefix);
    (prefix < 31).then(|| net + 1..net + !mask(prefix))
}

/// Asks by broadcast and multicast, again and again since either can get lost,
/// and meanwhile, unless `done`, each address.
async fn send_questions(s: &UdpSocket, (ip, prefix): (Ipv4Addr, u8), port: u16, msg: &[u8], done: &CancellationToken) {
    let send = |to: Ipv4Addr| async move {
        for port in ports(port) {
            let _ = s.send_to(msg, (to, port)).await;
        }
    };
    if ip.is_loopback() {
        return send(ip).await;
    }
    let broadcast = Ipv4Addr::from(u32::from(ip) | !mask(prefix));
    let everybody = async {
        for wait in [0, 250, 350].into_iter().chain(std::iter::repeat(700)) {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            for to in [GROUP, broadcast, Ipv4Addr::BROADCAST] {
                send(to).await;
            }
        }
    };
    let each = async {
        let Some(addresses) = sweep(ip, prefix, cfg!(not(windows))) else { return };
        tokio::time::sleep(Duration::from_millis(600)).await;
        for (i, address) in addresses.enumerate() {
            if done.is_cancelled() {
                return;
            }
            send(Ipv4Addr::from(address)).await;
            if i % 32 == 31 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    tokio::join!(everybody, each);
}

async fn read_answers(s: &UdpSocket, id: &str, tx: &mpsc::Sender<(SocketAddr, Found)>) {
    let mut buf = [0u8; 2048];
    loop {
        match s.recv_from(&mut buf).await {
            Ok((n, from)) => {
                if let Ok(f) = serde_json::from_slice::<Found>(&buf[..n]) {
                    if f.nh == VERSION
                        && f.id == id
                        && f.port != 0
                        && is_local(from.ip())
                        && tx.send((SocketAddr::new(from.ip(), f.port), f)).await.is_err()
                    {
                        return;
                    }
                }
            }
            // On Windows "port unreachable" of an earlier question.
            Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

/// Connects to a PC found with [`Finder::code`], taking its code. `supporter`
/// is the name shown to the helpee.
pub async fn dial_code(addr: SocketAddr, channel: &str, supporter: &str) -> Result<DynConn, LanError> {
    dial(addr, TcpHello { nh: VERSION, channel: channel.into(), supporter: supporter.into(), ..Default::default() })
        .await
}

/// Connects to a PC found with [`Finder::device`].
pub async fn dial_device(addr: SocketAddr, id: &str) -> Result<DynConn, LanError> {
    let nonce = new_nonce();
    let tag = device_tag(HELLO, &nonce, id);
    dial(addr, TcpHello { nh: VERSION, tag, nonce, ..Default::default() }).await
}

async fn dial(addr: SocketAddr, hello: TcpHello) -> Result<DynConn, LanError> {
    let err = |e: &dyn std::fmt::Display| LanError::Conn(e.to_string());
    let connect = async {
        let s = TcpStream::connect(addr).await.map_err(|e| err(&e))?;
        let conn = LanConn::new(s, MAX_HELLO, None);
        conn.write(&serde_json::to_vec(&hello).expect("plain strings")).await.map_err(|e| err(&e))?;
        let a: TcpAnswer = serde_json::from_slice(&conn.read().await.map_err(|e| err(&e))?).map_err(|e| err(&e))?;
        if !a.ok {
            return Err(LanError::NotOffered);
        }
        conn.max.store(crate::transport::MAX_MESSAGE, std::sync::atomic::Ordering::Relaxed);
        Ok(Arc::new(conn) as DynConn)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, connect).await.map_err(|_| LanError::Conn("timed out".into()))?
}

// ---------------------------------------------------------------- the connection

const CHUNK: usize = 64 << 10;

/// Frame kinds.
const LAST: u8 = 0; // the last (or only) chunk of a message
const PING: u8 = 1;
const PONG: u8 = 2;
const MORE: u8 = 3; // a chunk with more to come

type Writer = FramedWrite<OwnedWriteHalf, LengthDelimitedCodec>;

/// A [`MsgConn`] over TCP with keepalive. Dropping it closes the socket.
struct LanConn {
    tx: Arc<Mutex<Writer>>,
    rx: Mutex<mpsc::Receiver<Result<Vec<u8>, ConnError>>>,
    /// The largest message; small until both sides know what this is about.
    max: Arc<std::sync::atomic::AtomicUsize>,
    /// close() was called.
    closed: CancellationToken,
    /// The tasks and the socket go.
    stop: CancellationToken,
    /// The reader has seen the end of the connection.
    ended: CancellationToken,
    /// Free again once this side has closed the connection.
    place: StdMutex<Option<Place>>,
}

impl Drop for LanConn {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl LanConn {
    fn new(s: TcpStream, max: usize, place: Option<Place>) -> LanConn {
        let _ = s.set_nodelay(true);
        let (r, w) = s.into_split();
        let codec = LengthDelimitedCodec::builder().max_frame_length(CHUNK + 1).new_codec();
        let tx = Arc::new(Mutex::new(FramedWrite::new(w, codec.clone())));
        let (msg_tx, msg_rx) = mpsc::channel(4);
        let c = LanConn {
            tx: tx.clone(),
            rx: Mutex::new(msg_rx),
            max: Arc::new(max.into()),
            closed: CancellationToken::new(),
            stop: CancellationToken::new(),
            ended: CancellationToken::new(),
            place: StdMutex::new(place),
        };
        let pong = Arc::new(Notify::new());
        tokio::spawn({
            let (max, closed, pong, ended) =
                (c.max.clone(), c.closed.clone(), pong.clone(), c.ended.clone().drop_guard());
            c.stop.clone().run_until_cancelled_owned(async move {
                let _ended = ended;
                if let Err(e) = read_frames(FramedRead::new(r, codec), &max, &closed, &pong, &msg_tx).await {
                    tokio::select! {
                        _ = msg_tx.send(Err(e)) => {}
                        _ = closed.cancelled() => {}
                    }
                }
            })
        });
        // Control frames have a task of their own: the reader must never wait
        // for a write.
        tokio::spawn(c.closed.child_token().run_until_cancelled_owned(c.stop.clone().run_until_cancelled_owned({
            let ended = c.ended.clone();
            async move {
                loop {
                    let kind = tokio::select! {
                        _ = ended.cancelled() => return,
                        _ = tokio::time::sleep(PING_EVERY) => PING,
                        _ = pong.notified() => PONG,
                    };
                    if tx.lock().await.send(Bytes::from(vec![kind])).await.is_err() {
                        return;
                    }
                }
            }
        })));
        c
    }
}

async fn read_frames(
    mut r: FramedRead<OwnedReadHalf, LengthDelimitedCodec>,
    max: &std::sync::atomic::AtomicUsize,
    closed: &CancellationToken,
    pong: &Notify,
    out: &mpsc::Sender<Result<Vec<u8>, ConnError>>,
) -> Result<(), ConnError> {
    let mut msg = Vec::new();
    loop {
        let f = match tokio::time::timeout(DEAD_AFTER, r.next()).await {
            Err(_) => return Err(ConnError::Other("the other side no longer answers".into())),
            Ok(None) => return Err(ConnError::Closed),
            Ok(Some(f)) => f?,
        };
        let (Some(&kind), data) = (f.first(), f.get(1..).unwrap_or_default()) else {
            return Err(ConnError::Other("empty frame".into()));
        };
        match kind {
            PING => pong.notify_one(),
            PONG => {}
            LAST | MORE => {
                if closed.is_cancelled() {
                    continue; // only waiting for the end
                }
                msg.extend_from_slice(data);
                if msg.len() > max.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(ConnError::TooLarge(msg.len()));
                }
                if kind == LAST {
                    tokio::select! {
                        r = out.send(Ok(std::mem::take(&mut msg))) => if r.is_err() { return Ok(()) },
                        _ = closed.cancelled() => {}
                    }
                }
            }
            k => return Err(ConnError::Other(format!("unknown frame kind {k}"))),
        }
    }
}

#[async_trait]
impl MsgConn for LanConn {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(ConnError::Closed),
            m = async { self.rx.lock().await.recv().await } => m.unwrap_or(Err(ConnError::Closed)),
        }
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        if b.len() > self.max.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ConnError::TooLarge(b.len()));
        }
        let write = async {
            let mut tx = self.tx.lock().await;
            let mut chunks = b.chunks(CHUNK).peekable();
            if chunks.peek().is_none() {
                return tx.send(Bytes::from(vec![LAST])).await;
            }
            while let Some(c) = chunks.next() {
                let kind = if chunks.peek().is_some() { MORE } else { LAST };
                tx.send(Bytes::from([&[kind], c].concat())).await?;
            }
            Ok::<(), io::Error>(())
        };
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(ConnError::Closed),
            _ = self.ended.cancelled() => Err(ConnError::Closed), // also a dead peer that blocks the write
            r = write => Ok(r?),
        }
    }

    async fn close(&self) {
        self.closed.cancel();
        drop(self.place.lock().unwrap().take());
        // Closing the socket with data unread could cut off what was sent:
        // say that this side is done and wait for the other side's end.
        let _ = tokio::time::timeout(CLOSE_WAIT, async {
            let _ = SinkExt::<Bytes>::close(&mut *self.tx.lock().await).await;
            self.ended.cancelled().await;
        })
        .await;
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// A port no other test uses: they run at the same time.
    fn free_port() -> u16 {
        std::net::UdpSocket::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port()
    }

    #[tokio::test]
    async fn finds_connects_and_takes_the_code_once() {
        let port = free_port();
        let (h1, h2) = (Host::start("PC-1\n", port).await.unwrap(), Host::start("PC-2", port).await.unwrap());
        let mut code = h1.offer(Offer::Code { channel: "4829".into() });
        let mut dev = h2.offer(Offer::Device { id: "d1".into() });
        let f = Finder { port, timeout: Duration::from_millis(1500) };

        let near = f.nearby().await;
        assert_eq!(
            near.iter().map(|n| (n.computer.as_str(), n.channel.as_str())).collect::<Vec<_>>(),
            [("PC-1", "4829")]
        );
        assert_eq!(f.devices(&["d0".into(), "d1".into()]).await, ["d1"]);
        assert!(Finder { timeout: Duration::from_millis(300), ..f.clone() }.code("0000").await.is_empty());

        let addrs = f.code("4829").await;
        let c = dial_code(addrs[0], "4829", "Tom\u{202E}").await.unwrap();
        let p = code.next().await;
        assert_eq!(p.supporter, "Tom");
        // Large messages both ways at once.
        let big = vec![7u8; 5 << 20];
        let (a, b, x, y) = tokio::join!(c.write(&big), p.conn.write(&big), c.read(), p.conn.read());
        a.unwrap();
        b.unwrap();
        assert!(x.unwrap() == big && y.unwrap() == big);
        assert!(matches!(dial_code(addrs[0], "4829", "Eve").await, Err(LanError::NotOffered)));

        // What was written before the close arrives.
        c.write(b"bye").await.unwrap();
        let c2 = c.clone();
        let closing = tokio::spawn(async move { c2.close().await });
        assert_eq!(p.conn.read().await.unwrap(), b"bye");
        assert!(matches!(p.conn.read().await, Err(ConnError::Closed)));
        p.conn.close().await;
        closing.await.unwrap();
        assert!(c.write(b"x").await.is_err());

        for _ in 0..2 {
            let d = dial_device(f.device("d1").await[0], "d1").await.unwrap();
            d.write(b"m1").await.unwrap();
            assert_eq!(dev.next().await.conn.read().await.unwrap(), b"m1");
        }
        // Offered anew: the end of the earlier offer changes nothing.
        let again = h2.offer(Offer::Device { id: "d1".into() });
        drop(dev);
        assert!(!f.device("d1").await.is_empty());
        drop(again);
        assert!(Finder { timeout: Duration::from_millis(300), ..f }.device("d1").await.is_empty());
    }

    #[test]
    fn lasting_errors_are_a_failure() {
        let (mut f, mut now) = (Failing::default(), Instant::now());
        let mut errors = |f: &mut Failing, n: u32, apart: u64| {
            (0..n).any(|_| {
                now += Duration::from_millis(apart);
                f.error(now)
            })
        };
        assert!(!errors(&mut f, 50, 2000), "single errors far apart");
        assert!(!errors(&mut f, 90, 100));
        f.ok();
        assert!(!errors(&mut f, 90, 100));
        assert!(errors(&mut f, 20, 100));
    }

    #[tokio::test]
    async fn strangers_cannot_send_much() {
        let port = free_port();
        let h = Host::start("PC", port).await.unwrap();
        let _code = h.offer(Offer::Code { channel: "1111".into() });
        let s = TcpStream::connect(("127.0.0.1", h.shared.tcp_port)).await.unwrap();
        let c = LanConn::new(s, 1 << 20, None);
        c.write(&vec![b'x'; MAX_HELLO + 1]).await.unwrap();
        assert!(c.read().await.is_err());
        // The code is still there, and one address can't take all the places.
        let addr = ([127, 0, 0, 1], h.shared.tcp_port).into();
        let mut open = Vec::new();
        for _ in 0..MAX_PER_ADDRESS + 1 {
            open.push(TcpStream::connect(addr).await.unwrap());
        }
        assert!(matches!(dial_code(addr, "1111", "").await, Err(LanError::Conn(_))));
        drop(open);
        for _ in 0..100 {
            match dial_code(addr, "1111", "").await {
                Ok(_) => return,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        panic!("the places are not free again");
    }

    /// They are read in full, so they are no error on Windows either.
    #[tokio::test]
    async fn large_datagrams_are_no_trouble() {
        let port = free_port();
        let h = Host::start("PC", port).await.unwrap();
        let _code = h.offer(Offer::Code { channel: "1111".into() });
        let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let q = format!(r#"{:3000}{{"nh":1,"ask":"code","id":"x","channel":"1111"}}"#, "");
        s.send_to(q.as_bytes(), (Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let mut b = [0; 2048];
        let answer = tokio::time::timeout(Duration::from_secs(5), s.recv(&mut b)).await;
        assert!(answer.expect("no answer").is_ok());
    }

    #[test]
    fn answers_are_shared_out() {
        let mut a = Answers::new();
        a.networks = vec![(Ipv4Addr::new(192, 168, 1, 1), 24)];
        let ask = |a: &mut Answers, last| (0..100).filter(|_| a.allow(Ipv4Addr::new(192, 168, 1, last).into())).count();
        assert!(!a.allow(Ipv4Addr::new(192, 168, 2, 1).into()) && a.all == 0);
        assert_eq!((ask(&mut a, 7), ask(&mut a, 8)), (30, 30));
        assert_eq!((10..30).map(|i| ask(&mut a, i)).sum::<usize>(), 240);
        a.since = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert!(a.allow(Ipv4Addr::LOCALHOST.into()));
    }

    /// Whoever takes a code is handed over even if they are gone at once.
    #[tokio::test]
    async fn a_code_is_never_lost() {
        let h = Host::start("PC", free_port()).await.unwrap();
        for i in 0..20 {
            let mut code = h.offer(Offer::Code { channel: "1111".into() });
            let mut s = TcpStream::connect(("127.0.0.1", h.shared.tcp_port)).await.unwrap();
            socket2::SockRef::from(&s).set_linger(Some(Duration::ZERO)).unwrap();
            let hello = br#"{"nh":1,"channel":"1111"}"#;
            s.write_all(&[&[0, 0, 0, hello.len() as u8 + 1, LAST], &hello[..]].concat()).await.unwrap();
            if i % 2 == 0 {
                tokio::task::yield_now().await;
            }
            drop(s);
            // A reset may destroy the hello before it is read: no code is taken then.
            tokio::time::sleep(Duration::from_millis(20)).await;
            if h.shared.offers.lock().unwrap().is_empty() {
                let p = tokio::time::timeout(Duration::from_secs(2), code.next()).await.expect("the code is lost");
                while p.conn.read().await.is_ok() {}
            }
        }
    }

    /// Each of two programs on one PC gets the questions sent straight to it,
    /// and the newest code is the one shown.
    #[tokio::test]
    async fn two_programs_on_one_pc() {
        let port = free_port();
        let (h1, h2) = (Host::start("", port).await.unwrap(), Host::start("PC", port).await.unwrap());
        let _dev = h1.offer(Offer::Device { id: "d1".into() });
        let codes: Vec<_> = (0..30).map(|i| h2.offer(Offer::Code { channel: format!("{:04}", i * 7 % 30) })).collect();
        let f = Finder { port, ..Finder::default() };
        for (q, port) in [
            (Question { ask: "nearby".into(), ..f.question() }, h2.shared.tcp_port),
            (
                Question {
                    ask: "device".into(),
                    id: "n".into(),
                    tags: vec![device_tag(QUESTION, "n", "d1")],
                    ..f.question()
                },
                h1.shared.tcp_port,
            ),
        ] {
            let s = ask_socket(Ipv4Addr::LOCALHOST).unwrap();
            send_questions(&s, (Ipv4Addr::LOCALHOST, 8), f.port, &serde_json::to_vec(&q).unwrap(), &Default::default())
                .await;
            let mut buf = [0u8; 2048];
            let answer = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(n) = s.recv(&mut buf).await {
                        return n;
                    }
                }
            });
            let n = answer.await.expect("no answer");
            let a: Found = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(a.port, port);
            assert!(a.channel.is_empty() || a.channel == format!("{:04}", 29 * 7 % 30), "{}", a.channel);
        }
        drop(codes);
    }

    /// Someone who answers every question learns no device ID.
    #[tokio::test]
    async fn an_impostor_learns_no_id() {
        let udp = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let tcp = TcpListener::bind("0.0.0.0:0").await.unwrap();
        let tcp_port = tcp.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from)) = udp.recv_from(&mut buf).await else { continue };
                let q: Question = serde_json::from_slice(&buf[..n]).unwrap();
                for tag in ["wrong".to_string(), q.tags[0].clone()] {
                    let port = if tag == "wrong" { 1 } else { tcp_port };
                    let a = serde_json::json!({"nh": 1, "id": q.id, "port": port, "tag": tag});
                    let _ = udp.send_to(a.to_string().as_bytes(), from).await;
                }
            }
        });
        let id = "07".repeat(16);
        let found = Finder { port, timeout: Duration::from_secs(1) }.device(&id).await;
        assert!(!found.is_empty() && found.iter().all(|a| a.port() == tcp_port), "{found:?}");
        let dial = tokio::spawn(dial_device_owned(found[0], id.clone()));
        let conn = LanConn::new(tcp.accept().await.unwrap().0, MAX_HELLO, None);
        let hello = String::from_utf8(conn.read().await.unwrap()).unwrap();
        assert!(hello.contains("\"tag\"") && !hello.contains(&id), "{hello}");
        drop(conn);
        assert!(dial.await.unwrap().is_err());
    }

    async fn dial_device_owned(addr: SocketAddr, id: String) -> Result<DynConn, LanError> {
        dial_device(addr, &id).await
    }

    #[test]
    fn local_networks() {
        let net = (Ipv4Addr::new(192, 168, 1, 7), 24);
        assert!(in_network(Ipv4Addr::new(192, 168, 1, 200), net));
        assert!(!in_network(Ipv4Addr::new(192, 168, 2, 200), net));
        assert!(!in_network(Ipv4Addr::new(8, 8, 8, 8), (Ipv4Addr::new(10, 0, 0, 1), 0)));
        assert!(is_local("127.0.0.1".parse().unwrap()));
        assert!(!is_local("8.8.8.8".parse().unwrap()));
    }

    /// Tests on one PC work over loopback, too: this one asks the system for
    /// the address that others see.
    #[test]
    fn this_pc_is_in_its_networks() {
        if std::env::var_os("WINEPREFIX").is_some() {
            return; // Wine lists no networks where the kernel has no IPv6.
        }
        let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if s.connect("192.0.2.1:9").is_err() {
            return; // no network
        }
        let IpAddr::V4(ip) = s.local_addr().unwrap().ip() else { panic!() };
        let nets = networks();
        assert!(nets.iter().any(|(net, prefix)| *net == ip && (1..=32).contains(prefix)), "{ip} in {nets:?}");
        assert!(is_local(ip.into()));
    }

    #[test]
    fn who_is_asked_one_by_one() {
        let asked = |ip: [u8; 4], prefix, near| {
            sweep(ip.into(), prefix, near).map(|r| (Ipv4Addr::from(r.start).to_string(), r.len()))
        };
        for near in [false, true] {
            assert_eq!(asked([192, 168, 1, 7], 24, near), Some(("192.168.1.1".into(), 254)));
            assert_eq!(asked([10, 1, 7, 7], 22, near), Some(("10.1.4.1".into(), 1022)));
            assert_eq!(asked([10, 1, 7, 7], 30, near), Some(("10.1.7.5".into(), 2)));
            assert_eq!(asked([10, 1, 7, 7], 31, near), None);
            assert_eq!(asked([10, 1, 7, 7], 32, near), None);
        }
        assert_eq!(asked([172, 17, 3, 9], 16, false), None);
        assert_eq!(asked([172, 17, 3, 9], 16, true), Some(("172.17.3.1".into(), 254)));
    }

    #[tokio::test]
    async fn listens_where_a_firewall_can_let_it() {
        let taken = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        let port = |l: &TcpListener| l.local_addr().unwrap().port();
        let first = port(&taken);
        // Whatever comes after it may be in use as well.
        let got = port(&listen_tcp(Some(first..=first.saturating_add(20))).await.unwrap());
        assert_ne!(got, first);
        let other = port(&listen_tcp(Some(first..=first)).await.unwrap());
        assert!(other != first && other != 0, "none of them is free");
        assert!(port(&listen_tcp(None).await.unwrap()) != 0);
        assert!(!TCP_PORTS.contains(&PORT) && !ports(PORT).iter().any(|p| TCP_PORTS.contains(p)));
    }

    #[test]
    fn questions_fit_a_datagram() {
        let f = Finder::default();
        let mut q = Question { ask: "device".into(), ..f.question() };
        q.tags = vec![device_tag(QUESTION, &q.id, "x"); MAX_TAGS];
        assert!(serde_json::to_vec(&q).unwrap().len() <= MAX_DATAGRAM);
    }
}
