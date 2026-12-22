//! The relay: it pairs a helpee's helper with a supporter by a 4-digit
//! channel number, joins supporters to their PCs with permanent access
//! ("devices"), and forwards binary messages between the two without looking
//! inside. It also serves the helper's update files.
//!
//! The clients' side is `nh_core::relay_client`.

mod accounts;
mod device_server;
mod devices;
mod file;
mod listen;
mod server;
pub mod testing;
#[cfg(test)]
mod tests;
mod update_files;
mod ws;

pub use accounts::Accounts;
pub use devices::{DeviceError, DeviceRecord, Devices};
pub use listen::{listen, tls_config};
pub use server::{Moment, Options, Server};
