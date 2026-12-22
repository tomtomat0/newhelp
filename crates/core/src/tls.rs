//! TLS and HTTP clients that trust what the operating system trusts.

use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;
use std::sync::{Arc, LazyLock};

static CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    // ring needs only a C compiler to build for Windows; the relay session is
    // end-to-end encrypted besides, so post-quantum TLS is not missed.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_platform_verifier())
        .expect("the platform's certificate verifier")
        .with_no_client_auth();
    Arc::new(config)
});

/// The TLS client configuration of every outgoing connection.
pub fn client_config() -> Arc<ClientConfig> {
    CONFIG.clone()
}

/// A reqwest client with [`client_config`]. It keeps no connections, sets no
/// overall timeout, and uses the proxy the environment names.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .use_preconfigured_tls((*client_config()).clone())
        .connect_timeout(std::time::Duration::from_secs(30))
        .user_agent("newhelp")
        .build()
        .expect("an HTTP client")
}
