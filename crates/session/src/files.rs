//! The file requests: read_file, list_dir and write_file. Errors are plain
//! words for the agent.

use nh_core::{
    proto::{DirEntry, DirList, FileData, ReadFile, WriteFile, Written},
    CancellationToken,
};
#[cfg(windows)]
use rand::RngCore;
#[cfg(windows)]
use std::{fs::OpenOptions, io::Write};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
};

#[cfg(not(windows))]
mod linux;

/// The most a read_file returns in one reply; the agent reads on with offset.
pub const MAX_READ_BYTES: i64 = 1 << 20;
/// The most a write_file may write.
pub const MAX_WRITE_BYTES: usize = 2 << 20;
/// The most entries a list_dir returns.
pub const MAX_DIR_ENTRIES: usize = 2000;

/// `p` cleaned if it is a full path to something on this PC, which must not
/// be a device by its name.
pub fn check_path(p: &str) -> Result<String, String> {
    #[cfg(windows)]
    return check_windows_path(p);
    #[cfg(not(windows))]
    linux::check_path(p)
}

/// `p` cleaned (backslashes, no "." or ".." parts) if it is a full path on a
/// local drive, such as C:\folder\file.txt. It refuses relative and
/// drive-relative paths, UNC and device paths (anything starting with two
/// slashes), alternate data streams, reserved device names and characters
/// Windows does not allow in names.
#[cfg(any(windows, test))]
fn check_windows_path(p: &str) -> Result<String, String> {
    let b = p.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'/' | b'\\') {
        return Err(r"path must be a full local path such as C:\folder\file.txt (no network, device or relative paths; use run_powershell for those)".into());
    }
    let (drive, rest) = p.split_at(2);
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()), // at the root it stays at the root, as in Windows
            _ => parts.push(part),
        }
    }
    if parts.iter().any(|part| part.contains([':', '*', '?', '"', '<', '>', '|'])) {
        return Err(r#"path must not contain any of : * ? " < > | after the drive (alternate data streams and wildcards are not supported)"#.into());
    }
    for part in &parts {
        if part.contains(|c| c < ' ') {
            return Err("path must not contain control characters".into());
        }
        if is_reserved(part) {
            return Err(format!("{part:?} is a Windows device name, not a file"));
        }
    }
    Ok(format!(r"{drive}\{}", parts.join(r"\")))
}

/// Whether a file name is one of the Windows device names: the part before its
/// first dot, less trailing spaces, is one, whatever its case.
#[cfg(any(windows, test))]
fn is_reserved(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let mut digit = base.strip_prefix("COM").or(base.strip_prefix("LPT")).unwrap_or_default().chars();
    matches!((digit.next(), digit.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// An error from the file system in plain words.
fn file_error(p: &str, e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => format!("{p} does not exist"),
        io::ErrorKind::PermissionDenied => format!("access to {p} is denied"),
        _ => format!("{p}: {e}"),
    }
}

/// Opens a file or folder for reading.
#[cfg(windows)]
fn open(p: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Without the flag a folder can't be opened.
    let flag = windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    OpenOptions::new().read(true).custom_flags(flag).open(p)
}

/// Up to `r.max_bytes` (at most [`MAX_READ_BYTES`]; 0 means that much) of the
/// file at `r.path`, a checked path, starting at `r.offset`. An offset at or
/// past the end gives no data and `eof`.
pub fn read_file(r: &ReadFile) -> Result<FileData, String> {
    #[cfg(windows)]
    let p = &r.path;
    let Ok(offset) = u64::try_from(r.offset) else { return Err("offset must not be negative".into()) };
    let max = if r.max_bytes <= 0 { MAX_READ_BYTES } else { r.max_bytes.min(MAX_READ_BYTES) } as u64;
    #[cfg(windows)]
    return read_part(open(p).map_err(|e| file_error(p, e))?, r, offset, max);
    #[cfg(not(windows))]
    linux::read_file(r, offset, max)
}

/// The reply to `r` for the open file `f`: at most `max` bytes from `offset`.
fn read_part(mut f: File, r: &ReadFile, offset: u64, max: u64) -> Result<FileData, String> {
    let p = &r.path;
    let err = |e| file_error(p, e);
    let info = f.metadata().map_err(err)?;
    if info.is_dir() {
        return Err(format!("{p} is a folder; use list_dir"));
    }
    let mut data = Vec::new();
    let n = info.len().saturating_sub(offset).min(max);
    if n > 0 {
        f.seek(SeekFrom::Start(offset)).map_err(err)?;
        f.take(n).read_to_end(&mut data).map_err(err)?;
    }
    let eof = offset + data.len() as u64 >= info.len();
    Ok(FileData { path: p.clone(), size: info.len() as i64, offset: r.offset, data, eof })
}

/// The direct children of the folder at `p`, a checked path: folders first,
/// then by name ignoring case, at most [`MAX_DIR_ENTRIES`] of them. Links are
/// listed as they are and not followed.
pub fn list_dir(p: &str) -> Result<DirList, String> {
    let err = |e| file_error(p, e);
    if !fs::metadata(p).map_err(err)?.is_dir() {
        return Err(format!("{p} is not a folder; use read_file"));
    }
    let entries = fs::read_dir(p).map_err(err)?.map(|e| {
        let e = e?;
        // An entry gone since the folder was read is left out.
        Ok(e.metadata().ok().map(|m| DirEntry {
            name: e.file_name().to_string_lossy().into_owned(),
            dir: m.is_dir(),
            size: if m.is_dir() { 0 } else { m.len() as i64 },
            modified: m.modified().ok().map(Into::into),
        }))
    });
    dir_list(p, entries)
}

/// The reply for folder `p`. If reading it stops part way, the list is marked
/// truncated.
fn dir_list(p: &str, read: impl Iterator<Item = io::Result<Option<DirEntry>>>) -> Result<DirList, String> {
    let mut entries = Vec::new();
    let mut truncated = false;
    for (i, e) in read.enumerate() {
        match e {
            Ok(e) => entries.extend(e),
            Err(e) if i == 0 => return Err(file_error(p, e)),
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }
    entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase(), e.name.clone()));
    truncated |= entries.len() > MAX_DIR_ENTRIES;
    entries.truncate(MAX_DIR_ENTRIES);
    Ok(DirList { path: p.into(), entries, truncated })
}

/// Checks a write_file request before anything is written or the human is
/// asked, and returns the cleaned path.
pub fn check_write(w: &WriteFile) -> Result<String, String> {
    let p = check_path(&w.path)?;
    if w.data.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "data is {} bytes; write_file writes at most 2 MiB ({MAX_WRITE_BYTES} bytes)",
            w.data.len()
        ));
    }
    Ok(p)
}

/// Replaces the file at `p`, a checked path, with `data`, or creates it; its
/// folder must exist. The data goes to a temp file in the same folder first,
/// which is then renamed over the file, so the file is never half written, and
/// not at all if `stop` is cancelled before that.
pub fn write_file(p: &str, data: &[u8], stop: &CancellationToken) -> Result<Written, String> {
    #[cfg(windows)]
    return replace_file(p, data, stop);
    #[cfg(not(windows))]
    linux::write_file(p, data, stop)
}

/// An error if a write was stopped: a drive that answers again hours later must
/// not get the file then.
fn check_stop(stop: &CancellationToken) -> io::Result<()> {
    match stop.is_cancelled() {
        true => Err(io::Error::other("stopped before it was written")),
        false => Ok(()),
    }
}

#[cfg(windows)]
fn replace_file(p: &str, data: &[u8], stop: &CancellationToken) -> Result<Written, String> {
    let (dir, name) = p.rsplit_once('\\').unwrap_or_default();
    if name.is_empty() || fs::metadata(p).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{p} is a folder"));
    }
    // "C:" alone would be the drive's current folder.
    let folder = if dir.contains('\\') { dir.to_string() } else { format!(r"{dir}\") };
    match fs::metadata(&folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("folder {folder} does not exist; write_file does not create folders"))
        }
        Err(e) => return Err(file_error(&folder, e)),
        Ok(m) if !m.is_dir() => return Err(format!("{folder} is not a folder")),
        Ok(_) => {}
    }
    let mut random = [0u8; 8];
    rand::rng().fill_bytes(&mut random);
    let tmp = format!(r"{dir}\.{name}.nh-{}.tmp", hex::encode(random));
    let f = OpenOptions::new().write(true).create_new(true).open(&tmp);
    let mut f = f.map_err(|e| file_error(&folder, e))?;
    let written = f.write_all(data).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written.and_then(|()| check_stop(stop)).and_then(|()| fs::rename(&tmp, p)) {
        let _ = fs::remove_file(&tmp);
        return Err(file_error(p, e));
    }
    Ok(Written { path: p.into(), bytes: data.len() as i64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths() {
        for (p, want) in [
            (r"C:\Windows", r"C:\Windows"),
            ("c:/temp/../temp/a.txt", r"c:\temp\a.txt"),
            (r"C:\", r"C:\"),
            (r"C:\..\..\Windows\", r"C:\Windows"),
            (r"D:\a\\b\.\c.txt", r"D:\a\b\c.txt"),
            (r"C:\x\console.txt", r"C:\x\console.txt"), // CON is a device, CONSOLE is not
            (r"C:\x\COM10", r"C:\x\COM10"),
        ] {
            assert_eq!(check_windows_path(p).as_deref(), Ok(want), "{p}");
        }
        for p in [
            "a.txt",
            r"\Windows",
            "C:a.txt",
            "C:",
            r"\\server\share\a",
            "//server/share/a",
            r"\\?\C:\a",
            r"\\.\PhysicalDrive0",
            r"C:\a.txt:hidden",
            r"C:\x\CON",
            r"C:\x\nul.txt",
            r"C:\x\COM1",
            r"C:\CON\a.txt",
            r"C:\x\con .txt",
            r"C:\x\Lpt9",
            r"C:\x\COM¹",
            r"C:\x\CONIN$",
            r"C:\x\a?.txt",
            r"C:\x\*",
            r"C:\x\a|b",
            "C:\\x\\a\0b",
            "",
            "ä:\\x",
        ] {
            assert!(check_windows_path(p).is_err(), "{p}");
        }
        assert!(check_windows_path("a.txt").unwrap_err().contains(r"full local path such as C:\folder\file.txt"));
    }

    /// When reading a folder fails part way, what was read so far is returned
    /// and marked truncated.
    #[test]
    fn folder_read_in_part() {
        let entry = |name: &str, dir| Ok(Some(DirEntry { name: name.into(), dir, size: 7, modified: None }));
        let fail = || Err(io::Error::other("network name no longer available"));
        let l = dir_list("x", [entry("b", false), Ok(None), entry("sub", true), fail()].into_iter()).unwrap();
        assert!(l.truncated);
        assert_eq!(l.entries.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["sub", "b"]);
        assert!(!dir_list("x", [entry("b", false)].into_iter()).unwrap().truncated);
        assert_eq!(dir_list("x", [fail()].into_iter()).unwrap_err(), "x: network name no longer available");
    }

    #[cfg(windows)]
    mod on_disk {
        use super::super::*;
        use chrono::Utc;

        /// A temporary folder and its path as check_path gives it.
        fn temp() -> (tempfile::TempDir, String) {
            let t = tempfile::tempdir().unwrap();
            let p = check_path(t.path().to_str().unwrap()).unwrap();
            (t, p)
        }

        fn write_file(p: &str, data: &[u8]) -> Result<Written, String> {
            super::super::write_file(p, data, &CancellationToken::new())
        }

        fn names(dir: &str) -> Vec<String> {
            let mut n: Vec<_> =
                fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            n
        }

        #[test]
        fn reading() {
            let (_t, dir) = temp();
            let path = format!(r"{dir}\big.bin");
            let content: Vec<u8> = (0..MAX_READ_BYTES as usize + 5000).map(|i| (i % 251) as u8).collect();
            fs::write(&path, &content).unwrap();
            let read = |offset, max_bytes| {
                read_file(&ReadFile { path: path.clone(), offset, max_bytes, ..Default::default() })
            };
            let size = content.len() as i64;
            for (offset, max, n, eof) in [
                (0, 0, MAX_READ_BYTES, false),
                (0, i64::MAX, MAX_READ_BYTES, false),
                (MAX_READ_BYTES, 0, 5000, true),
                (10, 100, 100, false),
                (size, 0, 0, true),
                (size + 9, 0, 0, true),
                (i64::MAX, 0, 0, true),
            ] {
                let d = read(offset, max).unwrap();
                assert_eq!((d.data.len() as i64, d.eof, d.size, d.offset), (n, eof, size, offset));
                assert!(n == 0 || d.data == content[offset as usize..][..n as usize]);
            }
            assert_eq!(read(-1, 0).unwrap_err(), "offset must not be negative");
            let read = |p: &str| read_file(&ReadFile { path: p.into(), ..Default::default() });
            assert_eq!(read(&dir).unwrap_err(), format!("{dir} is a folder; use list_dir"));
            assert_eq!(read(&format!(r"{dir}\no")).unwrap_err(), format!(r"{dir}\no does not exist"));
            fs::write(&path, "").unwrap();
            assert!(read(&path).unwrap().eof);
        }

        #[test]
        fn listing() {
            let (_t, dir) = temp();
            for f in ["b.txt", "A.txt", "c.TXT"] {
                fs::write(format!(r"{dir}\{f}"), f).unwrap();
            }
            for d in ["Zed", "alpha"] {
                fs::create_dir(format!(r"{dir}\{d}")).unwrap();
                fs::write(format!(r"{dir}\{d}\inner.txt"), "").unwrap(); // not listed
            }
            let l = list_dir(&dir).unwrap();
            let got: Vec<_> = l.entries.iter().map(|e| (&*e.name, e.dir, e.size)).collect();
            assert_eq!(
                got,
                [("alpha", true, 0), ("Zed", true, 0), ("A.txt", false, 5), ("b.txt", false, 5), ("c.TXT", false, 5)]
            );
            assert!(l.path == dir && !l.truncated);
            assert!(l.entries.iter().all(|e| (Utc::now() - e.modified.unwrap()).num_minutes().abs() < 2));

            let many = format!(r"{dir}\alpha");
            for i in 0..MAX_DIR_ENTRIES + 4 {
                fs::write(format!(r"{many}\f{i:04}.txt"), "").unwrap();
            }
            let l = list_dir(&many).unwrap();
            assert!(l.truncated && l.entries.len() == MAX_DIR_ENTRIES);
            assert_eq!((&*l.entries[0].name, &*l.entries[MAX_DIR_ENTRIES - 1].name), ("f0000.txt", "f1999.txt"));

            let empty = format!(r"{dir}\empty");
            fs::create_dir(&empty).unwrap();
            assert!(list_dir(&empty).unwrap().entries.is_empty());
            assert_eq!(
                list_dir(&format!(r"{dir}\b.txt")).unwrap_err(),
                format!(r"{dir}\b.txt is not a folder; use read_file")
            );
            assert_eq!(list_dir(&format!(r"{dir}\no")).unwrap_err(), format!(r"{dir}\no does not exist"));
            assert!(!list_dir(r"C:\").unwrap().entries.is_empty());
        }

        #[test]
        fn writing() {
            let (_t, dir) = temp();
            let path = format!(r"{dir}\a.txt");
            for data in ["hello", "bye", ""] {
                assert_eq!(
                    write_file(&path, data.as_bytes()),
                    Ok(Written { path: path.clone(), bytes: data.len() as i64 })
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), data);
            }
            assert_eq!(write_file(&dir, b"x").unwrap_err(), format!("{dir} is a folder"));
            assert_eq!(write_file(r"C:\", b"x").unwrap_err(), r"C:\ is a folder");
            let e = write_file(&format!(r"{dir}\missing\a.txt"), b"x").unwrap_err();
            assert_eq!(e, format!(r"folder {dir}\missing does not exist; write_file does not create folders"));
            assert!(write_file(&format!(r"{path}\a.txt"), b"x").is_err()); // below a file
            assert_eq!(names(&dir), ["a.txt"], "a temp file was left");

            // One that was stopped changes nothing.
            let stop = CancellationToken::new();
            stop.cancel();
            let e = super::super::write_file(&path, b"new", &stop).unwrap_err();
            assert!(e.contains("stopped before it was written"), "{e}");
            assert_eq!((fs::read(&path).unwrap(), names(&dir)), (vec![], vec!["a.txt".into()]));

            // A write that fails late leaves the file as it was, and no other.
            fs::write(&path, "original").unwrap();
            let mut p = fs::metadata(&path).unwrap().permissions();
            p.set_readonly(true);
            fs::set_permissions(&path, p.clone()).unwrap();
            match write_file(&path, b"new") {
                Err(e) => {
                    assert_eq!(e, format!("access to {path} is denied"));
                    assert_eq!(fs::read_to_string(&path).unwrap(), "original");
                }
                Ok(_) => eprintln!("skipped: read-only files can be replaced here"),
            }
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            fs::set_permissions(&path, p).unwrap();
            assert_eq!(names(&dir), ["a.txt"], "a temp file was left");
        }
    }
}
