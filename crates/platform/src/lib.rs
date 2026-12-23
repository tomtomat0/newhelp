//! What NewHelp keeps and changes on a PC: the stored state of a PC with
//! permanent access ([`device`]), the installed program with its service and
//! entries ([`install`]) and the firewall rules for the local network
//! ([`firewall`]).

pub mod device;
pub mod firewall;
pub mod install;
#[cfg(not(windows))]
pub mod linuxutil;
pub mod testing;
#[cfg(windows)]
pub mod winutil;
