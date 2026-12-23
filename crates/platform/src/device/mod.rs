//! The stored state of a PC that has permanent access set up: its identity
//! and pairing (`device.json`), the lock that keeps two sessions from running
//! at once (`session.lock`) and the folder they live in,
//! `%ProgramData%\NewHelp`, which only SYSTEM and Administrators may write, or
//! `/var/lib/newhelp`, which only root may.

#[cfg(not(windows))]
pub mod linux;
mod lock;
mod protect;
mod store;
#[cfg(windows)]
pub mod win;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use ed25519_dalek::{SigningKey, VerifyingKey};
use nh_core::gojson;
use rand::RngCore;
use serde::{Deserialize, Serialize};

pub use lock::{FileLock, Lock, Release};
pub use protect::{machine_dpapi, user_dpapi, Protector};
#[cfg(windows)]
pub(crate) use store::valid_name;
pub use store::{decode_state, encode_state, FileStore, JsonStore, JsonStoreExt, Store};

/// Makes Administrators the owner of a new folder or file. The owner checks
/// ([`trusted_sid`]) accept only Administrators or SYSTEM, and without it the
/// owner comes from the creator's token: under the policy "default owner for
/// objects created by members of the Administrators group = Object creator"
/// that is the admin user, and the folder the elevated helper has just made
/// would be refused. An elevated token and SYSTEM may both set it; a standard
/// user may not, so tests use the DACLs below with an entry of their own.
pub const OWNER_SDDL: &str = "O:BA";
/// The access the data folder gets: full control for SYSTEM and
/// Administrators, inherited by what is in it, and read only for Users. The
/// folder sits in `%ProgramData%`, where every user may create folders, and
/// the service writes it with administrator rights: users must not be able to
/// put links in it.
pub const DATA_DIR_DACL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";
/// The data folder's owner and access: [`OWNER_SDDL`] + [`DATA_DIR_DACL`].
pub const DATA_DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";
/// The access of `device.json`, `session.lock`, `summaries.json` and the
/// uninstall copy: SYSTEM and Administrators only, no Users access.
pub const FILE_DACL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)";
/// Those files' owner and access: [`OWNER_SDDL`] + [`FILE_DACL`].
pub const FILE_SDDL: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

pub const SID_ADMINISTRATORS: &str = "S-1-5-32-544";
pub const SID_SYSTEM: &str = "S-1-5-18";

/// Whether `sid` is Administrators or SYSTEM, the owners the data folder and
/// its files must have.
#[cfg(windows)]
pub fn trusted_sid(sid: &str) -> bool {
    sid == SID_ADMINISTRATORS || sid == SID_SYSTEM
}

/// Whether the user ID `uid` (as text, where Windows has a SID) is root's, who
/// must own the data folder and its files.
#[cfg(not(windows))]
pub fn trusted_sid(uid: &str) -> bool {
    uid == "0"
}

/// Which owners (SID strings, on Linux user IDs) are trusted; tests add their
/// own user.
pub type Trusted = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// [`trusted_sid`] as a [`Trusted`].
pub fn trusted_owners() -> Trusted {
    Arc::new(trusted_sid)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Permanent access is not set up on this PC (or a file isn't there).
    #[error("permanent access is not set up")]
    NoState,
    /// The data folder or a file in it is not what the service made: a link
    /// (junction, symbolic link, hard link), not a plain folder or file, or
    /// owned by someone other than Administrators or SYSTEM (on Linux root),
    /// or, on Linux, writable by others.
    #[error("device: {0}: unsafe folder or file")]
    Unsafe(String),
    #[error("device: Windows only")]
    WindowsOnly,
    #[error("device: {0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The supporter this PC is paired with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    #[serde(default)]
    pub supporter_name: String,
    #[serde(with = "key_b64")]
    pub supporter_key: VerifyingKey,
    /// The helpee allowed screen view in permanent sessions.
    #[serde(default)]
    pub screen_away: bool,
    #[serde(default, with = "gojson::time")]
    pub paired: Option<DateTime<Utc>>,
}

/// A public key as padded base64 of its 32 bytes.
mod key_b64 {
    use super::*;
    use serde::{de::Error, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(k: &VerifyingKey, s: S) -> Result<S::Ok, S::Error> {
        gojson::b64::serialize(k.as_bytes(), s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<VerifyingKey, D::Error> {
        let b = gojson::b64::deserialize(d)?;
        VerifyingKey::try_from(&b[..]).map_err(|_| D::Error::custom("not an Ed25519 public key"))
    }
}

/// What the relay said about the device last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Registration {
    /// It knows the device. A `device.json` that says nothing means this too:
    /// before the local network was used, every device was set up through its
    /// relay.
    #[default]
    Known,
    /// Nothing yet: the pairing is new, and the supporter may not have (or not
    /// even use) the relay.
    New,
    /// It knew the device, and the supporter has removed it there since: nobody
    /// may connect, not in the local network either.
    Removed,
}

/// What a PC with permanent access keeps: who it is, where the relay is and,
/// once paired, whom it lets in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// 32 lowercase hex characters.
    pub device_id: String,
    /// In the file wrapped with a [`Protector`].
    pub key: SigningKey,
    /// "": no relay, the PC is reachable in the local network only.
    pub relay_url: String,
    pub lang: String,
    pub pairing: Option<Pairing>,
    pub last_client_end: Option<DateTime<Utc>>,
    /// Of no meaning without a relay.
    pub registration: Registration,
    /// Permanent access was set up by a helper started with `--no-lan`: the
    /// PC is reachable through the relay only.
    pub no_lan: bool,
}

/// A new device ID (32 lowercase hex characters, 16 random bytes) and signing
/// key.
pub fn new_identity() -> (String, SigningKey) {
    let mut id = [0u8; 16];
    rand::rng().fill_bytes(&mut id);
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(&mut *seed);
    (hex::encode(id), SigningKey::from_bytes(&seed))
}

/// The 16 bytes of a device ID: exactly 32 lowercase hex characters.
pub fn parse_id(id: &str) -> Result<[u8; 16]> {
    if id.len() != 32 {
        return Err(Error::Invalid(format!("device id: want 32 hex characters, got {}", id.len())));
    }
    let mut out = [0u8; 16];
    if !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) || hex::decode_to_slice(id, &mut out).is_err() {
        return Err(Error::Invalid("device id: not lowercase hex".into()));
    }
    Ok(out)
}

/// Where the service keeps its files: `<system drive>\ProgramData\NewHelp`.
/// The system drive comes from GetSystemWindowsDirectory, not from the
/// environment (the ProgramData and SystemDrive variables, which the
/// ProgramData known folder also expands), since the client's account could
/// point those at a folder it controls.
#[cfg(windows)]
pub fn data_dir() -> PathBuf {
    PathBuf::from(crate::winutil::system_volume() + r"\ProgramData\NewHelp")
}

/// Where the service keeps its files. Everybody may look into the folder: the
/// activity log is for the helpee to read.
#[cfg(not(windows))]
pub fn data_dir() -> PathBuf {
    PathBuf::from("/var/lib/newhelp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities() {
        let (id1, k1) = new_identity();
        let (id2, k2) = new_identity();
        assert!(id1 != id2 && k1 != k2);
        assert_eq!(hex::encode(parse_id(&id1).unwrap()), id1);
        let long = format!("{id1}0");
        for bad in ["", "xyz", &id1[..31], &long, "ABCDEF0123456789ABCDEF0123456789", "äääääääääääääääää"]
        {
            assert!(parse_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sddl_is_owner_and_dacl() {
        assert_eq!(DATA_DIR_SDDL, format!("{OWNER_SDDL}{DATA_DIR_DACL}"));
        assert_eq!(FILE_SDDL, format!("{OWNER_SDDL}{FILE_DACL}"));
        assert!(!DATA_DIR_DACL.contains("O:") && !FILE_DACL.contains("O:"));
        let trusted: &[&str] = if cfg!(windows) { &[SID_SYSTEM, SID_ADMINISTRATORS] } else { &["0"] };
        assert!(trusted.iter().all(|owner| trusted_sid(owner)));
        assert!(!["S-1-5-32-545", "1000", ""].iter().any(|owner| trusted_sid(owner)));
    }
}
