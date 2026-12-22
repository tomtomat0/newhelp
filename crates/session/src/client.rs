//! Waiting for a supporter: [`run_client`] shows a code, at the relay and in
//! the local network, and serves the first supporter who proves they know it.

use crate::session::{serve, CancelReason, Deps, ServeError, Supporter};
use futures_util::{
    future::{pending, select_all, BoxFuture},
    stream::FuturesUnordered,
    FutureExt, StreamExt,
};
use nh_core::{
    code,
    lan::{Host, Offer, Offered, Peer},
    relay_client::{dial_helper, within, HelperConn, RelayError},
    secure::{handshake, Channel, Role},
    transport::DynConn,
};
use std::{io, sync::Arc, time::Duration};
use tokio::time::{sleep, sleep_until, timeout, Instant};

/// The wait before the next attempt after a failure: from the first to the
/// second, doubling with each failure in a row.
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A connection to the relay, or listening in the local network, that lasted
/// this long starts the wait over.
const LASTED: Duration = Duration::from_secs(60);
/// How many failed attempts in a row to reach the relay, or to listen in the
/// local network, are accepted before giving up, if the other is no help.
const MAX_CONNECT_FAILURES: u32 = 10;
/// How many failed handshakes are accepted over each way before the helpee is
/// asked ([`Deps::wait_retry`]). Each one is a guess at the code by whoever
/// claimed it.
const MAX_HANDSHAKE_FAILURES: u32 = 5;

/// Where a shown code works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// At the relay and, unless switched off or given up after too many wrong
    /// guesses there, in the local network.
    Everywhere,
    /// In the local network; no relay is configured.
    LanNoRelay,
    /// In the local network; the relay can't be reached at the moment.
    LanRelayDown,
}

#[derive(Clone, Debug)]
pub struct ClientOpts {
    /// "": none.
    pub relay_url: String,
    /// Whether supporters in the local network can connect directly.
    pub lan: bool,
    /// The UDP port for that, usually [`nh_core::lan::port`].
    pub lan_port: u16,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("could not connect to the relay: {0}")]
    RelayUnreachable(RelayError),
    /// There is no relay, and the local network can't be used.
    #[error("could not listen in the local network: {0}")]
    Lan(io::Error),
    #[error("no relay is configured and the local network is switched off")]
    NoConnection,
    #[error("{0} connection attempts in a row failed")]
    TooManyFailures(u32),
    /// [`Deps::wait_retry`] gave up.
    #[error("{0}")]
    Retry(anyhow::Error),
    /// Cancelled before a supporter had connected.
    #[error("cancelled")]
    Cancelled,
    /// The session's result.
    #[error(transparent)]
    Serve(#[from] ServeError),
}

/// Waits for a supporter, showing codes through `on_code`, and serves the
/// first one who proves they know a code, returning [`serve`]'s result.
///
/// A code comes from the relay and works in the local network too. Without a
/// relay, or while it can't be reached, the code works in the local network
/// only. In the latter case the relay is tried again in the background; when
/// it answers, a new code that works everywhere is shown, and the one shown
/// before goes on working in the local network. The same goes for the local
/// network: if it fails, it is tried again, and the codes work there again.
///
/// Whoever claims a code has one try, and then there is a new code:
///
///   - Whoever claims one at the relay, for which they need an account, uses up
///     all codes shown so far.
///   - Anyone in the local network can claim one there. That uses up this code
///     in the local network, but not at the relay: a stranger can't keep out
///     the supporter who was just told the code.
///   - A code that expires unclaimed is no failure: the next one comes at once.
///   - After a failed handshake (a wrong code, or a supporter that drops or
///     stalls) it backs off before the next code: 1 s, doubling up to 30 s for
///     failures in a row.
///   - After [`MAX_HANDSHAKE_FAILURES`] failures in the local network codes
///     work only at the relay. Without one, or after as many failures at the
///     relay, no more codes are shown until [`Deps::wait_retry`] returns
///     (giving up if it returns an error or is `None`); then all starts over.
///   - Trouble with the relay or the local network backs off too. If only one
///     of them is there to be used, it gives up after
///     [`MAX_CONNECT_FAILURES`] failures in a row.
pub async fn run_client(
    cancel: &CancelReason,
    opts: ClientOpts,
    d: Deps,
    on_code: impl Fn(&str, Reach),
) -> Result<(), ClientError> {
    run_with(cancel, opts, d, on_code, Timing::default()).await
}

/// The time limits; tests set their own.
struct Timing {
    /// Bounds connecting to the relay. Checking its certificate alone can take
    /// Windows 10 s.
    dial: Duration,
    /// How long a code waits for the relay before one is shown that works in
    /// the local network only.
    patience: Duration,
    /// Bounds the key exchange once a supporter has claimed the code, so that
    /// one who stalls can't leave the helper waiting.
    handshake: Duration,
    /// The same in the local network, where answers take milliseconds.
    lan_handshake: Duration,
    /// How long a code works; the relay limits its own ones to the same time.
    ttl: Duration,
    /// How much longer the relay may take to end its codes: if nothing is heard
    /// of that, the connection is dead.
    grace: Duration,
    /// Waits out a backoff.
    sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            dial: Duration::from_secs(30),
            patience: Duration::from_secs(10),
            handshake: Duration::from_secs(60),
            lan_handshake: Duration::from_secs(10),
            ttl: Duration::from_secs(600),
            grace: Duration::from_secs(30),
            sleep: Arc::new(|d| sleep(d).boxed()),
        }
    }
}

async fn run_with(
    cancel: &CancelReason,
    opts: ClientOpts,
    d: Deps,
    on_code: impl Fn(&str, Reach),
    timing: Timing,
) -> Result<(), ClientError> {
    let connected = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(ClientError::Cancelled),
        r = connect(&opts, &d, &on_code, &timing) => r,
    };
    let (ch, supporter) = connected?;
    let ch = Arc::new(ch);
    let r = serve(cancel, ch.clone(), &supporter, d).await;
    ch.close().await;
    Ok(r?)
}

/// Shows codes until a supporter has proved they know one.
async fn connect(
    opts: &ClientOpts,
    d: &Deps,
    on_code: &impl Fn(&str, Reach),
    timing: &Timing,
) -> Result<(Channel, Supporter), ClientError> {
    let relay = !opts.relay_url.is_empty();
    let host = match opts.lan {
        true => match Host::start(&d.info.computer, opts.lan_port).await {
            Err(e) if !relay => return Err(ClientError::Lan(e)),
            r => r.ok(), // the relay alone will do for now
        },
        false if !relay => return Err(ClientError::NoConnection),
        false => None,
    };
    let w = Waiting {
        opts,
        d,
        on_code,
        timing,
        codes: Vec::new(),
        shown: None,
        handshakes: FuturesUnordered::new(),
        pause: None,
        guesses: Guesses::default(),
        relay: Way::default(),
        relay_down: false,
        patience: None,
        host,
        lan: Way::default(),
    };
    w.run().await
}

/// The wait after each failure in a row.
struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(MIN_BACKOFF)
    }
}

impl Backoff {
    fn next(&mut self) -> Duration {
        let wait = self.0;
        self.0 = (2 * wait).min(MAX_BACKOFF);
        wait
    }
}

/// A code that can be claimed.
struct Code {
    channel: String,
    secret: String,
    /// The connection on which the relay says who claims it.
    relay: Option<HelperConn>,
    /// Whether it is for the local network too, where nobody has claimed it yet.
    lan: bool,
    /// The offer there, while there is a [`Host`].
    offered: Option<Offered>,
    until: Instant,
}

impl Code {
    fn expiry(&self, grace: Duration) -> Instant {
        self.until + if self.relay.is_some() { grace } else { Duration::ZERO }
    }
}

/// What happened to a code.
enum Claim {
    /// By the relay's account of this name; an error if it expired or the
    /// relay is gone.
    Relay(Result<String, RelayError>),
    Lan(Peer),
}

/// The next thing to happen to one of the codes, and the code's index. What
/// the relay says comes first.
async fn claim(codes: &mut [Code]) -> (usize, Claim) {
    let (mut relay, mut lan) = (Vec::new(), Vec::new());
    for (i, c) in codes.iter_mut().enumerate() {
        if let Some(conn) = &c.relay {
            relay.push(async move { (i, Claim::Relay(conn.wait_paired().await)) }.boxed());
        }
        if let Some(offered) = &mut c.offered {
            lan.push(async move { (i, Claim::Lan(offered.next().await)) }.boxed());
        }
    }
    relay.append(&mut lan);
    if relay.is_empty() {
        return pending().await;
    }
    select_all(relay).await.0
}

/// A way to be reached that is being set up, and the trouble with that.
struct Way<'a, T, E> {
    /// Under way, maybe after a wait.
    next: Option<BoxFuture<'a, Result<T, E>>>,
    /// Failed attempts in a row.
    failures: u32,
    backoff: Backoff,
    /// When it was last there.
    since: Option<Instant>,
}

impl<T, E> Default for Way<'_, T, E> {
    fn default() -> Self {
        Way { next: None, failures: 0, backoff: Backoff::default(), since: None }
    }
}

impl<T, E> Way<'_, T, E> {
    fn up(&mut self) {
        (self.failures, self.since) = (0, Some(Instant::now()));
    }

    fn lost(&mut self) {
        if self.since.is_some_and(|t| t.elapsed() >= LASTED) {
            self.backoff = Backoff::default();
        }
    }
}

/// Failed handshakes since the helpee was last asked.
#[derive(Default)]
struct Guesses {
    relay: u32,
    lan: u32,
    backoff: Backoff,
}

/// How a handshake went: the session's channel, or `None`.
struct Shaken {
    lan: bool,
    done: Option<(Channel, Supporter)>,
}

struct Waiting<'a, F> {
    opts: &'a ClientOpts,
    d: &'a Deps,
    on_code: &'a F,
    timing: &'a Timing,
    /// The codes that can still be claimed, the newest last.
    codes: Vec<Code>,
    /// The code that is on the screen.
    shown: Option<(String, Reach)>,
    /// With the supporters who have claimed a code.
    handshakes: FuturesUnordered<BoxFuture<'static, Shaken>>,
    /// Until there is a new code after a failed handshake.
    pause: Option<BoxFuture<'static, ()>>,
    guesses: Guesses,
    relay: Way<'a, HelperConn, RelayError>,
    /// The last attempt to reach the relay failed or takes long, or its
    /// connection broke.
    relay_down: bool,
    /// When a first attempt has taken long.
    patience: Option<Instant>,
    host: Option<Host>,
    lan: Way<'a, Host, io::Error>,
}

/// Waits for what `f` holds, for ever if that is nothing.
async fn wait<T>(f: &mut Option<BoxFuture<'_, T>>) -> T {
    match f {
        Some(f) => f.await,
        None => pending().await,
    }
}

async fn wait_until(t: Option<Instant>) {
    match t {
        Some(t) => sleep_until(t).await,
        None => pending().await,
    }
}

async fn failed(host: &Option<Host>) {
    match host {
        Some(host) => host.failed().await,
        None => pending().await,
    }
}

impl<F: Fn(&str, Reach)> Waiting<'_, F> {
    async fn run(mut self) -> Result<(Channel, Supporter), ClientError> {
        loop {
            self.prepare().await?;
            let idle = self.idle();
            let grace = self.timing.grace;
            let expiry = self.codes.iter().map(|c| c.expiry(grace)).min();
            tokio::select! {
                biased;
                Some(s) = self.handshakes.next() => match s.done {
                    Some(done) => return Ok(done),
                    None => self.guessed(s.lan).await?,
                },
                (i, claim) = claim(&mut self.codes) => self.claimed(i, claim),
                r = wait(&mut self.relay.next), if idle => self.dialed(r)?,
                r = wait(&mut self.lan.next) => self.started(r)?,
                _ = failed(&self.host) => {
                    self.host = None;
                    self.lan.lost();
                    self.relay.failures = 0; // it was not alone before
                    self.codes.iter_mut().for_each(|c| c.offered = None);
                }
                _ = wait(&mut self.pause) => self.pause = None,
                _ = wait_until(self.patience) => {
                    self.patience = None;
                    self.relay_down = true;
                }
                _ = wait_until(expiry) => {
                    let now = Instant::now();
                    self.codes.retain(|c| c.expiry(grace) > now);
                }
            }
        }
    }

    /// Whether nobody is just proving that they know a code, or has just
    /// failed to.
    fn idle(&self) -> bool {
        self.handshakes.is_empty() && self.pause.is_none()
    }

    fn has_relay(&self) -> bool {
        !self.opts.relay_url.is_empty()
    }

    /// Whether codes are for the local network too.
    fn lan_on(&self) -> bool {
        self.opts.lan && self.guesses.lan < MAX_HANDSHAKE_FAILURES
    }

    /// Whether a new code is needed: there is none, or the newest one was used
    /// up in the local network.
    fn code_missing(&self) -> bool {
        !self.codes.last().is_some_and(|c| c.lan || !self.lan_on())
    }

    /// Sets up what is missing: the ways to be reached, a code, and what is on
    /// the screen.
    async fn prepare(&mut self) -> Result<(), ClientError> {
        let timing = self.timing;
        if self.lan_on() && self.host.is_none() && self.lan.next.is_none() {
            let (wait, opts, d) = ((timing.sleep)(self.lan.backoff.next()), self.opts, self.d);
            self.lan.next = Some(wait.then(|()| Host::start(&d.info.computer, opts.lan_port)).boxed());
        }
        if self.idle() && self.code_missing() && !self.lan_on() && self.opts.lan && self.relay.failures > 0 {
            // Neither way is left.
            self.ask(self.guesses.lan).await?;
        }
        if self.idle() {
            let at_relay = self.codes.last().is_some_and(|c| c.relay.is_some());
            if self.has_relay() && self.relay.next.is_none() && (self.code_missing() || !at_relay) {
                let url = &self.opts.relay_url;
                self.relay.next = Some(if self.relay_down {
                    (timing.sleep)(self.relay.backoff.next()).then(|()| within(timing.dial, dial_helper(url))).boxed()
                } else {
                    self.patience = Some(Instant::now() + timing.patience);
                    within(timing.dial, dial_helper(url)).boxed()
                });
            }
            if self.code_missing() && self.lan_on() && self.host.is_some() && (!self.has_relay() || self.relay_down) {
                self.add(code::new_digits(), None);
            }
        }
        if let Some(host) = &self.host {
            for c in self.codes.iter_mut().filter(|c| c.lan && c.offered.is_none()) {
                c.offered = Some(host.offer(Offer::Code { channel: c.channel.clone() }));
            }
        }
        self.show();
        Ok(())
    }

    /// A new code. `relay` is the connection if the relay gave it.
    fn add(&mut self, channel: String, relay: Option<HelperConn>) {
        // By chance the same as an earlier one, which gives way.
        self.codes.retain(|c| c.channel != channel);
        self.codes.push(Code {
            channel,
            secret: code::new_digits(),
            relay,
            lan: self.lan_on(),
            offered: None,
            until: Instant::now() + self.timing.ttl,
        });
    }

    /// Shows the newest code, if it is not on the screen or works elsewhere
    /// now than the screen says.
    fn show(&mut self) {
        let Some(c) = self.codes.last() else { return };
        let reach = match (&c.relay, &c.offered) {
            (Some(_), _) => Reach::Everywhere,
            (None, Some(_)) if self.has_relay() => Reach::LanRelayDown,
            (None, Some(_)) => Reach::LanNoRelay,
            (None, None) => return, // until the local network is back
        };
        let now = (code::format_code(&c.channel, &c.secret), reach);
        if self.shown.as_ref() != Some(&now) {
            (self.on_code)(&now.0, reach);
            self.shown = Some(now);
        }
    }

    fn dialed(&mut self, r: Result<HelperConn, RelayError>) -> Result<(), ClientError> {
        (self.relay.next, self.patience) = (None, None);
        self.relay_down = r.is_err();
        match r {
            Ok(conn) => {
                self.relay.up();
                self.add(conn.channel.clone(), Some(conn));
            }
            Err(e) => {
                self.relay.failures += 1;
                if self.host.is_none() && self.relay.failures >= MAX_CONNECT_FAILURES {
                    return Err(ClientError::RelayUnreachable(e));
                }
            }
        }
        Ok(())
    }

    fn started(&mut self, r: io::Result<Host>) -> Result<(), ClientError> {
        self.lan.next = None;
        match r {
            Ok(host) => {
                self.host = Some(host);
                self.lan.up();
            }
            Err(e) => {
                self.lan.failures += 1;
                if !self.has_relay() && self.lan.failures >= MAX_CONNECT_FAILURES {
                    return Err(ClientError::Lan(e));
                }
            }
        }
        Ok(())
    }

    fn claimed(&mut self, i: usize, claim: Claim) {
        let c = &mut self.codes[i];
        match claim {
            Claim::Relay(Ok(name)) => {
                let (conn, secret) = (c.relay.as_ref().expect("it claimed").conn(), std::mem::take(&mut c.secret));
                self.codes.clear();
                self.shake(conn, secret, Supporter { name, verified: true });
            }
            // It expired, and so have the ones before it.
            Claim::Relay(Err(RelayError::NoSuchChannel)) => drop(self.codes.drain(..=i)),
            Claim::Relay(Err(_)) => {
                c.relay = None;
                self.relay_down = true;
                self.relay.lost();
                self.codes.retain(|c| c.lan || c.relay.is_some());
            }
            Claim::Lan(Peer { conn, supporter: name, .. }) => {
                (c.lan, c.offered) = (false, None);
                let secret = c.secret.clone();
                self.codes.retain(|c| c.lan || c.relay.is_some());
                self.shake(conn, secret, Supporter { name, verified: false });
            }
        }
    }

    /// Lets the supporter prove that they know `secret`, the second half of the
    /// code they have claimed.
    fn shake(&mut self, conn: DynConn, secret: String, supporter: Supporter) {
        let lan = !supporter.verified;
        let limit = if lan { self.timing.lan_handshake } else { self.timing.handshake };
        self.handshakes.push(Box::pin(async move {
            let done = match timeout(limit, handshake(conn.clone(), Role::Helper, &secret)).await {
                Ok(Ok(ch)) => Some((ch, supporter)),
                _ => {
                    tokio::spawn(async move { conn.close().await });
                    None
                }
            };
            Shaken { lan, done }
        }));
    }

    /// After a wrong code, or a supporter that dropped or stalled.
    async fn guessed(&mut self, lan: bool) -> Result<(), ClientError> {
        let n = if lan { &mut self.guesses.lan } else { &mut self.guesses.relay };
        *n += 1;
        let n = *n;
        if lan && n >= MAX_HANDSHAKE_FAILURES {
            // Only the relay from now on, if a code works there.
            self.codes.retain(|c| c.relay.is_some());
            self.codes.iter_mut().for_each(|c| (c.lan, c.offered) = (false, None));
        }
        if n >= MAX_HANDSHAKE_FAILURES && (!lan || (self.codes.is_empty() && self.handshakes.is_empty())) {
            return self.ask(n).await;
        }
        if self.code_missing() {
            self.pause = Some((self.timing.sleep)(self.guesses.backoff.next()));
        }
        Ok(())
    }

    /// Withdraws the codes and asks the helpee whether to go on after `n`
    /// failures.
    async fn ask(&mut self, n: u32) -> Result<(), ClientError> {
        self.codes.clear();
        self.handshakes.clear();
        (self.pause, self.relay.next, self.patience) = (None, None, None);
        let Some(wait_retry) = &self.d.wait_retry else { return Err(ClientError::TooManyFailures(n)) };
        wait_retry().await.map_err(ClientError::Retry)?;
        self.guesses = Guesses::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
