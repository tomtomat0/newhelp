mod client;
mod manifest;
mod self_update;
mod updater;
mod watchdog;

use crate::{
    manifest::{sign, Manifest, HELPER_HERE},
    testing::{Answer, FakeSource},
    Client, LogFn,
};
use ed25519_dalek::{SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const OLD_BODY: &[u8] = b"MZ the old program";
const NEW_BODY: &[u8] = b"MZ the new program, a bit longer";

/// Where this system's helper asks the relay.
const MANIFEST: &str = if cfg!(windows) { "/v1/update/manifest" } else { "/v1/update/manifest-linux.json" };

/// What this system calls the helper's file with the Windows name `name`.
fn here(name: &str) -> String {
    if cfg!(windows) {
        return name.into();
    }
    name.replace("helper.exe.tmp", "helper.tmp").replace(".exe", "")
}

/// `here` for each of the calls that are expected.
#[track_caller]
fn assert_calls(sys: &nh_platform::testing::FakeSystem, want: &[&str]) {
    assert_eq!(sys.calls(), want.iter().map(|call| here(call)).collect::<Vec<_>>());
}

fn new_key() -> (VerifyingKey, SigningKey) {
    let k = SigningKey::from_bytes(&rand::random());
    (k.verifying_key(), k)
}

fn sum(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn manifest_for(version: &str, body: &[u8]) -> Manifest {
    Manifest {
        product: HELPER_HERE.into(),
        version: version.into(),
        sha256: sum(body),
        size: body.len() as u64,
        url: "/v1/update/helper.exe".into(),
    }
}

/// Collects lines.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn push(&self, s: impl Into<String>) {
        self.0.lock().unwrap().push(s.into());
    }
    fn log(&self) -> LogFn {
        let l = self.clone();
        Arc::new(move |s| l.push(s))
    }
    fn get(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    fn count(&self, s: &str) -> usize {
        self.get().iter().filter(|l| *l == s).count()
    }
}

type Status = Box<dyn FnMut() -> u16 + Send>;

/// Stands in for the relay's update files.
#[derive(Clone)]
struct Relay {
    source: Arc<FakeSource>,
    files: Arc<Mutex<(Vec<u8>, Vec<u8>)>>,
    status: Arc<Mutex<Status>>,
    /// The paths asked for.
    gets: Lines,
}

impl Relay {
    async fn new() -> Relay {
        let (files, gets) = (Arc::new(Mutex::new((Vec::new(), Vec::new()))), Lines::default());
        let status: Arc<Mutex<Status>> = Arc::new(Mutex::new(Box::new(|| 200)));
        let (f, g, s) = (files.clone(), gets.clone(), status.clone());
        let source = FakeSource::start(None, move |path| {
            g.push(path);
            let f = f.lock().unwrap();
            match path {
                MANIFEST => match (s.lock().unwrap())() {
                    200 if f.0.is_empty() => Answer::status(404),
                    200 => Answer::ok(f.0.clone()),
                    s => Answer::status(s),
                },
                "/v1/update/helper.exe" => Answer::ok(f.1.clone()),
                _ => Answer::status(404),
            }
        });
        Relay { source: Arc::new(source.await), files, status, gets }
    }
    fn client(&self) -> Client {
        Client::relay(&self.source.url)
    }
    /// Serves the version `version` with the file `body`.
    fn publish(&self, version: &str, body: &[u8], key: &SigningKey) {
        self.set(sign(&manifest_for(version, body), key).unwrap(), body);
    }
    fn set(&self, manifest: Vec<u8>, body: &[u8]) {
        *self.files.lock().unwrap() = (manifest, body.into());
    }
    /// The status of the manifest's answers.
    fn status(&self, s: u16) {
        self.status_by(move || s);
    }
    fn status_by(&self, f: impl FnMut() -> u16 + Send + 'static) {
        *self.status.lock().unwrap() = Box::new(f);
    }
    fn probes(&self) -> usize {
        self.gets.count(MANIFEST)
    }
    fn downloads(&self) -> usize {
        self.gets.count("/v1/update/helper.exe")
    }
}

/// Stands in for GitHub: an https server whose manifest has an absolute url
/// and is reached through a redirect.
struct GitHub {
    source: Arc<FakeSource>,
    files: Arc<Mutex<(Vec<u8>, Vec<u8>)>>,
    http: reqwest::Client,
}

/// A TLS server's configuration, and an HTTP client that trusts it.
fn tls() -> (tokio_rustls::TlsAcceptor, reqwest::Client) {
    use rustls::{pki_types::PrivatePkcs8KeyDer, ClientConfig, RootCertStore, ServerConfig};
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    #[allow(deprecated)] // as in nh_core::tls
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = ServerConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().unwrap();
    let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
    let server = server.with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key.into()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(made.cert.der().clone()).unwrap();
    let client = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    let client = client.with_root_certificates(roots).with_no_client_auth();
    (Arc::new(server).into(), crate::http_client(Arc::new(client)))
}

impl GitHub {
    async fn new(file: &[u8]) -> GitHub {
        let (tls, http) = tls();
        let files = Arc::new(Mutex::new((Vec::new(), file.to_vec())));
        let f = files.clone();
        let source = FakeSource::start(Some(tls), move |path| {
            let f = f.lock().unwrap();
            match path {
                "/latest/m.json" if !f.0.is_empty() => Answer::ok(f.0.clone()),
                "/v/file.exe" if !f.1.is_empty() => Answer::ok(f.1.clone()),
                "/latest/moved.json" => Answer(302, "Location: /latest/m.json\r\n".into(), vec![]),
                _ => Answer::status(404),
            }
        });
        GitHub { source: Arc::new(source.await), files, http }
    }
    fn client(&self) -> Client {
        Client {
            manifest_url: format!("{}/latest/moved.json", self.source.url),
            http: Some(self.http.clone()),
            ..Default::default()
        }
    }
    fn publish(&self, product: &str, version: &str, body: &[u8], key: &SigningKey) {
        let m = Manifest {
            product: product.into(),
            url: format!("{}/v/file.exe", self.source.url),
            ..manifest_for(version, body)
        };
        self.files.lock().unwrap().0 = sign(&m, key).unwrap();
    }
}

#[test]
fn release_key() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let key = STANDARD.encode(new_key().0.as_bytes());
    assert!(crate::release_key_of(&key, "1.0.0").is_some());
    for (k, v) in [(key.as_str(), "0.0.0"), (&key, "junk"), ("", "1.0.0"), ("AAAA", "1.0.0")] {
        assert!(crate::release_key_of(k, v).is_none(), "{k:?} {v}");
    }
    let released = nh_core::version::current() != Default::default();
    assert_eq!(crate::release_key().is_some(), released && !env!("NH_RELEASE_KEY").is_empty());
}
