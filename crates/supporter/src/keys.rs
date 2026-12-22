//! The supporter's long-term signing key: its file, and moving it to another
//! PC in an encrypted export together with the paired PCs.

use crate::{
    config::{write_atomic, Files},
    devices::{Device, DeviceList},
    error::{Error, Result},
};
use chacha20poly1305::{
    aead::{Aead, Payload},
    ChaCha20Poly1305, KeyInit,
};
use ed25519_dalek::{SigningKey, VerifyingKey};
use nh_core::gojson;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// The fewest characters an export passphrase may have.
pub const MIN_PASSPHRASE: usize = 10;

/// Parameters of the export's key derivation (scrypt). The file states them;
/// only these are accepted when reading it.
const LOG_N: u8 = 15;
const R: u32 = 8;
const P: u32 = 1;
const EXPORT_AD: &[u8] = b"nh-supporter-export-v1";

/// The supporter's signing key, made and saved the first time. On Windows the
/// file holds the key's seed wrapped with DPAPI for the current user.
pub fn load_or_create(files: &Files) -> Result<SigningKey> {
    if let Some(key) = load(files)? {
        return Ok(key);
    }
    let mut seed = [0; 32];
    rand::rng().fill_bytes(&mut seed);
    if !write(files, &seed, false)? {
        // Someone made it meanwhile.
        return load(files)?.ok_or_else(|| Error::Other(format!("{} disappeared", files.key().display())));
    }
    Ok(SigningKey::from_bytes(&seed))
}

/// The key in the key file, `None` if there is no file.
fn load(files: &Files) -> Result<Option<SigningKey>> {
    let path = files.key();
    let err = |e: String| Error::other(format_args!("read {}", path.display()), e);
    let b = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(err(e.to_string())),
    };
    let seed = protect::unprotect(&b).map_err(|e| err(e.to_string()))?;
    let seed: [u8; 32] = seed.as_slice().try_into().map_err(|_| err("the key has the wrong size".into()))?;
    Ok(Some(SigningKey::from_bytes(&seed)))
}

/// Saves the seed. Without `replace` an existing file is kept (`false`).
fn write(files: &Files, seed: &[u8; 32], replace: bool) -> Result<bool> {
    let b = protect::protect(seed).map_err(|e| Error::other("protect the supporter key", e))?;
    write_atomic(&files.key(), &b, replace)
}

/// The first 16 hex characters of the SHA-256 of the public key, in groups
/// of four: "ab12 cd34 ef56 7890".
pub fn fingerprint(key: &VerifyingKey) -> String {
    let h = hex::encode(&Sha256::digest(key.as_bytes())[..8]);
    format!("{} {} {} {}", &h[..4], &h[4..8], &h[8..12], &h[12..])
}

#[derive(Serialize, Deserialize)]
struct ExportFile {
    v: u32,
    kdf: String,
    n: u64,
    r: u32,
    p: u32,
    #[serde(with = "gojson::b64")]
    salt: Vec<u8>,
    #[serde(with = "gojson::b64")]
    nonce: Vec<u8>,
    #[serde(rename = "box", with = "gojson::b64")]
    sealed: Vec<u8>,
}

/// What is inside the box.
#[derive(Serialize, Deserialize)]
struct Bundle {
    #[serde(with = "gojson::b64")]
    seed: Vec<u8>,
    #[serde(default, deserialize_with = "gojson::null_default")]
    devices: Vec<Device>,
}

fn export_cipher(pass: &[u8], salt: &[u8]) -> ChaCha20Poly1305 {
    let params = scrypt::Params::new(LOG_N, R, P, 32).expect("valid parameters");
    let mut key = [0; 32];
    scrypt::scrypt(pass, salt, &params, &mut key).expect("a valid output length");
    ChaCha20Poly1305::new(&key.into())
}

/// The key and the paired devices, encrypted with the passphrase (scrypt,
/// then ChaCha20-Poly1305), as the contents of an export file.
pub fn export(files: &Files, pass: &[u8]) -> Result<Vec<u8>> {
    if String::from_utf8_lossy(pass).chars().count() < MIN_PASSPHRASE {
        return Err(Error::Other(format!("the passphrase needs at least {MIN_PASSPHRASE} characters")));
    }
    let key = load(files)?.ok_or_else(|| Error::Other("there is no supporter key to export yet".into()))?;
    let bundle = Bundle { seed: key.to_bytes().to_vec(), devices: DeviceList::new(files).list()? };
    let plain = serde_json::to_vec(&bundle).map_err(|e| Error::Other(e.to_string()))?;
    let (mut salt, mut nonce) = ([0; 16], [0; 12]);
    rand::rng().fill_bytes(&mut salt);
    rand::rng().fill_bytes(&mut nonce);
    let sealed = export_cipher(pass, &salt)
        .encrypt(&nonce.into(), Payload { msg: &plain, aad: EXPORT_AD })
        .map_err(|_| Error::Other("encryption failed".into()))?;
    let file = ExportFile {
        v: 1,
        kdf: "scrypt".into(),
        n: 1 << LOG_N,
        r: R,
        p: P,
        salt: salt.into(),
        nonce: nonce.into(),
        sealed,
    };
    let mut b = serde_json::to_vec(&file).map_err(|e| Error::Other(e.to_string()))?;
    b.push(b'\n');
    Ok(b)
}

/// Reads an export and makes its key and devices this supporter's. A
/// different key already here is [`Error::KeyExists`] unless `force` is set,
/// which replaces the key and the devices. The same key is kept and the
/// devices are added to the ones here.
pub fn import(files: &Files, export: &[u8], pass: &[u8], force: bool) -> Result<()> {
    let bad = |e: serde_json::Error| Error::other("not a supporter key file", e);
    let f: ExportFile = serde_json::from_slice(export).map_err(bad)?;
    if (f.v, f.kdf.as_str(), f.n, f.r, f.p) != (1, "scrypt", 1 << LOG_N, R, P) {
        return Err(Error::Other("not a supporter key file (unknown format)".into()));
    }
    let nonce: [u8; 12] =
        f.nonce.as_slice().try_into().map_err(|_| Error::Other("not a supporter key file (damaged)".into()))?;
    let plain = export_cipher(pass, &f.salt)
        .decrypt(&nonce.into(), Payload { msg: &f.sealed, aad: EXPORT_AD })
        .map_err(|_| Error::WrongPassphrase)?;
    let bundle: Bundle = serde_json::from_slice(&plain).map_err(bad)?;
    let seed: [u8; 32] =
        bundle.seed.as_slice().try_into().map_err(|_| Error::Other("not a supporter key file (bad key)".into()))?;
    let have = match load(files) {
        Ok(k) => k,
        // Unreadable: not overwritten unasked.
        Err(e) if !force => return Err(e),
        Err(_) => None,
    };
    let same = have.as_ref().is_some_and(|k| k.to_bytes() == seed);
    if have.is_some() && !same && !force {
        return Err(Error::KeyExists);
    }
    if !same {
        write(files, &seed, true)?;
    }
    DeviceList::new(files).merge(bundle.devices, !same)
}

/// Makes a name the supporter gave a PC fit to show and store: control and
/// format characters (such as the bidirectional overrides) are dropped,
/// spaces are trimmed and it is cut to 40 characters. A name with nothing
/// left is an error.
pub fn clean_pc_name(s: &str) -> Result<String> {
    use unicode_properties::GeneralCategory as C;
    let graphic = |c: &char| {
        *c != char::REPLACEMENT_CHARACTER
            && match c.general_category_group() {
                GeneralCategoryGroup::Other => false,
                GeneralCategoryGroup::Separator => c.general_category() == C::SpaceSeparator,
                _ => true,
            }
    };
    let s: String = s.chars().filter(graphic).collect();
    let s: String = s.trim().chars().take(40).collect();
    match s.trim() {
        "" => Err(Error::Other("the PC name is empty".into())),
        s => Ok(s.into()),
    }
}

/// Wraps the key's seed with DPAPI for the current user, so the file is of no
/// use to another account or another PC.
#[cfg(windows)]
mod protect {
    use std::{io, ptr::null};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr().cast_mut() }
    }

    fn take(ok: i32, out: CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if out.pbData.is_null() {
            return Ok(vec![]);
        }
        // SAFETY: on success the system allocated cbData bytes at pbData with LocalAlloc.
        unsafe {
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData.cast());
            Ok(v)
        }
    }

    pub fn protect(b: &[u8]) -> io::Result<Vec<u8>> {
        let (input, mut out) = (blob(b), blob(&[]));
        out.pbData = std::ptr::null_mut();
        // SAFETY: input points to b for the whole call and is only read; out is written.
        let ok =
            unsafe { CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        take(ok, out)
    }

    pub fn unprotect(b: &[u8]) -> io::Result<Vec<u8>> {
        if b.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the file is empty"));
        }
        let (input, mut out) = (blob(b), blob(&[]));
        out.pbData = std::ptr::null_mut();
        // SAFETY: input points to b for the whole call and is only read; out is written.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        take(ok, out)
    }
}

/// Off Windows there is no DPAPI: the seed is kept as it is, in a file only
/// the current user can read (0600, in a 0700 folder).
#[cfg(not(windows))]
mod protect {
    use std::io;
    pub fn protect(b: &[u8]) -> io::Result<Vec<u8>> {
        Ok(b.to_vec())
    }
    pub fn unprotect(b: &[u8]) -> io::Result<Vec<u8>> {
        Ok(b.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::device;

    const PASS: &[u8] = b"correct horse battery";

    fn pc() -> (tempfile::TempDir, Files) {
        let t = tempfile::tempdir().unwrap();
        let f = Files::in_dir(t.path().join("nh"));
        (t, f)
    }

    #[test]
    fn key_is_created_once_and_protected() {
        let (_t, f) = pc();
        let k = load_or_create(&f).unwrap();
        assert_eq!(load_or_create(&f).unwrap().to_bytes(), k.to_bytes());
        let raw = std::fs::read(f.key()).unwrap();
        assert_eq!(raw.windows(32).any(|w| w == k.to_bytes()), !cfg!(windows));
        std::fs::write(f.key(), b"short").unwrap();
        assert!(load_or_create(&f).is_err(), "a damaged key must not be replaced");
    }

    #[test]
    fn fingerprints() {
        let k = SigningKey::from_bytes(&[2; 32]).verifying_key();
        let sum = hex::encode(Sha256::digest(k.as_bytes()));
        assert_eq!(fingerprint(&k).replace(' ', ""), sum[..16]);
        assert_eq!(fingerprint(&k).split(' ').map(str::len).collect::<Vec<_>>(), [4; 4]);
    }

    #[test]
    fn export_and_import() {
        let (_t, a) = pc();
        assert!(export(&a, PASS).is_err(), "exported without a key");
        let key = load_or_create(&a).unwrap();
        let l = DeviceList::new(&a);
        l.put(device("aa", "Mum")).unwrap();
        l.put(device("bb", "Office")).unwrap();
        assert!(export(&a, b"123456789").is_err());
        let file = export(&a, PASS).unwrap();
        assert!(!String::from_utf8_lossy(&file).contains("Mum"));

        let (_t, b) = pc();
        assert!(matches!(import(&b, &file, b"wrong horse battery!", false), Err(Error::WrongPassphrase)));
        assert!(load(&b).unwrap().is_none());
        assert!(import(&b, b"{}", PASS, false).is_err());
        let weak = String::from_utf8(file.clone()).unwrap().replace("\"n\":32768", "\"n\":2");
        assert!(import(&b, weak.as_bytes(), PASS, false).unwrap_err().to_string().contains("unknown format"));
        import(&b, &file, PASS, false).unwrap();
        import(&b, &file, PASS, false).unwrap(); // adds nothing twice
        assert_eq!(load(&b).unwrap().unwrap().to_bytes(), key.to_bytes());
        assert_eq!(DeviceList::new(&b).list().unwrap(), l.list().unwrap());

        // A different key is here.
        let (_t, c) = pc();
        let other = load_or_create(&c).unwrap();
        DeviceList::new(&c).put(device("cc", "Other")).unwrap();
        assert!(matches!(import(&c, &file, PASS, false), Err(Error::KeyExists)));
        assert_eq!(load(&c).unwrap().unwrap().to_bytes(), other.to_bytes());
        import(&c, &file, PASS, true).unwrap();
        assert_eq!(load(&c).unwrap().unwrap().to_bytes(), key.to_bytes());
        assert_eq!(DeviceList::new(&c).list().unwrap(), l.list().unwrap());

        // The devices are never left out silently.
        std::fs::write(a.devices(), "{nope").unwrap();
        assert!(export(&a, PASS).is_err());
    }

    /// A file written by the first version of NewHelp.
    #[test]
    fn imports_an_old_export() {
        let (_t, f) = pc();
        import(&f, include_bytes!("../tests/export-v1.json"), b"passphrase for the test", false).unwrap();
        assert_eq!(load(&f).unwrap().unwrap().to_bytes(), [7; 32]);
        let l = DeviceList::new(&f).list().unwrap();
        assert_eq!((l.len(), l[0].name.as_str(), l[0].public_key.len()), (1, "Müller office", 32));
    }

    #[test]
    fn pc_names() {
        assert_eq!(clean_pc_name("  Müller office\x1b\u{202e} ").unwrap(), "Müller office");
        assert_eq!(clean_pc_name(&"ä".repeat(50)).unwrap().chars().count(), 40);
        assert_eq!(clean_pc_name("a\u{200b}\u{2028}\u{a0}b\u{e000}\u{fffd}😀").unwrap(), "a\u{a0}b😀");
        for bad in ["", "\0", "   ", "\u{202e}"] {
            assert!(clean_pc_name(bad).is_err(), "{bad:?}");
        }
    }
}
