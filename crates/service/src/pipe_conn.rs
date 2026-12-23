//! The connection over a session's pipe, on both systems.

use async_trait::async_trait;
use nh_core::{
    link::MAX_FRAME,
    transport::{ConnError, MsgConn, StreamConn},
};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::task_tracker::TaskTrackerToken;

/// A connection over a pipe or socket whose handle goes when it is closed: only
/// then does the other end see it.
pub(crate) struct PipeConn<S> {
    open: Mutex<Option<Arc<Open<S>>>>,
}

struct Open<S> {
    stream: StreamConn<S>,
    /// Lets the server wait for the end of the connection.
    _live: Option<TaskTrackerToken>,
}

impl<S: AsyncRead + AsyncWrite + Send + 'static> PipeConn<S> {
    pub fn new(stream: S, live: Option<TaskTrackerToken>) -> Arc<PipeConn<S>> {
        let open = Open { stream: StreamConn::new(stream, MAX_FRAME), _live: live };
        Arc::new(PipeConn { open: Mutex::new(Some(Arc::new(open))) })
    }

    fn open(&self) -> Result<Arc<Open<S>>, ConnError> {
        self.open.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or(ConnError::Closed)
    }
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Send + 'static> MsgConn for PipeConn<S> {
    async fn read(&self) -> Result<Vec<u8>, ConnError> {
        self.open()?.stream.read().await
    }

    async fn write(&self, b: &[u8]) -> Result<(), ConnError> {
        self.open()?.stream.write(b).await
    }

    async fn close(&self) {
        if let Ok(open) = self.open() {
            open.stream.close().await; // ends the reads and writes, which hold the pipe
            self.open.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}
