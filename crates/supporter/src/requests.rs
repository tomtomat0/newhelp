//! The requests to a PC in a session. Requests on one session take turns.
//! Every request is over with [`Error::SessionEnded`] if the session ends
//! first, and with the helper's message if the helper reports an error; every
//! one leaves a line in the audit log.

use crate::{
    approval::{write_body, Action, Approval, CannotAsk},
    audit::{approval, op, Record, RunRecord},
    client::{Session, CONNECTION_LOST},
    error::{Error, Result},
    feed::{self, outcome},
};
use nh_core::{
    proto::{self, cap, typ, Envelope, Shell},
    secure::{SecureError, MAX_PLAINTEXT},
    CancellationToken,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

/// A helper's answer to a request it does not know, such as one from before
/// permanent access to pair_request.
pub(crate) const UNKNOWN_TYPE: &str = "unknown message type";

/// The most a write_file may write; the helper has the same limit.
const MAX_WRITE: usize = 2 << 20;

/// One request to the helper.
pub(crate) struct Request<'a, B> {
    pub typ: &'static str,
    /// The message type of a successful reply.
    pub reply: &'static str,
    pub body: B,
    /// The capability the helper must list for it.
    pub need: Option<&'static str>,
    pub change: Option<Change<'a, B>>,
}

/// For a request that may need the supporter's approval.
pub(crate) struct Change<'a, B> {
    /// What the supporter is asked; who and why are filled in.
    pub approval: Box<dyn FnOnce() -> Approval + Send + 'a>,
    /// Binds the approval to what was approved, in the body sent again.
    pub approved: Box<dyn FnOnce(&mut B) + Send + 'a>,
}

/// The supporter's answer to a question that takes a yes: what goes wrong is a
/// no, unless they could not be asked at all.
pub(crate) fn answer(r: anyhow::Result<bool>) -> Result<bool> {
    match r {
        Ok(yes) => Ok(yes),
        Err(e) => match e.downcast::<CannotAsk>() {
            Ok(e) => Err(Error::CannotAsk(e.0)),
            Err(_) => Ok(false),
        },
    }
}

impl Session {
    /// [`Session::run_in`] with a script in the language of the PC, for whoever
    /// knows what the PC is.
    pub async fn run(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        script: &str,
        limit: Duration,
        note: &str,
    ) -> Result<proto::RunResult> {
        self.run_in(cancel, self.hello().shell, script, limit, note).await
    }

    /// Runs `script`, written in `shell`, on the PC; [`Error::WrongShell`] if
    /// the PC does not run that, before anything is sent. If the helper asks
    /// for approval, the supporter is asked once; [`Error::ApprovalDeclined`]
    /// if they decline. `note` says in plain words what it is for; the helpee's
    /// activity list shows it.
    pub async fn run_in(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        shell: Shell,
        script: &str,
        limit: Duration,
        note: &str,
    ) -> Result<proto::RunResult> {
        let run = RunRecord { script: script.into(), shell, ..Default::default() };
        let mut rec = Record { run: Some(run), ..Record::new(op::RUN) };
        let pc = self.hello().shell;
        if pc == Shell::Unknown || pc != shell {
            let e = Error::WrongShell { pc };
            self.audit(&rec, Some(&e));
            return Err(e);
        }
        let r = Request {
            typ: typ::RUN,
            reply: typ::RESULT,
            // Whole seconds, rounded up.
            body: proto::Run {
                script: script.into(),
                timeout_sec: limit.as_nanos().div_ceil(1_000_000_000) as i64,
                note: note.into(),
                shell,
                ..Default::default()
            },
            need: None,
            change: Some(Change {
                approval: Box::new(|| Approval {
                    action: Action::Run,
                    body: script.into(),
                    note: note.into(),
                    ..Default::default()
                }),
                approved: Box::new(|b| b.approved_sha256 = proto::script_hash(script)),
            }),
        };
        let res: Result<proto::RunResult> = self.exchange(cancel, r, &mut rec).await;
        if let (Ok(res), Some(run)) = (&res, &mut rec.run) {
            (run.exit_code, run.timed_out) = (Some(res.exit_code), res.timed_out);
        }
        self.audit(&rec, res.as_ref().err());
        res
    }

    /// Up to `max_bytes` of the file at `path`, starting at `offset`; 0 means
    /// as much as the helper sends at once.
    pub async fn read_file(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        path: &str,
        offset: i64,
        max_bytes: i64,
        note: &str,
    ) -> Result<proto::FileData> {
        let rec = Record { path: path.into(), ..Record::new(op::READ_FILE) };
        let body = proto::ReadFile { path: path.into(), offset, max_bytes, note: note.into() };
        self.simple(cancel, rec, typ::READ_FILE, typ::FILE_DATA, cap::FILES, body, |fd: &proto::FileData| {
            Some(fd.data.len())
        })
        .await
    }

    pub async fn list_dir(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        path: &str,
        note: &str,
    ) -> Result<proto::DirList> {
        let rec = Record { path: path.into(), ..Record::new(op::LIST_DIR) };
        let body = proto::ListDir { path: path.into(), note: note.into() };
        self.simple(cancel, rec, typ::LIST_DIR, typ::DIR_LIST, cap::FILES, body, |_| None).await
    }

    /// Replaces the file at `path` with `data`. In Supervised mode the
    /// supporter is asked first; [`Error::ApprovalDeclined`] if they decline.
    pub async fn write_file(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        path: &str,
        data: &[u8],
        note: &str,
    ) -> Result<proto::Written> {
        let mut rec = Record {
            path: path.into(),
            bytes: Some(data.len() as i64),
            approval: approval::NOT_NEEDED,
            ..Record::new(op::WRITE_FILE)
        };
        let res = if data.len() > MAX_WRITE {
            // The helper refuses it too; this saves sending it.
            Err(Error::Other(format!(
                "data is {} bytes; write_file writes at most 2 MiB ({MAX_WRITE} bytes)",
                data.len()
            )))
        } else {
            let r = Request {
                typ: typ::WRITE_FILE,
                reply: typ::WRITTEN,
                body: proto::WriteFile {
                    path: path.into(),
                    data: data.into(),
                    note: note.into(),
                    ..Default::default()
                },
                need: Some(cap::FILES),
                change: Some(Change {
                    approval: Box::new(|| Approval {
                        action: Action::Write,
                        path: path.into(),
                        body: write_body(data),
                        note: note.into(),
                        ..Default::default()
                    }),
                    // The helper binds the approval to the path exactly as sent.
                    approved: Box::new(|b| b.approved_sha256 = proto::write_hash(path, data)),
                }),
            };
            self.exchange(cancel, r, &mut rec).await
        };
        self.audit(&rec, res.as_ref().err());
        res
    }

    /// A picture of the screen, or [`Error::ScreenViewOff`].
    pub async fn screenshot(self: &Arc<Self>, cancel: &CancellationToken, note: &str) -> Result<proto::Image> {
        let body = proto::Screenshot { note: note.into() };
        self.simple(
            cancel,
            Record::new(op::SCREENSHOT),
            typ::SCREENSHOT,
            typ::IMAGE,
            cap::SCREENSHOT,
            body,
            |i: &proto::Image| Some(i.data.len()),
        )
        .await
    }

    /// The helper's JSON describing the PC.
    pub async fn system_info(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        note: &str,
    ) -> Result<Box<serde_json::value::RawValue>> {
        let body = proto::SystemInfo { note: note.into() };
        let len = |i: &proto::SysInfo| Some(i.info.get().len());
        let r = self
            .simple(cancel, Record::new(op::SYSTEM_INFO), typ::SYSTEM_INFO, typ::SYS_INFO, cap::SYSTEM_INFO, body, len)
            .await;
        r.map(|i| i.info)
    }

    /// Asks the helpee to switch screen view on, waits for the answer and
    /// reports whether it is on.
    pub async fn ask_screen_view(self: &Arc<Self>, cancel: &CancellationToken, note: &str) -> Result<bool> {
        let body = proto::AskScreenView { note: note.into() };
        let r = self
            .simple(
                cancel,
                Record::new(op::ASK_SCREEN_VIEW),
                typ::ASK_SCREEN_VIEW,
                typ::SCREEN_VIEW,
                cap::SCREENSHOT,
                body,
                |_| None,
            )
            .await;
        r.map(|v: proto::ScreenView| v.on)
    }

    /// A request that needs no approval, recorded; `bytes` is what the record
    /// says was received.
    #[allow(clippy::too_many_arguments)]
    async fn simple<B: Serialize + Sync, T: DeserializeOwned>(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        mut rec: Record,
        typ: &'static str,
        reply: &'static str,
        need: &'static str,
        body: B,
        bytes: impl Fn(&T) -> Option<usize>,
    ) -> Result<T> {
        let res = self.exchange(cancel, Request { typ, reply, body, need: Some(need), change: None }, &mut rec).await;
        if let Ok(t) = &res {
            rec.bytes = bytes(t).map(|n| n as i64);
        }
        self.audit(&rec, res.as_ref().err());
        res
    }

    /// Sends `r` and decodes the reply. The session is taken for the whole
    /// exchange, including the supporter's approval, which `rec` records.
    pub(crate) async fn exchange<B: Serialize + Sync, T: DeserializeOwned>(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        mut r: Request<'_, B>,
        rec: &mut Record,
    ) -> Result<T> {
        if let Some(c) = r.need {
            self.need(c)?;
        }
        let mut turn = tokio::select! {
            biased;
            _ = self.done().cancelled() => return Err(self.ended_err()),
            _ = cancel.cancelled() => return Err(Error::Canceled),
            t = self.busy.clone().acquire_owned() => t.ok(),
        };
        let mode = self.hello().mode;
        rec.mode = Some(mode);
        rec.approval = approval::NOT_NEEDED;
        self.publish(mode, rec.op, feed::request_detail(rec), outcome::RUNNING.into(), false);
        let mut env = self.request(cancel, r.typ, &r.body, &mut turn).await?;

        if let (typ::APPROVAL_REQUIRED, Some(change)) = (env.typ.as_str(), r.change) {
            let hello = self.hello();
            let a = Approval {
                session_id: self.id().into(),
                computer: hello.computer,
                shell: hello.shell,
                reason: env.parse::<proto::ApprovalRequired>().unwrap_or_default().reason,
                ..(change.approval)()
            };
            self.publish(mode, rec.op, feed::request_detail(rec), outcome::WAITING.into(), false);
            let answer = match &self.client.approver {
                None => Ok(false),
                // The question closes, declined, when it is moot.
                Some(ap) => tokio::select! {
                    r = ap.approve(&a) => answer(r),
                    _ = self.done().cancelled() => Ok(false),
                    _ = cancel.cancelled() => Ok(false),
                },
            };
            if !matches!(answer, Ok(true)) {
                rec.approval = approval::DECLINED;
                return Err(match answer {
                    _ if self.has_ended() => self.ended_err(),
                    Err(e) => e,
                    Ok(_) => Error::ApprovalDeclined,
                });
            }
            rec.approval = approval::GIVEN;
            if cancel.is_cancelled() {
                // The approval came after the call was given up: not sent.
                return Err(Error::Canceled);
            }
            (change.approved)(&mut r.body);
            env = self.request(cancel, r.typ, &r.body, &mut turn).await?;
        }

        match env.typ.as_str() {
            t if t == r.reply => env.parse().map_err(|e| Error::other(format_args!("invalid {}", r.reply), e)),
            typ::ERROR => Err(match env.error_message() {
                m if m == proto::ERR_SCREEN_VIEW_OFF => Error::ScreenViewOff,
                m if m == proto::ERR_STOPPED => Error::Stopped,
                m => Error::Helper(m),
            }),
            t => Err(Error::Other(format!("unexpected {t:?} answer to {}", r.typ))),
        }
    }

    /// Sends one message under a new ID and waits for its reply. Until the
    /// reply arrives it is the session's current request, which
    /// [`Session::stop_current`] stops. If `cancel` comes first (the agent gave
    /// up on the call), the helper is told to cancel the request, which it
    /// ignores if it has finished meanwhile; a helper without the cancel
    /// capability is told nothing. The helper may still be working on it, so
    /// `turn` is then handed back only once the reply is here. A message too
    /// large for the channel is an error for this request only.
    async fn request(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        typ: &'static str,
        body: &(impl Serialize + Sync),
        turn: &mut Option<OwnedSemaphorePermit>,
    ) -> Result<Envelope> {
        if self.has_ended() {
            return Err(self.ended_err());
        }
        let id = self.new_id();
        let mut reply = self.wait(&id);
        match self.send(typ, &id, body).await {
            Ok(()) => {}
            Err(SecureError::TooLarge) => {
                self.forget(&id);
                return Err(Error::Other(format!(
                    "{typ} request too large to send (a message carries at most {MAX_PLAINTEXT} bytes)"
                )));
            }
            Err(_) => {
                self.shutdown(CONNECTION_LOST);
                return Err(self.ended_err());
            }
        }
        self.set_current(&id);
        let answer = tokio::select! {
            biased;
            Ok(env) = &mut reply => Ok(env),
            _ = self.done().cancelled() => Err(self.ended_err()),
            _ = cancel.cancelled() => {
                let (s, turn) = (self.clone(), turn.take());
                tokio::spawn(async move {
                    s.give_up(&id).await;
                    tokio::select! {
                        _ = reply => {}
                        _ = s.done().cancelled() => {}
                    }
                    s.clear_current(&id);
                    drop(turn);
                });
                return Err(Error::Canceled);
            }
        };
        self.clear_current(&id);
        answer
    }

    /// Tells the helper to cancel request `id`, whose call was given up.
    async fn give_up(&self, id: &str) {
        if self.need(cap::CANCEL).is_err() {
            return;
        }
        let mode = self.hello().mode;
        match self.send_empty(typ::CANCEL, id).await {
            Ok(()) => self.control(feed::op::CANCEL, id, outcome::CANCEL_SENT, mode, None),
            Err(_) => {
                self.shutdown(CONNECTION_LOST);
                self.control(feed::op::CANCEL, id, "", mode, Some(&self.ended_err()));
            }
        }
    }
}
