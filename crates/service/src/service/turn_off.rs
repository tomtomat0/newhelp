//! Turning permanent access off for good.

use super::*;
use nh_core::{
    i18n::t,
    link::{typ, Reply},
    proto::REASON_TURNED_OFF,
};

/// Where a turn-off comes from: the part and its request's ID.
type From = (Arc<Part>, String);

impl Service {
    /// Turns permanent access off for good. It deletes device.json first, so
    /// that nothing can reconnect even if a later step fails, then ends the
    /// running session ("permanent access turned off"), asks the relay to forget
    /// the device (10 s, best effort), writes the activity log, tells every
    /// session part off, and removes the turn-off shortcut and the service.
    /// [`Service::run`] then returns `Ok`. If device.json can't be deleted,
    /// nothing else happens and that error is returned. Dropping the future does
    /// not stop it.
    pub async fn turn_off(self: &Arc<Self>) -> anyhow::Result<()> {
        let s = self.clone();
        tokio::spawn(async move { s.do_turn_off(None).await }).await?
    }

    /// Turns off for a part's request, which is answered as soon as device.json
    /// is deleted, or could not be.
    pub(super) fn turn_off_from(self: &Arc<Self>, part: &Arc<Part>, id: String) {
        let (s, from) = (self.clone(), (part.clone(), id));
        tokio::spawn(async move { s.do_turn_off(Some(from)).await });
    }

    async fn do_turn_off(self: &Arc<Self>, from: Option<From>) -> anyhow::Result<()> {
        let answer = async |reply: Reply| {
            if let Some((part, id)) = &from {
                let _ = part.conn.reply(id, reply).await;
            }
        };
        let _one = self.turning_off.lock().await;
        if self.off_done.is_cancelled() {
            answer(Reply::ack()).await;
            return Ok(());
        }

        let (st, deleted) = self.blocking(|s| s.delete_state()).await;
        if let Err(e) = deleted {
            answer(Reply::error("permanent access could not be turned off")).await;
            return Err(anyhow::Error::new(e).context("service: turn off"));
        }
        answer(Reply::ack()).await;
        let (stop_loop, current) = {
            let s = self.state();
            (s.stop_loop.clone(), s.current.clone())
        };
        stop_loop.cancel(); // no new sessions; the device connection closes

        if let Some(session) = current {
            session.cancel.cancel_with(REASON_TURNED_OFF);
            let _ = timeout(END_WAIT, session.done.cancelled()).await;
        }
        if let Some(st) = st.as_ref().filter(|st| !st.relay_url.is_empty()) {
            // Best effort: a relay that missed it lists the device as offline.
            let _ = timeout(FORGET_WAIT, (self.d.new_relay)(st).forget()).await;
        }
        if let Some(log) = &self.d.log {
            log(t(st.as_ref().map_or("", |st| &st.lang), "act_permanent_off"));
        }
        self.broadcast(typ::OFF, None);
        let removed = self.blocking(|s| (s.d.remove)()).await;
        self.off_done.cancel();
        removed
    }

    /// Deletes device.json; from then on permanent access is off. Also returns
    /// the state it held (else the last one loaded), to forget the device and
    /// pick the language.
    fn delete_state(&self) -> (Option<State>, device::Result<()>) {
        let st = self.d.store.load().ok().or_else(|| self.state().st.clone());
        let _files = self.files();
        self.state().off = true;
        let deleted = self.d.store.delete();
        if deleted.is_err() {
            self.state().off = false;
        }
        (st, deleted)
    }
}
