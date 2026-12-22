//! Accepting connections, with or without TLS.

use crate::server::{ClientIp, Server};
use anyhow::{anyhow, Context};
use axum::Extension;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig,
};
use socket2::{Domain, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    time::timeout,
};

/// How long a client may take for a TLS handshake, or to send a request's
/// header.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Listens on `addr`: "HOST:PORT", or ":PORT" for every address of the
/// machine, IPv4 and IPv6. Must be called in a tokio runtime.
pub fn listen(addr: &str) -> io::Result<TcpListener> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, format!("{addr:?} is not HOST:PORT or :PORT"));
    let (host, port) = addr.rsplit_once(':').ok_or_else(invalid)?;
    let port = match port {
        "http" => 80,
        "https" => 443,
        p => p.parse().map_err(|_| invalid())?,
    };
    if host.is_empty() {
        // Without IPv6 on the machine, IPv4 alone.
        return bind((Ipv6Addr::UNSPECIFIED, port).into()).or_else(|_| bind((Ipv4Addr::UNSPECIFIED, port).into()));
    }
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    let first = addrs.iter().find(|a| a.is_ipv4()).or(addrs.first());
    bind(*first.ok_or_else(invalid)?)
}

fn bind(addr: SocketAddr) -> io::Result<TcpListener> {
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
    if addr.ip() == Ipv6Addr::UNSPECIFIED {
        s.set_only_v6(false)?;
    }
    #[cfg(unix)] // on Windows it would let another program take the port over
    s.set_reuse_address(true)?;
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    s.listen(1024)?;
    TcpListener::from_std(s.into())
}

/// The TLS configuration for the PEM files `cert` (with its chain) and `key`.
pub fn tls_config(cert: &Path, key: &Path) -> anyhow::Result<Arc<ServerConfig>> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(cert)
        .and_then(Iterator::collect)
        .map_err(|e| anyhow!("{}: {e}", cert.display()))?;
    anyhow::ensure!(!certs.is_empty(), "{}: no certificate in it", cert.display());
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| anyhow!("{}: {e}", key.display()))?;
    #[allow(deprecated)] // as in nh_core::tls
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut c = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("TLS certificate and key")?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

impl Server {
    /// Serves on `listener` until [`Server::shutdown`].
    pub async fn serve(self: &Arc<Self>, listener: TcpListener, tls: Option<Arc<ServerConfig>>) {
        let tls = tls.map(tokio_rustls::TlsAcceptor::from);
        let router = self.router();
        loop {
            let accepted = tokio::select! {
                _ = self.stop.cancelled() => return,
                a = listener.accept() => a,
            };
            let (tcp, peer) = match accepted {
                Ok(a) => a,
                Err(e) => {
                    // Such as too many open files: goes on when some closed.
                    (self.opts.log)(&format!("relay: accept: {e}"));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let _ = tcp.set_nodelay(true);
            let app = router.clone().layer(Extension(ClientIp(peer.ip().to_canonical())));
            let (srv, tls) = (self.clone(), tls.clone());
            tokio::spawn(async move {
                let Some(tls) = tls else { return srv.connection(tcp, app).await };
                if let Ok(Ok(s)) = timeout(HEADER_TIMEOUT, tls.accept(tcp)).await {
                    srv.connection(s, app).await;
                }
            });
        }
    }

    async fn connection(&self, io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, app: axum::Router) {
        let conn = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_TIMEOUT)
            .serve_connection(TokioIo::new(io), TowerToHyperService::new(app))
            .with_upgrades();
        tokio::select! {
            _ = self.stop.cancelled() => {}
            _ = conn => {} // an error is the client's
        }
    }
}
