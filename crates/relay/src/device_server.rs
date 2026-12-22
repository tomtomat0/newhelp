//! The endpoints for PCs with permanent access ("devices"): their registry
//! (REST, for supporters), the control socket a device keeps open, and the
//! sessions between a supporter and a device.

use crate::{
    devices::{DeviceError, DeviceRecord, Devices},
    server::{bearer_token, binary, query, write_msg, Channel, ClientIp, Server},
    ws::{self, code, Gone, Ws},
};
use axum::{
    body::Body,
    extract::{Extension, Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use nh_core::{
    gojson,
    relay_client::{close_code, device_auth_message, forget_message, ControlMsg},
    transport::MAX_MESSAGE,
    CancellationToken,
};
use rand::RngCore;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::{sync::Mutex, time::timeout};

const MAX_BODY: usize = 4 << 10;
const MAX_NAME_CHARS: usize = 40;
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const FORGET_MAX_SKEW: TimeDelta = TimeDelta::minutes(5);
/// Device-side connects and forget requests per minute and IP.
const ATTEMPTS_PER_IP: usize = 60;

/// The authenticated control socket of an online device.
pub(crate) struct DeviceConn {
    id: String,
    c: Arc<Ws>,
    /// Held until the device was told "ready": nothing may be sent before.
    turn: Mutex<()>,
}

impl DeviceConn {
    async fn send(&self, m: &ControlMsg) -> Result<(), Gone> {
        let _turn = self.turn.lock().await;
        timeout(WRITE_TIMEOUT, write_msg(&self.c, m)).await.unwrap_or(Err(Gone))
    }
}

/// One supporter waiting for, or joined to, a device.
pub(crate) struct DevSession {
    id: String,
    account: String,
    token: String,
    sup: Arc<Ws>,
    expires: Instant,
    /// Set, with the server's state locked, when the device opens its
    /// session socket; then `arrived` is cancelled.
    ch: OnceLock<Arc<Channel>>,
    arrived: CancellationToken,
    /// Cancelled when serving the supporter has ended.
    gone: CancellationToken,
}

pub(crate) fn routes(r: Router<Arc<Server>>) -> Router<Arc<Server>> {
    r.route("/v1/devices", post(register).get(list))
        .route("/v1/devices/{id}", delete(remove))
        .route("/v1/device/forget", post(forget))
        .route("/v1/device", get(device))
        .route("/v1/device/session", get(device_session))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn verify(key: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let key = key.try_into().ok().and_then(|k| VerifyingKey::from_bytes(k).ok());
    let sig = Signature::from_slice(sig);
    matches!((key, sig), (Some(k), Ok(s)) if k.verify_strict(msg, &s).is_ok())
}

/// The JSON value `b` starts with.
async fn body<T: DeserializeOwned>(b: Body) -> Result<T, Response> {
    let bad = || ws::error(StatusCode::BAD_REQUEST, "bad body");
    let b = axum::body::to_bytes(b, MAX_BODY).await.map_err(|_| bad())?;
    T::deserialize(&mut serde_json::Deserializer::from_slice(&b)).map_err(|_| bad())
}

/// Runs a change of the registry, which waits for the disk, on a thread for
/// that.
async fn change(
    devices: &Arc<Devices>,
    f: impl FnOnce(&Devices) -> Result<(), DeviceError> + Send + 'static,
) -> Result<(), DeviceError> {
    let d = devices.clone();
    tokio::task::spawn_blocking(move || f(&d)).await.map_err(|e| DeviceError::Save(e.into()))?
}

fn device_error(e: DeviceError) -> Response {
    match e {
        DeviceError::NoSuchDevice => ws::error(StatusCode::NOT_FOUND, "no such device"),
        DeviceError::Taken => ws::error(StatusCode::CONFLICT, "device ID taken"),
        DeviceError::Save(_) => ws::error(StatusCode::INTERNAL_SERVER_ERROR, "cannot save"),
    }
}

type Srv = State<Arc<Server>>;
type Ip = Extension<ClientIp>;

impl Server {
    /// The registry; the device routes exist only if there is one.
    fn devices(&self) -> Result<&Arc<Devices>, Response> {
        self.opts.devices.as_ref().ok_or_else(crate::server::not_found)
    }

    /// The account a REST request's token belongs to.
    fn rest_account(&self, ip: IpAddr, h: &HeaderMap) -> Result<String, Response> {
        if !self.allow_attempt(ip) {
            return Err(ws::error(StatusCode::TOO_MANY_REQUESTS, "rate limited"));
        }
        self.accounts.verify(&bearer_token(h)).ok_or_else(|| ws::error(StatusCode::UNAUTHORIZED, "bad token"))
    }

    /// Closes the control socket and session of `id`, if it has them. The
    /// close handshakes run on their own, so a stuck peer can not hold the
    /// caller.
    fn close_device(self: &Arc<Self>, id: &str, code: u16, reason: &'static str) {
        let (dc, sess) = {
            let s = self.lock();
            (s.dev_conns.get(id).cloned(), s.dev_busy.get(id).map(|b| (b.ch.get().cloned(), b.sup.clone())))
        };
        match sess {
            // A joined session must not outlive the registration or key.
            Some((Some(ch), _)) => {
                let srv = self.clone();
                tokio::spawn(async move { srv.end(&ch).await });
            }
            Some((None, sup)) => drop(tokio::spawn(async move { sup.close(close_code::DEVICE_OFFLINE, reason).await })),
            None => {}
        }
        if let Some(dc) = dc {
            tokio::spawn(async move { dc.c.close(code, reason).await });
        }
    }

    /// Records that `id` is connected now. A failure is logged, not fatal.
    async fn seen(&self, devices: &Arc<Devices>, id: &str) {
        let (now, owned) = ((self.opts.now)().wall, id.to_string());
        if let Err(e) = change(devices, move |d| d.seen(&owned, now)).await {
            (self.opts.log)(&format!("relay: saving last seen of device {id}: {e}"));
        }
    }

    /// The device's control socket: challenge, auth, ready, then one
    /// "incoming" message per supporter.
    async fn serve_device(self: Arc<Self>, devices: Arc<Devices>, c: Arc<Ws>, ip: IpAddr) {
        if !self.allow_device_attempt(ip, ATTEMPTS_PER_IP) {
            return c.close(close_code::RATE_LIMITED, "rate limited").await;
        }
        let mut nonce = vec![0; 32];
        rand::rng().fill_bytes(&mut nonce);
        let challenge = ControlMsg { typ: "challenge".into(), nonce: nonce.clone(), ..Default::default() };
        if write_msg(&c, &challenge).await.is_err() {
            return;
        }
        let Ok(Ok(auth)) = timeout(AUTH_TIMEOUT, c.message()).await else {
            return c.close_now().await;
        };
        let m: ControlMsg = match serde_json::from_slice(&auth) {
            Ok(m) => m,
            Err(_) => return c.close(code::INVALID_PAYLOAD, "failed to unmarshal JSON").await,
        };
        if m.typ != "auth" {
            return c.close_now().await;
        }
        let Some(rec) = devices.get(&m.device) else {
            let removed = devices.was_removed(&m.device);
            let reason = if removed { close_code::DEVICE_REMOVED } else { "unknown device" };
            return c.close(close_code::NOT_FOUND, reason).await;
        };
        if !verify(&rec.public_key, &device_auth_message(&m.device, &nonce), &m.sig) {
            return c.close(close_code::BAD_DEVICE_KEY, "bad key").await;
        }

        let dc = Arc::new(DeviceConn { id: rec.id, c: c.clone(), turn: Mutex::default() });
        let ready = {
            let _turn = dc.turn.lock().await;
            let old = self.lock().dev_conns.insert(dc.id.clone(), dc.clone());
            if let Some(old) = old {
                tokio::spawn(
                    async move { old.c.close(code::POLICY_VIOLATION, "replaced by a newer connection").await },
                );
            }
            self.seen(&devices, &dc.id).await;
            write_msg(&c, &ControlMsg { typ: "ready".into(), ..Default::default() }).await
        };
        if ready.is_ok() {
            tokio::join!(self.ping_device(&c), async {
                // The device sends nothing after auth; reading notices it
                // leaving and answers pings.
                while c.message().await.is_ok() {}
                // A close under way ends soon and the pings with it.
                c.close_now().await;
            });
        }
        // Before it goes offline, so "offline" means the time is saved.
        self.seen(&devices, &dc.id).await;
        self.device_gone(&dc).await;
    }

    /// Drops a control socket whose peer stops answering pings.
    async fn ping_device(&self, c: &Ws) {
        loop {
            tokio::select! {
                _ = c.closed().cancelled() => return,
                _ = tokio::time::sleep(self.opts.ping_interval) => {}
            }
            if !c.ping(self.opts.ping_timeout).await {
                return c.close_now().await;
            }
        }
    }

    /// Forgets `dc` as the device's control socket. If it was the current one
    /// and a supporter still waits for the device to answer, that supporter
    /// is told the device went offline.
    async fn device_gone(&self, dc: &Arc<DeviceConn>) {
        let waiting = {
            let mut s = self.lock();
            if s.dev_conns.get(&dc.id).is_some_and(|c| Arc::ptr_eq(c, dc)) {
                s.dev_conns.remove(&dc.id);
                s.dev_busy.get(&dc.id).filter(|b| b.ch.get().is_none()).map(|b| b.sup.clone())
            } else {
                None
            }
        };
        dc.c.close_now().await;
        if let Some(sup) = waiting {
            sup.close(close_code::DEVICE_OFFLINE, "device went offline").await;
        }
    }

    /// Asks the device to open a session socket and joins the supporter to
    /// it.
    pub(crate) async fn serve_supporter_device(
        self: Arc<Self>,
        devices: Arc<Devices>,
        c: Arc<Ws>,
        ip: IpAddr,
        token: String,
        id: String,
    ) {
        if !self.allow_attempt(ip) {
            return c.close(close_code::RATE_LIMITED, "rate limited").await;
        }
        let Some(account) = self.accounts.verify(&token) else {
            return c.close(close_code::BAD_TOKEN, "bad token").await;
        };
        if devices.get(&id).is_none_or(|r| r.account != account) {
            return c.close(close_code::NOT_FOUND, "no such device").await;
        }
        let (sess, dc) = match self.open_session(id, account, &c) {
            Ok(x) => x,
            Err(code) => return c.close(code, "device unavailable").await,
        };
        let incoming = ControlMsg { typ: "incoming".into(), token: sess.token.clone(), ..Default::default() };
        if dc.send(&incoming).await.is_ok() {
            let _ = self.supporter_to_device(&sess, &c).await;
        } else {
            dc.c.close_now().await;
            c.close(close_code::DEVICE_OFFLINE, "device unreachable").await;
        }
        self.release_session(&sess).await;
    }

    async fn supporter_to_device(self: &Arc<Self>, sess: &Arc<DevSession>, c: &Arc<Ws>) -> Result<(), Gone> {
        let (srv, s) = (self.clone(), sess.clone());
        tokio::spawn(async move { srv.pair_device_session(&s).await });
        // Reading from the start notices a supporter that leaves before the
        // device answers.
        let kind = c.next().await?;
        let Some(ch) = sess.ch.get() else {
            c.close(code::POLICY_VIOLATION, "not paired yet").await;
            return Err(Gone);
        };
        binary(c, kind).await?;
        if !ch.wait_ready().await {
            return Err(Gone);
        }
        ch.forward(c, &ch.helper).await?;
        ch.forward_all(c, &ch.helper).await
    }

    /// Reserves the device for a supporter and registers a session token.
    /// `Err` is the close code to refuse with.
    fn open_session(
        &self,
        id: String,
        account: String,
        sup: &Arc<Ws>,
    ) -> Result<(Arc<DevSession>, Arc<DeviceConn>), u16> {
        let mut token = [0; 16];
        rand::rng().fill_bytes(&mut token);
        let now = (self.opts.now)().mono;
        let mut s = self.lock();
        if s.dev_busy.contains_key(&id) {
            return Err(close_code::DEVICE_BUSY);
        }
        let dc = s.dev_conns.get(&id).cloned().ok_or(close_code::DEVICE_OFFLINE)?;
        let sess = Arc::new(DevSession {
            id,
            account,
            token: URL_SAFE_NO_PAD.encode(token),
            sup: sup.clone(),
            expires: now + self.opts.session_token_ttl,
            ch: OnceLock::new(),
            arrived: CancellationToken::new(),
            gone: CancellationToken::new(),
        });
        s.tokens.insert(sess.token.clone(), sess.clone());
        s.dev_busy.insert(sess.id.clone(), sess.clone());
        Ok((sess, dc))
    }

    /// Ends `sess`: the token dies, the device is free again and an already
    /// joined session is torn down.
    async fn release_session(&self, sess: &Arc<DevSession>) {
        {
            let mut s = self.lock();
            s.tokens.remove(&sess.token);
            if s.dev_busy.get(&sess.id).is_some_and(|b| Arc::ptr_eq(b, sess)) {
                s.dev_busy.remove(&sess.id);
            }
        }
        sess.gone.cancel();
        if let Some(ch) = sess.ch.get() {
            self.end(ch).await;
        }
    }

    /// Waits for the device to open its session socket, then tells both
    /// sides they are paired (the supporter first, as for code channels).
    async fn pair_device_session(self: &Arc<Self>, sess: &Arc<DevSession>) {
        let arrived = tokio::select! {
            biased;
            _ = sess.arrived.cancelled() => true,
            _ = sess.gone.cancelled() => return,
            _ = tokio::time::sleep(self.opts.device_answer_timeout) => false,
        };
        if !arrived {
            if self.lock().tokens.remove(&sess.token).is_some() {
                return sess.sup.close(close_code::DEVICE_OFFLINE, "device did not answer").await;
            }
            // The device took the token just now; its socket is being set up.
            tokio::select! {
                biased;
                _ = sess.arrived.cancelled() => {}
                _ = sess.gone.cancelled() => return,
            }
        }
        let Some(ch) = sess.ch.get() else { return };
        let paired = ControlMsg { typ: "paired".into(), supporter: sess.account.clone(), ..Default::default() };
        if write_msg(&sess.sup, &paired).await.is_err() || write_msg(&ch.helper, &paired).await.is_err() {
            return self.end(ch).await;
        }
        ch.ready.cancel();
        self.keep_alive(ch, &sess.sup);
    }

    /// The device's end of a session, joined to the supporter that asked for
    /// it.
    async fn serve_device_session(self: Arc<Self>, c: Arc<Ws>, token: String) {
        let now = (self.opts.now)();
        let joined = {
            let mut s = self.lock();
            // A token works once, also when it has expired.
            s.tokens.remove(&token).filter(|t| now.mono < t.expires).map(|sess| {
                let ch = Channel::new(String::new(), now, c.clone(), Some(sess.sup.clone()));
                let _ = sess.ch.set(ch.clone());
                (sess, ch)
            })
        };
        let Some((sess, ch)) = joined else {
            return c.close(close_code::NOT_FOUND, "unknown or expired token").await;
        };
        sess.arrived.cancel();
        self.keep_alive(&ch, &c);
        let _ = async {
            binary(&c, c.next().await?).await?;
            if !ch.wait_ready().await {
                return Err(Gone);
            }
            ch.forward(&c, &sess.sup).await?;
            ch.forward_all(&c, &sess.sup).await
        }
        .await;
        self.end(&ch).await;
    }
}

async fn register(State(srv): Srv, Extension(ClientIp(ip)): Ip, h: HeaderMap, b: Body) -> Result<StatusCode, Response> {
    #[derive(Deserialize)]
    struct Register {
        #[serde(default)]
        id: String,
        #[serde(with = "gojson::b64", default)]
        public_key: Vec<u8>,
        #[serde(default)]
        name: String,
    }
    let account = srv.rest_account(ip, &h)?;
    let r: Register = body(b).await?;
    if !valid_id(&r.id) || r.public_key.len() != 32 || r.name.is_empty() || r.name.chars().count() > MAX_NAME_CHARS {
        return Err(ws::error(StatusCode::BAD_REQUEST, "bad device"));
    }
    let devices = srv.devices()?;
    let old = devices.get(&r.id);
    let (registered, last_seen) = match &old {
        Some(o) if o.account == account => (o.registered, o.last_seen),
        _ => (Some((srv.opts.now)().wall), None),
    };
    let new_key = old.is_some_and(|o| o.public_key != r.public_key);
    let id = r.id.clone();
    let rec = DeviceRecord { id: r.id, public_key: r.public_key, account, name: r.name, registered, last_seen };
    change(devices, move |d| d.put(rec)).await.map_err(device_error)?;
    if new_key {
        srv.close_device(&id, close_code::BAD_DEVICE_KEY, "key replaced"); // it must authenticate again
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list(State(srv): Srv, Extension(ClientIp(ip)): Ip, h: HeaderMap) -> Result<Response, Response> {
    #[derive(Serialize)]
    struct Entry {
        id: String,
        name: String,
        online: bool,
        #[serde(with = "gojson::time")]
        last_seen: Option<DateTime<Utc>>,
    }
    let account = srv.rest_account(ip, &h)?;
    let recs = srv.devices()?.list(&account);
    let s = srv.lock();
    let devices: Vec<_> = recs
        .into_iter()
        .map(|r| Entry { online: s.dev_conns.contains_key(&r.id), id: r.id, name: r.name, last_seen: r.last_seen })
        .collect();
    Ok(Json(serde_json::json!({ "devices": devices })).into_response())
}

async fn remove(
    State(srv): Srv,
    Extension(ClientIp(ip)): Ip,
    Path(id): Path<String>,
    h: HeaderMap,
) -> Result<StatusCode, Response> {
    let account = srv.rest_account(ip, &h)?;
    let owned = id.clone();
    change(srv.devices()?, move |d| d.delete(&account, &owned)).await.map_err(device_error)?;
    srv.close_device(&id, close_code::NOT_FOUND, close_code::DEVICE_REMOVED);
    Ok(StatusCode::NO_CONTENT)
}

/// A device asks to be dropped, signed with its key.
async fn forget(State(srv): Srv, Extension(ClientIp(ip)): Ip, b: Body) -> Result<StatusCode, Response> {
    #[derive(Deserialize)]
    struct Forget {
        #[serde(default)]
        id: String,
        #[serde(default)]
        time: String,
        #[serde(with = "gojson::b64", default)]
        sig: Vec<u8>,
    }
    if !srv.allow_device_attempt(ip, ATTEMPTS_PER_IP) {
        return Err(ws::error(StatusCode::TOO_MANY_REQUESTS, "rate limited"));
    }
    let r: Forget = body(b).await?;
    let age = DateTime::parse_from_rfc3339(&r.time).map(|t| (srv.opts.now)().wall.signed_duration_since(t));
    if !age.is_ok_and(|a| a.abs() <= FORGET_MAX_SKEW) {
        return Err(ws::error(StatusCode::UNAUTHORIZED, "bad time"));
    }
    let devices = srv.devices()?;
    let unknown = || ws::error(StatusCode::NOT_FOUND, "unknown device");
    let rec = devices.get(&r.id).ok_or_else(unknown)?;
    if !verify(&rec.public_key, &forget_message(&r.id, &r.time), &r.sig) {
        return Err(ws::error(StatusCode::UNAUTHORIZED, "bad signature"));
    }
    let id = r.id.clone();
    change(devices, move |d| d.forget(&r.id)).await.map_err(|e| {
        if matches!(e, DeviceError::NoSuchDevice) {
            unknown()
        } else {
            device_error(e)
        }
    })?;
    srv.close_device(&id, close_code::NOT_FOUND, "device forgotten");
    Ok(StatusCode::NO_CONTENT)
}

async fn device(State(srv): Srv, Extension(ClientIp(ip)): Ip, req: Request) -> Response {
    let devices = match srv.devices() {
        Ok(d) => d.clone(),
        Err(r) => return r,
    };
    let stop = srv.stop.clone();
    ws::accept(req, MAX_BODY, &stop, move |c| srv.serve_device(devices, c, ip))
}

async fn device_session(State(srv): Srv, req: Request) -> Response {
    let (stop, token) = (srv.stop.clone(), query(&req, "token").unwrap_or_default());
    ws::accept(req, MAX_MESSAGE, &stop, move |c| srv.serve_device_session(c, token))
}

#[cfg(test)]
impl Server {
    pub(crate) fn device_busy(&self, id: &str) -> bool {
        self.lock().dev_busy.contains_key(id)
    }
}
