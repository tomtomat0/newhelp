use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use ed25519_dalek::SigningKey;
use nh_core::gojson;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use zeroize::Zeroizing;

use super::*;

const STATE_NAME: &str = "device.json";

/// Keeps the [`State`].
pub trait Store: Send + Sync {
    /// [`Error::NoState`] if there is none.
    fn load(&self) -> Result<State>;
    fn save(&self, st: &State) -> Result<()>;
    /// Removes the state; nothing there is not an error.
    fn delete(&self) -> Result<()>;
    /// Removes the file `name` next to the state (uninstall removes
    /// `summaries.json` and others with it); not there is not an error. A
    /// store that keeps no other files does nothing.
    fn remove(&self, _name: &str) -> Result<()> {
        Ok(())
    }
}

/// Keeps other small JSON files (`summaries.json`) with the same safe write as
/// the state. Use it through [`JsonStoreExt`].
pub trait JsonStore: Send + Sync {
    fn save_raw(&self, name: &str, json: &[u8]) -> Result<()>;
    /// [`Error::NoState`] if the file is missing.
    fn load_raw(&self, name: &str) -> Result<Vec<u8>>;
}

pub trait JsonStoreExt: JsonStore {
    /// Writes `v` as the file `name`.
    fn save_json<T: Serialize + ?Sized>(&self, name: &str, v: &T) -> Result<()> {
        self.save_raw(name, &serde_json::to_vec(v).map_err(anyhow::Error::from)?)
    }
    /// Reads the file `name`; [`Error::NoState`] if it is not there.
    fn load_json<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        serde_json::from_slice(&self.load_raw(name)?).map_err(|e| Error::Invalid(format!("parse {name}: {e}")))
    }
}
impl<S: JsonStore + ?Sized> JsonStoreExt for S {}

/// `device.json`.
#[derive(Serialize, Deserialize)]
struct StateFile {
    #[serde(default)]
    v: i64,
    #[serde(default)]
    device_id: String,
    /// base64 of the protected 32-byte seed.
    #[serde(default)]
    key: String,
    #[serde(default)]
    relay_url: String,
    #[serde(default)]
    lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pairing: Option<Pairing>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "gojson::time")]
    last_client_end: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "is_default")]
    registration: Registration,
    #[serde(default, skip_serializing_if = "is_default")]
    no_lan: bool,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// `st` as the content of `device.json`.
pub fn encode_state(st: &State, protect: &dyn Protector) -> Result<Vec<u8>> {
    parse_id(&st.device_id)?;
    let seed = Zeroizing::new(st.key.to_bytes());
    let blob = protect.protect(&*seed).map_err(|e| Error::Invalid(format!("key: {e}")))?;
    let f = StateFile {
        v: 1,
        device_id: st.device_id.clone(),
        key: STANDARD.encode(blob),
        relay_url: st.relay_url.clone(),
        lang: st.lang.clone(),
        pairing: st.pairing.clone(),
        last_client_end: st.last_client_end,
        registration: st.registration,
        no_lan: st.no_lan,
    };
    Ok(serde_json::to_vec(&f).map_err(anyhow::Error::from)?)
}

/// Reads the content of `device.json`.
pub fn decode_state(b: &[u8], protect: &dyn Protector) -> Result<State> {
    let f: StateFile = serde_json::from_slice(b).map_err(|e| Error::Invalid(format!("parse {STATE_NAME}: {e}")))?;
    if f.v != 1 {
        return Err(Error::Invalid(format!("{STATE_NAME} has version {}, want 1", f.v)));
    }
    parse_id(&f.device_id)?;
    let blob = STANDARD.decode(&f.key).map_err(|e| Error::Invalid(format!("key: {e}")))?;
    let seed = Zeroizing::new(protect.unprotect(&blob).map_err(|e| Error::Invalid(format!("key: {e}")))?);
    let seed: &[u8; 32] = seed[..].try_into().map_err(|_| Error::Invalid("key has the wrong size".into()))?;
    Ok(State {
        device_id: f.device_id,
        key: SigningKey::from_bytes(seed),
        relay_url: f.relay_url,
        lang: f.lang,
        pairing: f.pairing,
        last_client_end: f.last_client_end,
        registration: f.registration,
        no_lan: f.no_lan,
    })
}

/// The [`Store`] (and [`JsonStore`]) in the data folder. [`FileStore::new`]
/// has the production values; tests set their own to run without
/// administrator rights.
///
/// The folder is in `%ProgramData%`, which users can write to, so saving makes
/// it with `dir_sddl` or, if it is there, requires a real folder (no link)
/// owned by a trusted owner; loading requires the same. Files are written to a
/// temp file created with `sddl`, flushed and renamed over the old one.
#[derive(Clone)]
pub struct FileStore {
    pub dir: PathBuf,
    pub protect: Arc<dyn Protector>,
    pub sddl: String,
    pub dir_sddl: String,
    pub trusted: Trusted,
}

impl FileStore {
    /// The store in [`data_dir`] protecting the key with [`machine_dpapi`].
    pub fn new() -> FileStore {
        FileStore {
            dir: data_dir(),
            protect: machine_dpapi(),
            sddl: FILE_SDDL.into(),
            dir_sddl: DATA_DIR_SDDL.into(),
            trusted: trusted_owners(),
        }
    }

    fn open(&self, create: bool) -> Result<StoreDir> {
        StoreDir::open(&self.dir, &self.dir_sddl, create, &*self.trusted)
    }

    fn read(&self, name: &str) -> Result<Vec<u8>> {
        self.open(false).and_then(|d| d.read_file(name, &*self.trusted)).map_err(|e| {
            if not_found(&e) {
                Error::NoState
            } else {
                e
            }
        })
    }

    fn write(&self, name: &str, b: &[u8]) -> Result<()> {
        self.open(true)?.write_file(name, b, &self.sddl)
    }
}

impl Default for FileStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Store for FileStore {
    fn load(&self) -> Result<State> {
        decode_state(&self.read(STATE_NAME)?, &*self.protect)
    }

    fn save(&self, st: &State) -> Result<()> {
        self.write(STATE_NAME, &encode_state(st, &*self.protect)?)
    }

    fn delete(&self) -> Result<()> {
        self.remove(STATE_NAME)
    }

    fn remove(&self, name: &str) -> Result<()> {
        check_name(name)?;
        match self.open(false) {
            Err(e) if not_found(&e) => Ok(()),
            d => d?.remove(name),
        }
    }
}

impl JsonStore for FileStore {
    fn save_raw(&self, name: &str, json: &[u8]) -> Result<()> {
        check_name(name)?;
        self.write(name, json)
    }

    fn load_raw(&self, name: &str) -> Result<Vec<u8>> {
        check_name(name)?;
        self.read(name)
    }
}

fn not_found(e: &Error) -> bool {
    matches!(e, Error::Io(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Only a plain file name will do (no folder, no drive, no stream).
fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(Error::Invalid(format!("bad file name {name:?}")))
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', ':'])
}

#[cfg(windows)]
use win::StoreDir;

/// The data folder exists on Windows only.
#[cfg(not(windows))]
struct StoreDir(std::convert::Infallible);

#[cfg(not(windows))]
impl StoreDir {
    fn open(_: &std::path::Path, _: &str, _: bool, _: &dyn Fn(&str) -> bool) -> Result<StoreDir> {
        Err(Error::WindowsOnly)
    }
    fn read_file(&self, _: &str, _: &dyn Fn(&str) -> bool) -> Result<Vec<u8>> {
        match self.0 {}
    }
    fn write_file(&self, _: &str, _: &[u8], _: &str) -> Result<()> {
        match self.0 {}
    }
    fn remove(&self, _: &str) -> Result<()> {
        match self.0 {}
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use chrono::TimeZone;

    /// "X" and the secret with every bit pattern changed.
    pub struct Xor;

    impl Protector for Xor {
        fn protect(&self, b: &[u8]) -> Result<Vec<u8>> {
            Ok(std::iter::once(b'X').chain(b.iter().map(|b| b ^ 0xA5)).collect())
        }
        fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>> {
            match b.split_first() {
                Some((b'X', b)) => Ok(b.iter().map(|b| b ^ 0xA5).collect()),
                _ => Err(Error::Invalid("bad blob".into())),
            }
        }
    }

    pub fn test_state() -> State {
        let (device_id, key) = new_identity();
        State {
            device_id,
            key,
            relay_url: "wss://relay.example/ws".into(),
            lang: "de".into(),
            pairing: Some(Pairing {
                supporter_name: "Tom".into(),
                supporter_key: new_identity().1.verifying_key(),
                screen_away: true,
                paired: Some(Utc.with_ymd_and_hms(2026, 11, 26, 10, 0, 0).unwrap()),
            }),
            last_client_end: Some(Utc.with_ymd_and_hms(2026, 11, 26, 11, 0, 0).unwrap()),
            registration: Registration::New,
            no_lan: true,
        }
    }

    /// The exact file of an existing installation, seed 0..31 with [`Xor`].
    #[test]
    fn state_file_format() {
        let seed: [u8; 32] = std::array::from_fn(|i| i as u8);
        let key = SigningKey::from_bytes(&seed);
        let st = State {
            device_id: "0123456789abcdef0123456789abcdef".into(),
            relay_url: String::new(),
            pairing: Some(Pairing {
                supporter_key: key.verifying_key(),
                paired: None,
                ..test_state().pairing.unwrap()
            }),
            last_client_end: None,
            lang: "de".into(),
            key,
            registration: Registration::Known,
            no_lan: false,
        };
        let json = concat!(
            r#"{"v":1,"device_id":"0123456789abcdef0123456789abcdef","key":"WKWkp6ahoKOirayvrqmoq6q1tLe2sbCzsr28v765uLu6","#,
            r#""relay_url":"","lang":"de","pairing":{"supporter_name":"Tom","supporter_key":"A6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=","#,
            r#""screen_away":true,"paired":"0001-01-01T00:00:00Z"}}"#
        );
        assert_eq!(String::from_utf8(encode_state(&st, &Xor).unwrap()).unwrap(), json);
        assert_eq!(decode_state(json.as_bytes(), &Xor).unwrap(), st);

        // Times with a zone and a zero last_client_end are read too.
        let json = json.replace(
            "0001-01-01T00:00:00Z\"}",
            "2026-11-26T11:00:00.25+01:00\"},\"last_client_end\":\"0001-01-01T00:00:00Z\"",
        );
        let got = decode_state(json.as_bytes(), &Xor).unwrap();
        assert_eq!(got.pairing.unwrap().paired.unwrap().to_rfc3339(), "2026-11-26T10:00:00.250+00:00");
        assert_eq!(got.last_client_end, None);

        // What an older program would not know is there only if it matters.
        let removed = State { registration: Registration::Removed, no_lan: true, ..st };
        let json = String::from_utf8(encode_state(&removed, &Xor).unwrap()).unwrap();
        assert!(
            json.ends_with(r#""paired":"0001-01-01T00:00:00Z"},"registration":"removed","no_lan":true}"#),
            "{json}"
        );
        assert_eq!(decode_state(json.as_bytes(), &Xor).unwrap(), removed);
    }

    #[test]
    fn state_round_trip_and_errors() {
        let st = test_state();
        let b = encode_state(&st, &Xor).unwrap();
        assert_eq!(decode_state(&b, &Xor).unwrap(), st);
        let text = String::from_utf8(b).unwrap();
        assert!(!text.contains(&STANDARD.encode(st.key.to_bytes())) && !text.contains(&hex::encode(st.key.to_bytes())));
        assert!(encode_state(&State { device_id: "x".into(), ..st.clone() }, &Xor).is_err());

        let short = encode_state(&st, &Xor).unwrap();
        let short = String::from_utf8(short)
            .unwrap()
            .replace(&STANDARD.encode(Xor.protect(&st.key.to_bytes()).unwrap()), "WKWk");
        for bad in
            ["", "{}", r#"{"v":2}"#, &text.replace("\"v\":1", "\"v\":2"), &text.replace(&st.device_id, "xyz"), &short]
        {
            assert!(matches!(decode_state(bad.as_bytes(), &Xor), Err(Error::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn names() {
        for good in ["summaries.json", "a..b"] {
            assert!(valid_name(good));
        }
        for bad in ["", ".", "..", r"..\x", "a/b", "c:x"] {
            assert!(!valid_name(bad), "{bad}");
            assert!(matches!(FileStore::new().remove(bad), Err(Error::Invalid(_))));
        }
    }
}
