//! The relay's registry of PCs with permanent access ("devices"), kept in a
//! JSON file.

use crate::file;
use chrono::{DateTime, Utc};
use nh_core::gojson;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

/// A paired PC as the relay knows it: only its ID, public key, the owning
/// supporter account and a display name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    #[serde(default)]
    pub id: String,
    #[serde(with = "gojson::b64", default)]
    pub public_key: Vec<u8>,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub name: String,
    #[serde(with = "gojson::time", default)]
    pub registered: Option<DateTime<Utc>>,
    #[serde(with = "gojson::time", default)]
    pub last_seen: Option<DateTime<Utc>>,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("relay: unknown device")]
    NoSuchDevice,
    #[error("relay: device ID belongs to another account")]
    Taken,
    #[error("{0:#}")]
    Save(#[from] anyhow::Error),
}

#[derive(Default, Serialize, Deserialize)]
struct DevicesFile {
    #[serde(default, deserialize_with = "gojson::null_default")]
    devices: Vec<DeviceRecord>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    removed: BTreeSet<String>,
}

#[derive(Clone, Default)]
struct Records {
    devices: HashMap<String, DeviceRecord>,
    /// The IDs of those that their supporters have removed. A PC that was away
    /// then must hear of it from the relay, and not from one that merely lost
    /// its registry.
    removed: BTreeSet<String>,
}

/// Changes block until the file is saved; reading never waits for that.
pub struct Devices {
    path: Option<PathBuf>,
    recs: RwLock<Arc<Records>>,
    change: Mutex<()>, // held while a change is made and saved
}

impl Devices {
    /// Reads the registry from `path`. A missing file is an empty registry,
    /// which the first change creates.
    pub fn load(path: &Path) -> anyhow::Result<Devices> {
        let f: DevicesFile = file::load(path)?;
        let recs = Records { devices: f.devices.into_iter().map(|r| (r.id.clone(), r)).collect(), removed: f.removed };
        Ok(Devices { path: Some(path.into()), recs: RwLock::new(Arc::new(recs)), change: Mutex::default() })
    }

    /// An empty registry that is not kept in a file.
    pub fn in_memory() -> Devices {
        Devices { path: None, recs: RwLock::default(), change: Mutex::default() }
    }

    fn current(&self) -> Arc<Records> {
        self.recs.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Applies `change` to a copy of the registry, saves it and, only if
    /// that worked, makes it current. `change` returns false if there is
    /// nothing to save.
    fn commit(&self, change: impl FnOnce(&mut Records) -> Result<bool, DeviceError>) -> Result<(), DeviceError> {
        let _one = self.change.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = (*self.current()).clone();
        if !change(&mut next)? {
            return Ok(());
        }
        if let Some(p) = &self.path {
            let mut devices: Vec<_> = next.devices.values().cloned().collect();
            devices.sort_by(|a, b| a.id.cmp(&b.id));
            file::save(p, &DevicesFile { devices, removed: next.removed.clone() })?;
        }
        *self.recs.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
        Ok(())
    }

    /// Adds `rec`, or replaces the record of the same ID if it belongs to
    /// the same account; otherwise [`DeviceError::Taken`].
    pub fn put(&self, rec: DeviceRecord) -> Result<(), DeviceError> {
        self.commit(|m| {
            if m.devices.get(&rec.id).is_some_and(|old| old.account != rec.account) {
                return Err(DeviceError::Taken);
            }
            m.removed.remove(&rec.id);
            m.devices.insert(rec.id.clone(), rec);
            Ok(true)
        })
    }

    pub fn get(&self, id: &str) -> Option<DeviceRecord> {
        self.current().devices.get(id).cloned()
    }

    /// Whether the supporter has removed `id`, and it was not registered again.
    pub fn was_removed(&self, id: &str) -> bool {
        self.current().removed.contains(id)
    }

    /// The devices of `account`, oldest registration first.
    pub fn list(&self, account: &str) -> Vec<DeviceRecord> {
        let mut out: Vec<_> = self.current().devices.values().filter(|r| r.account == account).cloned().collect();
        out.sort_by(|a, b| (a.registered, &a.id).cmp(&(b.registered, &b.id)));
        out
    }

    /// Removes `id` if it belongs to `account`.
    pub fn delete(&self, account: &str, id: &str) -> Result<(), DeviceError> {
        self.commit(|m| match m.devices.get(id) {
            Some(r) if r.account == account => Ok(m.devices.remove(id).is_some() && m.removed.insert(id.into())),
            _ => Err(DeviceError::NoSuchDevice),
        })
    }

    /// Removes `id` whatever account owns it (the device itself asked).
    pub fn forget(&self, id: &str) -> Result<(), DeviceError> {
        self.commit(|m| m.devices.remove(id).map(|_| true).ok_or(DeviceError::NoSuchDevice))
    }

    /// Records `t` as the last time `id` was connected. An unknown ID is
    /// ignored (the device may have been removed while connected).
    pub fn seen(&self, id: &str, t: DateTime<Utc>) -> Result<(), DeviceError> {
        self.commit(|m| Ok(m.devices.get_mut(id).map(|r| r.last_seen = Some(t)).is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn rec(id: &str, account: &str, key: &[u8]) -> DeviceRecord {
        DeviceRecord {
            id: id.into(),
            public_key: key.into(),
            account: account.into(),
            name: format!("{id} PC"),
            registered: Some("2026-11-20T12:00:00Z".parse().unwrap()),
            last_seen: None,
        }
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let d = Devices::load(&path).unwrap();
        for r in [rec("aa", "Tom", &[1, 2, 3]), rec("bb", "Tom", &[4]), rec("cc", "Eve", &[5])] {
            d.put(r).unwrap();
        }
        let t1 = rec("", "", &[]).registered.unwrap() + TimeDelta::hours(1);
        d.seen("aa", t1).unwrap();
        d.delete("Tom", "bb").unwrap();
        d.forget("cc").unwrap();
        assert!(matches!(d.delete("Tom", "bb"), Err(DeviceError::NoSuchDevice)));
        assert!(matches!(d.forget("cc"), Err(DeviceError::NoSuchDevice)));
        d.seen("cc", t1).unwrap(); // removed: ignored
        assert!(d.get("cc").is_none());

        let d2 = Devices::load(&path).unwrap();
        assert_eq!(d2.get("aa").unwrap(), DeviceRecord { last_seen: Some(t1), ..rec("aa", "Tom", &[1, 2, 3]) });
        assert!(d2.get("bb").is_none() && d2.get("cc").is_none());
        assert!(d2.was_removed("bb") && !d2.was_removed("cc") && !d2.was_removed("aa"));
        assert_eq!(d2.list("Tom").len(), 1);
        assert!(d2.list("Eve").is_empty());
        d2.put(rec("bb", "Tom", &[4])).unwrap(); // set up again
        assert!(!d2.was_removed("bb"));
    }

    #[test]
    fn other_accounts_can_not_touch_it() {
        let d = Devices::in_memory();
        d.put(rec("aa", "Tom", &[1])).unwrap();
        assert!(matches!(d.delete("Eve", "aa"), Err(DeviceError::NoSuchDevice)));
        assert!(matches!(d.put(rec("aa", "Eve", &[2])), Err(DeviceError::Taken)));
        d.put(rec("aa", "Tom", &[3])).unwrap();
        assert_eq!(d.get("aa").unwrap().public_key, [3]);
    }

    #[test]
    fn failed_save_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let d = Devices::load(&path).unwrap();
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();
        assert!(matches!(d.put(rec("aa", "Tom", &[1])), Err(DeviceError::Save(_))));
        assert!(d.get("aa").is_none());
    }
}
