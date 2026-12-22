//! Being reachable: the device connection to the relay, and which state the
//! local network is offered with.

use super::*;
use crate::deps::{Incoming, Relay};
use lan_loop::LanLoop;
use nh_core::{
    relay_client::RelayError,
    secure::{pinned_handshake, Role},
    transport::DynConn,
};
use nh_platform::device::parse_id;
use std::future::Future;
use tokio::sync::OwnedSemaphorePermit;

/// How long closing a device connection may take.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Same identity and pairing.
fn same_pairing(a: &State, b: &State) -> bool {
    let pairing = |st: &State| st.pairing.as_ref().map(|p| (p.supporter_key, p.paired));
    a.device_id == b.device_id && pairing(a) == pairing(b)
}

fn double(d: &mut Duration, max: Duration) -> Duration {
    let next = (*d * 2).min(max);
    std::mem::replace(d, next)
}

impl Service {
    /// Keeps the PC reachable until `stop` ends or device.json is gone
    /// ([`RunError::NotPaired`]; Ok after a turn-off). Sessions run until
    /// `running` ends, so stopping the loop does not end them.
    ///
    /// A relay that does not know the device gets a backoff of its own, from
    /// [`UNKNOWN_MIN`] doubling to [`UNKNOWN_MAX`]. Right after a pairing that
    /// is the normal case: setup starts the service before the supporter has
    /// registered the device. So while the pairing is recent, or the state
    /// loaded is not the one before (a new identity or pairing), it starts
    /// again at [`UNKNOWN_MIN`]: a new PC is reachable within seconds of its
    /// registration, not after minutes.
    ///
    /// A relay that knew the device and says that it was removed is how the
    /// supporter revokes the access: until the relay knows it again, or a new
    /// pairing, nobody can connect in the local network either. One that merely
    /// does not know it any more may have lost its registry.
    pub(super) async fn device_loop(
        self: &Arc<Self>,
        stop: &CancellationToken,
        running: &CancellationToken,
    ) -> Result<(), RunError> {
        let mut lan = LanLoop::new(self, stop, running);
        let (mut backoff, mut unknown) = (CONNECT_MIN, UNKNOWN_MIN);
        let mut last: Option<State> = None;
        while !stop.is_cancelled() {
            let mut st = match self.blocking(|s| s.d.store.load()).await {
                Ok(st) if st.pairing.is_some() => st,
                Ok(_) | Err(device::Error::NoState) => {
                    if self.is_off() {
                        return Ok(());
                    }
                    self.works().await;
                    return Err(RunError::NotPaired);
                }
                Err(_) => {
                    // Never removes itself over a file it can't read now.
                    wait(stop, STORE_RETRY).await;
                    continue;
                }
            };
            let same = last.filter(|last| same_pairing(last, &st));
            if same.is_none() || self.recently_paired(&st) {
                unknown = UNKNOWN_MIN;
            }
            let known = same.map(|last| last.registration);
            last = Some(st.clone());
            self.set_state(st.clone());
            if let Some(known) = known {
                self.register(&mut st, known).await; // if it could not be written
            }
            self.blocking(|s| s.retry_unwritten()).await;
            lan.offer(&st);
            if st.relay_url.is_empty() {
                wait(stop, LAN_RECHECK).await;
                continue;
            }

            let relay = (self.d.new_relay)(&st);
            // The dial and the key proof are bounded; the connection outlives
            // them.
            let connected = match stop.run_until_cancelled(timeout(DIAL_TIMEOUT, relay.connect())).await {
                None => return Ok(()),
                Some(Err(_)) => Err(RelayError::Conn("timed out".into())),
                Some(Ok(r)) => r,
            };
            if matches!(
                connected,
                Ok(_) | Err(RelayError::UnknownDevice | RelayError::DeviceRemoved | RelayError::BadDeviceKey)
            ) {
                self.works().await; // the relay answered
            }
            let ended = match connected {
                Err(e) => Some(e),
                Ok(incoming) => {
                    unknown = UNKNOWN_MIN; // the relay knows the device now
                    self.register(&mut st, Registration::Known).await;
                    lan.offer(&st);
                    let up = Instant::now();
                    let ended = self.accept(stop, running, &relay, &Arc::new(st.clone()), &*incoming).await;
                    let _ = timeout(CLOSE_WAIT, incoming.close()).await;
                    if up.elapsed() >= STABLE_AFTER {
                        backoff = CONNECT_MIN;
                    }
                    ended
                }
            };
            if matches!(ended, Some(RelayError::DeviceRemoved)) && st.registration == Registration::Known {
                self.register(&mut st, Registration::Removed).await;
                lan.offer(&st);
                if let Some(session) = self.current() {
                    session.cancel.cancel(); // the relay can't end one in the local network
                }
            }
            last = Some(st);
            let d = match ended {
                Some(RelayError::UnknownDevice | RelayError::DeviceRemoved) => double(&mut unknown, UNKNOWN_MAX),
                _ => double(&mut backoff, CONNECT_MAX),
            };
            wait(stop, d).await;
        }
        Ok(())
    }

    /// Notes what the relay said about the device, also in device.json.
    async fn register(self: &Arc<Self>, st: &mut State, registration: Registration) {
        if st.registration == registration {
            return;
        }
        st.registration = registration;
        self.state().st = Some(st.clone());
        let st = st.clone();
        self.blocking(move |s| {
            // Not in the state of a pairing that was made just now.
            let saved = s.change_state(|now| {
                if same_pairing(now, &st) {
                    now.registration = registration;
                }
            });
            if let Err(e) = saved {
                s.diag(format!("service: keeping whether the relay knows this PC: {e:#}"));
            }
        })
        .await;
    }

    /// Whether the state was paired less than [`RECENT_PAIR`] ago (a pairing
    /// time ahead of the PC's clock by less than that counts too), when the
    /// supporter may not have registered the device yet.
    fn recently_paired(&self, st: &State) -> bool {
        let paired = st.pairing.as_ref().and_then(|p| p.paired);
        paired.is_some_and(|t| ((self.d.now)() - t).abs().to_std().is_ok_and(|age| age < RECENT_PAIR))
    }

    /// Starts a session for each supporter the relay announces, until the
    /// connection fails (with that error) or the service stops.
    async fn accept(
        self: &Arc<Self>,
        stop: &CancellationToken,
        running: &CancellationToken,
        relay: &Arc<dyn Relay>,
        st: &Arc<State>,
        incoming: &dyn Incoming,
    ) -> Option<RelayError> {
        loop {
            let token = match stop.run_until_cancelled(incoming.next()).await? {
                Ok(token) => token,
                Err(e) => return Some(e),
            };
            let relay = relay.clone();
            let open = async move { relay.session(&token).await.ok() };
            if !self.start_session(running, st, DIAL_TIMEOUT, open, None) {
                return None;
            }
        }
    }

    /// Runs a session, in the background, with whoever is at the other end of
    /// the connection from `open`, if they prove to be the supporter within
    /// `limit`. A failed handshake is closed without a word: the client is told
    /// nothing about a stranger. `slot` is held until the handshake is over.
    /// False if the service is stopping.
    pub(super) fn start_session(
        self: &Arc<Self>,
        running: &CancellationToken,
        st: &Arc<State>,
        limit: Duration,
        open: impl Future<Output = Option<DynConn>> + Send + 'static,
        slot: Option<OwnedSemaphorePermit>,
    ) -> bool {
        let state = self.state(); // locked until the session counts as running
        if state.closed || state.off {
            return false;
        }
        let (s, running, st) = (self.clone(), running.clone(), st.clone());
        self.sessions.spawn(async move {
            let Some(pairing) = &st.pairing else { return };
            let handshake = async {
                let id = parse_id(&st.device_id).ok()?;
                let conn = open.await?;
                let ch = pinned_handshake(conn.clone(), Role::Helper, id, &st.key, &pairing.supporter_key).await;
                if ch.is_err() {
                    conn.close().await;
                }
                ch.ok()
            };
            let ch = running.run_until_cancelled(timeout(limit, handshake)).await;
            drop(slot);
            let Some(Ok(Some(ch))) = ch else { return };
            let ch = Arc::new(ch);
            if !s.state().revoked() {
                s.serve_session(&running, ch.clone(), &st, pairing).await;
            }
            ch.close().await;
        });
        true
    }
}
