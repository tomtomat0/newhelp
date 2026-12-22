//! The message-oriented connection every NewHelp component uses, with
//! implementations over a WebSocket, a framed byte stream (a named pipe), and
//! memory (for tests). The local-network one is in [`crate::lan`].
//!
//! Dropping a `read` future loses nothing: the next `read` goes on where it
//! was. A `write` that is dropped may still be sent.

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf},
    net::TcpStream,
    sync::{mpsc, Mutex},
};
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::{
    tungstenite::{
        protocol::{frame::coding::CloseCode, CloseFrame},
        Error as WsError, Message,
    },
    WebSocketStream,
};
use tokio_util::{
    bytes::Bytes,
    codec::{FramedRead, FramedWrite, LengthDelimitedCodec},
};

/// The largest message a relay connection accepts.
pub const MAX_MESSAGE: usize = 8 << 20;

/// How long closing waits for the peer to close too.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    /// The peer closed the connection normally, or this side did.
    #[error("connection closed")]
    Closed,
    /// The peer closed the WebSocket with this code.
    #[error("connection closed with code {code}: {reason}")]
    CloseCode { code: u16, reason: String },
    #[error("message of {0} bytes is over the limit")]
    TooLarge(usize),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Other(String),
}

/// A reliable, ordered connection carrying discrete messages. Reading and
/// writing may happen at the same time.
#[async_trait]
pub trait MsgConn: Send + Sync {
    async fn read(&self) -> Result<Vec<u8>, ConnError>;
    async fn write(&self, b: &[u8]) -> Result<(), ConnError>;
    /// Closes the connection once what was written is on its way; a pending
    /// or later `read` ends. Closing twice is fine.
    async fn close(&self);
}

pub type DynConn = Arc<dyn MsgConn>;

/// A WebSocket client connection's byte stream.
pub enum ClientStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

macro_rules! each {
    ($self:ident, $s:ident => $e:expr) => {
        match $self.get_mut() {
            ClientStream::Plain($s) => $e,
            ClientStream::Tls($s) => $e,
        }
    };
}

impl AsyncRead for ClientStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        each!(self, s => std::pin::Pin::new(s).poll_read(cx, buf))
    }
}

impl AsyncWrite for ClientStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        each!(self, s => std::pin::Pin::new(s).poll_write(cx, buf))
    }
    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        each!(self, s => std::pin::Pin::new(s).poll_flush(cx))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        each!(self, s => std::pin::Pin::new(s).poll_shutdown(cx))
    }
}

pub type ClientWs = WebSocketStream<ClientStream>;

/// A [`MsgConn`] of binary WebSocket messages. A read must be pending for the
/// relay's keepalive pings to be answered.
pub struct WsConn {
    tx: Mutex<futures_util::stream::SplitSink<ClientWs, Message>>,
    rx: Mutex<futures_util::stream::SplitStream<ClientWs>>,
}

impl WsConn {
    pub fn new(ws: ClientWs) -> WsConn {
        let (tx, rx) = ws.split();
        WsConn { tx: Mutex::new(tx), rx: Mutex::new(rx) }
    }

    /// Writes a text message (the relay's control messages).
    pub async fn write_text(&self, s: String) -> Result<(), ConnError> {
        self.tx.lock().await.send(Message::text(s)).await.map_err(ws_err)
    }

    /// The next text (`Ok(Err(text))`) or binary (`Ok(Ok(bytes))`) message.
    pub async fn read_any(&self) -> Result<Result<Vec<u8>, String>, ConnError> {
        let mut rx = self.rx.lock().await;
        loop {
            match rx.next().await {
                None => return Err(ConnError::Closed),
                Some(Err(e)) => return Err(ws_err(e)),
                Some(Ok(Message::Binary(b))) => return Ok(Ok(b.into())),
                Some(Ok(Message::Text(s))) => return Ok(Err(s.to_string())),
                Some(Ok(Message::Close(f))) => {
                    return Err(match f {
                        Some(f) if f.code != CloseCode::Normal => {
                            ConnError::CloseCode { code: f.code.into(), reason: f.reason.to_string() }
                        }
                        _ => ConnError::Closed,
                    })
                }
                Some(Ok(_)) => {} // ping (answered by the next poll), pong
            }
        }
    }
}

fn ws_err(e: WsError) -> ConnError {
    match e {
        WsError::ConnectionClosed | WsError::AlreadyClosed => ConnError::Closed,
        WsError::Io(e) => ConnError::Io(e),
        e => ConnError::Other(e.to_string()),
    }
}

#[async_trait]
impl MsgConn for WsConn {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        self.read_any().await.map(|m| m.unwrap_or_else(String::into_bytes))
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        self.tx.lock().await.send(Message::binary(b.to_vec())).await.map_err(ws_err)
    }

    async fn close(&self) {
        let _ = tokio::time::timeout(CLOSE_WAIT, async {
            let frame = CloseFrame { code: CloseCode::Normal, reason: "".into() };
            if self.tx.lock().await.send(Message::Close(Some(frame))).await.is_err() {
                return;
            }
            // Dropping the socket with data unread could cut off what was
            // sent: wait for the peer's close.
            let mut rx = self.rx.lock().await;
            while let Some(Ok(_)) = rx.next().await {}
        })
        .await;
    }
}

/// A [`MsgConn`] on a byte stream: each message is a 4-byte big-endian length
/// followed by that many bytes.
pub struct StreamConn<S> {
    rx: Mutex<FramedRead<ReadHalf<S>, LengthDelimitedCodec>>,
    tx: Mutex<FramedWrite<WriteHalf<S>, LengthDelimitedCodec>>,
    max: usize,
    closed: crate::CancellationToken,
}

impl<S: AsyncRead + AsyncWrite + Send> StreamConn<S> {
    /// A frame longer than `max` fails the read and closes the connection; a
    /// longer write is refused without writing.
    pub fn new(s: S, max: usize) -> StreamConn<S> {
        let (r, w) = tokio::io::split(s);
        let codec = LengthDelimitedCodec::builder().max_frame_length(max).new_codec();
        StreamConn {
            rx: Mutex::new(FramedRead::new(r, codec.clone())),
            tx: Mutex::new(FramedWrite::new(w, codec)),
            max,
            closed: crate::CancellationToken::new(),
        }
    }
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Send> MsgConn for StreamConn<S> {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        let r = tokio::select! {
            biased;
            _ = self.closed.cancelled() => return Err(ConnError::Closed),
            r = async { self.rx.lock().await.next().await } => r,
        };
        match r {
            None => Err(ConnError::Closed),
            Some(Ok(b)) => Ok(b.into()),
            Some(Err(e)) => {
                self.close().await;
                Err(e.into())
            }
        }
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        if b.len() > self.max {
            return Err(ConnError::TooLarge(b.len()));
        }
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(ConnError::Closed),
            r = async { self.tx.lock().await.send(Bytes::copy_from_slice(b)).await } => Ok(r?),
        }
    }

    async fn close(&self) {
        self.closed.cancel(); // before the shutdown, which waits for a blocked write
        let _ =
            tokio::time::timeout(CLOSE_WAIT, async { SinkExt::<Bytes>::close(&mut *self.tx.lock().await).await }).await;
    }
}

/// One side of an in-memory connection.
struct PipeEnd {
    tx: std::sync::Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    closed: crate::CancellationToken,
}

/// An in-memory connected pair. Closing one side makes the other side's read
/// return [`ConnError::Closed`] once already-queued messages are drained.
pub fn pipe() -> (DynConn, DynConn) {
    let (atx, arx) = mpsc::channel(64);
    let (btx, brx) = mpsc::channel(64);
    let end = |tx, rx| {
        Arc::new(PipeEnd { tx: std::sync::Mutex::new(Some(tx)), rx: Mutex::new(rx), closed: Default::default() })
    };
    (end(atx, brx), end(btx, arx))
}

#[async_trait]
impl MsgConn for PipeEnd {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(ConnError::Closed),
            m = async { self.rx.lock().await.recv().await } => m.ok_or(ConnError::Closed),
        }
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        let tx = self.tx.lock().unwrap().clone().ok_or(ConnError::Closed)?;
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(ConnError::Closed),
            r = tx.send(b.to_vec()) => r.map_err(|_| ConnError::Closed),
        }
    }

    async fn close(&self) {
        self.closed.cancel();
        self.tx.lock().unwrap().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pipe_drains_then_closes() {
        let (a, b) = pipe();
        a.write(b"hi").await.unwrap();
        a.close().await;
        assert_eq!(b.read().await.unwrap(), b"hi");
        assert!(matches!(b.read().await, Err(ConnError::Closed)));
        assert!(a.write(b"x").await.is_err());
    }

    #[tokio::test]
    async fn stream_round_trip_and_limit() {
        let (a, b) = tokio::io::duplex(1000);
        let (a, b) = (Arc::new(StreamConn::new(a, 1 << 20)), StreamConn::new(b, 1 << 20));
        let big = vec![7u8; 70_000];
        let (a2, big2) = (a.clone(), big.clone());
        let w = tokio::spawn(async move {
            for m in [&b"hello"[..], b"", &big2] {
                a2.write(m).await.unwrap();
            }
        });
        assert_eq!(b.read().await.unwrap(), b"hello");
        assert_eq!(b.read().await.unwrap(), b"");
        // A dropped read loses nothing.
        let _ = tokio::time::timeout(Duration::from_micros(1), b.read()).await.map(|r| assert_eq!(r.unwrap(), big));
        w.await.unwrap();
        a.close().await;
        assert!(matches!(a.write(&vec![0; 2 << 20]).await, Err(ConnError::TooLarge(_))));

        let (c, d) = tokio::io::duplex(1000);
        let (c, d) = (StreamConn::new(c, 100), StreamConn::new(d, 16));
        c.write(&[0; 17]).await.unwrap();
        assert!(d.read().await.is_err());
        assert!(d.read().await.is_err());
    }

    #[tokio::test]
    async fn close_ends_a_pending_read() {
        let (a, _keep) = tokio::io::duplex(10);
        let a = Arc::new(StreamConn::new(a, 16));
        let a2 = a.clone();
        let r = tokio::spawn(async move { a2.read().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        a.close().await;
        assert!(r.await.unwrap().is_err());
    }
}
