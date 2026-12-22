use super::{updater::t0, *};
use crate::{testing::*, updater::UNCONFIRMED_GRACE, watchdog::*, *};
use nh_platform::{
    device::JsonStoreExt,
    install::ServiceState,
    testing::{FakeSystem, MemStore},
};
use std::{fs, path::PathBuf, time::Duration};

fn min(m: f64) -> Duration {
    Duration::from_secs_f64(m * 60.0)
}

/// A watchdog on fakes, in the state the updater leaves: helper.exe and
/// helper.old.exe are 1.0.0, helper.new.exe is 1.1.0, update.json describes
/// the swap, and the old service is stopping.
struct Rig {
    dir: tempfile::TempDir,
    sys: Arc<FakeSystem>,
    files: Arc<FakeFiles>,
    scm: Arc<FakeScm>,
    store: Arc<MemStore>,
    clock: Arc<FakeClock>,
    relay: Relay,
    log: Lines,
    w: Watchdog,
}

fn swap() -> Pending {
    Pending {
        from: "1.0.0".into(),
        to: "1.1.0".into(),
        started: Some(t0()),
        sha256: sum(NEW_BODY),
        size: NEW_BODY.len() as u64,
        skip: "0.9.0".into(),
        ..Default::default()
    }
}

fn blamed() -> Pending {
    Pending { skip: "1.1.0".into(), failed: "1.1.0".into(), restored: "1.0.0".into(), ..Default::default() }
}

fn not_blamed() -> Pending {
    Pending { skip: "0.9.0".into(), started: Some(t0()), ..Default::default() }
}

/// What the new service does to update.json.
fn confirm(store: &MemStore) {
    let mut p: Pending = store.load_json(STATE_FILE).unwrap();
    p.confirmed = true;
    store.save_json(STATE_FILE, &p).unwrap();
}

async fn rig() -> Rig {
    let sys = Arc::new(FakeSystem::new());
    let (files, scm) = (Arc::new(FakeFiles::new(sys.clone())), Arc::new(FakeScm::new(sys.clone())));
    let (store, clock, relay) = (Arc::new(MemStore::new()), FakeClock::new(t0()), Relay::new().await);
    let (dir, log) = (tempfile::tempdir().unwrap(), Lines::default());
    relay.set(b"the probe only needs an answer".to_vec(), b"");
    store.save_json(STATE_FILE, &swap()).unwrap();
    let w = Watchdog {
        relay: Some(relay.client()),
        files: files.clone(),
        scm: scm.clone(),
        state: store.clone(),
        program_dir: dir.path().into(),
        log: log.log(),
        clock: clock.clone(),
    };
    let r = Rig { dir, sys, files, scm, store, clock, relay, log, w };
    for (name, body) in [("helper.exe", OLD_BODY), ("helper.old.exe", OLD_BODY), ("helper.new.exe", NEW_BODY)] {
        fs::write(r.path(name), body).unwrap();
    }
    r
}

const START: [&str; 3] = ["WaitStopped", "Replace helper.new.exe helper.exe", "Start"];
const RESTORE: [&str; 3] = ["Copy helper.old.exe helper.exe.tmp", "Replace helper.exe.tmp helper.exe", "Start"];

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn pending(&self) -> Pending {
        self.store.load_json(STATE_FILE).unwrap()
    }
    /// The new version confirms at `at`, in minutes, and the relay's manifest
    /// gets each status from its time on.
    fn script(&self, at: Option<f64>, relay: &[(f64, u16)]) {
        let (store, r, relay) = (self.store.clone(), self.relay.clone(), relay.to_vec());
        for &(m, s) in relay.iter().filter(|x| x.0 == 0.0) {
            assert!(m == 0.0);
            r.status(s);
        }
        let mut done = false;
        self.clock.on_sleep(move |t, d| {
            for &(m, s) in relay.iter().filter(|x| t >= min(x.0) && t - d < min(x.0)) {
                assert!(m > 0.0);
                r.status(s);
            }
            if at.is_some_and(|m| t >= min(m)) && !std::mem::replace(&mut done, true) {
                confirm(&store);
            }
        });
    }
    async fn run(&self) -> Duration {
        self.w.run().await.unwrap();
        self.clock.elapsed()
    }
    #[track_caller]
    fn kept(&self) {
        assert_eq!(fs::read(self.path("helper.exe")).unwrap(), NEW_BODY);
        assert_eq!(self.pending(), Pending { confirmed: true, ..swap() });
        assert!(!self.path("helper.bad.exe").exists());
        assert_eq!(self.scm.state(), ServiceState::Running);
    }
    #[track_caller]
    fn restored(&self, blame: bool) {
        assert_eq!(fs::read(self.path("helper.exe")).unwrap(), OLD_BODY);
        assert_eq!(self.pending(), if blame { blamed() } else { not_blamed() });
        assert_eq!(self.path("helper.bad.exe").exists(), blame);
        assert_eq!(self.scm.state(), ServiceState::Running);
        assert_eq!(self.sys.calls().last().unwrap(), "Start");
    }
}

#[tokio::test]
async fn confirmed() {
    let r = rig().await;
    let store = r.store.clone();
    r.scm.on_start(move || confirm(&store));
    assert!(r.run().await <= Duration::from_secs(10));
    r.kept();
    assert_eq!(r.sys.calls(), START);
    assert_eq!(r.w.run().await.unwrap_err().to_string(), UpdateError::NoSwap.to_string());
}

#[tokio::test]
async fn rolled_back() {
    let r = rig().await;
    let took = r.run().await;
    r.restored(true);
    assert_eq!(fs::read(r.path("helper.bad.exe")).unwrap(), NEW_BODY);
    assert_eq!(r.sys.calls(), [&START[..], &["Stop", "Copy helper.exe helper.bad.exe"], &RESTORE].concat());
    assert!(took >= CONFIRM_WINDOW && took <= CONFIRM_WINDOW + min(0.5), "{took:?}");
    // Right after the start, every 30 s during the window, and at its end.
    assert_eq!(r.relay.probes(), 5);
}

/// A PC without a relay: nothing is asked, and the new version alone counts.
#[tokio::test]
async fn no_relay() {
    let mut r = rig().await;
    r.w.relay = None;
    r.run().await;
    r.restored(true);
    let mut r = rig().await;
    r.w.relay = None;
    r.script(Some(0.5), &[]);
    r.run().await;
    r.kept();
    // The relay's address could not be read: no blame.
    let mut r = rig().await;
    r.w.relay = Some(Client::default());
    r.run().await;
    r.restored(false);
}

/// When the new version confirms, the relay's statuses, whether the new
/// version stays or is blamed, and when it ends, all in minutes.
#[tokio::test]
async fn relay_outages() {
    enum End {
        Kept,
        Blamed,
        NotBlamed,
    }
    use End::*;
    for (name, confirm, relay, end, from, to) in [
        ("no update folder is up", None, &[(0.0, 404)][..], Blamed, 2.0, 2.5),
        ("down, confirmed at 10 min", Some(10.0), &[(0.0, 503)], Kept, 10.0, 11.0),
        ("down, never confirmed", None, &[(0.0, 503)], NotBlamed, 30.0, 31.0),
        // Back before the 2:00 probe; the new service is still in its
        // reconnect backoff. The first probe saw the outage.
        ("outage ends just before the first window", Some(2.67), &[(0.0, 503), (1.83, 200)], Kept, 2.67, 3.0),
        // Seen by the 0:30 probe: a fresh window at 2:00, blamed at 4:00.
        ("short outage inside the first window", None, &[(0.33, 503), (0.67, 200)], Blamed, 4.0, 4.5),
        ("back, reconnects in the fresh window", Some(6.83), &[(0.0, 503), (5.5, 200)], Kept, 6.83, 7.0),
        ("back, still not confirmed", None, &[(0.0, 503), (6.0, 200)], Blamed, 8.0, 9.0),
    ] {
        let r = rig().await;
        r.script(confirm, relay);
        let took = r.run().await;
        println!("{name}: {took:?} {:?}", r.log.get());
        match end {
            Kept => {
                r.kept();
                assert_eq!(r.sys.calls(), START);
            }
            Blamed => r.restored(true),
            NotBlamed => r.restored(false),
        }
        assert!(took >= min(from) && took <= min(to), "{name}: {took:?}");
    }
}

/// The relay fails every probe inside a window but answers at each window's
/// end: the hard limit wins, without blame.
#[tokio::test]
async fn relay_flaps() {
    let r = rig().await;
    let clock = r.clock.clone();
    r.relay.status_by(move || if clock.elapsed().as_secs() % 120 == 0 { 200 } else { 503 });
    let took = r.run().await;
    r.restored(false);
    assert!(took >= MAX_BLAME_WAIT && took <= MAX_BLAME_WAIT + min(3.0), "{took:?}");
    assert!(r.relay.probes() <= 70);
}

#[tokio::test]
async fn late_confirmations() {
    // While a probe is under way.
    let r = rig().await;
    let store = r.store.clone();
    r.relay.status_by(move || {
        confirm(&store);
        200
    });
    r.run().await;
    r.kept();
    assert_eq!(r.sys.calls(), START);
    // Just before the stop: it is started again and kept.
    let r = rig().await;
    let store = r.store.clone();
    r.scm.on_stop(move || confirm(&store));
    r.run().await;
    r.kept();
    assert_eq!(r.sys.calls(), [&START[..], &["Stop", "Start"]].concat());
}

#[tokio::test]
async fn service_does_not_stop() {
    // It stops late, or never: nothing is replaced, and it is started again.
    for (fails, waits) in [(3, 4), (1000, 31)] {
        let r = rig().await;
        r.scm.fail("WaitStopped", fails);
        assert!(r.w.run().await.is_err());
        let calls = r.sys.calls();
        assert!(
            calls.len() == waits + 1 && calls[..waits].iter().all(|c| c == "WaitStopped") && calls[waits] == "Start",
            "{calls:?}"
        );
        assert_eq!(r.pending(), swap());
        assert_eq!(fs::read(r.path("helper.exe")).unwrap(), OLD_BODY);
        assert!(r.path("helper.new.exe").exists() && r.scm.state() == ServiceState::Running);
    }
}

#[tokio::test]
async fn replace_fails() {
    let r = rig().await;
    r.files.fail("Replace", 3);
    assert!(r.w.run().await.is_err());
    assert_eq!(r.sys.calls(), ["WaitStopped", START[1], START[1], START[1], "Remove helper.new.exe", "Start"]);
    assert_eq!(r.clock.elapsed(), Duration::from_secs(10));
    r.restored(false);

    let r = rig().await;
    r.files.fail("Replace", 1);
    r.script(Some(0.1), &[]);
    r.run().await;
    r.kept();
}

/// The old version can't be put back: the new one is started again, and may
/// still confirm.
#[tokio::test]
async fn restore_fails() {
    let r = rig().await;
    let files = r.files.clone();
    r.scm.on_stop(move || files.fail("Replace", 3));
    assert!(r.w.run().await.is_err());
    let calls = r.sys.calls();
    assert_eq!(calls[calls.len() - 2..], ["Remove helper.exe.tmp", "Start"]);
    assert_eq!(r.pending(), swap());
    assert_eq!(fs::read(r.path("helper.exe")).unwrap(), NEW_BODY);
}

#[tokio::test]
async fn new_version_does_not_start() {
    let r = rig().await;
    r.scm.fail("Start", 1);
    assert_eq!(r.run().await, Duration::ZERO);
    r.restored(true);
    assert_eq!(r.sys.calls(), [&START[..], &["Stop", "Copy helper.exe helper.bad.exe"], &RESTORE].concat());
}

#[tokio::test]
async fn unfit_files() {
    let r = rig().await;
    fs::write(r.path("helper.new.exe"), vec![b'y'; NEW_BODY.len()]).unwrap();
    assert!(r.w.run().await.is_err());
    assert_eq!(r.sys.calls(), ["WaitStopped", "Remove helper.new.exe", "Start"]);
    r.restored(false);
    let r = rig().await;
    fs::remove_file(r.path("helper.old.exe")).unwrap();
    assert!(r.w.run().await.is_err());
    r.restored(false);
}

/// Permanent access was turned off while the new version ran: the old file
/// goes back, nothing is started or skipped.
#[tokio::test]
async fn service_removed() {
    let r = rig().await;
    let scm = Arc::downgrade(&r.scm);
    r.scm.on_start(move || scm.upgrade().unwrap().set_state(ServiceState::Missing));
    r.run().await;
    assert_eq!(fs::read(r.path("helper.exe")).unwrap(), OLD_BODY);
    assert!(!r.path("helper.bad.exe").exists() && r.pending() == not_blamed());
    assert_eq!(r.sys.calls().iter().filter(|c| *c == "Start").count(), 1);
}

#[tokio::test]
async fn no_swap() {
    let mut r = rig().await;
    r.store.save_json(STATE_FILE, &not_blamed()).unwrap();
    assert!(matches!(r.w.run().await, Err(UpdateError::NoSwap)));
    r.w.state = Arc::new(MemStore::new());
    assert!(matches!(r.w.run().await, Err(UpdateError::NoSwap)));
    assert!(r.sys.calls().is_empty());
}

/// The updater does not start another swap while a watchdog still works on
/// this one.
#[test]
fn within_check_guard() {
    let replacing = (REPLACE_TRIES - 1) * REPLACE_RETRY;
    // A fresh window can still start just before the hard limit; then a probe
    // that began just before its end, a poll, and the final probe.
    let wait = MAX_BLAME_WAIT + RELAY_BACK_WINDOW + PROBE_TIMEOUT + CONFIRM_POLL + PROBE_TIMEOUT;
    let worst = STOP_WAIT + replacing + wait + STOP_TIMEOUT + replacing;
    let margin = min(2.0); // file copies, service calls, a slow PC
    assert!(worst + margin <= MAX_BLAME_WAIT + UNCONFIRMED_GRACE);
    // The service's longest reconnect wait (1 minute) plus a connect.
    assert!(RELAY_BACK_WINDOW >= min(1.5) && PROBE_EVERY < CONFIRM_WINDOW / 2);
    assert!(HEALTHY_AFTER * 2 < CONFIRM_WINDOW);
}
