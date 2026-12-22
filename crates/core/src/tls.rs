//! TLS and HTTP clients that trust what the operating system trusts.

use crate::connect::proxy_for;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
};
use rustls_platform_verifier::Verifier;
use std::sync::{Arc, LazyLock};
use tokio::runtime::{Handle, RuntimeFlavor};

static CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    // ring needs only a C compiler to build for Windows; the relay session is
    // end-to-end encrypted besides, so post-quantum TLS is not missed.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Verifier::new(provider.clone()).expect("the platform's certificate verifier");
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS versions the provider supports")
        .dangerous() // the platform's verifier does it all
        .with_custom_certificate_verifier(Arc::new(MayBlock(verifier)))
        .with_no_client_auth();
    Arc::new(config)
});

/// `V` is the platform's verifier. On Windows it asks the certificate's issuer
/// whether it was revoked, which can take 10 seconds where the network drops
/// such requests: other tasks must go on meanwhile.
#[derive(Debug)]
pub(crate) struct MayBlock<V>(pub V);

impl<V: ServerCertVerifier> ServerCertVerifier for MayBlock<V> {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let verify = || self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        match Handle::try_current().map(|h| h.runtime_flavor()) {
            Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(verify),
            _ => verify(),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// The TLS client configuration of every outgoing connection. Checking the
/// server's certificate may block the task that connects for seconds.
pub fn client_config() -> Arc<ClientConfig> {
    CONFIG.clone()
}

/// A builder for a reqwest client with the TLS configuration `tls`. It sets no
/// overall timeout, and uses the proxy the environment names.
pub fn http_client_builder(tls: Arc<ClientConfig>) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .proxy(reqwest::Proxy::custom(|url| proxy_for(url, |name| std::env::var(name).ok())))
        .connect_timeout(std::time::Duration::from_secs(30))
        .user_agent("newhelp")
}

/// A client with [`client_config`] that follows redirects.
pub fn http_client() -> reqwest::Client {
    http_client_builder(client_config()).build().expect("an HTTP client")
}
