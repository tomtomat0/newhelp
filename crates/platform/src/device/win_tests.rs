use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use windows_sys::Win32::Foundation::ERROR_INVALID_OWNER;
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorOwner, GetTokenInformation, TokenUser,
    ACCESS_ALLOWED_ACE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::super::store::tests::{test_state, Xor};
use super::super::*;
use super::*;
use crate::winutil::is_wine;

pub fn user_sid() -> String {
    // SAFETY: plain queries of our own token; buf is aligned and large enough
    // for the user's SID.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)).unwrap();
        let token = OwnedHandle::from_raw_handle(token);
        let (mut buf, mut n) = ([0u64; 32], 0);
        check(GetTokenInformation(token.as_raw_handle(), TokenUser, buf.as_mut_ptr().cast(), 256, &mut n)).unwrap();
        sid_to_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid).unwrap()
    }
}

/// The production access and the user running the tests, who can't set the
/// owner.
pub fn file_sddl_for_user() -> String {
    format!("{FILE_DACL}(A;;FA;;;{})", user_sid())
}

pub fn dir_sddl_for_user() -> String {
    format!("{DATA_DIR_DACL}(A;OICI;FA;;;{})", user_sid())
}

pub fn trust_user() -> Trusted {
    let user = user_sid();
    Arc::new(move |sid| sid == user || trusted_sid(sid))
}

fn test_store(tmp: &tempfile::TempDir) -> FileStore {
    FileStore {
        dir: tmp.path().join("NewHelp"),
        protect: Arc::new(Xor),
        sddl: file_sddl_for_user(),
        dir_sddl: dir_sddl_for_user(),
        trusted: trust_user(),
    }
}

fn test_lock(tmp: &tempfile::TempDir) -> FileLock {
    let s = test_store(tmp);
    FileLock { dir: s.dir, sddl: s.sddl, dir_sddl: s.dir_sddl, trusted: s.trusted }
}

/// Whether the access of `path` is protected and whom it names.
fn dacl(path: PathBuf) -> (bool, Vec<String>) {
    let path = wide(path).unwrap();
    // SAFETY: acl points into sd, and an allowing entry's SID starts at
    // SidStart.
    unsafe {
        let (mut acl, mut sd) = (null_mut(), null_mut());
        let info = DACL_SECURITY_INFORMATION;
        assert_eq!(
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                info,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd
            ),
            0
        );
        let (mut control, mut rev) = (0, 0);
        check(GetSecurityDescriptorControl(sd, &mut control, &mut rev)).unwrap();
        let sids = (0..(*acl).AceCount as u32).map(|i| {
            let mut ace = null_mut();
            check(GetAce(acl, i, &mut ace)).unwrap();
            sid_to_string((&raw mut (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast()).unwrap()
        });
        let r = (control & SE_DACL_PROTECTED != 0, sids.collect());
        LocalFree(sd);
        r
    }
}

fn system_and_admins() -> (bool, Vec<String>) {
    (true, vec![SID_SYSTEM.into(), SID_ADMINISTRATORS.into()])
}

#[test]
fn store_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    assert!(matches!(s.load(), Err(Error::NoState)));
    s.delete().unwrap(); // no folder
    let mut st = test_state();
    s.save(&st).unwrap();
    assert_eq!(s.load().unwrap(), st);
    assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 1, "temp files left");
    st.pairing = None;
    s.save(&st).unwrap();
    assert_eq!(s.load().unwrap(), st);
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
    assert!(j.save_json(r"..\x.json", &1).is_err());
    s.remove("summaries.json").unwrap();
    s.remove("summaries.json").unwrap();
    assert!(!s.dir.join("summaries.json").exists());
    // A folder in the file's place.
    fs::create_dir(s.dir.join("device.json")).unwrap();
    assert!(matches!(s.load(), Err(Error::Unsafe(_))));
    // A file with a second name.
    fs::write(s.dir.join("a"), "1").unwrap();
    if fs::hard_link(s.dir.join("a"), s.dir.join("b")).is_ok() {
        assert!(matches!(s.load_raw("a"), Err(Error::Unsafe(_))));
    }
}

#[test]
fn store_refuses_untrusted_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = test_store(&tmp);
    fs::create_dir(&s.dir).unwrap(); // someone else's folder
    s.trusted = Arc::new(|_| false);
    assert!(matches!(s.save(&test_state()), Err(Error::Unsafe(_))));
    assert_eq!(fs::read_dir(&s.dir).unwrap().count(), 0);
    assert!(matches!(s.load(), Err(Error::Unsafe(_))));
    let l = FileLock { trusted: s.trusted.clone(), ..test_lock(&tmp) };
    assert!(matches!(l.try_lock(), Err(Error::Unsafe(_))));
}

#[test]
fn store_refuses_junction() {
    let tmp = tempfile::tempdir().unwrap();
    let s = test_store(&tmp);
    let target = tmp.path().join("target");
    fs::create_dir(&target).unwrap();
    let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&s.dir).arg(&target).output();
    if !made.is_ok_and(|o| o.status.success()) || !fs::symlink_metadata(&s.dir).is_ok_and(|m| m.is_symlink()) {
        eprintln!("skipped: no junctions here");
        return;
    }
    assert!(matches!(s.save(&test_state()), Err(Error::Unsafe(_))));
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0, "written through the junction");
}

/// Files made with the production access name exactly SYSTEM and
/// Administrators.
#[test]
fn file_access() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = test_store(&tmp);
    s.sddl = FILE_DACL.into();
    s.save(&test_state()).unwrap();
    if is_wine() {
        return;
    }
    assert_eq!(dacl(s.dir.join("device.json")), system_and_admins());
    let l = FileLock { sddl: FILE_DACL.into(), ..test_lock(&tmp) };
    let held = l.try_lock().unwrap();
    assert!(held.is_some());
    assert_eq!(dacl(s.dir.join("session.lock")), system_and_admins());
}

#[test]
fn lock_is_exclusive() {
    let tmp = tempfile::tempdir().unwrap();
    let l = test_lock(&tmp);
    let held = l.try_lock().unwrap();
    assert!(held.is_some());
    assert!(l.try_lock().unwrap().is_none());
    drop(held);
    assert!(l.try_lock().unwrap().is_some());
}

/// The production SDDLs name Administrators as the owner, the DACLs none.
#[test]
fn sddl_owner() {
    let owner = |sddl: &str| {
        let sd = SecurityDescriptor::parse(sddl).unwrap();
        let (mut owner, mut defaulted) = (null_mut(), 0);
        // SAFETY: owner points into sd.
        unsafe {
            check(GetSecurityDescriptorOwner(sd.as_ptr(), &mut owner, &mut defaulted)).unwrap();
            (!owner.is_null()).then(|| sid_to_string(owner).unwrap())
        }
    };
    for sddl in [OWNER_SDDL, DATA_DIR_SDDL, FILE_SDDL] {
        assert_eq!(owner(sddl).as_deref(), Some(SID_ADMINISTRATORS), "{sddl}");
    }
    for dacl in [DATA_DIR_DACL, FILE_DACL] {
        assert_eq!(owner(dacl), None);
    }
}

/// What is made with the production SDDLs belongs to Administrators, not to
/// whoever made it. A token that may not set that owner skips this.
#[test]
fn owner_is_set() {
    let tmp = tempfile::tempdir().unwrap();
    let admins = |sid: &str| sid == SID_ADMINISTRATORS;
    if is_wine() {
        return;
    }
    let dir = match open_trusted_dir(&tmp.path().join("NewHelp"), DATA_DIR_SDDL, true, &trusted_sid) {
        Err(Error::Io(e)) if e.raw_os_error() == Some(ERROR_INVALID_OWNER as i32) => {
            return eprintln!("skipped: not elevated")
        }
        d => d.unwrap(),
    };
    assert!(owner_trusted(&dir, &admins));
    let sd = SecurityDescriptor::parse(FILE_SDDL).unwrap();
    let access = FILE_WRITE_DATA | READ_CONTROL;
    let f = open_rel(&dir, "f", access, 0, FILE_CREATE, FILE_NON_DIRECTORY_FILE, Some(&sd)).unwrap();
    assert!(owner_trusted(&f, &admins));
}

#[test]
fn dpapi_round_trip() {
    let secret = b"seed seed seed seed seed seed 12";
    for p in [machine_dpapi(), user_dpapi()] {
        let blob = p.protect(secret).unwrap();
        assert!(!blob.windows(secret.len()).any(|w| w == secret));
        assert_eq!(p.unprotect(&blob).unwrap(), secret);
        assert!(p.unprotect(&blob[..blob.len() - 3]).is_err());
        assert!(p.protect(b"").is_err() && p.unprotect(b"").is_err());
    }
}
