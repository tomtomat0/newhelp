use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::process::Command;
use std::sync::Arc;

use super::super::store::tests::{test_state, Xor};
use super::super::*;
use super::*;

/// Root and the user running the tests.
pub fn trust_user() -> Trusted {
    let me = rustix::process::geteuid().as_raw().to_string();
    Arc::new(move |uid| uid == me || trusted_sid(uid))
}

fn test_store(tmp: &tempfile::TempDir) -> FileStore {
    FileStore { dir: tmp.path().join("newhelp"), protect: Arc::new(Xor), trusted: trust_user(), ..FileStore::new() }
}

fn test_lock(tmp: &tempfile::TempDir) -> FileLock {
    let s = test_store(tmp);
    FileLock { dir: s.dir, trusted: s.trusted, ..FileLock::new() }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[track_caller]
fn is_unsafe<T>(r: Result<T>) {
    assert!(matches!(r, Err(Error::Unsafe(_))), "{:?}", r.err());
}

#[test]
fn store_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    assert!(matches!(s.load(), Err(Error::NoState)));
    s.delete().unwrap(); // no folder
    assert!(!s.dir.exists());
    let mut st = test_state();
    s.save(&st).unwrap();
    assert_eq!(s.load().unwrap(), st);
    assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 1, "temp files left");
    st.pairing = None;
    s.save(&st).unwrap();
    assert_eq!(s.load().unwrap(), st);
    assert_eq!((mode(&s.dir), mode(&s.dir.join("device.json"))), (0o755, 0o600));
    s.delete().unwrap();
    s.delete().unwrap();
    assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 0);
    assert!(matches!(s.load(), Err(Error::NoState)));
}

#[test]
fn store_other_files() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    let j: &dyn JsonStore = &s;
    assert!(matches!(j.load_json::<Vec<String>>("summaries.json"), Err(Error::NoState)));
    j.save_json("summaries.json", &["x", "y"]).unwrap();
    assert_eq!(j.load_json::<Vec<String>>("summaries.json").unwrap(), ["x", "y"]);
    assert!(matches!(j.load_json::<u32>("summaries.json"), Err(Error::Invalid(_))));
    assert!(j.save_json("../x.json", &1).is_err());
    fs::write(s.dir.join("large"), vec![b' '; MAX_FILE_SIZE as usize + 1]).unwrap();
    chmod(&s.dir.join("large"), 0o600);
    assert!(matches!(s.load_raw("large"), Err(Error::Invalid(_))));
    s.remove("summaries.json").unwrap();
    s.remove("summaries.json").unwrap();
    assert!(!s.dir.join("summaries.json").exists());
}

/// Whatever is not a plain file of a trusted owner is refused, and a link is
/// never followed, neither to read nor to write.
#[test]
fn store_refuses_planted_files() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    s.save(&test_state()).unwrap();
    let (f, secret) = (s.dir.join("device.json"), tmp.path().join("secret"));
    fs::write(&secret, "{}").unwrap();
    chmod(&secret, 0o600);

    chmod(&f, 0o620);
    is_unsafe(s.load());
    chmod(&f, 0o600);
    fs::hard_link(&f, s.dir.join("second")).unwrap();
    is_unsafe(s.load());

    fs::remove_file(&f).unwrap();
    symlink(&secret, &f).unwrap();
    is_unsafe(s.load());
    s.save(&test_state()).unwrap();
    assert_eq!(fs::read(&secret).unwrap(), b"{}", "written through the link");
    s.load().unwrap();

    fs::remove_file(&f).unwrap();
    fs::create_dir(&f).unwrap();
    is_unsafe(s.load());
    assert!(s.save(&test_state()).is_err());
    fs::remove_dir(&f).unwrap();
    // Nobody ever writes into this pipe.
    assert!(Command::new("mkfifo").arg(&f).status().unwrap().success());
    is_unsafe(s.load());

    symlink(&secret, s.dir.join("session.lock")).unwrap();
    is_unsafe(test_lock(&tmp).try_lock().map(drop));
}

#[test]
fn store_refuses_planted_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    let refused = |s: &FileStore| {
        is_unsafe(s.save(&test_state()));
        is_unsafe(s.load());
        is_unsafe(FileLock { trusted: s.trusted.clone(), ..test_lock(&tmp) }.try_lock().map(drop));
    };
    // A link.
    let target = tmp.path().join("target");
    fs::create_dir(&target).unwrap();
    symlink(&target, &s.dir).unwrap();
    refused(&s);
    fs::remove_file(&s.dir).unwrap();
    // One that others may write to.
    fs::create_dir(&s.dir).unwrap();
    for bad in [0o775, 0o757, 0o1777] {
        chmod(&s.dir, bad);
        refused(&s);
    }
    // Someone else's.
    chmod(&s.dir, 0o755);
    refused(&FileStore { trusted: Arc::new(|_| false), ..s.clone() });
    for d in [&target, &s.dir] {
        assert_eq!(fs::read_dir(d).unwrap().count(), 0);
    }
    // One made under a strict umask is opened up: the helpee may read the log.
    chmod(&s.dir, 0o700);
    s.save(&test_state()).unwrap();
    assert_eq!(mode(&s.dir), 0o755);
}

#[test]
fn lock_is_exclusive() {
    let tmp = tempfile::tempdir().unwrap();
    let l = test_lock(&tmp);
    let held = l.try_lock().unwrap();
    assert!(held.is_some());
    assert_eq!(mode(&l.dir.join("session.lock")), 0o600);
    assert!(l.try_lock().unwrap().is_none());
    // flock(1) is another process.
    let other = || Command::new("flock").args(["-n", "-x"]).arg(l.dir.join("session.lock")).arg("true").status();
    assert!(!other().unwrap().success());
    drop(held);
    assert!(other().unwrap().success());
    let held = l.try_lock().unwrap();
    assert!(held.is_some());
    // Uninstalled and set up again: a new file, a new lock.
    test_store(&tmp).remove("session.lock").unwrap();
    let new = l.try_lock().unwrap();
    assert!(new.is_some() && l.try_lock().unwrap().is_none());
    drop(held);
    assert!(l.try_lock().unwrap().is_none());
}

/// Nothing hides the secret here, so what is wrong must not look right either.
#[test]
fn protectors() {
    for p in [machine_dpapi(), user_dpapi()] {
        assert_eq!(p.unprotect(&p.protect(b"seed").unwrap()).unwrap(), b"seed");
        assert!(p.protect(b"").is_err() && p.unprotect(b"").is_err());
        let st = test_state();
        assert_eq!(decode_state(&encode_state(&st, &*p).unwrap(), &*p).unwrap(), st);
    }
}
