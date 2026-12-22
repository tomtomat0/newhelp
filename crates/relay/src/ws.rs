//! The server side of a WebSocket (RFC 6455, no extensions). Unlike what a
//! general library offers, it reads a message piece by piece and writes it in
//! small frames, so that a large message on a slow link shows progress and
//! pings pass in between.

use axum::{
    body::Body,
    extract::Request,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Version},
    response::Response,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use nh_core::CancellationToken;
use std::{
    future::Future,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf},
    sync::{watch, Mutex},
    time::timeout,
};

/// Close codes, besides the relay's own in `nh_core::relay_client`.
pub mod code {
    pub const NORMAL: u16 = 1000;
    pub const PROTOCOL_ERROR: u16 = 1002;
    pub const UNSUPPORTED_DATA: u16 = 1003;
    pub const INVALID_PAYLOAD: u16 = 1007;
    pub const POLICY_VIOLATION: u16 = 1008;
    pub const MESSAGE_TOO_BIG: u16 = 1009;
    pub const TRY_AGAIN_LATER: u16 = 1013;
}

/// The most that is read or written at a time.
const CHUNK: usize = 32 << 10;
const MAX_CONTROL: u64 = 125;
/// Bounds writing a close or pong frame, and waiting for the peer's close.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

const FIN: u8 = 0x80;
const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

type Io = TokioIo<Upgraded>;

/// The connection is over, whatever the reason; everything was done about it.
#[derive(Debug)]
pub struct Gone;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Binary,
}

/// Why reading ended.
enum End {
    /// The connection failed.
    Lost,
    /// The peer's close frame, with its payload.
    Closed(Vec<u8>),
    /// The peer broke the rules: close with this code and reason.
    Bad(u16, String),
}

impl From<io::Error> for End {
    fn from(_: io::Error) -> End {
        End::Lost
    }
}

/// The reading half and where it is in the current message.
struct Rd {
    io: BufReader<ReadHalf<Io>>,
    fin: bool, // the current frame is the message's last
    left: u64, // payload of the current frame still to come
    size: u64, // of the message so far, with the current frame
    mask: [u8; 4],
}

/// One connection. One task reads; any may write, ping or close.
pub struct Ws {
    rd: Mutex<Option<Rd>>,
    wr: Mutex<Option<WriteHalf<Io>>>,
    limit: u64,
    closing: AtomicBool, // a close has begun; no more data is sent
    peer_closed: CancellationToken,
    closed: CancellationToken,
    pings: AtomicU64,
    pong: watch::Sender<u64>, // the last ping answered
}

impl Ws {
    fn new(io: Io, limit: usize, stop: &CancellationToken) -> Ws {
        let (r, w) = tokio::io::split(io);
        Ws {
            rd: Mutex::new(Some(Rd {
                io: BufReader::with_capacity(CHUNK, r),
                fin: true,
                left: 0,
                size: 0,
                mask: [0; 4],
            })),
            wr: Mutex::new(Some(w)),
            limit: limit as u64,
            closing: AtomicBool::new(false),
            peer_closed: CancellationToken::new(),
            closed: stop.child_token(),
            pings: AtomicU64::new(0),
            pong: watch::Sender::new(0),
        }
    }

    /// Cancelled once the connection is over.
    pub fn closed(&self) -> &CancellationToken {
        &self.closed
    }

    /// Waits for the next message; its content is read with [`Ws::chunk`],
    /// to the end, before the next call. Pings are answered, and pongs
    /// noticed, only while this or `chunk` runs.
    pub async fn next(&self) -> Result<Kind, Gone> {
        self.read(async |rd: &mut Rd| {
            let op = self.data_frame(rd).await?;
            rd.size = rd.left;
            self.check_size(rd)?;
            match op {
                TEXT => Ok(Kind::Text),
                BINARY => Ok(Kind::Binary),
                _ => Err(End::Bad(
                    code::PROTOCOL_ERROR,
                    "received continuation frame without text or binary frame".into(),
                )),
            }
        })
        .await
    }

    /// Appends the next part of the message to `b`; false at its end.
    pub async fn chunk(&self, b: &mut Vec<u8>) -> Result<bool, Gone> {
        self.read(async |rd: &mut Rd| {
            while rd.left == 0 {
                if rd.fin {
                    return Ok(false);
                }
                if self.data_frame(rd).await? != CONTINUATION {
                    return Err(End::Bad(
                        code::PROTOCOL_ERROR,
                        "received new data message without finishing the previous message".into(),
                    ));
                }
                rd.size = rd.size.saturating_add(rd.left);
                self.check_size(rd)?;
            }
            let start = b.len();
            let want = rd.left.min(CHUNK as u64);
            b.reserve(want as usize);
            let n = (&mut rd.io).take(want).read_buf(b).await?;
            if n == 0 {
                return Err(End::Lost);
            }
            for (i, x) in b[start..].iter_mut().enumerate() {
                *x ^= rd.mask[i % 4];
            }
            rd.mask.rotate_left(n % 4);
            rd.left -= n as u64;
            Ok(true)
        })
        .await
    }

    /// The next message, whole.
    pub async fn message(&self) -> Result<Vec<u8>, Gone> {
        self.next().await?;
        let mut b = Vec::new();
        while self.chunk(&mut b).await? {}
        Ok(b)
    }

    async fn read<T>(&self, f: impl AsyncFnOnce(&mut Rd) -> Result<T, End>) -> Result<T, Gone> {
        let r = tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(End::Lost),
            r = async {
                match self.rd.lock().await.as_mut() {
                    Some(rd) => f(rd).await,
                    None => Err(End::Lost),
                }
            } => r,
        };
        match r {
            Ok(v) => return Ok(v),
            Err(End::Lost) => self.closed.cancel(),
            Err(End::Closed(payload)) => {
                self.peer_closed.cancel();
                // If this side is closing too, `close` finishes it.
                if !self.closing.swap(true, SeqCst) {
                    let _ = self.frame(FIN | CLOSE, &payload, Some(CONTROL_TIMEOUT)).await;
                    self.closed.cancel();
                }
            }
            Err(End::Bad(code, reason)) => self.close(code, &reason).await,
        }
        Err(Gone)
    }

    fn check_size(&self, rd: &Rd) -> Result<(), End> {
        if rd.size > self.limit {
            return Err(End::Bad(code::MESSAGE_TOO_BIG, format!("read limited at {} bytes", self.limit + 1)));
        }
        Ok(())
    }

    /// Reads up to the next data frame's payload, dealing with the control
    /// frames before it, and returns its opcode.
    async fn data_frame(&self, rd: &mut Rd) -> Result<u8, End> {
        let bad = |s: String| Err(End::Bad(code::PROTOCOL_ERROR, s));
        loop {
            let (b0, b1) = (rd.io.read_u8().await?, rd.io.read_u8().await?);
            let len = match b1 & 0x7f {
                126 => rd.io.read_u16().await?.into(),
                127 => rd.io.read_u64().await?,
                n => n.into(),
            };
            if b0 & 0x70 != 0 {
                return bad("received header with unexpected rsv bits set".into());
            }
            if b1 & 0x80 == 0 {
                return Err(End::Lost); // a client must mask
            }
            rd.io.read_exact(&mut rd.mask).await?;
            let op = b0 & 0x0f;
            match op {
                CONTINUATION | TEXT | BINARY => {
                    rd.fin = b0 & FIN != 0;
                    rd.left = len;
                    return Ok(op);
                }
                CLOSE | PING | PONG => {}
                _ => return bad(format!("received unknown opcode {op}")),
            }
            if len > MAX_CONTROL {
                return bad(format!("received control frame payload with invalid length: {len}"));
            }
            if b0 & FIN == 0 {
                return bad("received fragmented control frame".into());
            }
            let mut p = vec![0; len as usize];
            timeout(CONTROL_TIMEOUT, rd.io.read_exact(&mut p)).await.map_err(|_| End::Lost)??;
            for (i, x) in p.iter_mut().enumerate() {
                *x ^= rd.mask[i % 4];
            }
            match op {
                PING => {
                    let sent = self.frame(FIN | PONG, &p, Some(CONTROL_TIMEOUT)).await;
                    if sent.is_err() && !self.closing.load(SeqCst) {
                        return Err(End::Lost);
                    }
                }
                PONG => {
                    if let Some(n) = std::str::from_utf8(&p).ok().and_then(|s| s.parse().ok()) {
                        self.pong.send_replace(n);
                    }
                }
                _ if valid_close(&p) => return Err(End::Closed(p)),
                _ => return bad("received invalid close payload".into()),
            }
        }
    }

    pub async fn write_text(&self, s: &str) -> Result<(), Gone> {
        self.frame(FIN | TEXT, s.as_bytes(), None).await
    }

    /// Writes a binary message in frames of at most [`CHUNK`] bytes, calling
    /// `progressed` after each. Only one task at a time may do this.
    pub async fn write_binary(&self, mut b: &[u8], progressed: impl Fn()) -> Result<(), Gone> {
        let mut op = BINARY;
        loop {
            let (now, later) = b.split_at(b.len().min(CHUNK));
            self.frame(if later.is_empty() { FIN | op } else { op }, now, None).await?;
            progressed();
            if later.is_empty() {
                return Ok(());
            }
            (b, op) = (later, CONTINUATION);
        }
    }

    /// Writes one frame. If it is not written within `limit`, the connection
    /// is given up, unless it was still waiting for another write to end.
    async fn frame(&self, head: u8, payload: &[u8], limit: Option<Duration>) -> Result<(), Gone> {
        let mut buf = Vec::with_capacity(payload.len() + 10);
        buf.push(head);
        match payload.len() {
            n @ 0..=125 => buf.push(n as u8),
            n @ 126..=0xffff => {
                buf.push(126);
                buf.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                buf.push(127);
                buf.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        buf.extend_from_slice(payload);
        let started = AtomicBool::new(false);
        let write = async {
            let mut wr = self.wr.lock().await;
            if self.closing.load(SeqCst) && head & 0x0f != CLOSE {
                return Ok(false);
            }
            let Some(wr) = wr.as_mut() else { return Ok(false) };
            started.store(true, SeqCst);
            wr.write_all(&buf).await?;
            wr.flush().await?;
            io::Result::Ok(true)
        };
        let r = tokio::select! {
            biased;
            _ = self.closed.cancelled() => return Err(Gone),
            r = timeout(limit.unwrap_or(Duration::MAX), write) => r,
        };
        match r {
            Ok(Ok(true)) => return Ok(()),
            Ok(Ok(false)) => {}
            Ok(Err(_)) => self.closed.cancel(),
            Err(_) if started.load(SeqCst) => self.closed.cancel(), // half a frame is on its way
            Err(_) => {}
        }
        Err(Gone)
    }

    /// Whether the peer answers a ping within `limit`. It is noticed only
    /// while another task reads.
    pub async fn ping(&self, limit: Duration) -> bool {
        let n = self.pings.fetch_add(1, SeqCst) + 1;
        let mut pong = self.pong.subscribe();
        let answered = async {
            self.frame(FIN | PING, n.to_string().as_bytes(), Some(limit)).await.is_ok()
                && pong.wait_for(|v| *v == n).await.is_ok()
        };
        tokio::select! {
            _ = self.closed.cancelled() => false,
            r = timeout(limit, answered) => r.unwrap_or(false),
        }
    }

    /// Closes the connection: sends a close frame, waits for the peer's and
    /// ends. Takes at most 10 seconds. If a close is under way already, waits
    /// for that one.
    pub async fn close(&self, code: u16, reason: &str) {
        if self.closing.swap(true, SeqCst) {
            let _ = timeout(3 * CONTROL_TIMEOUT, self.closed.cancelled()).await;
            return;
        }
        let payload = [&code.to_be_bytes()[..], reason.as_bytes()].concat();
        if self.frame(FIN | CLOSE, &payload, Some(CONTROL_TIMEOUT)).await.is_ok() {
            // Another task may be reading; then that one sees the peer's close.
            let drained = async {
                let mut rd = self.rd.lock().await;
                let Some(rd) = rd.as_mut() else { return };
                while discard(rd).await.is_ok() && self.data_frame(rd).await.is_ok() {}
            };
            tokio::select! {
                _ = self.closed.cancelled() => {}
                _ = self.peer_closed.cancelled() => {}
                _ = timeout(CONTROL_TIMEOUT, drained) => {}
            }
        }
        self.closed.cancel();
    }

    /// Ends the connection at once, without a word to the peer (who may be
    /// gone). If a close is under way already, waits for that one.
    pub async fn close_now(&self) {
        if self.closing.swap(true, SeqCst) {
            let _ = timeout(3 * CONTROL_TIMEOUT, self.closed.cancelled()).await;
        }
        self.closed.cancel();
    }

    /// Closes the socket once the connection is over.
    async fn release(&self) {
        self.closed.cancelled().await;
        self.rd.lock().await.take();
        if let Some(mut w) = self.wr.lock().await.take() {
            let _ = timeout(Duration::from_secs(1), w.shutdown()).await;
        }
    }
}

/// Reads past the rest of the current frame.
async fn discard(rd: &mut Rd) -> io::Result<()> {
    while rd.left > 0 {
        let n = (rd.io.fill_buf().await?.len() as u64).min(rd.left);
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        rd.io.consume(n as usize);
        rd.left -= n;
    }
    Ok(())
}

fn valid_close(p: &[u8]) -> bool {
    match p {
        [] => true,
        [a, b, ..] => matches!(u16::from_be_bytes([*a, *b]), 1000..=1003 | 1007..=1014 | 3000..=4999),
        _ => false,
    }
}

/// An error answer with a line of text.
pub fn error(status: StatusCode, text: impl std::fmt::Display) -> Response {
    let mut r = Response::new(Body::from(format!("{text}\n")));
    *r.status_mut() = status;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    r.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

/// Answers a WebSocket handshake and, if it is valid, runs `serve` with the
/// connection in a task of its own; the connection ends with it. Messages
/// over `limit` bytes are refused. A web page of another origin is refused.
/// Cancelling `stop` ends the connection at once.
pub fn accept<F>(
    mut req: Request,
    limit: usize,
    stop: &CancellationToken,
    serve: impl FnOnce(Arc<Ws>) -> F + Send + 'static,
) -> Response
where
    F: Future<Output = ()> + Send,
{
    let key = match verify(&req) {
        Ok(k) => k,
        Err((status, text)) => {
            let mut r = error(status, format!("WebSocket protocol violation: {text}"));
            match status {
                StatusCode::UPGRADE_REQUIRED => upgrade_headers(r.headers_mut()),
                StatusCode::BAD_REQUEST => {
                    drop(r.headers_mut().insert(header::SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13")))
                }
                _ => {}
            }
            return r;
        }
    };
    let Ok(accept) =
        HeaderValue::from_str(&tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes()))
    else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "");
    };
    let upgrade = hyper::upgrade::on(&mut req);
    let stop = stop.clone();
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let ws = Arc::new(Ws::new(TokioIo::new(io), limit, &stop));
        tokio::join!(ws.release(), async {
            serve(ws.clone()).await;
            ws.close_now().await;
        });
    });
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    upgrade_headers(r.headers_mut());
    r.headers_mut().insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    r
}

fn upgrade_headers(h: &mut HeaderMap) {
    h.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

/// Checks the handshake and returns its key.
fn verify(req: &Request) -> Result<String, (StatusCode, String)> {
    let h = req.headers();
    let has = |name: header::HeaderName, token: &str| {
        h.get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|t| t.trim().eq_ignore_ascii_case(token))
    };
    let text = |name: header::HeaderName| h.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if req.version() < Version::HTTP_11 {
        return Err((StatusCode::UPGRADE_REQUIRED, "handshake request must be at least HTTP/1.1".into()));
    }
    if !has(header::CONNECTION, "Upgrade") {
        return Err((StatusCode::UPGRADE_REQUIRED, "Connection header does not contain Upgrade".into()));
    }
    if !has(header::UPGRADE, "websocket") {
        return Err((StatusCode::UPGRADE_REQUIRED, "Upgrade header does not contain websocket".into()));
    }
    if req.method() != Method::GET {
        return Err((StatusCode::METHOD_NOT_ALLOWED, "handshake request method is not GET".into()));
    }
    if text(header::SEC_WEBSOCKET_VERSION) != "13" {
        return Err((StatusCode::BAD_REQUEST, "only version 13 is supported".into()));
    }
    let key = text(header::SEC_WEBSOCKET_KEY).trim();
    if h.get_all(header::SEC_WEBSOCKET_KEY).iter().count() != 1 || STANDARD.decode(key).map_or(true, |k| k.len() != 16)
    {
        return Err((StatusCode::BAD_REQUEST, "want one Sec-WebSocket-Key of 16 bytes in base64".into()));
    }
    let origin = text(header::ORIGIN);
    if h.contains_key(header::ORIGIN) && !origin.is_empty()
        || h.get(header::ORIGIN).is_some_and(|o| o.to_str().is_err())
    {
        let host =
            origin.split_once("://").map_or("", |(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
        if host.is_empty() || !host.eq_ignore_ascii_case(text(header::HOST)) {
            return Err((StatusCode::FORBIDDEN, "the request comes from a page of another host".into()));
        }
    }
    Ok(key.into())
}
