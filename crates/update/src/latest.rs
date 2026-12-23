//! The newest version among the sources.

use crate::{
    client::Client,
    files::make_program,
    manifest::{self, Manifest, HELPER_LINUX, SUPPORTER, SUPPORTER_LINUX},
    LogFn, UpdateError,
};
use anyhow::anyhow;
use ed25519_dalek::VerifyingKey;
use nh_core::version;
use std::{path::Path, time::Duration};
use tokio::time::timeout;

/// Where the newest GitHub release's files are. GitHub leaves drafts and
/// pre-releases out of "latest", so a pre-release updates nobody.
const GITHUB_LATEST: &str = "https://github.com/tomtomat0/newhelp/releases/latest/download/";

/// Bounds a manifest request and a download ([`Client`] has no limit of its
/// own).
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The client for the newest GitHub release of `product`. The manifest is the
/// one the workflow .github/workflows/release.yml uploads.
pub fn github(product: &str) -> Client {
    Client { manifest_url: format!("{GITHUB_LATEST}{}", manifest_name(product)), ..Default::default() }
}

/// The file name of `product`'s manifest in a GitHub release.
pub fn manifest_name(product: &str) -> &'static str {
    match product {
        SUPPORTER => "supporter-manifest.json",
        HELPER_LINUX => "helper-linux-manifest.json",
        SUPPORTER_LINUX => "supporter-linux-manifest.json",
        _ => "helper-manifest.json",
    }
}

/// A valid manifest and the client it came from, which also downloads its
/// file.
#[derive(Clone)]
pub struct Found {
    pub manifest: Manifest,
    pub from: Client,
}

/// Asks every client for `product`'s manifest and returns those signed by
/// `key`, newest version first (for the same version, in the clients' order).
/// One source that does not answer, or has no manifest, is normal as long as
/// another has one; a manifest with a bad signature is always passed to `log`.
/// Only if there is no valid manifest at all is it an error, so the list is
/// never empty.
pub async fn latest(
    clients: &[Client],
    key: &VerifyingKey,
    product: &str,
    log: &LogFn,
) -> Result<Vec<Found>, UpdateError> {
    let (mut found, mut errors) = (Vec::new(), Vec::new());
    for c in clients {
        match one(c, key, product).await {
            Ok(manifest) => found.push(Found { manifest, from: c.clone() }),
            Err(e) => {
                if e.is_bad_signature() {
                    log(&format!("update: {}: {e}", c.manifest_url()));
                }
                errors.push(e);
            }
        }
    }
    if found.is_empty() {
        return Err(UpdateError::Sources(errors));
    }
    found.sort_by_key(|f| std::cmp::Reverse(version::parse(&f.manifest.version).unwrap_or_default()));
    Ok(found)
}

async fn one(c: &Client, key: &VerifyingKey, product: &str) -> Result<Manifest, UpdateError> {
    let b = timeout(MANIFEST_TIMEOUT, c.manifest())
        .await
        .map_err(|_| anyhow!("update: {} did not answer in time", c.manifest_url()))??;
    manifest::verify(&b, key, product)
}

/// Puts the newest found version's file at `dst`, as a program that can be run,
/// from the first source with that version that delivers it. An older version is not a fallback.
pub(crate) async fn download_any(found: &[Found], dst: &Path) -> Result<Manifest, UpdateError> {
    let mut errors = Vec::new();
    for f in found.iter().take_while(|f| f.manifest.version == found[0].manifest.version) {
        let r = match timeout(DOWNLOAD_TIMEOUT, f.from.download(&f.manifest, dst)).await {
            Ok(r) => r,
            Err(_) => Err(anyhow!("it took too long").into()),
        };
        match r {
            Ok(()) => {
                make_program(dst)?;
                return Ok(f.manifest.clone());
            }
            Err(e) => errors.push(anyhow!("download {}: {e}", f.manifest.version).into()),
        }
    }
    Err(UpdateError::Sources(errors))
}
