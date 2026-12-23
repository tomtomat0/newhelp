//! The supporter's open sessions under short IDs s1, s2, …, and the paired
//! PCs with their state.

use crate::{
    client::{blocking, or_canceled, Client, Session},
    devices::{id_bytes, Device},
    error::{Error, Result},
    feed::{op, Feed},
    permanent::Paired,
};
use chrono::{DateTime, Local, Utc};
use nh_core::{
    code,
    lan::Nearby,
    proto::{Hello, Shell},
    relay_client::RelayError,
    CancellationToken,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// An open session.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub id: String,
    pub computer: String,
    pub user: String,
    /// The language of its scripts.
    pub shell: Shell,
    pub mode: nh_core::proto::Mode,
    pub started: DateTime<Local>,
}

pub struct Manager {
    client: Arc<Client>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    last: u64,
    sessions: BTreeMap<u64, (Arc<Session>, DateTime<Local>)>,
}

/// A paired PC with its state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    /// It is in the local network.
    pub lan: bool,
    /// It is connected to the relay.
    pub online: bool,
    /// When the relay last saw it connected.
    pub last_seen: Option<DateTime<Utc>>,
    /// The relay lists it.
    pub registered: bool,
    /// The relay lists it for this account, but it is not in the device list
    /// (such as a replaced PC's old registration): it can't be connected to,
    /// only removed by its ID.
    pub relay_only: bool,
}

/// What the relay said about the paired PCs.
#[derive(Debug)]
pub enum RelayState {
    Asked,
    /// None is set up.
    NotUsed,
    /// It could not be asked: which PCs are online there is unknown.
    Down(RelayError),
}

impl RelayState {
    /// Says so if the relay could not be asked.
    pub fn problem(&self) -> Option<String> {
        match self {
            RelayState::Down(e) => Some(format!("could not get the PCs' state from the relay: {e}")),
            _ => None,
        }
    }
}

impl DeviceInfo {
    /// The PC on one line, for the CLI and the AI agent alike:
    /// "<name>  <state>  <id>".
    pub fn line(&self, relay: &RelayState) -> String {
        let state = match (self, relay) {
            (d, _) if d.relay_only => {
                format!("relay only (no key on this PC; remove with supporter devices remove {})", d.id)
            }
            (d, _) if d.lan => "online (local network)".into(),
            (_, RelayState::NotUsed) => "not in this local network".into(),
            (_, RelayState::Down(_)) => "state unknown".into(),
            (d, _) if !d.registered => {
                "not registered at the relay (set permanent access up again in a live session)".into()
            }
            (d, _) if d.online => "online".into(),
            (DeviceInfo { last_seen: Some(t), .. }, _) => {
                format!("offline (last seen {})", t.with_timezone(&Local).format("%Y-%m-%d %H:%M"))
            }
            _ => "offline".into(),
        };
        format!("{}  {state}  {}", self.name, self.id)
    }
}

/// Where a removed PC was removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// Here and at the relay, which tells the PC.
    Everywhere,
    /// No relay is set up: the PC itself still trusts the key.
    HereOnly,
    /// The relay did not know the PC.
    NotAtRelay,
}

impl Manager {
    pub fn new(client: Arc<Client>) -> Arc<Manager> {
        Arc::new(Manager { client, state: Mutex::default() })
    }

    /// The live feed of every session, for the supporter to watch.
    pub fn feed(&self) -> &Arc<Feed> {
        &self.client.feed
    }

    /// Whether PCs can be reached through a relay too.
    pub fn has_relay(&self) -> bool {
        self.client.relay.is_some()
    }

    /// Connects to `target` and returns the new session's ID: an 8-digit code
    /// the helpee read out, or else the ID or the name of a paired PC.
    /// Anything else is [`Error::UnknownDevice`], or for a target of only
    /// digits [`Error::BadCode`].
    pub async fn connect(&self, cancel: &CancellationToken, target: &str) -> Result<(String, Hello)> {
        let s = match code::parse_code(target) {
            Ok(_) => self.client.connect(cancel, target).await?,
            Err(bad) => match self.find(target).await {
                Err(Error::UnknownDevice { .. }) if code_like(target) => return Err(bad.into()),
                d => self.client.connect_device(cancel, &d?).await?,
            },
        };
        Ok(self.add(s))
    }

    /// Takes in a session that just started.
    pub(crate) fn add(&self, s: Arc<Session>) -> (String, Hello) {
        let id = {
            let mut st = self.state.lock().unwrap();
            st.last += 1;
            let (n, id) = (st.last, format!("s{}", st.last));
            let _ = s.id.set(id.clone());
            st.sessions.insert(n, (s.clone(), Local::now()));
            id
        };
        let hello = s.hello();
        s.publish(hello.mode, op::CONNECT, "", format!("connected ({})", hello.mode), false);
        if let Some(w) = s.warning() {
            s.control(op::WARNING, "", &w, hello.mode, None);
        }
        tokio::spawn(async move {
            s.done().cancelled().await;
            s.publish(s.hello().mode, op::END, "", format!("ended ({})", s.end_reason()), true);
        });
        (id, hello)
    }

    async fn find(&self, target: &str) -> Result<Device> {
        let (list, target) = (self.client.devices(), target.to_string());
        blocking(move || list.find(&target)).await
    }

    /// Asks to set up permanent access to session `id`'s PC.
    pub async fn request_permanent(
        &self,
        cancel: &CancellationToken,
        id: &str,
        pc_name: &str,
        note: &str,
    ) -> Result<Paired> {
        self.get(id)?.request_permanent(cancel, pc_name, note).await
    }

    /// The paired PCs with their state in the local network and at the relay,
    /// then the devices only the relay lists. If the relay can't be asked, the
    /// list comes without that part.
    pub async fn devices(&self, cancel: &CancellationToken) -> Result<(Vec<DeviceInfo>, RelayState)> {
        let list = self.client.devices();
        let devices = blocking(move || list.list()).await?;
        let ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
        let mut infos: Vec<_> =
            devices.into_iter().map(|d| DeviceInfo { id: d.id, name: d.name, ..Default::default() }).collect();
        let (finder, api) = (self.client.finder(), self.client.api());
        let in_lan = async {
            match &finder {
                Some(f) => f.devices(&ids).await,
                None => vec![],
            }
        };
        let at_relay = async {
            match &api {
                Some(a) => Some(a.list_devices().await),
                None => None,
            }
        };
        let (in_lan, at_relay) = or_canceled(cancel, async { Ok(tokio::join!(in_lan, at_relay)) }).await?;
        for i in &mut infos {
            i.lan = in_lan.contains(&i.id);
        }
        let status = match at_relay {
            None => return Ok((infos, RelayState::NotUsed)),
            Some(Err(e)) => return Ok((infos, RelayState::Down(e))),
            Some(Ok(s)) => s,
        };
        for st in status {
            let i = infos.iter().position(|i| i.id == st.id).unwrap_or_else(|| {
                infos.push(DeviceInfo { id: st.id, name: st.name, relay_only: true, ..Default::default() });
                infos.len() - 1
            });
            (infos[i].online, infos[i].last_seen, infos[i].registered) = (st.online, st.last_seen, true);
        }
        Ok((infos, RelayState::Asked))
    }

    /// The PCs in the local network that wait with a code.
    pub async fn nearby(&self, cancel: &CancellationToken) -> Result<Vec<Nearby>> {
        let f = self.client.finder().ok_or(Error::LanOff)?;
        or_canceled(cancel, async { Ok(f.nearby().await) }).await
    }

    /// Removes the paired PC whose ID or name is `target`: first at the relay,
    /// if there is one (one it does not know is fine), which ends a session
    /// with it and closes its connection, then from the device list. If the
    /// relay can't be asked, nothing is removed. A device ID that is not in
    /// the device list is removed at the relay only. Only the human supporter
    /// removes PCs (the CLI); the agent has no tool for it.
    pub async fn remove_device(&self, target: &str) -> Result<Removed> {
        let api = self.client.api();
        let d = match (self.find(target).await, &api) {
            (Err(Error::UnknownDevice { target: id, known }), Some(api)) if id_bytes(&id).is_ok() => {
                return match api.remove_device(&id).await {
                    Ok(()) => Ok(Removed::Everywhere),
                    Err(RelayError::NoSuchDevice) => Err(Error::UnknownDevice { target: id, known }),
                    Err(e) => Err(Error::other(format_args!("the relay did not remove {id} (try again)"), e)),
                }
            }
            (d, _) => d?,
        };
        let removed = match &api {
            None => Removed::HereOnly,
            Some(api) => match api.remove_device(&d.id).await {
                Ok(()) => Removed::Everywhere,
                Err(RelayError::NoSuchDevice) => Removed::NotAtRelay,
                Err(e) => {
                    return Err(Error::other(
                        format_args!("the relay did not remove {:?} (nothing was removed; try again)", d.name),
                        e,
                    ))
                }
            },
        };
        let list = self.client.devices();
        match blocking(move || list.remove(&d.id)).await {
            Ok(()) | Err(Error::NoSuchDevice) => Ok(removed),
            Err(e) => Err(e),
        }
    }

    /// Stops the request in flight on session `id`, see [`Session::stop_current`].
    pub async fn stop_current(&self, id: &str) -> Result<()> {
        self.get(id)?.stop_current().await
    }

    /// Switches session `id` to Supervised, see [`Session::set_supervised`].
    pub async fn set_supervised(&self, cancel: &CancellationToken, id: &str) -> Result<()> {
        self.get(id)?.set_supervised(cancel).await
    }

    /// The session with ID `id`, or [`Error::UnknownSession`]. One that has
    /// ended is forgotten and reported with [`Error::SessionEnded`].
    pub fn get(&self, id: &str) -> Result<Arc<Session>> {
        let mut st = self.state.lock().unwrap();
        let (n, s) = st.find(id)?;
        if s.has_ended() {
            st.sessions.remove(&n);
            return Err(s.ended_err());
        }
        Ok(s)
    }

    /// The open sessions in the order they were connected. Sessions that have
    /// ended are forgotten.
    pub fn list(&self) -> Vec<SessionInfo> {
        let mut st = self.state.lock().unwrap();
        st.sessions.retain(|_, (s, _)| !s.has_ended());
        let info = |(s, started): &(Arc<Session>, DateTime<Local>)| {
            let h = s.hello();
            SessionInfo {
                id: s.id().into(),
                computer: h.computer,
                user: h.user,
                shell: h.shell,
                mode: h.mode,
                started: *started,
            }
        };
        st.sessions.values().map(info).collect()
    }

    /// Ends the session with ID `id` and forgets it.
    /// [`Error::SessionEnded`], with the reason, if it had already ended.
    pub async fn end(&self, id: &str) -> Result<()> {
        let s = {
            let mut st = self.state.lock().unwrap();
            let (n, s) = st.find(id)?;
            st.sessions.remove(&n);
            s
        };
        if s.has_ended() {
            return Err(s.ended_err());
        }
        s.end().await
    }

    /// Ends every session, all at once.
    pub async fn end_all(&self) {
        let ids = self.list().into_iter().map(|i| i.id);
        futures_util::future::join_all(ids.map(|id| async move { self.end(&id).await })).await;
    }
}

impl State {
    fn find(&self, id: &str) -> Result<(u64, Arc<Session>)> {
        self.sessions
            .iter()
            .find(|(_, (s, _))| s.id() == id)
            .map(|(n, (s, _))| (*n, s.clone()))
            .ok_or_else(|| Error::UnknownSession(id.into()))
    }
}

/// Whether `s` has only digits, spaces and dashes, with a digit: a mistyped
/// code rather than a PC's name.
fn code_like(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_digit()) && s.chars().all(|c| c.is_ascii_digit() || c == ' ' || c == '-')
}
