//! The supporter's side of NewHelp: connecting to PCs in the local network
//! and through a relay ([`client`], [`manager`]), what can be asked of them,
//! the human supporter's approval ([`approval`], [`ui`]), permanent access,
//! and the MCP server for the AI agent ([`mcp`]).

pub mod approval;
mod audit;
pub mod client;
pub mod config;
#[cfg(not(windows))]
pub mod desktop;
pub mod devices;
pub mod error;
pub mod feed;
pub mod keys;
pub mod manager;
pub mod mcp;
pub mod permanent;
mod requests;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
pub mod ui;
pub mod windows_ui;

pub use client::{Client, Options, Relay, Session};
pub use error::{Error, Result};
pub use manager::Manager;
