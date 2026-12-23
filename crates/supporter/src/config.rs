//! The supporter's files: the config, the key, the paired PCs and the audit
//! log, all in one folder only the current user can read.

use crate::error::{Error, Result};
use nh_core::gojson::null_default;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Where the supporter's files are: `%APPDATA%\NewHelp` on Windows, `newhelp` in
/// `$XDG_CONFIG_HOME` or else `~/.config` on Linux.
#[derive(Clone, Debug)]
pub struct Files {
    dir: PathBuf,
}

impl Default for Files {
    fn default() -> Self {
        #[cfg(windows)]
        return Files::in_dir(PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("NewHelp"));
        #[cfg(not(windows))]
        Files::in_dir(config_home(std::env::var_os("XDG_CONFIG_HOME"), std::env::home_dir()).join("newhelp"))
    }
}

/// The folder for the user's configuration. The variable counts only if it is a
/// full path, as its specification says. Without a home it is one that only
/// root can make: a key must not end up in whatever folder is the current one.
#[cfg(not(windows))]
fn config_home(xdg: Option<std::ffi::OsString>, home: Option<PathBuf>) -> PathBuf {
    let full = |p: &PathBuf| p.is_absolute();
    let home = || home.filter(full).unwrap_or("/".into()).join(".config");
    xdg.map(PathBuf::from).filter(full).unwrap_or_else(home)
}

impl Files {
    pub fn in_dir(dir: impl Into<PathBuf>) -> Files {
        Files { dir: dir.into() }
    }
    pub fn config(&self) -> PathBuf {
        self.dir.join("supporter.json")
    }
    pub fn key(&self) -> PathBuf {
        self.dir.join("supporter.key")
    }
    pub fn devices(&self) -> PathBuf {
        self.dir.join("devices.json")
    }
    pub fn audit(&self) -> PathBuf {
        self.dir.join("audit.log")
    }

    /// Opens the audit log for appending.
    pub fn open_audit(&self) -> io::Result<std::fs::File> {
        make_dir(&self.dir)?;
        let mut o = std::fs::OpenOptions::new();
        o.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(self.audit())
    }
}

/// The relay account and the name shown to PCs in the local network. All of
/// it is optional: with no config the supporter reaches the local network.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, deserialize_with = "null_default")]
    pub relay_url: String,
    #[serde(default, deserialize_with = "null_default")]
    pub token: String,
    /// "" means the user's name on this PC, see [`Config::display_name`].
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "String::is_empty")]
    pub name: String,
}

impl Config {
    /// Reads the config; a missing file is the empty config.
    pub fn load(files: &Files) -> Result<Config> {
        let path = files.config();
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::other(format_args!("parse {}", path.display()), e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(Error::other(format_args!("read {}", path.display()), e)),
        }
    }

    pub fn save(&self, files: &Files) -> Result<()> {
        let mut b = serde_json::to_vec_pretty(self).expect("plain strings");
        b.push(b'\n');
        write_atomic(&files.config(), &b, true).map(drop)
    }

    /// What the supporter is called in the local network.
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().into();
        }
        user_name()
    }
}

/// The user's name on this PC, "" if unknown.
fn user_name() -> String {
    #[cfg(windows)]
    {
        let mut buf = [0u16; 257];
        let mut n = buf.len() as u32;
        // SAFETY: buf has room for n UTF-16 units; n becomes the length with the NUL.
        if unsafe { windows_sys::Win32::System::WindowsProgramming::GetUserNameW(buf.as_mut_ptr(), &mut n) } != 0
            && n > 1
        {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
    }
    let env = |n| std::env::var(n).ok().filter(|v| !v.is_empty());
    let name = env("USERNAME").or_else(|| env("USER")).or_else(|| env("LOGNAME"));
    #[cfg(not(windows))]
    let name = name.or_else(|| {
        let users = std::fs::read_to_string("/etc/passwd").ok()?;
        name_in_passwd(&users, rustix::process::getuid().as_raw())
    });
    name.unwrap_or_default()
}

/// A program may be started without the variables, for example by another one.
#[cfg(not(windows))]
fn name_in_passwd(users: &str, uid: u32) -> Option<String> {
    let uid = uid.to_string();
    users.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next().filter(|name| !name.is_empty())?;
        (fields.nth(1) == Some(&*uid)).then(|| name.into())
    })
}

/// Makes the folder for the files, on Linux closed to everyone else, also if it
/// is there already.
fn make_dir(dir: &Path) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(dir)?.permissions();
        if p.mode() & 0o077 != 0 {
            p.set_mode(0o700);
            std::fs::set_permissions(dir, p)?;
        }
    }
    Ok(())
}

/// Writes `data` to `path`, readable only by the current user, through a temp
/// file that is flushed and renamed, so a half-written file never replaces a
/// good one. Without `replace` an existing file is kept and the result is
/// `false`.
pub(crate) fn write_atomic(path: &Path, data: &[u8], replace: bool) -> Result<bool> {
    let err = |e: io::Error| Error::other(format_args!("write {}", path.display()), e);
    let dir = path.parent().unwrap_or(Path::new("."));
    make_dir(dir).map_err(err)?;
    let base = path.file_name().unwrap_or_default().to_string_lossy();
    // The temp file is made readable by the current user only.
    let mut f = tempfile::Builder::new().prefix(&format!("{base}-")).suffix(".tmp").tempfile_in(dir).map_err(err)?;
    f.write_all(data).map_err(err)?;
    f.as_file().sync_all().map_err(err)?;
    if !replace {
        return match f.persist_noclobber(path) {
            Ok(_) => Ok(true),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(err(e.error)),
        };
    }
    // A reader in another process can hold the file open for a moment, which
    // makes the rename fail on Windows.
    for _ in 0..9 {
        match f.persist(path) {
            Ok(_) => return Ok(true),
            Err(e) => f = e.file,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    f.persist(path).map(|_| true).map_err(|e| err(e.error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(windows))]
    fn names_of_users() {
        let users = "root:x:0:0:root:/root:/bin/bash\n+::::::\noma:x:1001:1001:Oma,,,:/home/oma:/bin/bash\n";
        assert_eq!(name_in_passwd(users, 1001).as_deref(), Some("oma"));
        assert_eq!(name_in_passwd(users, 1), None);
    }

    #[test]
    fn round_trip() {
        let t = tempfile::tempdir().unwrap();
        let files = Files::in_dir(t.path().join("a").join("b"));
        assert_eq!(Config::load(&files).unwrap(), Config::default());
        let c = Config { relay_url: "https://relay.example".into(), token: "secret".into(), name: String::new() };
        c.save(&files).unwrap();
        // The form the file has always had.
        let text = std::fs::read_to_string(files.config()).unwrap();
        assert_eq!(text, "{\n  \"relay_url\": \"https://relay.example\",\n  \"token\": \"secret\"\n}\n");
        assert_eq!(Config::load(&files).unwrap(), c);
        assert!(!c.display_name().is_empty() || std::env::var_os("USER").is_none());
        let c = Config { name: " Tom ".into(), ..Default::default() };
        c.save(&files).unwrap();
        assert_eq!(Config::load(&files).unwrap().display_name(), "Tom");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(files.config()).unwrap().permissions().mode() & 0o777, 0o600);
            files.open_audit().unwrap();
            assert_eq!(std::fs::metadata(files.audit()).unwrap().permissions().mode() & 0o777, 0o600);
            // A folder others can look into is closed.
            let dir = files.audit().parent().unwrap().to_path_buf();
            let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(), 0o700);
            std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
            files.open_audit().unwrap();
            assert_eq!(mode(), 0o700);
        }
        std::fs::write(files.config(), "{nope").unwrap();
        assert!(Config::load(&files).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn folders() {
        for (xdg, home, want) in [
            (None, Some("/home/tom"), "/home/tom/.config"),
            (Some("/x/y"), Some("/home/tom"), "/x/y"),
            (Some(""), Some("/home/tom"), "/home/tom/.config"),
            (Some("rel"), Some("/home/tom"), "/home/tom/.config"),
            (None, Some(""), "/.config"),
            (None, None, "/.config"),
        ] {
            assert_eq!(config_home(xdg.map(Into::into), home.map(Into::into)), Path::new(want), "{xdg:?} {home:?}");
        }
    }

    #[test]
    fn write_without_replace_keeps_the_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        assert!(write_atomic(&p, b"1", false).unwrap());
        assert!(!write_atomic(&p, b"2", false).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), b"1");
        assert!(write_atomic(&p, b"3", true).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), b"3");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
    }
}
