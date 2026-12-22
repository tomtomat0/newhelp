//! The connection between the NewHelp service and its session part (the agent
//! role in each logged-on user's session): one [`Envelope`] per frame on the
//! session's named pipe, at most [`MAX_FRAME`] bytes.
//!
//! Either side may send a request (an envelope with an ID), which the other
//! side answers with one of the reply types (answer, image, ack, error) and
//! the same ID, or a notification (no ID), which gets no reply.
//!
//! Service → part:
//!
//! | type | body | |
//! |---|---|---|
//! | status | Status | notification: who may connect, whether a session runs, its mode, screen view |
//! | activity | Activity | notification: one line of the session's activity |
//! | ask_allow | AskAllow | request → answer: may the supporter connect (after the client ended a session) |
//! | ask_screen | AskScreen | request → answer: may the supporter see the screen |
//! | capture | | request → image (proto Image) or error: a picture of the screen |
//! | summary | Summary | request → ack once the client has read it (OK) |
//! | off | | notification: permanent access is off, close everything and exit |
//!
//! Part → service (the first message is always part_hello):
//!
//! | type | body | |
//! |---|---|---|
//! | part_hello | PartHello | notification: "part" (the tray) or "turn_off" (agent --turn-off, which may then only send turn_off) |
//! | end_session | EndSession | request → ack: the client ended the session (and maybe turns access off) |
//! | turn_off | | request → ack once the PC's pairing is deleted, or error |
//! | screen_toggle | ScreenToggle | request → ack: the client switched screen view on or off |
//! | idle | Idle | notification: seconds since the client last touched the PC |

use crate::{
    gojson::is_default,
    proto::{self, Envelope, ErrorMsg, Mode},
    transport::DynConn,
    CancellationToken,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::value::{to_raw_value, RawValue};
use std::{collections::HashMap, future::Future, sync::Arc, sync::Mutex, time::Duration};
use tokio::sync::oneshot;

/// The largest message on the pipe (a screenshot fits).
pub const MAX_FRAME: usize = 8 << 20;

pub mod typ {
    // service → part
    pub const STATUS: &str = "status";
    pub const ACTIVITY: &str = "activity";
    pub const ASK_ALLOW: &str = "ask_allow";
    pub const ASK_SCREEN: &str = "ask_screen";
    pub const CAPTURE: &str = "capture";
    pub const SUMMARY: &str = "summary";
    pub const OFF: &str = "off";
    // part → service
    pub const PART_HELLO: &str = "part_hello";
    pub const END_SESSION: &str = "end_session";
    pub const TURN_OFF: &str = "turn_off";
    pub const SCREEN_TOGGLE: &str = "screen_toggle";
    pub const IDLE: &str = "idle";
    // replies
    pub const ANSWER: &str = "answer";
    pub const IMAGE: &str = "image";
    pub const ACK: &str = "ack";
    pub const ERROR: &str = "error";
}

/// The session part's first message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartHello {
    pub kind: PartKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    Part,
    TurnOff,
}

/// Tells the part about permanent access and the running session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub supporter: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub screen_on: bool,
    #[serde(default)]
    pub lang: String,
}

/// One line of a session's activity, already localized, with the time in
/// front ("15:04  ").
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Activity {
    pub line: String,
}

/// Asks whether `supporter` may connect in `mode`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskAllow {
    pub supporter: String,
    pub mode: Mode,
}

/// Asks whether `supporter` may see the screen; `note` says why ("" if nothing).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AskScreen {
    pub supporter: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub note: String,
}

/// The reply to [`AskAllow`] and [`AskScreen`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub yes: bool,
}

/// Ends the running session; `turn_off` also turns permanent access off.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EndSession {
    #[serde(default)]
    pub turn_off: bool,
}

/// Switches screen view for the running session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScreenToggle {
    #[serde(default)]
    pub on: bool,
}

/// How long the client has not touched the PC.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Idle {
    #[serde(default)]
    pub sec: i64,
}

/// A session the client may have missed: when, with whom and what was done
/// (localized lines with the time in front).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub supporter: String,
    #[serde(default, deserialize_with = "crate::gojson::null_default")]
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("link: connection closed")]
    Closed,
    /// An error reply.
    #[error("{0}")]
    Remote(String),
    #[error("link: {0}")]
    Failed(String),
}

/// Bounds every write.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// A message's type and body, for a reply. Made with [`Reply::new`].
pub struct Reply {
    typ: &'static str,
    body: Option<Box<RawValue>>,
}

impl Reply {
    pub fn new<T: Serialize>(typ: &'static str, body: &T) -> Reply {
        Reply { typ, body: to_raw_value(body).ok() }
    }
    pub fn ack() -> Reply {
        Reply { typ: typ::ACK, body: None }
    }
    pub fn error(message: impl Into<String>) -> Reply {
        Reply::new(typ::ERROR, &ErrorMsg { message: message.into() })
    }
}

struct State {
    next_id: u64,
    waiters: HashMap<String, oneshot::Sender<Envelope>>,
}

/// One end of the link. One reader ([`Conn::run`]) dispatches replies to the
/// requests waiting for them and passes everything else to the handler.
pub struct Conn {
    c: DynConn,
    state: Mutex<State>,
    done: CancellationToken,
}

impl Conn {
    pub fn new(c: DynConn) -> Arc<Conn> {
        Arc::new(Conn {
            c,
            state: Mutex::new(State { next_id: 0, waiters: HashMap::new() }),
            done: CancellationToken::new(),
        })
    }

    /// Reads until the connection fails or is closed (dropping the future
    /// closes it too), then fails every waiting request. `handle` gets every
    /// message that is not a reply to one of this side's requests, in order;
    /// if it returns a reply and the message had an ID, that is sent back
    /// (`None` sends nothing, and the answer may come later through
    /// [`Conn::reply`]). `handle` must not wait for a reply on this Conn.
    pub async fn run<H, F>(self: &Arc<Self>, mut handle: H) -> LinkError
    where
        H: FnMut(Envelope) -> F,
        F: Future<Output = Option<Reply>>,
    {
        struct CloseOnDrop<'a>(&'a Arc<Conn>);
        impl Drop for CloseOnDrop<'_> {
            fn drop(&mut self) {
                self.0.close();
            }
        }
        let _close = CloseOnDrop(self);
        loop {
            let b = tokio::select! {
                _ = self.done.cancelled() => return LinkError::Closed,
                r = self.c.read() => match r {
                    Ok(b) => b,
                    Err(e) => return LinkError::Failed(e.to_string()),
                },
            };
            let env = match proto::decode(&b) {
                Ok(e) => e,
                Err(e) => return LinkError::Failed(e.to_string()),
            };
            if !env.id.is_empty() && matches!(env.typ.as_str(), typ::ANSWER | typ::IMAGE | typ::ACK | typ::ERROR) {
                let w = self.state.lock().unwrap().waiters.remove(&env.id);
                if let Some(w) = w {
                    let _ = w.send(env);
                }
                continue; // a late reply is dropped
            }
            let id = env.id.clone();
            if let Some(r) = handle(env).await {
                if !id.is_empty() {
                    if let Err(e) = self.reply(&id, r).await {
                        return e;
                    }
                }
            }
        }
    }

    /// Cancelled once the connection is closed.
    pub fn done(&self) -> &CancellationToken {
        &self.done
    }

    /// Sends `typ` with `body` and waits for its reply, without a time limit.
    /// An error reply is [`LinkError::Remote`]. Dropping the future forgets
    /// the request.
    pub async fn request<T: Serialize>(&self, typ: &str, body: Option<&T>) -> Result<Envelope, LinkError> {
        struct Forget<'a>(&'a Conn, String);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                self.0.state.lock().unwrap().waiters.remove(&self.1);
            }
        }
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut st = self.state.lock().unwrap();
            st.next_id += 1;
            let id = format!("s{}", st.next_id);
            st.waiters.insert(id.clone(), tx);
            id
        };
        let _forget = Forget(self, id.clone());
        self.write(typ, &id, to_body(body)?).await?;
        tokio::select! {
            biased;
            env = rx => match env {
                Ok(env) if env.typ == typ::ERROR => Err(LinkError::Remote(env.error_message())),
                Ok(env) => Ok(env),
                Err(_) => Err(LinkError::Closed),
            },
            _ = self.done.cancelled() => Err(LinkError::Closed),
        }
    }

    /// Sends `typ` with `body`, expecting no reply.
    pub async fn notify<T: Serialize>(&self, typ: &str, body: Option<&T>) -> Result<(), LinkError> {
        self.write(typ, "", to_body(body)?).await
    }

    /// Answers the request with ID `id`.
    pub async fn reply(&self, id: &str, r: Reply) -> Result<(), LinkError> {
        self.write(r.typ, id, r.body).await
    }

    async fn write(&self, typ: &str, id: &str, body: Option<Box<RawValue>>) -> Result<(), LinkError> {
        if self.done.is_cancelled() {
            return Err(LinkError::Closed);
        }
        let b = serde_json::to_vec(&Envelope { typ: typ.into(), id: id.into(), body })
            .map_err(|e| LinkError::Failed(e.to_string()))?;
        let err = match tokio::time::timeout(WRITE_TIMEOUT, self.c.write(&b)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e.to_string(),
            Err(_) => "timed out".into(),
        };
        // A write cut short leaves the peer out of step: give up on it.
        self.close();
        Err(LinkError::Failed(format!("send {typ}: {err}")))
    }

    /// Closes the connection; `run` returns and waiting requests fail.
    pub fn close(&self) {
        if self.done.is_cancelled() {
            return;
        }
        self.done.cancel();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let c = self.c.clone();
            rt.spawn(async move { c.close().await });
        }
    }
}

fn to_body<T: Serialize>(body: Option<&T>) -> Result<Option<Box<RawValue>>, LinkError> {
    body.map(to_raw_value).transpose().map_err(|e| LinkError::Failed(e.to_string()))
}

/// No body, for [`Conn::request`] and [`Conn::notify`].
pub const NO_BODY: Option<&()> = None;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::pipe;

    #[tokio::test]
    async fn requests_replies_and_close() {
        let (a, b) = pipe();
        let (a, b) = (Conn::new(a), Conn::new(b));
        let b2 = b.clone();
        tokio::spawn(async move {
            b2.run(|env| async move {
                match env.typ.as_str() {
                    typ::ASK_SCREEN => Some(Reply::new(typ::ANSWER, &Answer { yes: true })),
                    typ::CAPTURE => Some(Reply::error("no screen")),
                    _ => None,
                }
            })
            .await
        });
        let a2 = a.clone();
        let run = tokio::spawn(async move { a2.run(|_| async { None }).await });
        let ask = AskScreen { supporter: "Tom".into(), note: String::new() };
        assert!(a.request(typ::ASK_SCREEN, Some(&ask)).await.unwrap().parse::<Answer>().unwrap().yes);
        assert_eq!(a.request(typ::CAPTURE, NO_BODY).await.unwrap_err(), LinkError::Remote("no screen".into()));
        // Never answered: fails once the other side goes.
        let (r, _) = tokio::join!(a.request(typ::SUMMARY, NO_BODY), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            b.close();
        });
        assert_eq!(r.unwrap_err(), LinkError::Closed);
        run.await.unwrap();
        assert_eq!(a.notify(typ::OFF, NO_BODY).await.unwrap_err(), LinkError::Closed);
    }
}
