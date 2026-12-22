//! Waiting for a supporter: [`run_client`] shows a code, at the relay and in
//! the local network, and serves the first supporter who proves they know it.

use crate::session::{serve, CancelReason, Deps, ServeError, Supporter};
use futures_util::{
    future::{select_all, BoxFuture},
    FutureExt,
};
use nh_core::{
    code,
    lan::{Host, Offer, Offered, Peer},
    relay_client::{dial_helper, HelperConn, RelayError},
    secure::{handshake, Channel, Role},
    transport::DynConn,
};
use std::{io, sync::Arc, time::Duration};
use tokio::time::{sleep, sleep_until, timeout, Instant};

/// The wait before the next attempt after a failure: from the first to the
/// second, doubling with each failure in a row.
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How many failed relay connections in a row are accepted before giving up,
/// if there is no local network to wait in.
const MAX_DIAL_FAILURES: u32 = 10;
/// How many failed handshakes in a row are accepted before the helpee is asked
/// ([`Deps::wait_retry`]). Each one is a guess at the code by whoever claimed it.
const MAX_HANDSHAKE_FAILURES: u32 = 5;

/// Where a shown code works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// At the relay and, unless switched off, in the local network.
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
/// first one who proves they know the code, returning [`serve`]'s result.
///
/// A code comes from the relay and works in the local network too. Without a
/// relay, or while it can't be reached, the code works in the local network
/// only. In the latter case the relay is tried again in the background; when
/// it answers, a new code that works everywhere is shown, and the one shown
/// before goes on working in the local network.
///
/// Whoever connects first, over either way, burns all codes shown so far. Any
/// failure after that brings a fresh code:
///
///   - A code that expires unclaimed is no failure: the next one comes at once.
///   - After a failed handshake (a wrong code, or a supporter that drops or
///     stalls) it backs off before the next code: 1 s, doubling up to 30 s for
///     failures in a row.
///   - After [`MAX_HANDSHAKE_FAILURES`] failed handshakes in a row no more
///     codes are shown until [`Deps::wait_retry`] returns (giving up if it
///     returns an error or is `None`); the count and backoff then start over.
///   - Trouble with the relay backs off too. If the local network can't be
///     used, it gives up after [`MAX_DIAL_FAILURES`] failed connections in a
///     row.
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
    /// Bounds connecting to the relay.
    dial: Duration,
    /// Bounds the key exchange once a supporter has claimed the code, so that
    /// one who stalls can't leave the helper waiting.
    handshake: Duration,
    /// How long a code works without the relay, which limits its own ones to
    /// the same time.
    ttl: Duration,
    /// Waits out a backoff.
    sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            dial: Duration::from_secs(10),
            handshake: Duration::from_secs(60),
            ttl: Duration::from_secs(600),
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
    let lan = match opts.lan {
        true => match Host::start(&d.info.computer, opts.lan_port).await {
            Err(e) if !relay => return Err(ClientError::Lan(e)),
            r => r.ok(), // the relay alone will do
        },
        false if !relay => return Err(ClientError::NoConnection),
        false => None,
    };
    let mut w = Waiting {
        url: relay.then_some(&*opts.relay_url),
        on_code,
        timing,
        relay_down: false,
        relay_backoff: Backoff::default(),
    };
    let mut backoff = Backoff::default();
    let (mut dial_failures, mut handshake_failures) = (0, 0);
    loop {
        // Without a local network, trouble with the relay is a failure like
        // any other; with one, waiting goes on there meanwhile.
        let claim = match &lan {
            Some(lan) => w.round_with_lan(lan).await,
            None => match w.round_at_relay(&mut dial_failures).await {
                Ok(claim) => claim,
                Err(e) if dial_failures >= MAX_DIAL_FAILURES => return Err(ClientError::RelayUnreachable(e)),
                Err(_) => {
                    (timing.sleep)(backoff.next()).await;
                    continue;
                }
            },
        };
        let Some(Claim { conn, secret, supporter }) = claim else { continue };

        if let Ok(Ok(ch)) = timeout(timing.handshake, handshake(conn.clone(), Role::Helper, &secret)).await {
            return Ok((ch, supporter));
        }
        // A wrong code, or the supporter dropped or stalled.
        tokio::spawn(async move { conn.close().await });
        handshake_failures += 1;
        if handshake_failures < MAX_HANDSHAKE_FAILURES {
            (timing.sleep)(backoff.next()).await;
            continue;
        }
        let Some(wait_retry) = &d.wait_retry else {
            return Err(ClientError::TooManyFailures(handshake_failures));
        };
        wait_retry().await.map_err(ClientError::Retry)?;
        handshake_failures = 0;
        backoff = Backoff::default();
    }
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

/// A supporter that has claimed a code and must now prove they know `secret`,
/// its second half.
struct Claim {
    conn: DynConn,
    secret: String,
    supporter: Supporter,
}

/// A code offered in the local network.
struct Code {
    channel: String,
    secret: String,
    offered: Offered,
    /// When it stops working, unless the relay says so before.
    until: Instant,
}

struct Waiting<'a, F> {
    /// `None`: no relay configured.
    url: Option<&'a str>,
    on_code: &'a F,
    timing: &'a Timing,
    /// The last attempt to reach the relay failed (only used with a
    /// local network).
    relay_down: bool,
    relay_backoff: Backoff,
}

async fn dial(url: &str, limit: Duration) -> Result<HelperConn, RelayError> {
    timeout(limit, dial_helper(url)).await.unwrap_or_else(|_| Err(RelayError::Conn("no answer".into())))
}

/// The first supporter to connect for one of `codes` in the local network, and
/// the code's index.
async fn claimed(codes: &mut [Code]) -> (Peer, usize) {
    let (peer, i, _) = select_all(codes.iter_mut().map(|c| c.offered.next().boxed())).await;
    (peer, i)
}

/// Tells the relay that a code is no longer waited for.
fn close(relay: HelperConn) {
    tokio::spawn(async move { relay.conn().close().await });
}

fn from_relay(relay: &HelperConn, secret: String, name: String) -> Claim {
    Claim { conn: relay.conn(), secret, supporter: Supporter { name, verified: true } }
}

impl<'a, F: Fn(&str, Reach)> Waiting<'a, F> {
    /// Shows one code of the relay's and waits until a supporter claims it;
    /// `None` if it expired. `dial_failures` counts the failed connections in
    /// a row.
    async fn round_at_relay(&self, dial_failures: &mut u32) -> Result<Option<Claim>, RelayError> {
        *dial_failures += 1;
        let relay = dial(self.url.unwrap_or_default(), self.timing.dial).await?;
        *dial_failures = 0;
        let secret = code::new_digits();
        (self.on_code)(&code::format_code(&relay.channel, &secret), Reach::Everywhere);
        match relay.wait_paired().await {
            Ok(name) => Ok(Some(from_relay(&relay, secret, name))),
            Err(e) => {
                close(relay);
                if e == RelayError::NoSuchChannel {
                    Ok(None)
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Shows a code for the relay (if it can be reached) and the local
    /// network, and waits until a supporter claims it over either; `None` if
    /// it expired. If the relay comes back meanwhile, there are more codes.
    async fn round_with_lan(&mut self, lan: &Host) -> Option<Claim> {
        let mut codes: Vec<Code> = Vec::new();
        let mut relay: Option<HelperConn> = None;
        let mut redial: Option<BoxFuture<'a, _>> = None;
        if let (Some(url), false) = (self.url, self.relay_down) {
            match dial(url, self.timing.dial).await {
                Ok(r) => {
                    self.show(lan, &mut codes, r.channel.clone(), Reach::Everywhere);
                    relay = Some(r);
                }
                Err(_) => self.relay_down = true,
            }
        }
        if relay.is_none() {
            let reach = if self.url.is_some() { Reach::LanRelayDown } else { Reach::LanNoRelay };
            self.show(lan, &mut codes, code::new_digits(), reach);
        }
        loop {
            if let (Some(url), None, None) = (self.url, &relay, &redial) {
                let (wait, limit) = ((self.timing.sleep)(self.relay_backoff.next()), self.timing.dial);
                redial = Some(wait.then(move |()| dial(url, limit)).boxed());
            }
            let at_relay = |c: &Code| relay.as_ref().is_some_and(|r| r.channel == c.channel);
            let expiry = codes.iter().filter(|c| !at_relay(c)).map(|c| c.until).min();
            tokio::select! {
                r = async { relay.as_ref().expect("checked").wait_paired().await }, if relay.is_some() => {
                    // The relay's code is always the one shown last.
                    let (conn, code) = (relay.take()?, codes.last()?);
                    match r {
                        Ok(name) => return Some(from_relay(&conn, code.secret.clone(), name)),
                        Err(RelayError::NoSuchChannel) => {
                            close(conn);
                            return None;
                        }
                        Err(_) => {
                            // The code still works in the local network.
                            close(conn);
                            self.relay_down = true;
                            (self.on_code)(&code::format_code(&code.channel, &code.secret), Reach::LanRelayDown);
                        }
                    }
                }
                (peer, i) = claimed(&mut codes) => {
                    if let Some(relay) = relay {
                        close(relay);
                    }
                    let Peer { conn, supporter: name, .. } = peer;
                    return Some(Claim { conn, secret: codes.swap_remove(i).secret, supporter: Supporter { name, verified: false } });
                }
                r = async { redial.as_mut().expect("checked").await }, if redial.is_some() => {
                    redial = None;
                    if let Ok(r) = r {
                        self.relay_down = false;
                        self.show(lan, &mut codes, r.channel.clone(), Reach::Everywhere);
                        relay = Some(r);
                    }
                }
                _ = sleep_until(expiry.unwrap_or_else(Instant::now)), if expiry.is_some() => {
                    let now = Instant::now();
                    codes.retain(|c| at_relay(c) || c.until > now);
                    if codes.is_empty() {
                        return None;
                    }
                }
            }
        }
    }

    /// Offers a new code on `channel` in the local network and shows it.
    fn show(&self, lan: &Host, codes: &mut Vec<Code>, channel: String, reach: Reach) {
        // By chance the same as an earlier one, which gives way: its offer
        // must be withdrawn before the new one is made.
        codes.retain(|c| c.channel != channel);
        let code = Code {
            offered: lan.offer(Offer::Code { channel: channel.clone() }),
            channel,
            secret: code::new_digits(),
            until: Instant::now() + self.timing.ttl,
        };
        (self.on_code)(&code::format_code(&code.channel, &code.secret), reach);
        codes.push(code);
    }
}

#[cfg(test)]
mod tests;
