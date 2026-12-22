//! The client side of the relay: connecting as a one-time helper, as a PC
//! with permanent access (a "device") and as a supporter, and the REST calls
//! for the device registry.
//!
//! None of the functions bounds its time; callers use `tokio::time::timeout`.

use crate::{
    gojson, tls,
    transport::{ClientStream, ConnError, DynConn, MsgConn, WsConn, MAX_MESSAGE},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, SecondsFormat, Utc};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig};
use url::Url;

/// WebSocket close codes the relay uses to refuse or end a connection.
pub mod close_code {
    pub const BAD_TOKEN: u16 = 4401;
    pub const BAD_DEVICE_KEY: u16 = 4403;
    /// Unknown, expired or used channel; also an unknown device.
    pub const NOT_FOUND: u16 = 4404;
    pub const DEVICE_BUSY: u16 = 4409;
    pub const DEVICE_OFFLINE: u16 = 4410;
    pub const RATE_LIMITED: u16 = 4429;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    #[error("relay: invalid supporter token")]
    BadToken,
    #[error("relay: unknown, expired or already used channel")]
    NoSuchChannel,
    #[error("relay: too many attempts, try again in a minute")]
    RateLimited,
    /// To a supporter: no such device for this account.
    #[error("relay: unknown device")]
    NoSuchDevice,
    /// To a device: the relay does not know it (any more).
    #[error("relay: device is not registered")]
    UnknownDevice,
    #[error("relay: device key rejected")]
    BadDeviceKey,
    #[error("relay: device already has a supporter")]
    DeviceBusy,
    #[error("relay: device is offline or did not answer")]
    DeviceOffline,
    #[error("relay: device ID belongs to another account")]
    DeviceTaken,
    #[error("relay: HTTP {0}: {1}")]
    Http(u16, String),
    /// The relay answered with something unexpected.
    #[error("relay: {0}")]
    Protocol(String),
    /// The relay could not be reached, or the connection failed.
    #[error("connect to relay: {0}")]
    Conn(String),
}

/// A control message, on every relay socket before the session's own
/// (binary) messages.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ControlMsg {
    #[serde(rename = "type", default)]
    pub typ: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
    #[serde(with = "gojson::b64", default, skip_serializing_if = "Vec::is_empty")]
    pub nonce: Vec<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    #[serde(with = "gojson::b64", default, skip_serializing_if = "Vec::is_empty")]
    pub sig: Vec<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub supporter: String,
}

/// What a device signs to prove it holds its key.
pub fn device_auth_message(id: &str, nonce: &[u8]) -> Vec<u8> {
    [b"nh-device-auth-v1\0", id.as_bytes(), b"\0", nonce].concat()
}

/// What a device signs to ask the relay to forget it; `ts` is the RFC 3339
/// UTC time as sent.
pub fn forget_message(id: &str, ts: &str) -> Vec<u8> {
    [b"nh-device-forget-v1\0", id.as_bytes(), b"\0", ts.as_bytes()].concat()
}

/// `base` as an http(s):// URL without a trailing slash; ws(s):// is mapped.
pub fn http_url(base: &str) -> String {
    let base = base.strip_suffix('/').unwrap_or(base);
    if let Some(rest) = base.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if let Some(rest) = base.strip_prefix("wss://") {
        format!("https://{rest}")
    } else {
        base.to_string()
    }
}

fn conn_err(e: impl std::fmt::Display) -> RelayError {
    RelayError::Conn(e.to_string())
}

/// The HTTP proxy the environment names for `url` (HTTPS_PROXY, HTTP_PROXY,
/// NO_PROXY), as host:port.
fn proxy_for(url: &Url) -> Option<String> {
    let env = |n: &str| std::env::var(n.to_uppercase()).or_else(|_| std::env::var(n)).ok().filter(|v| !v.is_empty());
    let host = url.host_str()?;
    if host == "localhost" || url.host().is_some_and(|h| matches!(h, url::Host::Ipv4(a) if a.is_loopback())) {
        return None;
    }
    let no = env("no_proxy").unwrap_or_default();
    if no
        .split(',')
        .map(|s| s.trim().trim_start_matches('.'))
        .any(|s| s == "*" || (!s.is_empty() && (host == s || host.ends_with(&format!(".{s}")))))
    {
        return None;
    }
    let p = env(if url.scheme() == "https" { "https_proxy" } else { "http_proxy" })?;
    let p = Url::parse(&if p.contains("://") { p } else { format!("http://{p}") }).ok()?;
    Some(format!("{}:{}", p.host_str()?, p.port_or_known_default()?))
}

async fn connect_tcp(url: &Url) -> Result<TcpStream, RelayError> {
    let host = url.host_str().ok_or_else(|| conn_err("the relay address has no host"))?;
    let port = url.port_or_known_default().ok_or_else(|| conn_err("the relay address has no port"))?;
    let target = format!("{host}:{port}");
    let Some(proxy) = proxy_for(url) else {
        return TcpStream::connect(target).await.map_err(conn_err);
    };
    let mut s = TcpStream::connect(proxy).await.map_err(conn_err)?;
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).await.map_err(conn_err)?;
    // Byte by byte: what follows the header belongs to the tunnel.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Err(conn_err("bad answer from the proxy"));
        }
        head.push(s.read_u8().await.map_err(conn_err)?);
    }
    let status = String::from_utf8_lossy(&head).split(' ').nth(1).unwrap_or_default().to_string();
    if !status.starts_with('2') {
        return Err(conn_err(format!("the proxy answered {status}")));
    }
    Ok(s)
}

/// Opens a WebSocket to `path` (with the query `query`) on the relay.
async fn dial(
    base: &str,
    path: &str,
    query: Option<(&str, &str)>,
    bearer: Option<&str>,
) -> Result<Arc<WsConn>, RelayError> {
    let mut url = Url::parse(&(http_url(base) + path)).map_err(|e| conn_err(format!("bad relay address: {e}")))?;
    if let Some((k, v)) = query {
        url.query_pairs_mut().append_pair(k, v);
    }
    let tcp = connect_tcp(&url).await?;
    let _ = tcp.set_nodelay(true);
    let secure = match url.scheme() {
        "https" => true,
        "http" => false,
        s => return Err(conn_err(format!("bad relay address: unknown scheme {s:?}"))),
    };
    let stream = if secure {
        let name = rustls::pki_types::ServerName::try_from(
            url.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string(),
        )
        .map_err(conn_err)?;
        let tls = tokio_rustls::TlsConnector::from(tls::client_config()).connect(name, tcp).await.map_err(conn_err)?;
        ClientStream::Tls(Box::new(tls))
    } else {
        ClientStream::Plain(tcp)
    };
    url.set_scheme("ws").ok(); // only the request line and Host are used from here on
    let mut req = url.as_str().replacen("https://", "wss://", 1).into_client_request().map_err(conn_err)?;
    if let Some(t) = bearer {
        let v = HeaderValue::from_str(&format!("Bearer {t}")).map_err(|_| RelayError::BadToken)?;
        req.headers_mut().insert("Authorization", v);
    }
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(config)).await.map_err(conn_err)?;
    Ok(Arc::new(WsConn::new(ws)))
}

/// Reads one text control message, mapping the relay's close codes to
/// errors; `not_found` is the error for 4404.
async fn read_control(c: &WsConn, not_found: RelayError) -> Result<ControlMsg, RelayError> {
    match c.read_any().await {
        Ok(Err(text)) => {
            serde_json::from_str(&text).map_err(|e| RelayError::Protocol(format!("bad control message: {e}")))
        }
        Ok(Ok(_)) => Err(RelayError::Protocol("expected a text control message".into())),
        Err(ConnError::CloseCode { code, reason }) => Err(match code {
            close_code::BAD_TOKEN => RelayError::BadToken,
            close_code::NOT_FOUND => not_found,
            close_code::BAD_DEVICE_KEY => RelayError::BadDeviceKey,
            close_code::DEVICE_BUSY => RelayError::DeviceBusy,
            close_code::DEVICE_OFFLINE => RelayError::DeviceOffline,
            close_code::RATE_LIMITED => RelayError::RateLimited,
            _ => RelayError::Conn(format!("closed with code {code}: {reason}")),
        }),
        Err(e) => Err(conn_err(e)),
    }
}

/// [`read_control`], which must be of type `want`.
async fn expect(c: &Arc<WsConn>, want: &str, not_found: RelayError) -> Result<ControlMsg, RelayError> {
    let msg = read_control(c, not_found).await?;
    if msg.typ != want {
        close_later(c);
        return Err(RelayError::Protocol(format!("unexpected {:?} message, want {want}", msg.typ)));
    }
    Ok(msg)
}

fn close_later(c: &Arc<WsConn>) {
    let c = c.clone();
    tokio::spawn(async move { c.close().await });
}

/// A one-time helper's connection, waiting for a supporter.
pub struct HelperConn {
    conn: Arc<WsConn>,
    /// The channel number to show the helpee.
    pub channel: String,
}

/// Connects to the relay as a helper and gets a channel number.
pub async fn dial_helper(base: &str) -> Result<HelperConn, RelayError> {
    let conn = dial(base, "/v1/helper", None, None).await?;
    let msg = expect(&conn, "channel", RelayError::NoSuchChannel).await?;
    if msg.channel.len() != 4 || !msg.channel.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RelayError::Protocol("bad channel".into()));
    }
    Ok(HelperConn { conn, channel: msg.channel })
}

impl HelperConn {
    /// Blocks until a supporter claims the channel and returns the
    /// supporter's account name; [`RelayError::NoSuchChannel`] if the channel
    /// expires unclaimed. Must return before [`HelperConn::conn`] is used.
    pub async fn wait_paired(&self) -> Result<String, RelayError> {
        Ok(expect(&self.conn, "paired", RelayError::NoSuchChannel).await?.supporter)
    }

    pub fn conn(&self) -> DynConn {
        self.conn.clone()
    }
}

/// Claims `channel` on the relay with the supporter's account token.
pub async fn dial_supporter(base: &str, token: &str, channel: &str) -> Result<DynConn, RelayError> {
    let conn = dial(base, "/v1/supporter", Some(("channel", channel)), Some(token)).await?;
    expect(&conn, "paired", RelayError::NoSuchChannel).await?;
    Ok(conn)
}

/// Asks the relay to join the supporter to device `id` and waits until the
/// device has answered.
pub async fn dial_supporter_device(base: &str, token: &str, id: &str) -> Result<DynConn, RelayError> {
    let conn = dial(base, "/v1/supporter", Some(("device", id)), Some(token)).await?;
    expect(&conn, "paired", RelayError::NoSuchDevice).await?;
    Ok(conn)
}

/// A device's authenticated control connection to the relay.
pub struct DeviceConn(Arc<WsConn>);

impl DeviceConn {
    /// Connects as device `id` and proves possession of `key`.
    /// [`RelayError::UnknownDevice`] if the relay does not know the device
    /// (also after the supporter removed it), [`RelayError::BadDeviceKey`] if
    /// the key does not match.
    pub async fn dial(base: &str, id: &str, key: &SigningKey) -> Result<DeviceConn, RelayError> {
        let conn = dial(base, "/v1/device", None, None).await?;
        let msg = expect(&conn, "challenge", RelayError::UnknownDevice).await?;
        if msg.nonce.is_empty() {
            return Err(RelayError::Protocol("challenge without a nonce".into()));
        }
        let sig = key.sign(&device_auth_message(id, &msg.nonce)).to_bytes().to_vec();
        let auth = ControlMsg { typ: "auth".into(), device: id.into(), sig, ..Default::default() };
        conn.write_text(serde_json::to_string(&auth).expect("plain strings")).await.map_err(conn_err)?;
        expect(&conn, "ready", RelayError::UnknownDevice).await?;
        Ok(DeviceConn(conn))
    }

    /// Blocks until a supporter wants a session and returns the token to open
    /// it with [`dial_device_session`]; [`RelayError::UnknownDevice`] when the
    /// relay drops the registration. Keep calling it: the relay's pings are
    /// answered only while a read is pending.
    pub async fn next(&self) -> Result<String, RelayError> {
        loop {
            let msg = read_control(&self.0, RelayError::UnknownDevice).await?;
            if msg.typ == "incoming" && !msg.token.is_empty() {
                return Ok(msg.token);
            }
        }
    }

    pub async fn close(&self) {
        self.0.close().await;
    }
}

/// Opens the device's end of a session with the token from
/// [`DeviceConn::next`]; returns the connection and the supporter's account
/// name. An unknown, expired or used token is [`RelayError::UnknownDevice`].
pub async fn dial_device_session(base: &str, token: &str) -> Result<(DynConn, String), RelayError> {
    let conn = dial(base, "/v1/device/session", Some(("token", token)), None).await?;
    let msg = expect(&conn, "paired", RelayError::UnknownDevice).await?;
    Ok((conn, msg.supporter))
}

/// The supporter's REST client for the relay's device registry.
#[derive(Clone)]
pub struct Api {
    base: String,
    token: String,
    http: reqwest::Client,
}

/// One of the account's devices as the relay lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub online: bool,
    #[serde(with = "gojson::time", default)]
    pub last_seen: Option<DateTime<Utc>>,
}

impl Api {
    pub fn new(base: &str, token: &str) -> Api {
        Api { base: http_url(base), token: token.into(), http: tls::http_client() }
    }

    /// Registers (or, for the same account, replaces) a device;
    /// [`RelayError::DeviceTaken`] if another account owns the ID.
    pub async fn register_device(&self, id: &str, key: &VerifyingKey, name: &str) -> Result<(), RelayError> {
        let body = serde_json::json!({"id": id, "public_key": STANDARD.encode(key.as_bytes()), "name": name});
        let req = self.http.post(format!("{}/v1/devices", self.base)).bearer_auth(&self.token).json(&body);
        send(req).await.map(drop)
    }

    /// The account's devices.
    pub async fn list_devices(&self) -> Result<Vec<DeviceStatus>, RelayError> {
        #[derive(Deserialize)]
        struct Out {
            #[serde(default, deserialize_with = "gojson::null_default")]
            devices: Vec<DeviceStatus>,
        }
        let b = send(self.http.get(format!("{}/v1/devices", self.base)).bearer_auth(&self.token)).await?;
        let out: Out = serde_json::from_slice(&b).map_err(|e| RelayError::Protocol(format!("bad device list: {e}")))?;
        Ok(out.devices)
    }

    /// Removes one of the account's devices; [`RelayError::NoSuchDevice`] if
    /// it is not registered to this account.
    pub async fn remove_device(&self, id: &str) -> Result<(), RelayError> {
        let mut url = Url::parse(&format!("{}/v1/devices", self.base)).map_err(conn_err)?;
        url.path_segments_mut().map_err(|()| conn_err("bad relay address"))?.push(id);
        send(self.http.delete(url).bearer_auth(&self.token)).await.map(drop)
    }
}

/// Asks the relay to drop the device's registration, signed with the
/// device's key. [`RelayError::UnknownDevice`] if the relay does not know it,
/// [`RelayError::BadDeviceKey`] if the signature or clock is rejected.
pub async fn forget_device(base: &str, id: &str, key: &SigningKey) -> Result<(), RelayError> {
    let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let sig = STANDARD.encode(key.sign(&forget_message(id, &ts)).to_bytes());
    let body = serde_json::json!({"id": id, "time": ts, "sig": sig});
    match send(tls::http_client().post(format!("{}/v1/device/forget", http_url(base))).json(&body)).await {
        Ok(_) => Ok(()),
        Err(RelayError::NoSuchDevice) => Err(RelayError::UnknownDevice),
        Err(RelayError::BadToken) => Err(RelayError::BadDeviceKey),
        Err(e) => Err(e),
    }
}

/// Sends the request; a status that is not 2xx is an error.
async fn send(req: reqwest::RequestBuilder) -> Result<Vec<u8>, RelayError> {
    const MAX: usize = 1 << 20;
    let mut resp = req.send().await.map_err(conn_err)?;
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(c) = resp.chunk().await.map_err(conn_err)? {
        body.extend_from_slice(&c[..c.len().min(MAX - body.len())]);
        if body.len() == MAX {
            break;
        }
    }
    match status.as_u16() {
        200..=299 => Ok(body),
        401 => Err(RelayError::BadToken),
        404 => Err(RelayError::NoSuchDevice),
        409 => Err(RelayError::DeviceTaken),
        429 => Err(RelayError::RateLimited),
        s => Err(RelayError::Http(s, String::from_utf8_lossy(&body).trim().to_string())),
    }
}
