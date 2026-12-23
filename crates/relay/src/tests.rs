//! The relay over real connections, with `nh_core::relay_client` and, where
//! that is too polite, a bare WebSocket client.

use crate::{
    testing::{TestClock, TestRelay},
    Devices, Moment, Options,
};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use nh_core::{
    relay_client::{self as rc, close_code, Api, ControlMsg, DeviceConn, HelperConn, RelayError},
    transport::{ConnError, DynConn, MAX_MESSAGE},
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, time::sleep};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
    MaybeTlsStream, WebSocketStream,
};

/// A relay with a device registry and a clock that stands still.
fn relay(opts: Options) -> (TestRelay, TestClock) {
    let clock = TestClock::new("2026-11-20T12:00:00Z".parse().unwrap());
    let r = TestRelay::with(Options { now: clock.source(), devices: Some(Arc::new(Devices::in_memory())), ..opts });
    (r, clock)
}

fn default_relay() -> (TestRelay, TestClock) {
    relay(Options::default())
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(5), "not in time: {what}");
        sleep(Duration::from_millis(5)).await;
    }
}

async fn http_get(url: impl reqwest::IntoUrl) -> reqwest::Result<reqwest::Response> {
    nh_core::tls::http_client().get(url).send().await
}

async fn no_channels(r: &TestRelay) {
    wait_for("all channels freed", || r.server.channel_count() == 0).await;
}

/// The error, for results whose value has no Debug.
fn err<T, E>(r: Result<T, E>) -> Option<E> {
    r.err()
}

async fn pair(r: &TestRelay) -> (DynConn, DynConn) {
    let h = rc::dial_helper(&r.url).await.unwrap();
    let (name, s) = tokio::join!(h.wait_paired(), rc::dial_supporter(&r.url, &r.token, &h.channel));
    assert_eq!(name.unwrap(), "Tom");
    (h.conn(), s.unwrap())
}

fn closed(e: Result<Vec<u8>, ConnError>) -> bool {
    matches!(e, Err(ConnError::Closed))
}

type Raw = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn raw(r: &TestRelay, path: &str, token: &str) -> Raw {
    let mut req = format!("{}{path}", r.url.replace("http", "ws")).into_client_request().unwrap();
    req.headers_mut().insert("Authorization", format!("bearer  {token} ").parse().unwrap());
    connect_async(req).await.unwrap().0
}

/// The close code the relay ends `c` with.
async fn close_code_of(c: &mut Raw) -> u16 {
    loop {
        match c.next().await {
            Some(Ok(Message::Close(Some(f)))) => {
                while c.next().await.is_some() {} // answers it
                return f.code.into();
            }
            Some(Ok(_)) => {}
            x => panic!("no close code: {x:?}"),
        }
    }
}

#[tokio::test]
async fn pairs_and_forwards() {
    let (r, _) = default_relay();
    let (h, s) = pair(&r).await;
    h.write(b"ping").await.unwrap();
    assert_eq!(s.read().await.unwrap(), b"ping");
    h.write(b"").await.unwrap();
    assert_eq!(s.read().await.unwrap(), b"");
    let big: Vec<u8> = (0..MAX_MESSAGE).map(|i| (i * 7 / 5) as u8).collect();
    let (w, got) = tokio::join!(s.write(&big), h.read());
    w.unwrap();
    assert!(got.unwrap() == big, "the largest message is damaged");
}

#[tokio::test]
async fn too_large_or_fragmented() {
    use tokio_tungstenite::tungstenite::protocol::frame::{
        coding::{Data, OpCode},
        Frame,
    };
    let (r, _) = default_relay();
    let h = rc::dial_helper(&r.url).await.unwrap();
    let mut s = raw(&r, &format!("/v1/supporter?channel={}", h.channel), &r.token).await;
    h.wait_paired().await.unwrap();
    assert_eq!(s.next().await.unwrap().unwrap(), Message::text(r#"{"type":"paired"}"#));
    // One message in pieces, with a ping in between.
    let part = |b: &'static [u8], op, fin| Message::Frame(Frame::message(b, OpCode::Data(op), fin));
    for m in [
        part(b"one ", Data::Binary, false),
        Message::Ping("hi".into()),
        part(b"", Data::Continue, false),
        part(b"two", Data::Continue, true),
    ] {
        s.send(m).await.unwrap();
    }
    assert_eq!(h.conn().read().await.unwrap(), b"one two");
    assert_eq!(s.next().await.unwrap().unwrap(), Message::Pong("hi".into()));

    s.send(Message::binary(vec![0; MAX_MESSAGE + 1])).await.unwrap();
    assert_eq!(close_code_of(&mut s).await, 1009);
    assert!(closed(h.conn().read().await));
    no_channels(&r).await;
}

#[tokio::test]
async fn refusals() {
    let (r, _) = default_relay();
    let h = rc::dial_helper(&r.url).await.unwrap();
    assert!(h.channel.len() == 4 && h.channel.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(err(rc::dial_supporter(&r.url, "not-a-token", &h.channel).await), Some(RelayError::BadToken));
    for ch in ["12", "abcd", "", "00000"] {
        assert_eq!(err(rc::dial_supporter(&r.url, &r.token, ch).await), Some(RelayError::NoSuchChannel), "{ch:?}");
    }
    let (_, s) = tokio::join!(h.wait_paired(), rc::dial_supporter(&r.url, &r.token, &h.channel));
    let _s = s.unwrap();
    assert_eq!(
        err(rc::dial_supporter(&r.url, &r.token, &h.channel).await),
        Some(RelayError::NoSuchChannel),
        "claimed twice"
    );
}

#[tokio::test]
async fn expired_channel() {
    let (r, clock) = default_relay();
    let h = rc::dial_helper(&r.url).await.unwrap();
    clock.advance(Duration::from_secs(11 * 60));
    let (waited, dialled) = tokio::join!(h.wait_paired(), rc::dial_supporter(&r.url, &r.token, &h.channel));
    assert_eq!(waited, Err(RelayError::NoSuchChannel));
    assert_eq!(err(dialled), Some(RelayError::NoSuchChannel));

    let (r, _) = relay(Options { code_ttl: Duration::from_millis(50), ..Default::default() });
    let h = rc::dial_helper(&r.url).await.unwrap();
    assert_eq!(h.wait_paired().await, Err(RelayError::NoSuchChannel));
    no_channels(&r).await;
}

#[tokio::test]
async fn rate_limit() {
    let (r, clock) = default_relay();
    for i in 0..20 {
        assert_eq!(err(rc::dial_supporter(&r.url, "wrong", "1234").await), Some(RelayError::BadToken), "attempt {i}");
    }
    // Refused even with a valid token, and for REST requests too.
    assert_eq!(err(rc::dial_supporter(&r.url, &r.token, "1234").await), Some(RelayError::RateLimited));
    assert_eq!(err(Api::new(&r.url, &r.token).list_devices().await), Some(RelayError::RateLimited));
    // A header can not make it another client.
    let resp = nh_core::tls::http_client()
        .get(format!("{}/v1/devices", r.url))
        .header("X-Forwarded-For", "9.9.9.9")
        .bearer_auth(&r.token);
    assert_eq!(resp.send().await.unwrap().status(), 429);
    clock.advance(Duration::from_secs(61));
    assert_eq!(err(rc::dial_supporter(&r.url, "wrong", "1234").await), Some(RelayError::BadToken));
}

#[tokio::test]
async fn one_side_closing_closes_the_other() {
    for helper_first in [true, false] {
        let (r, _) = default_relay();
        let (h, s) = pair(&r).await;
        let (first, other) = if helper_first { (h, s) } else { (s, h) };
        // What was sent before still arrives.
        first.write(&vec![7; 300_000]).await.unwrap();
        let (_, got) = tokio::join!(first.close(), other.read());
        assert_eq!(got.unwrap().len(), 300_000);
        assert!(closed(other.read().await));
        no_channels(&r).await;
    }
}

#[tokio::test]
async fn leaving_or_talking_before_pairing() {
    let (r, _) = default_relay();
    let h = rc::dial_helper(&r.url).await.unwrap();
    h.conn().close().await;
    no_channels(&r).await;
    assert_eq!(err(rc::dial_supporter(&r.url, &r.token, &h.channel).await), Some(RelayError::NoSuchChannel));
    drop(rc::dial_helper(&r.url).await.unwrap()); // without a close
    no_channels(&r).await;

    let mut c = raw(&r, "/v1/helper", "").await;
    c.send(Message::binary("too early")).await.unwrap();
    assert_eq!(close_code_of(&mut c).await, 1008);
    no_channels(&r).await;
}

#[tokio::test]
async fn text_is_refused() {
    let (r, _) = default_relay();
    let h = rc::dial_helper(&r.url).await.unwrap();
    let mut s = raw(&r, &format!("/v1/supporter?channel={}", h.channel), &r.token).await;
    h.wait_paired().await.unwrap();
    s.send(Message::text("hello")).await.unwrap();
    assert_eq!(close_code_of(&mut s).await, 1003);
    assert!(closed(h.conn().read().await));
}

fn keepalive() -> Options {
    Options { ping_interval: Duration::from_millis(50), ping_timeout: Duration::from_millis(100), ..Default::default() }
}

/// Patient enough for a busy PC, but not for the length of the tests with it.
fn patient_keepalive() -> Options {
    Options { ping_timeout: Duration::from_millis(400), ..keepalive() }
}

/// A peer answers pings only while it reads, so one that does not stands in
/// for one whose network silently went away.
#[tokio::test]
async fn silent_peers_are_dropped() {
    for helper_silent in [true, false] {
        let (r, _) = relay(keepalive());
        let (h, s) = pair(&r).await;
        let start = Instant::now();
        assert!(closed(if helper_silent { &s } else { &h }.read().await));
        assert!(start.elapsed() < Duration::from_secs(2));
        no_channels(&r).await;
    }
    let (r, _) = relay(keepalive());
    let _h = rc::dial_helper(&r.url).await.unwrap(); // never waits for the supporter
    no_channels(&r).await;
}

#[tokio::test]
async fn live_peers_are_kept() {
    let (r, _) = relay(patient_keepalive());
    let (h, s) = pair(&r).await;
    let h2 = h.clone();
    let reading = tokio::spawn(async move { h2.read().await });
    let got = tokio::spawn(async move { (s.read().await, s) });
    sleep(Duration::from_millis(600)).await;
    assert_eq!(r.server.channel_count(), 1);
    h.write(b"still here").await.unwrap();
    assert_eq!(got.await.unwrap().0.unwrap(), b"still here");
    assert!(!reading.is_finished());
    reading.abort();
}

/// A message that takes longer than the ping timeout to send, on a
/// connection whose pongs wait behind it, is not taken for silence.
#[tokio::test]
async fn slow_message_is_not_silence() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (r, _) = relay(patient_keepalive());
    let h = rc::dial_helper(&r.url).await.unwrap();
    let mut s = TcpStream::connect(r.url.strip_prefix("http://").unwrap()).await.unwrap();
    let head = format!(
        "GET /v1/supporter?channel={} HTTP/1.1\r\nHost: x\r\nConnection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg==\r\nAuthorization: Bearer {}\r\n\r\n",
        h.channel, r.token
    );
    s.write_all(head.as_bytes()).await.unwrap();
    h.wait_paired().await.unwrap();
    let mut buf = [0; 1000];
    assert!(s.read(&mut buf).await.unwrap() > 0 && buf.starts_with(b"HTTP/1.1 101"));
    let hc = h.conn();
    let got = tokio::spawn(async move { hc.read().await });
    // A frame of 60 bytes, masked with zeros, 2 bytes at a time: 600 ms.
    s.write_all(&[0x82, 0x80 | 60, 0, 0, 0, 0]).await.unwrap();
    for _ in 0..30 {
        s.write_all(b"ab").await.unwrap();
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(got.await.unwrap().unwrap(), b"ab".repeat(30));
}

#[tokio::test]
async fn handshake_is_checked() {
    let (r, _) = default_relay();
    let get = |headers: &[(&str, &str)]| {
        let mut req = nh_core::tls::http_client().get(format!("{}/v1/helper", r.url));
        for (k, v) in [
            ("Connection", "Upgrade"),
            ("Upgrade", "websocket"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "MDEyMzQ1Njc4OWFiY2RlZg=="),
        ] {
            let v = headers.iter().find(|h| h.0 == k).map_or(v, |h| h.1);
            req = req.header(k, v);
        }
        for h in headers.iter().filter(|h| h.0 == "Origin") {
            req = req.header(h.0, h.1);
        }
        async { req.send().await.unwrap().status().as_u16() }
    };
    let own = r.url.clone();
    assert_eq!(get(&[]).await, 101);
    assert_eq!(get(&[("Origin", &own)]).await, 101);
    assert_eq!(get(&[("Origin", "https://evil.example")]).await, 403);
    assert_eq!(get(&[("Origin", "null")]).await, 403);
    assert_eq!(get(&[("Upgrade", "h2c")]).await, 426);
    assert_eq!(get(&[("Sec-WebSocket-Version", "8")]).await, 400);
    assert_eq!(get(&[("Sec-WebSocket-Key", "short")]).await, 400);
    assert_eq!(http_get(format!("{}/other", r.url)).await.unwrap().status(), 404);
}

// Devices.

struct Dev {
    id: String,
    key: SigningKey,
}

fn new_key() -> SigningKey {
    SigningKey::from_bytes(&rand::random())
}

async fn register(r: &TestRelay, name: &str) -> Dev {
    let d = Dev { id: hex::encode(rand::random::<[u8; 16]>()), key: new_key() };
    api(r).register_device(&d.id, &d.key.verifying_key(), name).await.unwrap();
    d
}

fn api(r: &TestRelay) -> Api {
    Api::new(&r.url, &r.token)
}

async fn connect(r: &TestRelay, d: &Dev) -> DeviceConn {
    DeviceConn::dial(&r.url, &d.id, &d.key).await.unwrap()
}

/// The supporter "Tom" dials the device and it answers: supporter's end,
/// device's end.
async fn session(r: &TestRelay, d: &Dev, dc: &DeviceConn) -> (DynConn, DynConn) {
    let (sup, dev) = tokio::join!(rc::dial_supporter_device(&r.url, &r.token, &d.id), async {
        rc::dial_device_session(&r.url, &dc.next().await.unwrap()).await.unwrap()
    });
    assert_eq!(dev.1, "Tom");
    (sup.unwrap(), dev.0)
}

#[tokio::test]
async fn register_list_remove() {
    let (r, clock) = default_relay();
    let d = register(&r, "Mum PC").await;
    let l = api(&r).list_devices().await.unwrap();
    assert_eq!((l.len(), &l[0].id, l[0].name.as_str(), l[0].online, l[0].last_seen), (1, &d.id, "Mum PC", false, None));
    api(&r).remove_device(&d.id).await.unwrap();
    assert!(api(&r).list_devices().await.unwrap().is_empty());
    assert_eq!(api(&r).remove_device(&d.id).await, Err(RelayError::NoSuchDevice));

    let d = register(&r, "Dad PC").await;
    let dc = connect(&r, &d).await;
    let l = api(&r).list_devices().await.unwrap();
    assert!(l[0].online && l[0].last_seen == Some(clock.now().wall));
    clock.advance(Duration::from_secs(3600));
    dc.close().await;
    let devices = r.server.opts.devices.clone().unwrap();
    wait_for("last seen", || devices.get(&d.id).unwrap().last_seen == Some(clock.now().wall)).await;
    let l = api(&r).list_devices().await.unwrap();
    assert!(l[0].last_seen == Some(clock.now().wall));
    // Registering again keeps both times.
    api(&r).register_device(&d.id, &d.key.verifying_key(), "New name").await.unwrap();
    let rec = devices.get(&d.id).unwrap();
    assert!(rec.name == "New name" && rec.last_seen == Some(clock.now().wall) && rec.registered != rec.last_seen);
}

#[tokio::test]
async fn bad_registrations() {
    let (r, clock) = default_relay();
    let http = nh_core::tls::http_client();
    let url = format!("{}/v1/devices", r.url);
    let id = "ab".repeat(16);
    let key = new_key().verifying_key();
    let good = json!({"id": id, "public_key": base64_of(key.as_bytes()), "name": "PC"});
    let with = |k: &str, v: serde_json::Value| {
        let mut g = good.clone();
        g[k] = v;
        g
    };
    let post = |token: &str, body: serde_json::Value| {
        clock.advance(Duration::from_secs(61));
        let req = http.post(&url).bearer_auth(token).json(&body);
        async { req.send().await.unwrap().status().as_u16() }
    };
    for (k, v) in [
        ("id", json!("abcd")),
        ("id", json!("zz".repeat(16))),
        ("id", json!("AB".repeat(16))),
        ("public_key", json!("AQI=")),
        ("name", json!("")),
        ("name", json!("ä".repeat(41))),
        ("name", json!(7)),
        ("name", json!("x".repeat(5000))),
    ] {
        assert_eq!(post(&r.token, with(k, v.clone())).await, 400, "{k} {v}");
    }
    assert_eq!(post("", good.clone()).await, 401);
    assert_eq!(post("wrong", good.clone()).await, 401);
    assert_eq!(post(&r.token, with("name", json!("ä".repeat(40)))).await, 204);
    // Another account can neither take the ID over nor remove the device.
    let eve = r.server.accounts().add("Eve").unwrap();
    assert_eq!(post(&eve, good.clone()).await, 409);
    assert_eq!(Api::new(&r.url, &eve).register_device(&id, &key, "x").await, Err(RelayError::DeviceTaken));
    assert_eq!(Api::new(&r.url, &eve).remove_device(&id).await, Err(RelayError::NoSuchDevice));
    assert_eq!(Api::new(&r.url, "wrong").remove_device(&id).await, Err(RelayError::BadToken));
    assert_eq!(Api::new(&r.url, "").list_devices().await, Err(RelayError::BadToken));
    assert_eq!(api(&r).list_devices().await.unwrap().len(), 1);
}

fn base64_of(b: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    STANDARD.encode(b)
}

#[tokio::test]
async fn no_registry_no_device_endpoints() {
    let r = TestRelay::with(Options::default());
    for p in [
        "/v1/devices",
        "/v1/device",
        "/v1/supporter?device=aa",
        "/v1/device/session?token=x",
        "/v1/update/manifest",
        "/v1/update/helper.exe",
        "/v1/update/manifest-linux.json",
        "/v1/update/helper-linux-amd64",
    ] {
        assert_eq!(http_get(format!("{}{p}", r.url)).await.unwrap().status(), 404, "{p}");
    }
    assert!(rc::dial_supporter_device(&r.url, &r.token, "aa").await.is_err());
}

#[tokio::test]
async fn device_auth() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let _dc = connect(&r, &d).await;
    assert_eq!(err(DeviceConn::dial(&r.url, &d.id, &new_key()).await), Some(RelayError::BadDeviceKey));
    assert_eq!(err(DeviceConn::dial(&r.url, &"cd".repeat(16), &d.key).await), Some(RelayError::UnknownDevice));
    // Neither displaced the good connection.
    assert!(api(&r).list_devices().await.unwrap()[0].online);

    // A signature over another nonce is worth nothing.
    let mut c = raw(&r, "/v1/device", "").await;
    c.next().await.unwrap().unwrap(); // the challenge
    let sig = d.key.sign(&rc::device_auth_message(&d.id, &[0; 32])).to_bytes().to_vec();
    let auth = ControlMsg { typ: "auth".into(), device: d.id.clone(), sig, ..Default::default() };
    c.send(Message::text(serde_json::to_string(&auth).unwrap())).await.unwrap();
    assert_eq!(close_code_of(&mut c).await, close_code::BAD_DEVICE_KEY);
    // The control socket takes small messages only.
    let mut c = raw(&r, "/v1/device", "").await;
    c.send(Message::text("x".repeat(5000))).await.unwrap();
    assert_eq!(close_code_of(&mut c).await, 1009);
}

#[tokio::test]
async fn device_session() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let dc = connect(&r, &d).await;
    let (sup, dev) = session(&r, &d, &dc).await;
    sup.write(b"to device").await.unwrap();
    assert_eq!(dev.read().await.unwrap(), b"to device");
    dev.write(b"to supporter").await.unwrap();
    assert_eq!(sup.read().await.unwrap(), b"to supporter");
    // Closing one end closes the other, and the device is free again.
    sup.close().await;
    assert!(closed(dev.read().await));
    wait_for("the device is free", || !r.server.device_busy(&d.id)).await;
    let (sup, dev) = session(&r, &d, &dc).await;
    dev.close().await;
    assert!(closed(sup.read().await));
}

#[tokio::test]
async fn supporter_refused() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let dial = |token: String, id: String| {
        let url = r.url.clone();
        async move { err(rc::dial_supporter_device(&url, &token, &id).await) }
    };
    assert_eq!(dial(r.token.clone(), d.id.clone()).await, Some(RelayError::DeviceOffline));
    let _dc = connect(&r, &d).await;
    let eve = r.server.accounts().add("Eve").unwrap();
    assert_eq!(dial(eve, d.id.clone()).await, Some(RelayError::NoSuchDevice));
    assert_eq!(dial(r.token.clone(), "ee".repeat(16)).await, Some(RelayError::NoSuchDevice));
    assert_eq!(dial("wrong".into(), d.id.clone()).await, Some(RelayError::BadToken));
}

#[tokio::test]
async fn busy_and_tokens_work_once() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let dc = connect(&r, &d).await;
    let again = || async { err(rc::dial_supporter_device(&r.url, &r.token, &d.id).await) };
    let ((sup, _), (dev, token)) =
        tokio::join!(async { (rc::dial_supporter_device(&r.url, &r.token, &d.id).await.unwrap(), ()) }, async {
            let token = dc.next().await.unwrap();
            assert_eq!(again().await, Some(RelayError::DeviceBusy), "while the device has not answered");
            (rc::dial_device_session(&r.url, &token).await.unwrap().0, token)
        });
    assert_eq!(again().await, Some(RelayError::DeviceBusy), "while joined");
    for t in [&token, "nonsense", ""] {
        assert_eq!(err(rc::dial_device_session(&r.url, t).await), Some(RelayError::UnknownDevice));
    }
    sup.write(b"still here").await.unwrap(); // the session is untouched
    assert_eq!(dev.read().await.unwrap(), b"still here");
}

#[tokio::test]
async fn unanswered_and_expired() {
    let (r, _) = relay(Options { device_answer_timeout: Duration::from_millis(100), ..Default::default() });
    let d = register(&r, "PC").await;
    let _dc = connect(&r, &d).await;
    assert_eq!(err(rc::dial_supporter_device(&r.url, &r.token, &d.id).await), Some(RelayError::DeviceOffline));
    wait_for("the device is free", || !r.server.device_busy(&d.id)).await;

    let (r, clock) = default_relay();
    let d = register(&r, "PC").await;
    let dc = connect(&r, &d).await;
    tokio::select! {
        _ = rc::dial_supporter_device(&r.url, &r.token, &d.id) => panic!("the supporter's wait ended"),
        _ = async {
            let token = dc.next().await.unwrap();
            clock.advance(Duration::from_secs(30));
            assert_eq!(err(rc::dial_device_session(&r.url, &token).await), Some(RelayError::UnknownDevice));
        } => {}
    }
}

#[tokio::test]
async fn gone_while_pending() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let dc = connect(&r, &d).await;
    let (e, ()) = tokio::join!(rc::dial_supporter_device(&r.url, &r.token, &d.id), async {
        dc.next().await.unwrap();
        dc.close().await;
    });
    assert_eq!(err(e), Some(RelayError::DeviceOffline));
    wait_for("the device is free", || !r.server.device_busy(&d.id)).await;

    // The supporter vanishes before the device answers.
    let dc = connect(&r, &d).await;
    let c = raw(&r, &format!("/v1/supporter?device={}", d.id), &r.token).await;
    let token = dc.next().await.unwrap();
    drop(c);
    wait_for("the device is free", || !r.server.device_busy(&d.id)).await;
    assert_eq!(err(rc::dial_device_session(&r.url, &token).await), Some(RelayError::UnknownDevice));

    // A supporter that talks before it is paired.
    let mut c = raw(&r, &format!("/v1/supporter?device={}", d.id), &r.token).await;
    c.send(Message::binary("x")).await.unwrap();
    assert_eq!(close_code_of(&mut c).await, 1008);
}

#[tokio::test]
async fn newer_connection_replaces_the_old() {
    let (r, _) = default_relay();
    let d = register(&r, "PC").await;
    let (old, new) = (connect(&r, &d).await, connect(&r, &d).await);
    assert!(matches!(old.next().await, Err(RelayError::Conn(s)) if s.contains("1008")));
    old.close().await;
    sleep(Duration::from_millis(50)).await;
    assert!(api(&r).list_devices().await.unwrap()[0].online);
    session(&r, &d, &new).await;
}

#[tokio::test]
async fn silent_device_goes_offline() {
    let (r, _) = relay(keepalive());
    let d = register(&r, "PC").await;
    let _dc = connect(&r, &d).await; // never calls next
    let start = Instant::now();
    while api(&r).list_devices().await.is_ok_and(|l| l[0].online) {
        assert!(start.elapsed() < Duration::from_secs(5));
        sleep(Duration::from_millis(300)).await;
    }
}

/// Removing, forgetting or giving the device another key ends its session and
/// its control socket; the same key does not.
#[tokio::test]
async fn sessions_end_with_the_registration() {
    for how in ["remove", "forget", "new key"] {
        let r = TestRelay::start(); // forgetting is signed with the real time
        let d = register(&r, "PC").await;
        let dc = connect(&r, &d).await;
        let (sup, dev) = session(&r, &d, &dc).await;

        api(&r).register_device(&d.id, &d.key.verifying_key(), "Renamed").await.unwrap();
        sup.write(b"x").await.unwrap();
        assert_eq!(dev.read().await.unwrap(), b"x");

        let want = match how {
            "remove" => {
                api(&r).remove_device(&d.id).await.unwrap();
                RelayError::DeviceRemoved
            }
            "forget" => {
                rc::forget_device(&r.url, &d.id, &d.key).await.unwrap();
                RelayError::UnknownDevice
            }
            _ => {
                api(&r).register_device(&d.id, &new_key().verifying_key(), "PC").await.unwrap();
                RelayError::BadDeviceKey
            }
        };
        let (a, b, c) = tokio::join!(sup.read(), dev.read(), dc.next());
        assert!(closed(a) && closed(b), "{how}");
        assert_eq!(c, Err(want.clone()), "{how}");
        assert_eq!(err(DeviceConn::dial(&r.url, &d.id, &d.key).await), Some(want), "{how}");
    }
}

#[tokio::test]
async fn forget_must_be_signed_and_fresh() {
    let r = TestRelay::start();
    let d = register(&r, "PC").await;
    let post = |id: &str, key: &SigningKey, minutes: i64| {
        let ts = (chrono::Utc::now() + chrono::TimeDelta::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let body = json!({"id": id, "time": ts, "sig": base64_of(&key.sign(&rc::forget_message(id, &ts)).to_bytes())});
        let req = nh_core::tls::http_client().post(format!("{}/v1/device/forget", r.url)).json(&body);
        async { req.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(post(&d.id, &d.key, -6).await, 401);
    assert_eq!(post(&d.id, &d.key, 6).await, 401);
    assert_eq!(post(&d.id, &new_key(), 0).await, 401);
    assert_eq!(post(&"ee".repeat(16), &d.key, 0).await, 404);
    assert_eq!(api(&r).list_devices().await.unwrap().len(), 1);
    assert_eq!(post(&d.id, &d.key, 4).await, 204);
    assert_eq!(rc::forget_device(&r.url, &d.id, &d.key).await, Err(RelayError::UnknownDevice));
}

#[tokio::test]
async fn device_side_rate_limit() {
    let (r, _) = default_relay();
    for _ in 0..60 {
        let mut c = raw(&r, "/v1/device", "").await;
        assert!(c.next().await.unwrap().unwrap().is_text());
    }
    assert_eq!(close_code_of(&mut raw(&r, "/v1/device", "").await).await, close_code::RATE_LIMITED);
    assert_eq!(rc::forget_device(&r.url, "x", &new_key()).await, Err(RelayError::RateLimited));
    assert!(api(&r).list_devices().await.is_ok(), "supporters have a limit of their own");
}

#[tokio::test]
async fn failing_to_save_last_seen_is_logged() {
    let dir = tempfile::tempdir().unwrap();
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let l = logs.clone();
    let r = TestRelay::with(Options {
        devices: Some(Arc::new(Devices::load(&dir.path().join("devices.json")).unwrap())),
        log: Arc::new(move |s| l.lock().unwrap().push(s.into())),
        ..Default::default()
    });
    let d = register(&r, "PC").await;
    std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();
    let _dc = connect(&r, &d).await;
    wait_for("logged", || logs.lock().unwrap().iter().any(|s| s.contains(&d.id))).await;
    let resp = nh_core::tls::http_client()
        .delete(format!("{}/v1/devices/{}", r.url, d.id))
        .bearer_auth(&r.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
}

#[tokio::test]
async fn update_files() {
    let dir = tempfile::tempdir().unwrap();
    let write = |n: &str, b: &str| std::fs::write(dir.path().join(n), b).unwrap();
    write("manifest.json", "{\"a\":1}");
    write("accounts.json", "secret");
    std::fs::create_dir(dir.path().join("helper.exe")).unwrap(); // a folder is not a file
    let r = TestRelay::with(Options { updates_dir: Some(dir.path().into()), ..Default::default() });
    let get = |p: &str| {
        let url = format!("{}{p}", r.url);
        async { http_get(url).await.unwrap() }
    };
    let m = get("/v1/update/manifest").await;
    assert_eq!(
        (m.status().as_u16(), &m.headers()["content-type"], &m.headers()["cache-control"]),
        (200, &"application/json".parse().unwrap(), &"no-cache".parse().unwrap())
    );
    assert_eq!(m.text().await.unwrap(), "{\"a\":1}");
    assert_eq!(get("/v1/update/helper.exe").await.status(), 404);
    std::fs::remove_dir(dir.path().join("helper.exe")).unwrap();
    for body in ["MZ-one", "MZ-two!"] {
        write("helper.exe", body); // no restart needed
        let e = get("/v1/update/helper.exe").await;
        assert_eq!(e.headers()["content-type"], "application/octet-stream");
        assert_eq!(e.text().await.unwrap(), body);
    }
    // The Linux helper's are others: neither gets what is for the other.
    for p in ["/v1/update/manifest-linux.json", "/v1/update/helper-linux-amd64"] {
        assert_eq!(get(p).await.status(), 404, "{p}");
    }
    write("manifest-linux.json", "{\"b\":2}");
    write("helper-linux-amd64", "ELF");
    let m = get("/v1/update/manifest-linux.json").await;
    assert_eq!(
        (&m.headers()["content-type"], &m.headers()["cache-control"]),
        (&"application/json".parse().unwrap(), &"no-cache".parse().unwrap())
    );
    assert_eq!(m.text().await.unwrap(), "{\"b\":2}");
    let e = get("/v1/update/helper-linux-amd64").await;
    assert_eq!(e.headers()["content-type"], "application/octet-stream");
    assert_eq!(e.text().await.unwrap(), "ELF");
    assert_eq!(get("/v1/update/manifest").await.text().await.unwrap(), "{\"a\":1}");
    assert_eq!(get("/v1/update/helper.exe").await.text().await.unwrap(), "MZ-two!");
    for p in [
        "/v1/update/accounts.json",
        "/v1/update/..%2faccounts.json",
        "/v1/update/",
        "/v1/update",
        "/v1/update/manifest.json",
        "/v1/update/manifest/",
        "/v1/update/helper.exe/x",
    ] {
        assert_eq!(get(p).await.status(), 404, "{p}");
    }
}

/// Everything ends at once when the relay is shut down.
#[tokio::test]
async fn shutdown() {
    let r = TestRelay::with(Options { now: Arc::new(Moment::now), ..Default::default() });
    let h: HelperConn = rc::dial_helper(&r.url).await.unwrap();
    r.stop();
    assert!(h.wait_paired().await.is_err());
    assert!(rc::dial_helper(&r.url).await.is_err());
}

#[test]
fn listen_addresses() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _rt = rt.enter();
    assert!(crate::listen(":0").unwrap().local_addr().unwrap().port() != 0);
    assert!(crate::listen("127.0.0.1:0").unwrap().local_addr().unwrap().is_ipv4());
    for bad in ["", "8080", "127.0.0.1:x", "127.0.0.1:99999"] {
        assert!(crate::listen(bad).is_err(), "{bad:?}");
    }
}

/// ":PORT" serves IPv4 clients, who are limited under their IPv4 address.
#[tokio::test]
async fn dual_stack_tls() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = (dir.path().join("c.pem"), dir.path().join("k.pem"));
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let tls = crate::tls_config(&cert, &key).unwrap();
    assert!(crate::tls_config(&key, &key).is_err() && crate::tls_config(&cert, &dir.path().join("none")).is_err());
    let l = crate::listen(":0").unwrap();
    let port = l.local_addr().unwrap().port();
    let accounts = crate::Accounts::in_memory();
    let token = accounts.add("Tom").unwrap();
    let srv =
        crate::Server::new(accounts, Options { devices: Some(Arc::new(Devices::in_memory())), ..Default::default() });
    let s = srv.clone();
    tokio::spawn(async move { s.serve(l, Some(tls)).await });
    let mut roots = rustls::RootCertStore::empty();
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    roots.add(CertificateDer::from_pem_file(&cert).unwrap()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let c = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let http = reqwest::Client::builder().use_preconfigured_tls(c).build().unwrap();
    let resp = http.get(format!("https://localhost:{port}/v1/devices")).bearer_auth(&token).send().await.unwrap();
    assert_eq!(resp.text().await.unwrap(), r#"{"devices":[]}"#);
    assert!(srv.has_attempts("127.0.0.1") || srv.has_attempts("::1"));
    srv.shutdown();
}
