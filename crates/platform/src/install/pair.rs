use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use ed25519_dalek::VerifyingKey;
use futures_util::future::BoxFuture;
use nh_core::proto::{PairRequest, PairResult};
use nh_core::{i18n, textsafe, CancellationToken};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::*;
use crate::device::{self, new_identity, Pairing, Registration};

/// How long the helpee has to answer the setup question; no answer is a No.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(120);

/// Most characters of text from the supporter the helpee is shown.
const MAX_NAME: usize = 80;
const MAX_PC_NAME: usize = 40;
const MAX_NOTE: usize = 80;

/// What the setup dialog asks the helpee. Every text is printable (no control
/// or bidirectional characters), trimmed and cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Who asks: at most 80 characters, "?" if nothing is left. Show
    /// [`Question::label`] instead where there is room.
    pub supporter: String,
    /// The relay vouches for the name; false in the local network, where it
    /// is only claimed.
    pub verified: bool,
    /// The supporter's name for this PC: at most 40 characters.
    pub pc_name: String,
    /// Why, from the supporter: at most 80 characters, may be "".
    pub note: String,
    /// The supporter whose access this replaces, "" if none.
    pub replaces: String,
}

impl Question {
    /// The supporter's name, in the local network saying that it is only
    /// claimed.
    pub fn label(&self, lang: &str) -> String {
        match (self.verified, self.supporter.as_str()) {
            (true, name) => name.to_string(),
            (false, "?") => i18n::t(lang, "someone_lan").to_string(),
            (false, name) => i18n::tf(lang, "via_lan", &[&name]),
        }
    }
}

/// The helpee's answer; the default is a No.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub allow: bool,
    /// They also allowed screen view when they are not there.
    pub screen_away: bool,
}

/// The setup dialog. Dropping the future closes it.
pub type Ask = Arc<dyn Fn(Question) -> BoxFuture<'static, Answer> + Send + Sync>;

/// Takes a line for the diagnostic log.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// [`pair`]'s collaborators.
#[derive(Clone)]
pub struct PairDeps {
    pub sys: Arc<dyn System>,
    pub store: Arc<dyn Store>,
    /// This program's file and version, both for [`install`].
    pub this_exe: PathBuf,
    pub version: String,
    /// The relay the device connects to, also for the Start menu entry; "" for
    /// none: the PC is then reachable in the local network only, unless it has
    /// a relay with the same supporter already.
    pub relay_url: String,
    /// The PC is reachable in the local network; false if this helper was
    /// started with `--no-lan`.
    pub lan: bool,
    /// The helpee's language, kept in the state for the service and the Start
    /// menu entry.
    pub lang: String,
    pub ask: Ask,
    /// Asks the relay to forget a device the PC no longer is (it gets the old
    /// state, to sign with its key). `None`: nothing is forgotten.
    pub forget: Option<Forget>,
    pub now: fn() -> DateTime<Utc>,
    /// Told what went wrong without failing the setup (the firewall).
    pub log: Option<Log>,
    /// Held while permanent access is set up, so two requests can't ask or set
    /// up at once: [`setup_lock`], in tests one of their own.
    pub busy: Arc<Mutex<()>>,
}

/// The process-wide [`PairDeps::busy`].
pub fn setup_lock() -> Arc<Mutex<()>> {
    static LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
    LOCK.get_or_init(Default::default).clone()
}

/// Answers a supporter's pair_request: it asks the helpee ([`ASK_TIMEOUT`]; no
/// answer, or `cancel`, is a No, and nothing changes) and, if they allow it,
/// installs the program and turns permanent access on for the supporter.
/// `verified`: the relay vouches for the name `supporter`.
///
/// A PC already paired with the same supporter key keeps its device ID and
/// key, and its relay if this helper has none; one paired with another
/// supporter gets new ones, and the relay is
/// asked to forget the old ID (best effort). If turning permanent access on
/// fails, the old state (or none) is put back and a service made here is
/// deleted. A PC that can't have the service (a Linux without systemd) is an
/// error with the text "no_systemd" of [`i18n`], before anybody is asked.
///
/// Dropping the future while it asks is a No as well. Once the helpee has
/// allowed it, the setup is finished (or undone) whatever happens to `cancel`
/// or the future.
pub async fn pair(
    cancel: &CancellationToken,
    d: &PairDeps,
    supporter: &str,
    verified: bool,
    r: &PairRequest,
) -> Result<PairResult> {
    let supporter_key =
        VerifyingKey::try_from(&r.supporter_key[..]).map_err(|_| anyhow!("install: invalid supporter key"))?;
    if !d.sys.has_services() {
        bail!("install: {}", i18n::t(&d.lang, "no_systemd"));
    }
    let Ok(busy) = d.busy.clone().try_lock_owned() else {
        bail!("install: permanent access is already being set up");
    };

    let store = d.store.clone();
    let old = match tokio::task::spawn_blocking(move || store.load()).await.context("install")? {
        Ok(st) => Some(st),
        Err(e @ device::Error::Unsafe(_)) => return Err(e.into()),
        // Nothing usable there (none, or unreadable): a new identity replaces
        // it.
        Err(_) => None,
    };
    let old_pairing = old.as_ref().and_then(|o| o.pairing.as_ref());
    let same_key = old_pairing.is_some_and(|p| p.supporter_key == supporter_key);
    let q = Question {
        supporter: clean_or(supporter, MAX_NAME, "?"),
        verified,
        pc_name: textsafe::cut(&r.pc_name, MAX_PC_NAME),
        note: textsafe::cut(&r.note, MAX_NOTE),
        replaces: match old_pairing {
            Some(p) if !same_key => clean_or(&p.supporter_name, MAX_NAME, "?"),
            _ => String::new(),
        },
    };
    let supporter_name = q.supporter.clone();

    let deadline = Instant::now() + ASK_TIMEOUT;
    let answer = tokio::select! {
        biased;
        _ = cancel.cancelled() => Answer::default(),
        a = tokio::time::timeout_at(deadline, (d.ask)(q)) => a.unwrap_or_default(),
    };
    // An answer after the end doesn't count.
    if !answer.allow || cancel.is_cancelled() || Instant::now() >= deadline {
        return Ok(PairResult::default());
    }

    let (device_id, key, old_relay) = match &old {
        Some(o) if same_key => (o.device_id.clone(), o.key.clone(), &*o.relay_url),
        _ => {
            let (device_id, key) = new_identity();
            (device_id, key, "")
        }
    };
    let relay_url = if d.relay_url.is_empty() { old_relay } else { &d.relay_url };
    let st = State {
        device_id,
        key,
        relay_url: relay_url.into(),
        lang: d.lang.clone(),
        pairing: Some(Pairing {
            supporter_name,
            supporter_key,
            screen_away: answer.screen_away,
            paired: Some((d.now)()),
        }),
        last_client_end: None,
        registration: Registration::New,
        no_lan: !d.lan,
    };
    let result = PairResult {
        allowed: true,
        device_id: st.device_id.clone(),
        device_key: st.key.verifying_key().to_bytes().to_vec(),
        screen_away: answer.screen_away,
    };

    let d = d.clone();
    let setup = tokio::spawn(async move {
        let _busy = busy;
        let (replaced, d) = tokio::task::spawn_blocking(move || {
            set_up(&d, &st, old.as_ref())?;
            // The PC is no longer the old device: have the relay drop it.
            anyhow::Ok((old.filter(|o| o.device_id != st.device_id && !o.relay_url.is_empty()), d))
        })
        .await??;
        if let (Some(old), Some(forget)) = (replaced, &d.forget) {
            // Best effort: the old supporter can remove it.
            let _ = tokio::time::timeout(FORGET_TIMEOUT, forget(old)).await;
        }
        anyhow::Ok(())
    });
    setup.await.context("install")??;
    Ok(result)
}

/// Installs the program and turns permanent access on with `st`.
fn set_up(d: &PairDeps, st: &State, old: Option<&State>) -> Result<()> {
    let (sys, store) = (&*d.sys, &*d.store);
    let installed = install(sys, &d.this_exe, &d.version, &st.relay_url, d.lan, &mut |_| {})?;
    if let (Some(e), Some(log)) = (installed.firewall_error, &d.log) {
        log(&format!("install: firewall rule: {e:#}"));
    }
    let mut done = Enabled::default();
    try_enable(sys, store, st, &mut done).inspect_err(|_| {
        // Half on is worse than either: put the old pairing (or none) back.
        // The old device ID stays, so it is not forgotten.
        if done.saved {
            undo_enable(sys, store, old, done.created);
        }
    })
}

/// [`textsafe::cut`], or `fallback` if nothing is left.
fn clean_or(s: &str, max: usize, fallback: &str) -> String {
    let s = textsafe::cut(s, max);
    if s.is_empty() {
        fallback.into()
    } else {
        s
    }
}
