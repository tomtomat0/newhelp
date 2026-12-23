use super::*;
use std::path::PathBuf;

fn call(args: &[&str]) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[track_caller]
fn ok(args: &[&str]) -> String {
    let (code, out, err) = call(args);
    assert_eq!(code, 0, "nhsign {args:?}: {err}");
    out
}

#[track_caller]
fn fails(args: &[&str]) -> String {
    let (code, _, err) = call(args);
    assert_eq!(code, 1, "nhsign {args:?}");
    err
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> String {
        self.0.path().join(name).to_str().unwrap().into()
    }
    fn write(&self, name: &str, content: &str) -> String {
        fs::write(self.path(name), content).unwrap();
        self.path(name)
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }
    /// A new key in the folder `name`: the key file and the public key.
    fn keygen(&self, name: &str) -> (String, String) {
        ok(&["keygen", "--out", &self.path(name)]);
        (self.path(&format!("{name}/release.key")), self.read(&format!("{name}/release.pub")).trim().into())
    }
}

#[test]
fn keygen_refuses_to_overwrite() {
    let d = Dir::new();
    let dir = d.path("a/keys");
    let out = ok(&["keygen", "-out", &dir]);
    let (key, public) = (d.read("a/keys/release.key"), d.read("a/keys/release.pub"));
    assert!(key.ends_with('\n') && key.len() == 45 && public.len() == 45);
    assert!(out.contains(public.trim()) && !out.contains(key.trim()));
    assert!(fails(&["keygen", "--out", &dir]).contains("already exists"));
    assert_eq!(d.read("a/keys/release.key"), key);
    let p = PathBuf::from(d.path("a/keys/release.key"));
    assert_eq!(key_file::write(&p, b"x").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(p).unwrap().permissions()) & 0o777, 0o600);
}

#[test]
fn sign_and_verify() {
    let d = Dir::new();
    let (key, public) = d.keygen("keys");
    let exe = d.write("helper.exe", "pretend helper");
    let man = d.path("manifest.json");
    let sign = |key: &str, version: &str, url: &str| {
        let args = ["sign", "--key", key, "--exe", &exe, "--version", version, "--url", url, "--out", &man];
        call(&args)
    };
    ok(&["sign", "--key", &key, "--exe", &exe, "--version=1.4.0", "--out", &man]);
    let m = manifest::verify(&fs::read(&man).unwrap(), &manifest::parse_public_key(&public).unwrap(), HELPER).unwrap();
    assert_eq!((m.version.as_str(), m.size, m.url.as_str()), ("1.4.0", 14, "/v1/update/helper.exe"));
    let verify = ["verify", "--pub", &public, "--manifest", &man, "--exe", &exe];
    assert!(ok(&verify[..5]).starts_with("OK: helper-windows-amd64 version 1.4.0, 14 bytes"));
    ok(&verify);
    for changed in ["pretend HELPER", "longer pretend helper"] {
        d.write("helper.exe", changed);
        fails(&verify);
    }

    let (_, other) = d.keygen("other");
    fails(&["verify", "--pub", &other, "--manifest", &man]);
    let before = d.read("manifest.json");
    assert_eq!(sign(&key, "1.4", "/v1/update/helper.exe").0, 1);
    assert_eq!(sign(&key, "1.4.0", "http://x/y").0, 1);
    assert_eq!(d.read("manifest.json"), before);
    // A key file edited on Windows still works; a bad one is not echoed.
    let crlf = d.write("crlf.key", &format!("{}\r\n", d.read("keys/release.key").trim()));
    assert_eq!(sign(&crlf, "1.4.1", "/v1/update/helper-1.4.1.exe").0, 0);
    ok(&verify);
    let bad = d.write("bad.key", "secret-looking-text\n");
    let (code, _, err) = sign(&bad, "1.4.0", "/v1/update/helper.exe");
    assert!(code == 1 && err.contains("not a release key file") && !err.contains("secret-looking"));
}

/// The Linux programs have products of their own, which nothing else is taken
/// for.
#[test]
fn linux_products() {
    let d = Dir::new();
    let (key, public) = d.keygen("keys");
    let (exe, man) = (d.write("program", "pretend program"), d.path("m.json"));
    let args = ["sign", "--key", &key, "--exe", &exe, "--version", "1.4.0", "--out", &man];
    let sign = |more: &[&str]| call(&[&args, more].concat());
    let verify = |product: &str| call(&["verify", "--pub", &public, "--manifest", &man, "--product", product]);
    assert_eq!(sign(&["--product", "helper-linux"]).0, 0);
    let (code, out, _) = verify("helper-linux");
    assert!(code == 0 && out.starts_with("OK: helper-linux-amd64 version 1.4.0"), "{out}");
    assert!(out.contains("url /v1/update/helper-linux-amd64"), "{out}");
    for other in ["helper", "supporter", "supporter-linux"] {
        assert_eq!(verify(other).0, 1, "{other}");
    }
    let url = "https://example.com/supporter-linux-amd64";
    assert_eq!(sign(&["--product", "supporter-linux", "--url", url]).0, 0);
    assert!(verify("supporter-linux").1.starts_with("OK: supporter-linux-amd64 "));
    assert_eq!((verify("supporter").0, verify("helper-linux").0), (1, 1));
    let (code, _, err) = sign(&["--product", "supporter-linux"]);
    assert!(code == 1 && err.contains("needs --url"), "{err}");
}

/// The release workflow's way: the secret key only ever goes through stdout
/// and an environment variable.
#[test]
fn key_from_env() {
    let d = Dir::new();
    let pub_file = d.path("release.pub");
    let seed = ok(&["keygen", "--pub", &pub_file]);
    assert_eq!(fs::read_dir(d.0.path()).unwrap().count(), 1);
    let (public, exe, man) = (d.read("release.pub"), d.write("x.exe", "MZ program"), d.path("m.json"));
    env::set_var("NHSIGN_TEST_SEED", &seed);
    let args = [
        "sign",
        "--key-env",
        "NHSIGN_TEST_SEED",
        "--product",
        "supporter",
        "--exe",
        &exe,
        "--version",
        "1.2.3",
        "--url",
        "https://example.com/x.exe",
        "--out",
        &man,
    ];
    assert!(!ok(&args).contains(seed.trim()));
    ok(&["verify", "--pub", public.trim(), "--product", "supporter", "--manifest", &man, "--exe", &exe]);
    fails(&["verify", "--pub", public.trim(), "--product", "helper", "--manifest", &man]);
    env::set_var("NHSIGN_TEST_SEED", "not a secret key");
    assert!(!fails(&args).contains("not a secret key"));
}

#[test]
fn usage() {
    assert_eq!(call(&[]).0, 2);
    assert_eq!(call(&["frobnicate"]).0, 2);
    let (code, _, err) = call(&["sign", "-h"]);
    assert!(code == 2 && err.contains("-key-env string"));
    for args in [
        &["keygen"][..],
        &["keygen", "--pub", "x", "--out", "y"],
        &["keygen", "--out", "y", "z"],
        &["sign", "--key", "x"],
        &["verify", "--pub", "x"],
        &["sign", "--nope"],
    ] {
        fails(args);
    }
    let all = ["--exe", "x", "--version", "1.0.0", "--out", "y"];
    fails(&[&["sign"], &all[..]].concat());
    fails(&[&["sign", "--key", "a", "--key-env", "b"], &all[..]].concat());
    assert!(fails(&["verify", "--pub", "x", "--manifest", "y", "--product", "z"]).contains("--product must be"));
}

/// release.key has one access entry, for the current user, and does not
/// inherit any.
#[cfg(windows)]
#[test]
fn key_file_access() {
    use nh_platform::winutil::{from_wide_ptr, wide};
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
                SE_FILE_OBJECT,
            },
            DACL_SECURITY_INFORMATION,
        },
    };
    let d = Dir::new();
    let path = wide(d.keygen("k").0).unwrap();
    let (mut sd, mut text) = (null_mut(), null_mut());
    // SAFETY: path is NUL-terminated, the others are places for results, freed below.
    let sddl = unsafe {
        assert_eq!(
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut sd
            ),
            0
        );
        assert_ne!(
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                null_mut()
            ),
            0
        );
        let s = from_wide_ptr(text).to_string_lossy().into_owned();
        LocalFree(text.cast());
        LocalFree(sd);
        s
    };
    let sid = key_file::user_sid().unwrap();
    if is_wine() {
        // It keeps Unix permissions instead: nobody else but SYSTEM.
        return assert!(
            sddl.matches('(').count() == 2 && sddl.contains(";;;SY)") && sddl.contains(&sid),
            "{sddl}, not for {sid}"
        );
    }
    // Well-known accounts, also this PC's Administrator (…-500), are shown with
    // an alias, not with their SID.
    assert!(sddl.starts_with("D:P") && sddl.matches('(').count() == 1, "{sddl}");
    assert!(
        sddl.contains("(A;;FA;;;") && (sddl.contains(&sid) || !sid.starts_with("S-1-5-21") || sid.ends_with("-500")),
        "{sddl}, not for {sid}"
    );
}

#[cfg(windows)]
fn is_wine() -> bool {
    use windows_sys::{
        s,
        Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress},
    };
    // SAFETY: both names are NUL-terminated, and ntdll.dll is always loaded.
    unsafe { GetProcAddress(GetModuleHandleA(s!("ntdll.dll")), s!("wine_get_version")).is_some() }
}
