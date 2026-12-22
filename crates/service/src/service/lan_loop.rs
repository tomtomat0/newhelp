//! Being reachable in the local network, besides the relay or without one.
//! Nothing that goes wrong here ends the service: it tries again.

use super::*;
use nh_platform::device::Pairing;
use std::future::pending;
use tokio::{sync::Semaphore, time::sleep};

/// How long a supporter in the local network has for the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections in the local network that have not proved yet who they are, at
/// most.
const MAX_HANDSHAKES: usize = 8;
/// When a PC has listened this long while its relay did not answer, this version
/// counts as working: the relay may be gone for good. It is long enough for an
/// update that can't reach a relay that does answer to be taken back first, and
/// ends before the watchdog gives up waiting ([`nh_update::MAX_BLAME_WAIT`]).
const WORKS_WITHOUT_RELAY: Duration = Duration::from_secs(20 * 60);
const _: () = assert!(WORKS_WITHOUT_RELAY.as_secs() < nh_update::MAX_BLAME_WAIT.as_secs());
/// The waits after a failed attempt to open the firewall. At a PC's start the
/// firewall may not run yet.
const FIREWALL_RETRY: [Duration; 3] =
    [Duration::from_secs(60), Duration::from_secs(5 * 60), Duration::from_secs(30 * 60)];

/// Offers the PC in the local network with the newest state, until it is
/// dropped or the service stops.
pub(super) struct LanLoop<'a> {
    s: &'a Arc<Service>,
    stop: &'a CancellationToken,
    running: &'a CancellationToken,
    /// Cancelled after the first attempt to open the firewall.
    firewall: Option<CancellationToken>,
    offered: Option<(Offered, tokio_util::sync::DropGuard)>,
}

/// What a state says about sessions in the local network.
type Offered = (String, Vec<u8>, Option<Pairing>, String, bool);

fn offered(st: &State) -> Offered {
    (st.device_id.clone(), st.key.to_bytes().to_vec(), st.pairing.clone(), st.lang.clone(), st.relay_url.is_empty())
}

impl<'a> LanLoop<'a> {
    pub fn new(s: &'a Arc<Service>, stop: &'a CancellationToken, running: &'a CancellationToken) -> LanLoop<'a> {
        LanLoop { s, stop, running, firewall: None, offered: None }
    }

    /// Offers `st` from now on, instead of a state before; nothing if nobody may
    /// connect in the local network.
    pub fn offer(&mut self, st: &State) {
        if st.no_lan || st.registration == Registration::Removed {
            self.offered = None;
            return;
        }
        if self.s.d.lan.is_none() || self.offered.as_ref().is_some_and(|(o, _)| *o == offered(st)) {
            return;
        }
        let firewall = self.firewall.get_or_insert_with(|| open_firewall(self.s, self.stop)).clone();
        let stop = self.stop.child_token();
        self.offered = Some((offered(st), stop.clone().drop_guard()));
        let (s, running, st) = (self.s.clone(), self.running.clone(), Arc::new(st.clone()));
        tokio::spawn(async move {
            if stop.run_until_cancelled(firewall.cancelled()).await.is_some() {
                s.lan_loop(&stop, &running, &st).await;
            }
        });
    }
}

/// Lets the program be reached from the local network, trying again if that
/// fails. The result is cancelled after the first attempt.
fn open_firewall(s: &Arc<Service>, stop: &CancellationToken) -> CancellationToken {
    let tried = CancellationToken::new();
    let Some(open) = s.d.open_firewall.clone() else {
        tried.cancel();
        return tried;
    };
    let (s, stop, first) = (s.clone(), stop.clone(), tried.clone());
    tokio::spawn(async move {
        let _first = first.clone().drop_guard();
        let mut waits = FIREWALL_RETRY.iter();
        loop {
            let open = open.clone();
            let r = s.blocking(move |_| open()).await;
            first.cancel();
            let Err(e) = r else { return };
            s.diag(format!("service: other PCs in the local network may not reach this one: {e:#}"));
            match waits.next() {
                Some(d) if wait(&stop, *d).await => {}
                _ => return,
            }
        }
    });
    tried
}

impl Service {
    async fn lan_loop(self: &Arc<Self>, stop: &CancellationToken, running: &CancellationToken, st: &Arc<State>) {
        let Some(lan) = &self.d.lan else { return };
        let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
        let mut backoff = CONNECT_MIN;
        let mut told = String::new();
        loop {
            let up = Instant::now();
            let failed = match stop.run_until_cancelled(lan.listen(&st.device_id)).await {
                None => return,
                Some(Err(e)) => e,
                Some(Ok(mut incoming)) => {
                    let works = async {
                        if !st.relay_url.is_empty() {
                            sleep(WORKS_WITHOUT_RELAY).await;
                        }
                        self.works().await;
                        pending().await
                    };
                    let serve = async {
                        loop {
                            // While too many are at it, further ones are refused.
                            let slot = handshakes.clone().acquire_owned().await.ok();
                            let conn = match incoming.next().await {
                                Ok(conn) => async { Some(conn) },
                                Err(e) => return Some(e),
                            };
                            if !self.start_session(running, st, HANDSHAKE_TIMEOUT, conn, slot) {
                                return None;
                            }
                        }
                    };
                    let ended = async {
                        tokio::select! {
                            e = serve => e,
                            e = works => e,
                        }
                    };
                    match stop.run_until_cancelled(ended).await.flatten() {
                        Some(e) => e,
                        None => return,
                    }
                }
            };
            if up.elapsed() >= STABLE_AFTER {
                backoff = CONNECT_MIN;
                told.clear();
            }
            let failed = failed.to_string();
            if failed != told {
                self.diag(format!("service: listen in the local network: {failed}"));
                told = failed;
            }
            if !wait(stop, backoff).await {
                return;
            }
            backoff = (backoff * 2).min(CONNECT_MAX);
        }
    }
}
