//! Fetching the manifest and the file it names.

use crate::{
    manifest::{too_large, Manifest, MAX_MANIFEST, URL_PREFIX},
    UpdateError,
};
use anyhow::anyhow;
use nh_core::{
    tls,
    version::{self, V},
};
use reqwest::{redirect, Response, StatusCode};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{Arc, LazyLock},
};

/// The name of the manifest for this system's helper on the relay, whose
/// /v1/update/manifest is the Windows helper's.
const ON_RELAY: &str = if cfg!(windows) { "manifest" } else { "manifest-linux.json" };

/// Fetches the update manifest and file from one source: the relay
/// (`base_url`) or a fixed address (`manifest_url`, see [`crate::github`]).
#[derive(Clone, Default)]
pub struct Client {
    /// The relay's http:// or https:// URL (`relay_client::http_url` maps a
    /// ws:// one). A manifest url "/v1/update/NAME" is fetched from here.
    pub base_url: String,
    /// If not "", where the manifest is, instead of on the relay. Its url
    /// must then be an https:// one.
    pub manifest_url: String,
    /// The client to use, made with [`http_client`]; `None`: one that trusts
    /// what the operating system trusts.
    pub http: Option<reqwest::Client>,
}

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| http_client(tls::client_config()));

/// An HTTP client with the TLS configuration `config` that follows at most four
/// redirects, and none from https to http.
pub fn http_client(config: Arc<rustls::ClientConfig>) -> reqwest::Client {
    let policy = redirect::Policy::custom(|a| {
        let from_https = a.previous().first().is_some_and(|u| u.scheme() == "https");
        if a.previous().len() >= 5 {
            a.error("update: too many redirects")
        } else if from_https && a.url().scheme() != "https" {
            a.error("update: redirect from https to http refused")
        } else {
            a.follow()
        }
    });
    tls::http_client_builder(config).redirect(policy).build().expect("an HTTP client")
}

/// Removes the file when dropped, unless told to keep it.
pub(crate) struct Partial<'a>(pub Option<&'a Path>);

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

impl Client {
    /// The relay at `base_url` as the source.
    pub fn relay(base_url: impl Into<String>) -> Client {
        Client { base_url: base_url.into(), ..Default::default() }
    }

    async fn get(&self, url: &str) -> Result<Response, UpdateError> {
        let resp = self.http.as_ref().unwrap_or(&HTTP).get(url).send().await?;
        if resp.status() != StatusCode::OK {
            return Err(UpdateError::Status(resp.status()));
        }
        Ok(resp)
    }

    fn on_relay(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.strip_suffix('/').unwrap_or(&self.base_url))
    }

    pub(crate) fn manifest_url(&self) -> String {
        if self.manifest_url.is_empty() {
            return self.on_relay(&format!("{URL_PREFIX}{ON_RELAY}"));
        }
        self.manifest_url.clone()
    }

    /// Ok if the relay answers. One that has no update folder answers 404: it
    /// is up. Any other status is not the relay's own (a proxy that wants a
    /// sign-in, or one in front of a relay that is down).
    pub async fn reachable(&self) -> Result<(), UpdateError> {
        match self.manifest().await {
            Ok(_) | Err(UpdateError::Status(StatusCode::NOT_FOUND)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The bytes of the manifest, at most [`MAX_MANIFEST`]. Nothing is
    /// verified; pass the result to [`crate::manifest::verify`].
    pub async fn manifest(&self) -> Result<Vec<u8>, UpdateError> {
        let mut resp = self.get(&self.manifest_url()).await?;
        let mut b = Vec::new();
        while let Some(c) = resp.chunk().await? {
            if b.len() + c.len() > MAX_MANIFEST {
                return Err(too_large().into());
            }
            b.extend_from_slice(&c);
        }
        Ok(b)
    }

    /// Fetches `m`'s file into `dst`, which must not exist: it is created
    /// exclusively, so an existing file or link there is never opened. `m`
    /// must be a manifest that was verified (its rules are checked again
    /// here: an absolute URL must be https). The file must be exactly the
    /// size and have the SHA-256 the manifest says, and is on the disk when
    /// this returns. On any error, or if the future is dropped, the partial
    /// file is removed.
    pub async fn download(&self, m: &Manifest, dst: &Path) -> Result<(), UpdateError> {
        m.check()?;
        let url = if m.url.starts_with(URL_PREFIX) { self.on_relay(&m.url) } else { m.url.clone() };
        let mut resp = self.get(&url).await?;
        let larger = || anyhow!("update: file is larger than the {} bytes the manifest says", m.size);
        if resp.content_length().is_some_and(|n| n > m.size) {
            return Err(larger().into());
        }
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let file = opts.open(dst)?;
        let mut partial = Partial(Some(dst));
        let mut file = file; // dropped, and so closed, before `partial` removes it
        let (mut hash, mut n) = (Sha256::new(), 0);
        // The cap is enforced while reading; the hash covers exactly the
        // bytes written.
        while let Some(c) = resp.chunk().await? {
            n += c.len() as u64;
            if n > m.size {
                return Err(larger().into());
            }
            file.write_all(&c)?;
            hash.update(&c);
        }
        if n != m.size {
            return Err(anyhow!("update: file is {n} bytes, not the {} the manifest says", m.size).into());
        }
        if hex::encode(hash.finalize()) != m.sha256 {
            return Err(anyhow!("update: file does not match the manifest's SHA-256").into());
        }
        file.sync_all()?;
        partial.0 = None;
        Ok(())
    }
}

/// Whether `m` is worth installing: its version is strictly newer than
/// `current`, and, if `skip` is a version (the one that failed the last time),
/// strictly newer than that too, so everything up to a failed version is
/// skipped. A version that does not parse is never newer; a `skip` that does
/// not parse is ignored.
pub fn decide(m: &Manifest, current: V, skip: &str) -> bool {
    version::parse(&m.version).is_ok_and(|v| v > current && version::parse(skip).map_or(true, |s| v > s))
}
