//! The desktop's session bus, and what it says about light and dark.

use super::window::{spawn_as_user, windows};
use crate::handle::lock;
use crate::theme::Palette;
use futures_util::StreamExt;
use rustix::process::getuid;
use std::future::Future;
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};
use zbus::zvariant::Value;
use zbus::Connection;

/// How long the first window waits for the desktop to say whether it is dark. A later
/// answer changes the windows then.
const ANSWER_TIME: Duration = Duration::from_millis(300);
/// How long a request to the bus may take.
pub(crate) const BUS_TIME: Duration = Duration::from_secs(2);

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// Whether the desktop prefers dark windows, `None` until it has answered.
static DARK: Mutex<Option<bool>> = Mutex::new(None);
static ANSWERED: Condvar = Condvar::new();

/// Replaces what [`current_palette`] reads from the desktop.
static PALETTE_FOR_TEST: Mutex<Option<Palette>> = Mutex::new(None);

/// The palette for the desktop's state: dark if it says that it prefers dark windows,
/// else light.
pub fn current_palette() -> Palette {
    if let Some(p) = *lock(&PALETTE_FOR_TEST) {
        return p;
    }
    if is_dark() {
        Palette::dark()
    } else {
        Palette::light()
    }
}

/// Sets only what [`current_palette`] returns, without telling the windows.
pub(crate) fn override_palette(p: Option<Palette>) {
    *lock(&PALETTE_FOR_TEST) = p;
}

/// Makes [`current_palette`] return `p` (`None` goes back to the desktop's) and
/// repaints every window in it.
pub fn set_palette(p: Option<Palette>) {
    override_palette(p);
    let (tx, rx) = std::sync::mpsc::channel();
    for w in windows() {
        let tx = tx.clone();
        w.post(move |w| {
            w.theme_changed();
            let _ = tx.send(());
        });
    }
    drop(tx);
    // Until all have changed; one whose thread is busy does it later.
    let end = Instant::now() + BUS_TIME;
    while rx.recv_timeout(end.saturating_duration_since(Instant::now())).is_ok() {}
}

fn is_dark() -> bool {
    static FIRST: Once = Once::new();
    watch();
    FIRST.call_once(|| {
        let answer = lock(&DARK);
        drop(ANSWERED.wait_timeout_while(answer, ANSWER_TIME, |dark| dark.is_none()));
    });
    lock(&DARK).unwrap_or(false)
}

/// Starts to follow the desktop's setting, once.
pub(crate) fn watch() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let follow = || {
            run(follow_setting());
            answer(None); // no bus, no portal, or the session ended: as it was
        };
        if spawn_as_user("theme", follow).is_err() {
            answer(None);
        }
    });
}

/// Runs `f` on this thread, with a runtime for D-Bus.
pub(crate) fn run(f: impl Future<Output = Option<()>>) {
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
        runtime.block_on(f);
    }
}

/// The desktop answered (`None`: there is no answer).
fn answer(dark: Option<bool>) {
    let mut now = lock(&DARK);
    let (old, new) = (now.unwrap_or(false), dark.or(*now).unwrap_or(false));
    *now = Some(new);
    drop(now);
    ANSWERED.notify_all();
    if old != new {
        for w in windows() {
            w.post(|w| w.theme_changed());
        }
    }
}

async fn follow_setting() -> Option<()> {
    let bus = session_bus().await.ok()?;
    let (name, path) = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop");
    let portal = zbus::Proxy::new(&bus, name, path, "org.freedesktop.portal.Settings").await.ok()?;
    let mut changes = portal.receive_signal("SettingChanged").await.ok()?;
    let now = async {
        // `ReadOne` is new; `Read` wraps the value once more.
        for method in ["ReadOne", "Read"] {
            if let Ok(reply) = portal.call_method(method, &(NAMESPACE, KEY)).await {
                return reply.body().deserialize::<Value>().ok().and_then(|v| prefers_dark(&v));
            }
        }
        None
    };
    answer(now.await);
    while let Some(change) = changes.next().await {
        let body = change.body();
        if let Ok((namespace, key, value)) = body.deserialize::<(&str, &str, Value)>() {
            if (namespace, key) == (NAMESPACE, KEY) {
                answer(prefers_dark(&value));
            }
        }
    }
    Some(())
}

/// What a value of the setting means: 1 is dark, 2 light, 0 no preference.
fn prefers_dark(v: &Value) -> Option<bool> {
    match v {
        Value::Value(v) => prefers_dark(v),
        Value::U32(n) => Some(*n == 1),
        _ => None,
    }
}

/// The desktop's session bus.
pub(crate) async fn session_bus() -> zbus::Result<Connection> {
    // The address may name a program to start and talk to. Root starts none that a user
    // chose.
    if getuid().is_root() && !only_sockets(&std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default()) {
        return Err(zbus::Error::Address("not a socket".into()));
    }
    let connect = zbus::connection::Builder::session()?.build();
    let late = || zbus::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
    tokio::time::timeout(BUS_TIME, connect).await.map_err(|_| late())?
}

/// Whether every address in a list of D-Bus addresses is a Unix socket's.
fn only_sockets(addresses: &str) -> bool {
    addresses.split(';').all(|a| a.is_empty() || a.starts_with("unix:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_the_setting() {
        assert_eq!(prefers_dark(&Value::U32(1)), Some(true));
        assert_eq!(prefers_dark(&Value::U32(2)), Some(false));
        assert_eq!(prefers_dark(&Value::Value(Box::new(Value::U32(1)))), Some(true));
        assert_eq!(prefers_dark(&Value::from("dark")), None);
    }

    #[test]
    fn addresses_root_may_use() {
        assert!(only_sockets("") && only_sockets("unix:path=/run/user/1000/bus,guid=1;unix:abstract=x"));
        for bad in ["unixexec:path=/tmp/x", "unix:path=/a;unixexec:path=/tmp/x", "tcp:host=x", "autolaunch:"] {
            assert!(!only_sockets(bad), "{bad}");
        }
    }
}
