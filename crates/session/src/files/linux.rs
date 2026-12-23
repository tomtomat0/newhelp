//! Opening and replacing files on Linux, mostly as root: nothing but plain
//! files is touched, as opening a device or a pipe can hang or do something,
//! and no other user's link leads a write elsewhere.

use super::file_error;
use crate::classify::bash;
use nh_core::{
    proto::{FileData, ReadFile, Written},
    CancellationToken,
};
use rand::RngCore;
use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags, Stat},
    io::Errno,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, OwnedFd},
};

/// How far into a file of /proc or /sys a read may begin: they can't seek.
const MAX_SKIP: u64 = 64 << 20;
/// As many links as the kernel follows in one path.
const MAX_LINKS: usize = 40;

/// The file systems the kernel makes up (proc, sysfs, cgroup and the like), by
/// the numbers in linux/magic.h. Reading a file there can do anything.
const MADE_UP: &[u32] = &[
    0x9fa0,      // proc
    0x6265_6572, // sysfs
    0x6462_6720, // debugfs
    0x7472_6163, // tracefs
    0x7363_6673, // securityfs
    0x27_e0eb,   // cgroup
    0x6367_7270, // cgroup2
    0x6265_6570, // configfs
    0xf97c_ff8c, // selinuxfs
    0x4341_5d53, // smackfs
    0xcafe_4a11, // bpf
    0xde5e_81e4, // efivarfs
    0x6165_676c, // pstore
    0x4249_4e4d, // binfmt_misc
    0x6573_5543, // fusectl
    0x1980_0202, // mqueue
    0x1cd1,      // devpts
    0x187,       // autofs
];

/// `p` cleaned (no "." or ".." parts) if it is a full path.
pub fn check_path(p: &str) -> Result<String, String> {
    if !p.starts_with('/') {
        return Err("path must be a full path such as /home/user/file.txt (no relative paths and no ~)".into());
    }
    if p.chars().any(char::is_control) {
        return Err("path must not contain control characters; use run_shell for such a file".into());
    }
    if p.len() > 4095 || p.split('/').any(|part| part.len() > 255) {
        return Err("path is too long".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

fn error(p: &str) -> impl Fn(Errno) -> String + '_ {
    move |e| file_error(p, e.into())
}

/// Whether what `f` is on is made up by the kernel.
fn is_made_up(f: impl AsFd) -> bool {
    fs::fstatfs(f).is_ok_and(|s| MADE_UP.contains(&(s.f_type as u32)))
}

fn file_type(s: &Stat) -> FileType {
    FileType::from_raw_mode(s.st_mode)
}

/// Where the open file `f` really is.
fn real_path(f: &OwnedFd) -> Option<String> {
    std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).ok()?.into_os_string().into_string().ok()
}

/// Opens the plain file at `p` to read; also says whether the kernel makes it
/// up, so that its size is not known.
///
/// It is looked at before it is opened, and what is opened is what was looked
/// at.
fn open(p: &str) -> Result<(File, bool), String> {
    let at = fs::open(p, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).map_err(error(p))?;
    match file_type(&fs::fstat(&at).map_err(error(p))?) {
        FileType::RegularFile => {}
        FileType::Directory => return Err(format!("{p} is a folder; use list_dir")),
        _ => {
            return Err(format!("{p} is not a plain file but a device, pipe or socket; read_file does not open those"))
        }
    }
    let (real, made_up) = (real_path(&at).unwrap_or_else(|| p.into()), is_made_up(&at));
    if made_up && !bash::only_facts(&real) {
        return Err(format!("reading {p} may do more than read; use run_shell, which the user can approve"));
    }
    if bash::is_secret(&real) {
        return Err(format!("{p} holds secrets such as passwords or keys, or may do so; use run_shell, which the user can approve"));
    }
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let f = fs::open(format!("/proc/self/fd/{}", at.as_raw_fd()), flags, Mode::empty()).map_err(error(p))?;
    Ok((f.into(), made_up))
}

/// See [`super::read_file`].
pub fn read_file(r: &ReadFile, offset: u64, max: u64) -> Result<FileData, String> {
    let p = &r.path;
    let err = |e| file_error(p, e);
    let (mut f, made_up) = open(p)?;
    if !made_up {
        return super::read_part(f, r, offset, max);
    }
    // It says nothing true about its size and can only be read from the start.
    if offset > MAX_SKIP {
        return Err(format!("{p} can only be read from its start; offset is too large"));
    }
    let skipped = io::copy(&mut (&mut f).take(offset), &mut io::sink()).map_err(err)?;
    let mut data = Vec::new();
    if skipped == offset {
        f.take(max + 1).read_to_end(&mut data).map_err(err)?;
    }
    let size = skipped + data.len() as u64;
    let eof = data.len() as u64 <= max;
    data.truncate(max as usize);
    Ok(FileData { path: p.clone(), size: size as i64, offset: r.offset, data, eof })
}

/// Goes to the folder of the file at `p`, a checked path, and returns it open
/// with the file's name there. Links are followed as usual, also one the file
/// itself is, but as root only root's own: another user's could lead anywhere,
/// and be changed after the write was approved.
fn find_place(p: &str) -> Result<(OwnedFd, String), String> {
    let folder = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = || fs::open("/", folder, Mode::empty()).map_err(error("/"));
    let is_root = rustix::process::geteuid().is_root();
    let mut dir = root()?;
    // What is left of the path, its next part last.
    let split =
        |p: &str| p.split('/').filter(|part| !part.is_empty() && *part != ".").rev().map(String::from).collect();
    let mut left: Vec<String> = split(p);
    let mut links = 0;
    while let Some(name) = left.pop() {
        let last = left.is_empty();
        let missing = || match last {
            true => format!("{p} does not exist"),
            false => format!("the folder {name:?} in {p} does not exist; write_file does not create folders"),
        };
        let info = match fs::statat(&dir, &*name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) if last && name != ".." => return Ok((dir, name)),
            Err(Errno::NOENT) => return Err(missing()),
            r => r.map_err(error(p))?,
        };
        match file_type(&info) {
            FileType::Symlink => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(format!("{p} has too many links"));
                }
                if is_root && info.st_uid != 0 {
                    return Err(format!("{name:?} in {p} is a link made by a user; give the path it leads to"));
                }
                let target = fs::readlinkat(&dir, &*name, Vec::new()).map_err(error(p))?;
                let target = target.into_string().map_err(|_| format!("{name:?} in {p} leads to a strange name"))?;
                if target.starts_with('/') {
                    dir = root()?;
                }
                let target: Vec<String> = split(&target);
                left.extend(target);
                if left.is_empty() {
                    return Err(format!("{p} is a folder"));
                }
            }
            FileType::Directory if last => return Err(format!("{p} is a folder")),
            FileType::Directory => dir = fs::openat(&dir, &*name, folder, Mode::empty()).map_err(error(p))?,
            _ if !last => return Err(format!("{name:?} in {p} is not a folder")),
            _ => return Ok((dir, name)),
        }
    }
    Err(format!("{p} is a folder"))
}

/// See [`super::write_file`]. The new file has the owner and permissions of the
/// one it replaces, or of a file made by whose folder it is.
pub fn write_file(p: &str, data: &[u8], stop: &CancellationToken) -> Result<Written, String> {
    let (dir, name) = find_place(p)?;
    if is_made_up(&dir) {
        return Err(format!("{p} is no file on a disk; use run_shell to change it"));
    }
    // Kept until the end, so that it is still the same.
    let old = match fs::openat(&dir, &*name, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()) {
        Ok(old) => Some(old),
        Err(Errno::NOENT) => None,
        Err(e) => return Err(error(p)(e)),
    };
    let old_info = old.as_ref().map(fs::fstat).transpose().map_err(error(p))?;
    if old_info.as_ref().is_some_and(|i| file_type(i) != FileType::RegularFile) {
        return Err(format!("{p} is not a plain file but a device, pipe or socket; write_file does not replace those"));
    }
    let folder = fs::fstat(&dir).map_err(error(p))?;
    let (owner, mode) = match &old_info {
        // Not the right to run as its owner.
        Some(i) => (Some((i.st_uid, i.st_gid)), i.st_mode & 0o777),
        // In a folder all can write to (/tmp) it is root's.
        None if folder.st_mode & 0o1002 == 0 => (Some((folder.st_uid, folder.st_gid)), 0o644),
        None => (None, 0o644),
    };

    let mut random = [0u8; 8];
    rand::rng().fill_bytes(&mut random);
    let tmp = format!(".nh-{}.tmp", hex::encode(random));
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut f = File::from(fs::openat(&dir, &*tmp, flags, Mode::from_raw_mode(0o600)).map_err(error(p))?);
    let written = (|| {
        f.write_all(data)?;
        if let Some((uid, gid)) = owner.filter(|_| rustix::process::geteuid().is_root()) {
            fs::fchown(&f, Some(fs::Uid::from_raw(uid)), Some(fs::Gid::from_raw(gid)))?;
        }
        fs::fchmod(&f, Mode::from_raw_mode(mode))?;
        if let Some(old) = &old {
            keep_attributes(old, &f);
        }
        f.sync_all()?;
        super::check_stop(stop)?;
        fs::renameat(&dir, &*tmp, &dir, &*name)?;
        // The new name is on the disk, too, if the file system can do that.
        if let Ok(dir) = fs::openat(&dir, ".", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) {
            let _ = fs::fsync(dir);
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::unlinkat(&dir, &*tmp, AtFlags::empty());
        return Err(file_error(p, e));
    }
    Ok(Written { path: p.into(), bytes: data.len() as i64 })
}

/// Gives `new` the SELinux label and the access list of `old`; many systems
/// have neither.
fn keep_attributes(old: &OwnedFd, new: &File) {
    let old = format!("/proc/self/fd/{}", old.as_raw_fd());
    for name in ["security.selinux", "system.posix_acl_access"] {
        let mut value = vec![0u8; 4096];
        if let Ok(n) = fs::getxattr(&*old, name, &mut value[..]) {
            let _ = fs::fsetxattr(new, name, &value[..n], fs::XattrFlags::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{check_path, list_dir, read_file, MAX_READ_BYTES};
    use nh_core::{
        proto::{FileData, ReadFile, Written},
        CancellationToken,
    };
    use std::{
        fs,
        os::unix::fs::{symlink, FileTypeExt, MetadataExt, PermissionsExt},
        time::Duration,
    };

    fn temp() -> (tempfile::TempDir, String) {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().to_str().unwrap().to_string();
        (t, p)
    }

    fn read(p: &str) -> Result<FileData, String> {
        read_file(&ReadFile { path: p.into(), ..Default::default() })
    }

    fn write_file(p: &str, data: &[u8]) -> Result<Written, String> {
        super::write_file(p, data, &CancellationToken::new())
    }

    /// A write that was stopped leaves everything as it was.
    #[test]
    fn stopped_write() {
        let (t, dir) = temp();
        let path = format!("{dir}/a.txt");
        fs::write(&path, "old").unwrap();
        let stop = CancellationToken::new();
        stop.cancel();
        let e = super::write_file(&path, b"new", &stop).unwrap_err();
        assert!(e.contains("stopped before it was written"), "{e}");
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    }

    fn is_root() -> bool {
        let root = rustix::process::geteuid().is_root();
        if !root {
            eprintln!("skipped: not root");
        }
        root
    }

    #[test]
    fn paths() {
        for (p, want) in [
            ("/", "/"),
            ("/etc/hosts", "/etc/hosts"),
            ("//etc/./x/../hosts/", "/etc/hosts"),
            ("/../../etc", "/etc"),
            (r"/home/oma/a\b: *?|ä ", r"/home/oma/a\b: *?|ä "),
        ] {
            assert_eq!(check_path(p).as_deref(), Ok(want), "{p}");
        }
        let long = format!("/{}", "a".repeat(256));
        for p in ["", "a", "./a", "~/a", "~", r"C:\a", "file:///etc", "/a\0b", "/a\nb", "/a\u{85}", &long] {
            assert!(check_path(p).is_err(), "{p}");
        }
        assert!(check_path(&format!("/{}", "a/".repeat(2100))).is_err());
    }

    /// What is no plain file is not opened: that could wait for ever or do
    /// something.
    #[test]
    fn special_files() {
        let (_t, dir) = temp();
        let fifo = format!("{dir}/fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let _socket = std::os::unix::net::UnixListener::bind(format!("{dir}/socket")).unwrap();
        symlink("/dev/null", format!("{dir}/link")).unwrap();
        let start = std::time::Instant::now();
        for p in [&*fifo, &format!("{dir}/socket"), &format!("{dir}/link"), "/dev/null", "/dev/tty"] {
            if !std::path::Path::new(p).exists() {
                continue;
            }
            assert!(read(p).unwrap_err().contains("not a plain file"), "{p}");
            if p != format!("{dir}/link") || !is_root() {
                assert!(write_file(p, b"x").unwrap_err().contains("not a plain file"), "{p}");
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(fs::metadata("/dev/null").unwrap().file_type().is_char_device());
    }

    #[test]
    fn made_up_files() {
        let d = read("/proc/cpuinfo").unwrap();
        assert!(d.data.len() > 50 && d.size == d.data.len() as i64 && d.eof, "{}", d.size);
        let part = ReadFile { path: "/proc/cpuinfo".into(), offset: 5, max_bytes: 20, ..Default::default() };
        let part = read_file(&part).unwrap();
        assert!(part.data == d.data[5..25] && !part.eof);
        let past = ReadFile { path: "/proc/version".into(), offset: 1 << 20, ..Default::default() };
        assert!(read_file(&past).is_ok_and(|d| d.data.is_empty() && d.eof));
        assert_eq!(read("/sys/class/net/lo/operstate").unwrap().data, b"unknown\n");
        for p in ["/proc/kmsg", "/proc/1/environ", "/proc/self/environ", "/proc/self/mem", "/proc/sysrq-trigger"] {
            let missing = !std::path::Path::new(p).exists();
            assert!(missing || !is_root() || read(p).unwrap_err().contains("run_shell"), "{p}: {:?}", read(p));
        }
        for p in ["/proc/sys/kernel/hostname", "/sys/power/state", "/proc/newfile"] {
            if std::path::Path::new(p).exists() {
                assert!(write_file(p, b"x").unwrap_err().contains("no file on a disk"), "{p}");
            }
        }
    }

    #[test]
    fn secrets() {
        if std::path::Path::new("/etc/shadow").exists() && is_root() {
            let (_t, dir) = temp();
            symlink("/etc/shadow", format!("{dir}/x")).unwrap();
            for p in ["/etc/shadow", &format!("{dir}/x")] {
                assert!(read(p).unwrap_err().contains("secrets"), "{p}");
            }
        }
    }

    #[test]
    fn reading() {
        let (_t, dir) = temp();
        let path = format!("{dir}/big.bin");
        let content: Vec<u8> = (0..MAX_READ_BYTES as usize + 5000).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &content).unwrap();
        let part =
            |offset, max_bytes| read_file(&ReadFile { path: path.clone(), offset, max_bytes, ..Default::default() });
        let size = content.len() as i64;
        for (offset, max, n, eof) in [
            (0, 0, MAX_READ_BYTES, false),
            (0, i64::MAX, MAX_READ_BYTES, false),
            (MAX_READ_BYTES, 0, 5000, true),
            (10, 100, 100, false),
            (size, 0, 0, true),
            (i64::MAX, 0, 0, true),
        ] {
            let d = part(offset, max).unwrap();
            assert_eq!((d.data.len() as i64, d.eof, d.size, d.offset), (n, eof, size, offset));
            assert!(n == 0 || d.data == content[offset as usize..][..n as usize]);
        }
        assert_eq!(part(-1, 0).unwrap_err(), "offset must not be negative");
        assert_eq!(read(&dir).unwrap_err(), format!("{dir} is a folder; use list_dir"));
        assert_eq!(read(&format!("{dir}/no")).unwrap_err(), format!("{dir}/no does not exist"));
        symlink(&path, format!("{dir}/link")).unwrap();
        assert_eq!(read(&format!("{dir}/link")).unwrap().size, size);
        assert!(read(&format!("{path}/x")).is_err());
    }

    #[test]
    fn listing() {
        let (_t, dir) = temp();
        for f in ["b.txt", "A.txt", "c.TXT"] {
            fs::write(format!("{dir}/{f}"), f).unwrap();
        }
        fs::create_dir(format!("{dir}/Zed")).unwrap();
        symlink("/", format!("{dir}/link")).unwrap();
        let l = list_dir(&dir).unwrap();
        let got: Vec<_> = l.entries.iter().map(|e| (&*e.name, e.dir, e.size)).collect();
        assert_eq!(
            got,
            [("Zed", true, 0), ("A.txt", false, 5), ("b.txt", false, 5), ("c.TXT", false, 5), ("link", false, 1)]
        );
        assert_eq!(
            list_dir(&format!("{dir}/b.txt")).unwrap_err(),
            format!("{dir}/b.txt is not a folder; use read_file")
        );
        assert_eq!(list_dir(&format!("{dir}/no")).unwrap_err(), format!("{dir}/no does not exist"));
        assert!(!list_dir("/").unwrap().entries.is_empty() && !list_dir("/proc").unwrap().entries.is_empty());
    }

    fn names(dir: &str) -> Vec<String> {
        let mut n: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        n.sort();
        n
    }

    #[test]
    fn writing() {
        let (_t, dir) = temp();
        let path = format!("{dir}/a.txt");
        for data in ["hello", "bye", ""] {
            assert_eq!(
                write_file(&path, data.as_bytes()),
                Ok(Written { path: path.clone(), bytes: data.len() as i64 })
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
        }
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o644);
        // Its permissions stay, but it runs as nobody else.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o6750)).unwrap();
        write_file(&path, b"x").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o750);

        assert_eq!(write_file(&dir, b"x").unwrap_err(), format!("{dir} is a folder"));
        assert_eq!(write_file("/", b"x").unwrap_err(), "/ is a folder");
        let e = write_file(&format!("{dir}/missing/a.txt"), b"x").unwrap_err();
        assert!(e.contains("\"missing\"") && e.ends_with("does not exist; write_file does not create folders"), "{e}");
        assert!(write_file(&format!("{path}/a.txt"), b"x").unwrap_err().contains("not a folder"));
        assert_eq!(names(&dir), ["a.txt"], "a temp file was left");
    }

    #[test]
    fn writing_through_links() {
        let (_t, dir) = temp();
        fs::create_dir_all(format!("{dir}/real/sub")).unwrap();
        fs::write(format!("{dir}/real/file"), "old").unwrap();
        symlink("real", format!("{dir}/rel")).unwrap();
        symlink(format!("{dir}/real/sub"), format!("{dir}/abs")).unwrap();
        symlink("../rel/file", format!("{dir}/real/filelink")).unwrap();
        symlink("loop", format!("{dir}/loop")).unwrap();
        symlink("/", format!("{dir}/root")).unwrap();
        for (p, real) in
            [("rel/new", "real/new"), ("abs/../new2", "new2"), ("abs/x", "real/sub/x"), ("rel/filelink", "real/file")]
        {
            let p = check_path(&format!("{dir}/{p}")).unwrap();
            write_file(&p, b"new").unwrap();
            assert_eq!(fs::read(format!("{dir}/{real}")).unwrap(), b"new", "{p}");
        }
        // The link is still one.
        assert!(fs::symlink_metadata(format!("{dir}/real/filelink")).unwrap().is_symlink());
        assert!(write_file(&format!("{dir}/loop"), b"x").unwrap_err().contains("too many links"));
        assert!(write_file(&format!("{dir}/root"), b"x").unwrap_err().contains("is a folder"));
    }

    /// As root: other users' links are not followed, and their files stay
    /// theirs.
    #[test]
    fn other_users() {
        if !is_root() {
            return;
        }
        let (_t, dir) = temp();
        let user = |p: &str| std::os::unix::fs::lchown(p, Some(1234), Some(2345)).unwrap();
        let (home, safe) = (format!("{dir}/home"), format!("{dir}/safe"));
        for dir in [&home, &safe] {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(format!("{safe}/file"), "keep").unwrap();
        for (name, to) in [("dir", &safe), ("file", &format!("{safe}/file")), ("new", &format!("{safe}/new"))] {
            symlink(to, format!("{home}/{name}")).unwrap();
            user(&format!("{home}/{name}"));
        }
        user(&home);
        for p in ["dir/file", "dir/x", "file", "new"] {
            let e = write_file(&format!("{home}/{p}"), b"x").unwrap_err();
            assert!(e.contains("link made by a user"), "{e}");
        }
        assert!(names(&safe) == ["file"] && fs::read(format!("{safe}/file")).unwrap() == b"keep");

        let owner = |p: &str| fs::metadata(p).map(|m| (m.uid(), m.gid())).unwrap();
        let new = format!("{home}/notes.txt");
        write_file(&new, b"x").unwrap();
        assert_eq!(owner(&new), (1234, 2345));
        fs::write(format!("{safe}/file"), "x").unwrap();
        user(&format!("{safe}/file"));
        write_file(&format!("{safe}/file"), b"y").unwrap();
        assert_eq!(owner(&format!("{safe}/file")), (1234, 2345));
        fs::set_permissions(&home, fs::Permissions::from_mode(0o1777)).unwrap();
        write_file(&format!("{home}/other"), b"x").unwrap();
        assert_eq!(owner(&format!("{home}/other")), (0, 0));
    }
}
