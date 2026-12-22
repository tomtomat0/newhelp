//! The relay's JSON files.

use anyhow::Context;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

/// Reads `path`; a missing file is the default value.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> anyhow::Result<T> {
    let raw = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        r => r.with_context(|| format!("open {}", path.display()))?,
    };
    serde_json::from_slice(&raw).with_context(|| format!("parse {}", path.display()))
}

/// Writes `v` to a temporary file and renames it over `path`, so a crash
/// never leaves a half-written file. Only the owner may read it.
pub fn save<T: Serialize>(path: &Path, v: &T) -> anyhow::Result<()> {
    let mut raw = serde_json::to_vec_pretty(v)?;
    raw.push(b'\n');
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)
        .and_then(|mut f| f.write_all(&raw))
        .with_context(|| format!("write {}", Path::new(&tmp).display()))?;
    fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .with_context(|| format!("replace {}", path.display()))
}
