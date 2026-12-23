//! What can go wrong between the supporter and a PC. The texts are shown to
//! the human supporter and, unless [`crate::mcp`] has a better one, to the AI
//! agent; the audit log records them.

use nh_core::{
    code::BadCode,
    lan::LanError,
    proto::{self, Shell},
    relay_client::RelayError,
    secure::SecureError,
};
use std::net::IpAddr;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    BadCode(#[from] BadCode),
    /// The call was given up.
    #[error("context canceled")]
    Canceled,

    // Connecting.
    #[error(transparent)]
    Relay(#[from] RelayError),
    #[error(transparent)]
    Lan(LanError),
    /// A code connection failed; [`SecureError::WrongCode`] for a wrong code.
    #[error("pairing: {0}")]
    Pairing(SecureError),
    /// A connection to a paired PC failed; [`SecureError::PeerKey`] if it
    /// does not hold the key stored at pairing.
    #[error("handshake with the PC: {0}")]
    DeviceHandshake(SecureError),
    /// Whoever answered for the code in the local network failed the
    /// handshake: the code was wrong, or that is not the PC.
    #[error("wrong code, or not the right PC: {ip} answered for this code in the local network but did not prove that it knows it ({cause}). The code can't be used again: ask the helpee for the new one in their window. If the window still shows the same code, {ip} may only pose as their PC")]
    NotThePc { ip: IpAddr, cause: Box<Error> },
    /// This code has been tried in the local network before.
    #[error("this code has been used already: ask the helpee for a new one")]
    CodeUsed,
    #[error("the PC did not finish connecting in time")]
    HandshakeTimeout,
    /// No relay is set up and no PC in the local network waits with the code.
    #[error("no PC in this local network waits with this code: the PC is in another network, or the code is wrong or expired (a relay, set up with `supporter init --relay URL --token TOKEN`, also reaches PCs in other networks)")]
    CodeNotInLan,
    /// No relay is set up and the paired PC is not in the local network.
    #[error("{0:?} was not found in this local network: it is switched off or in another network (a relay, set up with `supporter init --relay URL --token TOKEN`, also reaches PCs in other networks)")]
    DeviceNotInLan(String),
    #[error("no relay is set up (`supporter init --relay URL --token TOKEN`) and the local network is switched off (--no-lan)")]
    NoWayToConnect,
    #[error("the local network is switched off (--no-lan)")]
    LanOff,
    #[error("the helpee did not allow the session")]
    Denied,
    /// The helpee did not answer the Allow prompt in time.
    #[error("helpee did not answer")]
    NoAnswer,
    #[error("{}", proto::ERR_PC_BUSY)]
    PcBusy,
    /// The PC refused the session because its data folder is not safe to use;
    /// nobody else is connected.
    #[error("{}", proto::ERR_DATA_FOLDER_UNSAFE)]
    PcDataFolder,
    /// The PC could not check whether another session is running.
    #[error("{}", proto::ERR_SESSION_LOCK)]
    PcSessionLock,
    /// The PC closed the connection before the session started: its permanent
    /// access was turned off or replaced.
    #[error("the PC refused the connection")]
    PcRefused,

    // Sessions.
    #[error("unknown session {0:?}")]
    UnknownSession(String),
    /// The session is over: ended by either side, or the connection was lost.
    /// `reason` is such as "idle", "time limit" or "connection lost".
    #[error("session ended: {reason}")]
    SessionEnded { reason: String },
    #[error("the supporter did not approve this change")]
    ApprovalDeclined,
    /// The supporter could not be asked, see [`crate::approval::CannotAsk`]:
    /// nothing was done.
    #[error("the supporter could not be asked, so this was not done: {0}")]
    CannotAsk(String),
    /// The script is in another language than the PC's scripts (or the PC's is
    /// one this program does not know); nothing was sent and nobody was asked.
    #[error("{}", wrong_shell(.pc))]
    WrongShell { pc: Shell },
    /// The supporter stopped the request.
    #[error("{}", proto::ERR_STOPPED)]
    Stopped,
    #[error("{}", proto::ERR_SCREEN_VIEW_OFF)]
    ScreenViewOff,
    /// The helper does not list this capability (a [`proto::cap`]), which the
    /// call needs; nothing was sent.
    #[error("{}", too_old(.0))]
    TooOld(&'static str),
    /// [`Error::TooOld`] for switching to Supervised: rather no session than
    /// one that goes on in Auto.
    #[error(
        "{}; the session was ended so that nothing more runs without approval",
        Error::TooOld(proto::cap::SET_MODE)
    )]
    TooOldSoEnded,
    /// The helper's own error message.
    #[error("helper: {0}")]
    Helper(String),

    // Permanent access and the device list.
    /// The human supporter did not confirm; the helpee was not asked.
    #[error("the supporter did not confirm permanent access")]
    NotConfirmed,
    #[error("the helpee did not allow permanent access")]
    PermanentDenied,
    /// The helper answered that it does not know the request for permanent access.
    #[error("this helper cannot set up permanent access (it is too old)")]
    PermanentNotSupported,
    /// The PC is paired and saved, but the relay did not register it.
    #[error("the PC is set up, but the relay did not register it (run request_permanent_access again): {err}{}", .stale.as_ref().map(|s| format!("\n{s}")).unwrap_or_default())]
    NotRegistered { err: RelayError, stale: Option<StaleRegistration> },
    /// A target that is neither a code nor a paired PC's ID or name; `known`
    /// are the names of the paired PCs.
    #[error("no such device {target:?} (paired PCs: {})", if .known.is_empty() { "none".into() } else { .known.join(", ") })]
    UnknownDevice { target: String, known: Vec<String> },
    #[error("no such device")]
    NoSuchDevice,
    #[error("another device already has that name")]
    NameTaken,
    #[error("wrong passphrase, or the file is damaged")]
    WrongPassphrase,
    #[error("a different supporter key already exists")]
    KeyExists,

    /// Anything else, already in words.
    #[error("{0}")]
    Other(String),
}

/// A pairing that replaced a PC under another ID could not remove that old ID
/// at the relay, which lists it until it is removed by its ID.
#[derive(Debug, Clone, thiserror::Error)]
#[error("the replaced PC's old registration {id} could not be removed at the relay (remove it with \"supporter devices remove {id}\"): {err}")]
pub struct StaleRegistration {
    pub id: String,
    pub err: RelayError,
}

impl Error {
    pub(crate) fn other(context: impl std::fmt::Display, e: impl std::fmt::Display) -> Error {
        Error::Other(format!("{context}: {e}"))
    }
    pub fn is_ended(&self) -> bool {
        matches!(self, Error::SessionEnded { .. })
    }
}

fn wrong_shell(pc: &Shell) -> String {
    match pc {
        Shell::Unknown => {
            "this PC runs scripts in a language this supporter does not know: update the supporter (`supporter update`)"
                .into()
        }
        pc => format!("this PC runs only {} scripts", pc.name()),
    }
}

fn too_old(cap: &str) -> String {
    format!("this helper is too old for {} (it does not list {cap:?})", feature(cap))
}

/// A capability in words, such as "file access".
pub fn feature(cap: &str) -> &str {
    use proto::cap::*;
    match cap {
        CANCEL => "stopping a command",
        SET_MODE => "switching to Supervised",
        FILES => "file access",
        SCREENSHOT => "screenshots",
        SYSTEM_INFO => "system info",
        PERMANENT_SETUP => "permanent access",
        PERMANENT => "permanent sessions",
        c => c,
    }
}
