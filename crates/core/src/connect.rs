//! Opening the connections to a relay: through the proxy the environment
//! names, to the address that answers first, and with TLS.

use crate::tls;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{stream::FuturesUnordered, StreamExt};
use ipnet::IpNet;
use percent_encoding::percent_decode_str;
use rustls::ClientConfig;
use socket2::{SockRef, TcpKeepalive};
use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_util::task::AbortOnDropHandle;
use url::Url;

/// How long an address may take before the next one is tried beside it.
const NEXT_ADDRESS: Duration = Duration::from_millis(300);
/// After this long without traffic the other end is asked whether it is still
/// there, and again after each [`KEEPALIVE_EVERY`]. Without an answer (the PC
/// slept, the router lost the connection) reading fails after a few minutes.
const KEEPALIVE_AFTER: Duration = Duration::from_secs(30);
const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);

/// A TCP connection, maybe with TLS, maybe through a proxy.
pub type Stream = Box<dyn ByteStream>;

pub trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> ByteStream for T {}

/// Connects to the host of `url`, an http(s):// one; https means TLS.
pub async fn open(url: &Url) -> io::Result<Stream> {
    let secure = match url.scheme() {
        "https" => true,
        "http" => false,
        s => return Err(io::Error::other(format!("bad relay address: unknown scheme {s:?}"))),
    };
    let target = host_port(url)?;
    let s = match proxy_for(url, |name| std::env::var(name).ok()) {
        Some(proxy) => tunnel(&proxy, &target).await?,
        None => Box::new(connect(&target).await?),
    };
    if secure {
        start_tls(tls::client_config(), url, s).await
    } else {
        Ok(s)
    }
}

fn host_port(url: &Url) -> io::Result<String> {
    let host = url.host_str().ok_or_else(|| io::Error::other("the address has no host"))?;
    let port = url.port_or_known_default().ok_or_else(|| io::Error::other("the address has no port"))?;
    Ok(format!("{host}:{port}"))
}

/// Connects to `target` (host:port), a name with one or more addresses.
async fn connect(target: &str) -> io::Result<TcpStream> {
    let addrs = tokio::net::lookup_host(target).await?.collect();
    let s = race(alternate(addrs), TcpStream::connect).await?;
    let _ = s.set_nodelay(true);
    let _ = SockRef::from(&s)
        .set_tcp_keepalive(&TcpKeepalive::new().with_time(KEEPALIVE_AFTER).with_interval(KEEPALIVE_EVERY));
    Ok(s)
}

/// IPv4 and IPv6 in turn, starting with the kind the system prefers.
fn alternate(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (a, b): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|x| x.is_ipv6() == v6);
    let (mut a, mut b) = (a.into_iter(), b.into_iter());
    let mut out = Vec::new();
    while a.len() + b.len() > 0 {
        out.extend(a.next().into_iter().chain(b.next()));
    }
    out
}

/// Tries the addresses in this order until one works. One that takes long (a
/// broken IPv6 network swallows packets) does not hold up the next. If none
/// works, the error is the first one.
async fn race<T, F>(addrs: Vec<SocketAddr>, connect: impl Fn(SocketAddr) -> F) -> io::Result<T>
where
    F: Future<Output = io::Result<T>>,
{
    let mut left = addrs.into_iter();
    let mut tries = FuturesUnordered::new();
    let mut error = None;
    loop {
        tries.extend(left.next().map(&connect));
        tokio::select! {
            r = tries.next() => match r {
                Some(Ok(t)) => return Ok(t),
                Some(Err(e)) => drop(error.get_or_insert(e)),
                None => return Err(error.unwrap_or_else(|| io::Error::other("the name has no address"))),
            },
            _ = tokio::time::sleep(NEXT_ADDRESS), if left.len() > 0 => {}
        }
    }
}

/// Checking the certificate can block for seconds ([`tls::client_config`]). So
/// that is in a task of its own: whatever else the caller's task does goes on.
async fn start_tls(config: Arc<ClientConfig>, url: &Url, s: Stream) -> io::Result<Stream> {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    let name = rustls::pki_types::ServerName::try_from(host).map_err(io::Error::other)?;
    let connect = tokio::spawn(tokio_rustls::TlsConnector::from(config).connect(name, s));
    Ok(Box::new(AbortOnDropHandle::new(connect).await.map_err(io::Error::other)??))
}

/// A connection to `target` (host:port) through `proxy`.
async fn tunnel(proxy: &Url, target: &str) -> io::Result<Stream> {
    let secure = match proxy.scheme() {
        "https" => true,
        "http" => false,
        s => return Err(io::Error::other(format!("{s} proxies are not supported"))),
    };
    let mut s: Stream = Box::new(connect(&host_port(proxy)?).await?);
    if secure {
        s = start_tls(tls::client_config(), proxy, s).await?;
    }
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    let (user, password) = (proxy.username(), proxy.password());
    if !user.is_empty() || password.is_some() {
        let mut login: Vec<u8> = percent_decode_str(user).collect();
        login.push(b':');
        login.extend(percent_decode_str(password.unwrap_or_default()));
        request += &format!("Proxy-Authorization: Basic {}\r\n", STANDARD.encode(login));
    }
    s.write_all((request + "\r\n").as_bytes()).await?;
    s.flush().await?;
    // Byte by byte: what follows the header belongs to the tunnel.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Err(io::Error::other("bad answer from the proxy"));
        }
        head.push(s.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let status = head.split(' ').nth(1).unwrap_or_default();
    if !status.starts_with('2') {
        return Err(io::Error::other(format!("the proxy answered {status}")));
    }
    Ok(s)
}

/// The proxy that the environment (HTTPS_PROXY, HTTP_PROXY, NO_PROXY) names
/// for `url`. This PC itself never needs one.
pub(crate) fn proxy_for(url: &Url, env: impl Fn(&str) -> Option<String>) -> Option<Url> {
    let env = |n: &str| [n.to_uppercase(), n.to_string()].iter().find_map(|n| env(n).filter(|v| !v.is_empty()));
    let host = url.host_str()?.trim_matches(['[', ']']);
    let ip = host.parse::<IpAddr>().ok();
    if host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return None;
    }
    let port = url.port_or_known_default()?;
    if env("no_proxy")
        .is_some_and(|no| no.split(',').any(|entry| no_proxy(&entry.trim().to_lowercase(), host, ip, port)))
    {
        return None;
    }
    let p = env(if url.scheme() == "https" { "https_proxy" } else { "http_proxy" })?;
    Url::parse(&if p.contains("://") { p } else { format!("http://{p}") }).ok()
}

/// Whether an entry of NO_PROXY is about this host: "*", an address, a
/// network (10.0.0.0/8), a name with its subdomains, or only the subdomains
/// (.example.com, *.example.com); all but the first two may have a port.
fn no_proxy(entry: &str, host: &str, ip: Option<IpAddr>, port: u16) -> bool {
    if entry == "*" {
        return true;
    }
    if let Ok(net) = entry.parse::<IpNet>() {
        return ip.is_some_and(|ip| net.contains(&ip));
    }
    let name = match entry.rsplit_once(':') {
        Some((name, p)) if !name.contains(':') || name.ends_with(']') => {
            if p.parse() != Ok(port) {
                return false;
            }
            name
        }
        _ => entry,
    };
    let name = name.trim_matches(['[', ']']);
    if let Ok(a) = name.parse::<IpAddr>() {
        return ip == Some(a);
    }
    let name = name.strip_prefix('*').unwrap_or(name);
    match name.strip_prefix('.') {
        Some(domain) => !domain.is_empty() && host.ends_with(name),
        None => !name.is_empty() && (host == name || host.ends_with(&format!(".{name}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
        DigitallySignedStruct, ServerConfig, SignatureScheme,
    };
    use std::{
        pin::pin,
        sync::atomic::{AtomicBool, Ordering::SeqCst},
    };
    use tokio::{net::TcpListener, sync::Notify, time::Instant};

    #[tokio::test(start_paused = true)]
    async fn the_first_address_that_answers() {
        let addr = |s: &str| s.parse::<SocketAddr>().unwrap();
        let (six, six2, four, four2) =
            (addr("[2001:db8::1]:1"), addr("[2001:db8::2]:1"), addr("1.1.1.1:1"), addr("1.1.1.2:1"));
        assert_eq!(alternate(vec![six, six2, four, four2]), [six, four, six2, four2]);
        assert_eq!(alternate(vec![four, four2, six]), [four, six, four2]);

        // IPv6 swallows packets, one IPv4 address refuses.
        let start = Instant::now();
        let connect = |a: SocketAddr| async move {
            match a {
                a if a.is_ipv6() => std::future::pending().await,
                a if a == four => Err(io::Error::other("refused")),
                a => Ok(a),
            }
        };
        assert_eq!(race(vec![six, four, six2, four2], connect).await.unwrap(), four2);
        assert_eq!(start.elapsed(), 2 * NEXT_ADDRESS);
        assert_eq!(race(vec![four], connect).await.unwrap_err().to_string(), "refused");
        assert!(race(vec![], connect).await.is_err());
    }

    #[tokio::test]
    async fn keepalive_is_on() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s = connect(&l.local_addr().unwrap().to_string()).await.unwrap();
        assert!(SockRef::from(&s).keepalive().unwrap());
    }

    /// Takes any certificate, after a while.
    #[derive(Clone, Debug, Default)]
    struct Slow {
        checking: Arc<Notify>,
        done: Arc<AtomicBool>,
    }

    impl ServerCertVerifier for Slow {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            self.checking.notify_one();
            std::thread::sleep(Duration::from_millis(500));
            self.done.store(true, SeqCst);
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ECDSA_NISTP384_SHA384]
        }
    }

    /// The caller's task goes on while the certificate is being checked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_certificate_check_holds_up_nothing() {
        let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
        #[allow(deprecated)] // as in tls
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()).into();
        let server = ServerConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions();
        let server = server.unwrap().with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key);
        let slow = Slow::default();
        let config = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions();
        let verifier = Arc::new(tls::MayBlock(slow.clone()));
        let config = config.unwrap().dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth();

        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let accept = tokio_rustls::TlsAcceptor::from(Arc::new(server.unwrap())).accept(theirs);
        let url = Url::parse("https://localhost").unwrap();
        let mut dial = pin!(futures_util::future::join(start_tls(Arc::new(config), &url, Box::new(ours)), accept));
        tokio::select! {
            _ = &mut dial => panic!("no check"),
            _ = slow.checking.notified() => assert!(!slow.done.load(SeqCst), "held up"),
        }
        let (s, accepted) = dial.await;
        assert!(s.is_ok() && accepted.is_ok());
    }

    #[test]
    fn proxies() {
        let ask = |url: &str, no: &str| {
            let env = |n: &str| match n {
                "HTTPS_PROXY" => Some("proxy:3128".to_string()),
                "http_proxy" => Some("http://plain:1".to_string()),
                "NO_PROXY" => Some(no.to_string()),
                _ => None,
            };
            proxy_for(&Url::parse(url).unwrap(), env).map(|p| p.to_string())
        };
        assert_eq!(ask("https://relay.example.com", "").unwrap(), "http://proxy:3128/");
        assert_eq!(ask("http://relay.example.com", "").unwrap(), "http://plain:1/");
        for here in ["https://localhost", "https://127.0.0.2", "https://[::1]:8443"] {
            assert_eq!(ask(here, ""), None, "{here}");
        }
        for (url, no, direct) in [
            ("https://a.example.com", "x, *", true),
            ("https://a.example.com", "x, Example.com", true),
            ("https://example.com", "example.com", true),
            ("https://a.example.com", ".example.com", true),
            ("https://a.example.com", "*.example.com", true),
            ("https://example.com", "*.example.com", false),
            ("https://notexample.com", "example.com", false),
            ("https://example.com:8443", "example.com:8443", true),
            ("https://example.com", "example.com:8443", false),
            ("https://10.1.2.3", "10.0.0.0/8", true),
            ("https://11.1.2.3", "10.0.0.0/8", false),
            ("https://10.1.2.3", "10.1.2.3:443", true),
            ("https://10.1.2.3", "10.1.2.3:80", false),
            ("https://[fd00::1]", "fd00::1", true),
            ("https://[fd00::1]", "[fd00::1]:443", true),
            ("https://[fd00::1]", "fd00::/8", true),
            ("https://example.com", ",.,*.,:443", false),
        ] {
            assert_eq!(ask(url, no).is_none(), direct, "{url} {no}");
        }
    }

    #[tokio::test]
    async fn signs_in_at_the_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let proxy = tokio::spawn(async move {
            let mut heads = Vec::new();
            for answer in ["HTTP/1.1 200 OK\r\n\r\nhello", "HTTP/1.1 407 Who\r\n\r\n"] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(s.read_u8().await.unwrap());
                }
                s.write_all(answer.as_bytes()).await.unwrap();
                heads.push(String::from_utf8(head).unwrap());
            }
            heads
        });
        let with_login = Url::parse(&format!("http://us%40er:p%3Aw@{addr}")).unwrap();
        let mut s = tunnel(&with_login, "relay:443").await.unwrap();
        let mut rest = String::new();
        s.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest, "hello");
        let e = tunnel(&Url::parse(&format!("http://{addr}")).unwrap(), "relay:443").await.err().unwrap();
        assert_eq!(e.to_string(), "the proxy answered 407");
        let heads = proxy.await.unwrap();
        assert_eq!(
            heads[0],
            format!(
                "CONNECT relay:443 HTTP/1.1\r\nHost: relay:443\r\nProxy-Authorization: Basic {}\r\n\r\n",
                STANDARD.encode("us@er:p:w")
            )
        );
        assert!(!heads[1].contains("Authorization"));
        let e = tunnel(&Url::parse("socks5://127.0.0.1:1").unwrap(), "relay:443").await.err().unwrap();
        assert_eq!(e.to_string(), "socks5 proxies are not supported");
    }
}
