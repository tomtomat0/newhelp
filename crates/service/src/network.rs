//! The real relay and local network.

use crate::deps::{Incoming, Lan, LanIncoming, Relay};
use async_trait::async_trait;
use nh_core::{
    lan::{Host, Offer, Offered},
    relay_client::{dial_device_session, forget_device, DeviceConn, RelayError},
    transport::DynConn,
};
use nh_platform::device::State;
use std::{io, sync::Arc};

/// The relay at a state's relay_url, as its device: for
/// [`crate::Deps::new_relay`].
pub fn net_relay(st: &State) -> Arc<dyn Relay> {
    Arc::new(NetRelay(st.clone()))
}

struct NetRelay(State);

#[async_trait]
impl Relay for NetRelay {
    async fn connect(&self) -> Result<Box<dyn Incoming>, RelayError> {
        let st = &self.0;
        Ok(Box::new(DeviceConn::dial(&st.relay_url, &st.device_id, &st.key).await?))
    }

    async fn session(&self, token: &str) -> Result<DynConn, RelayError> {
        // The supporter's account name from the relay is not used: the name
        // shown is the one stored at setup.
        dial_device_session(&self.0.relay_url, token).await.map(|(conn, _)| conn)
    }

    async fn forget(&self) -> Result<(), RelayError> {
        let st = &self.0;
        forget_device(&st.relay_url, &st.device_id, &st.key).await
    }
}

#[async_trait]
impl Incoming for DeviceConn {
    async fn next(&self) -> Result<String, RelayError> {
        DeviceConn::next(self).await
    }

    async fn close(&self) {
        DeviceConn::close(self).await
    }
}

/// The local network, on a UDP port ([`nh_core::lan::port`]).
pub struct NetLan {
    pub port: u16,
}

#[async_trait]
impl Lan for NetLan {
    async fn listen(&self, id: &str) -> io::Result<Box<dyn LanIncoming>> {
        // Only a PC that waits with a code tells its name.
        let host = Host::start("", self.port).await?;
        Ok(Box::new(Listening { offered: host.offer(Offer::Device { id: id.into() }), host }))
    }
}

struct Listening {
    offered: Offered,
    host: Host,
}

#[async_trait]
impl LanIncoming for Listening {
    async fn next(&mut self) -> io::Result<DynConn> {
        tokio::select! {
            peer = self.offered.next() => Ok(peer.conn),
            _ = self.host.failed() => Err(io::Error::other("the network failed")),
        }
    }
}
