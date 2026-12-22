//! What every NewHelp program shares: the session protocol, the end-to-end
//! encryption, the transports (relay and local network), the relay client,
//! the texts and the version.

pub mod code;
mod connect;
pub mod flags;
pub mod gojson;
pub mod i18n;
pub mod lan;
pub mod link;
pub mod pake;
pub mod proto;
pub mod relay_client;
pub mod secure;
pub mod textsafe;
pub mod tls;
pub mod transport;
pub mod version;

pub use tokio_util::sync::CancellationToken;
