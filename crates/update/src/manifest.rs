//! The format of manifest.json, which GitHub releases have, the relay serves
//! and nhsign writes, with its signing and verification:
//!
//! ```text
//! manifest.json = {"payload":"<base64 std of P>","sig":"<base64 std of Ed25519(releaseKey, "nh-update-v1\n" || P)>"}
//! P (UTF-8 JSON, the exact signed bytes) =
//!   {"product":"helper-windows-amd64","version":"1.4.0","sha256":"<64 lowercase hex>","size":<bytes>,"url":"/v1/update/helper.exe"}
//! ```
//!
//! The signature covers the exact bytes P, which travel base64-encoded, so no
//! JSON canonicalisation is ever needed. [`verify`] checks the signature
//! before it parses P, and then these rules: product is the wanted one;
//! version is accepted by [`version::parse`]; sha256 is 64 lowercase hex
//! digits; size is 1 to [`MAX_SIZE`]; url is "/v1/update/" and a file name of
//! [A-Za-z0-9._-] (no ".." and not "."), or an https:// URL. The whole
//! manifest is at most [`MAX_MANIFEST`] bytes. Unknown extra fields in P are
//! ignored.

use crate::UpdateError;
use anyhow::{anyhow, bail, ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use nh_core::version;
use serde::{Deserialize, Serialize};

/// The helper for Windows.
pub const HELPER: &str = "helper-windows-amd64";
/// The supporter program for Windows.
pub const SUPPORTER: &str = "supporter-windows-amd64";
/// The helper for Linux.
pub const HELPER_LINUX: &str = "helper-linux-amd64";
/// The supporter program for Linux.
pub const SUPPORTER_LINUX: &str = "supporter-linux-amd64";
/// The only product the helper this was built into installs updates for.
pub const HELPER_HERE: &str = if cfg!(windows) { HELPER } else { HELPER_LINUX };
/// The only product the supporter program this was built into installs.
pub const SUPPORTER_HERE: &str = if cfg!(windows) { SUPPORTER } else { SUPPORTER_LINUX };
/// Put in front of the payload before it is signed, so the key signs nothing
/// else by accident.
const SIG_CONTEXT: &[u8] = b"nh-update-v1\n";
/// The largest update file, in bytes.
pub const MAX_SIZE: u64 = 32 << 20;
/// The largest manifest.json, in bytes.
pub const MAX_MANIFEST: usize = 64 << 10;

pub(crate) const URL_PREFIX: &str = "/v1/update/";

/// Says which file is the current version of a product.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub product: String,
    pub version: String,
    /// 64 lowercase hex digits of the file.
    pub sha256: String,
    /// In bytes.
    pub size: u64,
    /// "/v1/update/NAME" on the relay, or https://…
    pub url: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Envelope {
    payload: String,
    sig: String,
}

/// manifest.json for `m`, signed with `key`. Refuses a manifest [`verify`]
/// would refuse.
pub fn sign(m: &Manifest, key: &SigningKey) -> anyhow::Result<Vec<u8>> {
    m.check()?;
    Ok(seal(&serde_json::to_vec(m)?, key))
}

/// Signs the exact payload `p` and wraps it.
pub(crate) fn seal(p: &[u8], key: &SigningKey) -> Vec<u8> {
    let sig = key.sign(&[SIG_CONTEXT, p].concat()).to_bytes();
    let env = Envelope { payload: STANDARD.encode(p), sig: STANDARD.encode(sig) };
    serde_json::to_vec(&env).expect("two plain strings")
}

/// Checks that `b` is a manifest for `product` signed by `key` that follows
/// the rules above, and returns it. Nothing in the payload is parsed before
/// its signature is valid.
pub fn verify(b: &[u8], key: &VerifyingKey, product: &str) -> Result<Manifest, UpdateError> {
    if b.len() > MAX_MANIFEST {
        return Err(too_large().into());
    }
    let env: Envelope = serde_json::from_slice(b).context("update: manifest is not valid")?;
    let bad = |_| UpdateError::BadSignature;
    let p = STANDARD.decode(env.payload).map_err(bad)?;
    let sig = STANDARD.decode(env.sig).map_err(bad)?;
    let sig = Signature::from_slice(&sig).map_err(|_| UpdateError::BadSignature)?;
    key.verify_strict(&[SIG_CONTEXT, &p].concat(), &sig).map_err(|_| UpdateError::BadSignature)?;
    let m: Manifest = serde_json::from_slice(&p).context("update: manifest payload is not valid")?;
    if m.product != product {
        return Err(anyhow!("update: manifest is for product {:?}, not {product:?}", m.product).into());
    }
    m.check()?;
    Ok(m)
}

pub(crate) fn too_large() -> anyhow::Error {
    anyhow!("update: manifest is larger than {MAX_MANIFEST} bytes")
}

impl Manifest {
    /// Applies the rules every manifest follows.
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if ![HELPER, SUPPORTER, HELPER_LINUX, SUPPORTER_LINUX].contains(&self.product.as_str()) {
            bail!("update: unknown product {:?}", self.product);
        }
        version::parse(&self.version).with_context(|| format!("update: manifest version {:?}", self.version))?;
        ensure!(
            self.sha256.len() == 64 && self.sha256.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
            "update: manifest sha256 is not 64 lowercase hex digits"
        );
        ensure!(
            (1..=MAX_SIZE).contains(&self.size),
            "update: manifest size {} is not between 1 and {MAX_SIZE}",
            self.size
        );
        ensure!(valid_url(&self.url), "update: manifest url {:?} is not allowed", self.url);
        Ok(())
    }
}

fn valid_url(s: &str) -> bool {
    if let Some(name) = s.strip_prefix(URL_PREFIX) {
        return !name.is_empty()
            && name != "."
            && !name.contains("..")
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    }
    // The url crate corrects what is not quite a URL; that is refused here.
    let rest = match s.split_at_checked(8) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https://") => rest,
        _ => return false,
    };
    !rest.starts_with(['/', '?', '#', ':', '@'])
        && !s.contains(|c: char| c == '\\' || c.is_whitespace() || c.is_control())
        && url::Url::parse(s).is_ok_and(|u| u.scheme() == "https" && u.has_host())
}

/// Reads a base64 (standard alphabet) Ed25519 public key.
pub fn parse_public_key(s: &str) -> anyhow::Result<VerifyingKey> {
    let b = STANDARD.decode(s).ok().and_then(|b| b.try_into().ok());
    b.and_then(|b| VerifyingKey::from_bytes(&b).ok())
        .ok_or_else(|| anyhow!("update: public key is not 32 bytes of base64"))
}

/// Reads a base64 (standard alphabet) 32-byte Ed25519 seed and returns the
/// private key it makes. It does not trim anything: the caller removes the
/// newline a key file ends with.
pub fn parse_private_key(s: &str) -> anyhow::Result<SigningKey> {
    let b: Option<[u8; 32]> = STANDARD.decode(s).ok().and_then(|b| b.try_into().ok());
    b.map(|b| SigningKey::from_bytes(&b)).ok_or_else(|| anyhow!("update: private key is not 32 bytes of base64"))
}
