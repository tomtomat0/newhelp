//! The PCs this supporter has permanent access to.

use crate::{
    config::{write_atomic, Files},
    error::{Error, Result},
};
use chrono::{DateTime, Utc};
use ed25519_dalek::VerifyingKey;
use nh_core::gojson;
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::Mutex};

/// A PC this supporter has paired with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Its Ed25519 public key.
    #[serde(with = "gojson::b64", default)]
    pub public_key: Vec<u8>,
    #[serde(with = "gojson::time", default)]
    pub paired: Option<DateTime<Utc>>,
}

impl Device {
    /// The ID as the 16 bytes of the handshake: it is 32 lowercase hex characters.
    pub fn id_bytes(&self) -> Result<[u8; 16]> {
        id_bytes(&self.id)
    }
    pub fn key(&self) -> Option<VerifyingKey> {
        VerifyingKey::from_bytes(self.public_key.as_slice().try_into().ok()?).ok()
    }
}

pub(crate) fn id_bytes(id: &str) -> Result<[u8; 16]> {
    let mut b = [0; 16];
    match hex::decode_to_slice(id, &mut b) {
        Ok(()) if hex::encode(b) == id => Ok(b),
        _ => Err(Error::Other(format!("invalid device ID {id:?}"))),
    }
}

/// Whether two names are the same without regard to case.
pub fn same_name(a: &str, b: &str) -> bool {
    fn fold(c: char) -> char {
        fn one(mut it: impl Iterator<Item = char>, or: char) -> char {
            match (it.next(), it.next()) {
                (Some(c), None) => c,
                _ => or,
            }
        }
        let up = one(c.to_uppercase(), c);
        one(up.to_lowercase(), up)
    }
    a.chars().map(fold).eq(b.chars().map(fold))
}

/// The paired PCs in devices.json. It holds no state: every operation reads
/// the file again and every change is written through a temp file and a
/// rename, so a second supporter process (the MCP server, the CLI) always
/// sees the current list and a crash never leaves half a file.
#[derive(Clone, Debug)]
pub struct DeviceList {
    path: PathBuf,
}

/// Keeps this process's read-modify-write cycles from interleaving, and its
/// readers from a file that is being replaced (on Windows a rename over a
/// file that is being read fails).
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
struct DevicesFile {
    #[serde(default, deserialize_with = "gojson::null_default")]
    devices: Vec<Device>,
}

impl DeviceList {
    pub fn new(files: &Files) -> DeviceList {
        DeviceList { path: files.devices() }
    }

    /// The devices; a missing file is an empty list, one that can't be read
    /// an error.
    pub fn list(&self) -> Result<Vec<Device>> {
        let _lock = LOCK.lock().unwrap();
        self.read()
    }

    fn read(&self) -> Result<Vec<Device>> {
        let path = self.path.display();
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice::<DevicesFile>(&b)
                .map(|f| f.devices)
                .map_err(|e| Error::Other(format!("device list: parse {path}: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(Error::Other(format!("device list: read {path}: {e}"))),
        }
    }

    fn update(&self, f: impl FnOnce(&mut Vec<Device>) -> Result<()>) -> Result<()> {
        let _lock = LOCK.lock().unwrap();
        let mut devices = self.read()?;
        f(&mut devices)?;
        let mut b = serde_json::to_vec_pretty(&DevicesFile { devices }).map_err(|e| Error::Other(e.to_string()))?;
        b.push(b'\n');
        write_atomic(&self.path, &b, true).map(drop)
    }

    /// The device whose ID is `target`, or else whose name is;
    /// [`Error::UnknownDevice`] if there is none.
    pub fn find(&self, target: &str) -> Result<Device> {
        let devices = self.list()?;
        let target = target.trim();
        let i = devices
            .iter()
            .position(|d| d.id == target)
            .or_else(|| devices.iter().position(|d| same_name(&d.name, target)));
        match i {
            Some(i) => Ok(devices[i].clone()),
            None => Err(Error::UnknownDevice {
                target: target.into(),
                known: devices.into_iter().map(|d| d.name).collect(),
            }),
        }
    }

    /// Adds the device, or replaces the one with the same ID. Another device
    /// with the same name is [`Error::NameTaken`].
    pub fn put(&self, d: Device) -> Result<()> {
        valid(&d)?;
        self.update(|devices| {
            if devices.iter().any(|e| e.id != d.id && same_name(&e.name, &d.name)) {
                return Err(Error::NameTaken);
            }
            match devices.iter_mut().find(|e| e.id == d.id) {
                Some(e) => *e = d,
                None => devices.push(d),
            }
            Ok(())
        })
    }

    /// Adds the device in place of every device with the same name or ID:
    /// pairing a PC again under a name that is taken, once the supporter
    /// confirmed the replacement.
    pub fn replace_by_name(&self, d: Device) -> Result<()> {
        valid(&d)?;
        self.update(|devices| {
            devices.retain(|e| e.id != d.id && !same_name(&e.name, &d.name));
            devices.push(d);
            Ok(())
        })
    }

    /// Deletes the device with that ID; [`Error::NoSuchDevice`] if there is none.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.update(|devices| {
            let i = devices.iter().position(|d| d.id == id).ok_or(Error::NoSuchDevice)?;
            devices.remove(i);
            Ok(())
        })
    }

    /// Adds imported devices: all of them in place of the list if `replace`,
    /// else only those whose ID and name are not there yet.
    pub(crate) fn merge(&self, new: Vec<Device>, replace: bool) -> Result<()> {
        self.update(|devices| {
            if replace {
                devices.clear();
            }
            for d in new {
                if !devices.iter().any(|e| e.id == d.id || same_name(&e.name, &d.name)) {
                    devices.push(d);
                }
            }
            Ok(())
        })
    }
}

fn valid(d: &Device) -> Result<()> {
    if d.id.is_empty() || d.name.trim().is_empty() {
        return Err(Error::Other("a device needs an ID and a name".into()));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn device(id: &str, name: &str) -> Device {
        let key = ed25519_dalek::SigningKey::from_bytes(&[id.len() as u8 + 1; 32]);
        Device {
            id: id.into(),
            name: name.into(),
            public_key: key.verifying_key().to_bytes().to_vec(),
            paired: Some("2026-11-26T09:00:00Z".parse().unwrap()),
        }
    }

    fn names(l: &DeviceList) -> Vec<String> {
        l.list().unwrap().into_iter().map(|d| format!("{}={}", d.id, d.name)).collect()
    }

    #[test]
    fn names_compare_without_case() {
        for (a, b, same) in [
            ("MÜLLER Office", "müller office", true),
            ("Straße", "STRASSE", false),
            ("ΣΑΣ", "σας", true),
            ("a", "ab", false),
            ("ẞ", "ß", true),
        ] {
            assert_eq!(same_name(a, b), same, "{a} {b}");
        }
    }

    #[test]
    fn list_operations() {
        let t = tempfile::tempdir().unwrap();
        let l = DeviceList::new(&Files::in_dir(t.path()));
        assert!(l.list().unwrap().is_empty());
        l.put(device("aa", "Müller office")).unwrap();
        l.put(device("bb", "aa2")).unwrap();
        assert_eq!(l.find(" müller OFFICE ").unwrap().id, "aa");
        assert_eq!(l.find("bb").unwrap().name, "aa2");
        match l.find(" x ") {
            Err(Error::UnknownDevice { target, known }) => assert!(target == "x" && known == ["Müller office", "aa2"]),
            r => panic!("{r:?}"),
        }
        assert!(matches!(l.put(device("cc", "MÜLLER office")), Err(Error::NameTaken)));
        assert!(l.put(device("cc", "  ")).is_err() && l.put(device("", "x")).is_err());
        l.put(device("aa", "Oma")).unwrap(); // the same ID again: renamed, in place
        assert_eq!(names(&l), ["aa=Oma", "bb=aa2"]);
        l.replace_by_name(device("dd", "oma")).unwrap();
        assert_eq!(names(&l), ["bb=aa2", "dd=oma"]);
        assert!(matches!(l.remove("aa"), Err(Error::NoSuchDevice)));
        l.remove("bb").unwrap();
        l.merge(vec![device("dd", "other"), device("ee", "OMA"), device("ff", "new")], false).unwrap();
        assert_eq!(names(&l), ["dd=oma", "ff=new"]);
        l.merge(vec![device("ee", "e")], true).unwrap();
        assert_eq!(names(&l), ["ee=e"]);
        l.remove("ee").unwrap();
        assert_eq!(std::fs::read_to_string(&l.path).unwrap(), "{\n  \"devices\": []\n}\n");

        std::fs::write(&l.path, "{nope").unwrap();
        assert!(l.list().is_err() && l.put(device("aa", "x")).is_err());
        assert_eq!(std::fs::read_to_string(&l.path).unwrap(), "{nope");
        std::fs::write(&l.path, r#"{"devices":null}"#).unwrap();
        assert!(l.list().unwrap().is_empty());
    }

    #[test]
    fn device_ids() {
        assert_eq!(id_bytes("07070707070707070707070707070707").unwrap(), [7; 16]);
        for bad in ["", "07", "0707070707070707070707070707070A", "zz070707070707070707070707070707"] {
            assert!(id_bytes(bad).is_err(), "{bad}");
        }
    }
}
