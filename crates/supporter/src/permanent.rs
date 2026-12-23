//! Setting up permanent access to the PC of a running session.

use crate::{
    approval::PermanentRequest,
    audit::{approval, op, Control, Record},
    client::{blocking, Session},
    devices::{id_bytes, same_name, Device},
    error::{Error, Result, StaleRegistration},
    feed::outcome,
    keys::clean_pc_name,
    requests::{answer, Request, UNKNOWN_TYPE},
};
use chrono::Utc;
use nh_core::{
    proto::{self, cap, typ},
    relay_client::RelayError,
    CancellationToken,
};
use std::sync::Arc;

/// A PC that is set up.
#[derive(Debug)]
pub struct Paired {
    pub device: Device,
    /// The helpee allowed screen view while nobody is there.
    pub screen_away: bool,
    /// The PC replaced another ID, which the relay still lists.
    pub stale: Option<StaleRegistration>,
}

impl Session {
    /// Asks to set up permanent access to the session's PC under the name
    /// `pc_name` (see [`clean_pc_name`]). The human supporter confirms first
    /// ([`Error::NotConfirmed`] if not; with a name that is taken, as
    /// replacing that PC), then the helpee is asked
    /// ([`Error::PermanentDenied`]). A helper too old for it is
    /// [`Error::TooOld`] before anyone is asked. Once allowed, the PC is stored
    /// in the device list and, if there is a relay, registered there
    /// ([`Error::NotRegistered`] if that fails), and a replaced PC's old ID is
    /// removed there.
    pub async fn request_permanent(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        pc_name: &str,
        note: &str,
    ) -> Result<Paired> {
        let name = clean_pc_name(pc_name)?;
        if self.has_ended() {
            return Err(self.ended_err());
        }
        self.need(cap::PERMANENT_SETUP)?;
        let list = self.client.devices();
        let mut paired = blocking(move || list.list()).await?.into_iter();
        let replaces = paired.find(|d| same_name(&d.name, &name));
        let key = self.client.key().await?;

        let mut rec = Record { pc_name: name.clone(), ..Record::new(op::PAIR) };
        let hello = self.hello();
        let ask = PermanentRequest {
            session_id: self.id().into(),
            computer: hello.computer,
            pc_name: name.clone(),
            note: note.into(),
            replaces: replaces.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
        };
        self.publish(hello.mode, op::PAIR, &name, outcome::WAITING.into(), false);
        let answer = match &self.client.approver {
            None => Ok(false),
            Some(ap) => tokio::select! {
                r = ap.confirm_permanent(&ask) => answer(r),
                _ = self.done().cancelled() => Ok(false),
                _ = cancel.cancelled() => Ok(false),
            },
        };
        let refused = if self.has_ended() {
            Some(self.ended_err())
        } else if let Err(e) = answer {
            Some(e)
        } else if !matches!(answer, Ok(true)) {
            Some(Error::NotConfirmed)
        } else if cancel.is_cancelled() {
            // Confirmed after the call was given up: the helpee is not asked.
            Some(Error::Canceled)
        } else {
            None
        };
        if let Some(e) = refused {
            rec.approval = if matches!(e, Error::Canceled) { approval::GIVEN } else { approval::DECLINED };
            self.audit(&rec, Some(&e));
            return Err(e);
        }

        let r = Request {
            typ: typ::PAIR_REQUEST,
            reply: typ::PAIR_RESULT,
            body: proto::PairRequest {
                pc_name: name.clone(),
                supporter_key: key.verifying_key().to_bytes().into(),
                note: note.into(),
            },
            need: None,
            change: None,
        };
        let res: Result<proto::PairResult> = self.exchange(cancel, r, &mut rec).await;
        rec.approval = approval::GIVEN;
        let res = match res {
            Ok(r) if r.allowed => self.save_pairing(name, replaces, r).await,
            Ok(_) => Err(Error::PermanentDenied),
            Err(Error::Helper(m)) if m == UNKNOWN_TYPE => Err(Error::PermanentNotSupported),
            Err(e) => Err(e),
        };
        match &res {
            Ok(Paired { stale: Some(s), .. }) => self.audit(&rec, Some(&Error::Other(s.to_string()))),
            r => self.audit(&rec, r.as_ref().err()),
        }
        res
    }

    /// Stores the PC the helpee allowed, in place of `replaces`, and registers
    /// it at the relay. A PC it replaces under another ID is removed there,
    /// also when the registration failed: a later run could no longer tell the
    /// old ID.
    async fn save_pairing(&self, name: String, replaces: Option<Device>, res: proto::PairResult) -> Result<Paired> {
        let device = Device { id: res.device_id, name, public_key: res.device_key, paired: Some(Utc::now()) };
        let (Ok(_), Some(key)) = (id_bytes(&device.id), device.key()) else {
            return Err(Error::Other("the PC answered with an invalid device ID or key; nothing was saved".into()));
        };
        let (list, d, replace) = (self.client.devices(), device.clone(), replaces.is_some());
        blocking(move || if replace { list.replace_by_name(d) } else { list.put(d) })
            .await
            .map_err(|e| Error::other("the PC is set up, but it could not be saved in the device list", e))?;
        let mut stale = None;
        if let Some(api) = self.client.api() {
            let registered = api.register_device(&device.id, &key, &device.name).await;
            if let Some(old) = replaces.filter(|old| old.id != device.id) {
                stale = self.unregister_old(&api, old.id).await.err();
            }
            if let Err(err) = registered {
                return Err(Error::NotRegistered { err, stale });
            }
        }
        Ok(Paired { device, screen_away: res.screen_away, stale })
    }

    /// Removes the old registration of a PC a pairing replaced at the relay
    /// (one the relay does not know is fine) and records the outcome.
    async fn unregister_old(&self, api: &nh_core::relay_client::Api, id: String) -> Result<(), StaleRegistration> {
        let err = api.remove_device(&id).await.err().filter(|e| *e != RelayError::NoSuchDevice);
        let outcome = if err.is_none() { outcome::REMOVED } else { "" };
        let c = Control { op: op::UNREGISTER_OLD, device: &id, outcome, ..Default::default() };
        self.write_control(self.hello().mode, &c, err.as_ref().map(RelayError::to_string));
        err.map_or(Ok(()), |err| Err(StaleRegistration { id, err }))
    }
}
