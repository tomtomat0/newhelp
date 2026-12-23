use super::*;
use crate::{testing::*, *};
use nh_core::version;
use nh_platform::{
    device::{JsonStoreExt, Lock},
    install::ServiceState,
    testing::{FakeSystem, MemLock, MemStore},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub(super) fn t0() -> chrono::DateTime<chrono::Utc> {
    "2026-11-20T12:00:00Z".parse().unwrap()
}

/// An updater of version 1.0.0 on fakes, with a relay and no GitHub.
struct Rig {
    dir: tempfile::TempDir,
    sys: Arc<FakeSystem>,
    files: Arc<FakeFiles>,
    store: Arc<MemStore>,
    lock: MemLock,
    clock: Arc<FakeClock>,
    relay: Relay,
    key: SigningKey,
    activity: Lines,
    log: Lines,
    shown: Lines,
    watchdog_fails: Arc<AtomicBool>,
}

async fn rig() -> Rig {
    let sys = Arc::new(FakeSystem::new());
    let r = Rig {
        dir: tempfile::tempdir().unwrap(),
        files: Arc::new(FakeFiles::new(sys.clone())),
        store: Arc::new(MemStore::with_log(sys.clone())),
        sys,
        lock: MemLock::new(),
        clock: FakeClock::new(t0()),
        relay: Relay::new().await,
        key: new_key().1,
        activity: Lines::default(),
        log: Lines::default(),
        shown: Lines::default(),
        watchdog_fails: Default::default(),
    };
    fs::write(r.path("helper.exe"), OLD_BODY).unwrap();
    r
}

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(here(name))
    }
    fn deps(&self, current: &str) -> UpdaterDeps {
        let (sys, fails, shown) = (self.sys.clone(), self.watchdog_fails.clone(), self.shown.clone());
        UpdaterDeps {
            github: None,
            relay: Some(self.relay.client()),
            key: Some(self.key.verifying_key()),
            current: version::parse(current).unwrap(),
            program_dir: self.dir.path().into(),
            files: self.files.clone(),
            state: self.store.clone(),
            lock: Arc::new(self.lock.clone()),
            start_watchdog: Box::new(move |exe| {
                sys.record(format!("StartWatchdog {}", exe.file_name().unwrap().display()));
                anyhow::ensure!(!fails.load(Ordering::SeqCst), "access denied");
                Ok(())
            }),
            set_display_version: Some(Box::new(move |v| {
                shown.push(v);
                Ok(())
            })),
            activity: self.activity.log(),
            log: self.log.log(),
            lang: "en".into(),
            clock: self.clock.clone(),
        }
    }
    fn updater(&self, current: &str) -> Updater {
        Updater::new(self.deps(current))
    }
    async fn check(&self, current: &str) -> Result<Outcome, UpdateError> {
        self.updater(current).check(&CancellationToken::new()).await
    }
    fn publish(&self, version: &str) {
        self.relay.publish(version, NEW_BODY, &self.key);
    }
    fn set_pending(&self, p: Pending) {
        self.store.save_json(STATE_FILE, &p).unwrap();
        self.sys.reset();
    }
    fn pending(&self) -> Pending {
        self.store.load_json(STATE_FILE).unwrap_or_default()
    }
    fn is(&self, name: &str, want: &[u8]) {
        assert_eq!(fs::read(self.path(name)).unwrap(), want, "{name}");
    }
}

fn swap_to(to: &str) -> Pending {
    Pending { from: "1.0.0".into(), to: to.into(), started: Some(t0()), ..Default::default() }
}

#[tokio::test]
async fn schedule() {
    let r = rig().await;
    r.publish("1.0.0"); // nothing newer yet
    let (waits, relay, key, lock) = (Lines::default(), r.relay.clone(), r.key.clone(), r.lock.clone());
    let (w, mut held) = (waits.clone(), Vec::new());
    r.clock.on_sleep(move |_, d| {
        w.push(format!("{}", d.as_secs() / 60));
        match w.get().len() {
            2 => {
                // A newer version while a session runs.
                relay.publish("1.1.0", NEW_BODY, &key);
                held.push(lock.try_lock().unwrap());
            }
            3 => held.clear(),
            _ => {}
        }
    });
    let exits = Lines::default();
    r.updater("1.0.0").run_loop(&CancellationToken::new(), || exits.push("exit")).await;
    assert_eq!(waits.get(), ["2", "360", "10"]);
    assert_eq!(exits.get(), ["exit"]);
    assert_eq!((r.relay.probes(), r.relay.downloads()), (3, 1), "the file was not kept for the retry");
    assert!(r.lock.held(), "the lock is let go before the service exits");
    assert!(r.log.get().is_empty());
}

#[tokio::test]
async fn loop_errors_no_key_and_cancel() {
    let r = rig().await;
    r.relay.status(503);
    let (waits, cancel) = (Lines::default(), CancellationToken::new());
    let (w, c) = (waits.clone(), cancel.clone());
    r.clock.on_sleep(move |_, d| {
        w.push(format!("{}", d.as_secs() / 60));
        if w.get().len() == 2 {
            c.cancel();
        }
    });
    r.updater("1.0.0").run_loop(&cancel, || panic!("exit")).await;
    assert_eq!(waits.get(), ["2", "360"]);
    assert!(r.activity.get().is_empty() && r.log.get().len() == 1);

    let r = rig().await;
    r.publish("1.1.0");
    let u = Updater::new(UpdaterDeps { key: None, ..r.deps("1.0.0") });
    u.run_loop(&CancellationToken::new(), || panic!("exit")).await;
    assert_eq!(u.check(&CancellationToken::new()).await.unwrap(), Outcome::NoUpdate);
    assert!(r.relay.gets.get().is_empty() && r.sys.calls().is_empty() && r.clock.elapsed().is_zero());
}

/// Without a relay, running for a while is the sign that a version works,
/// and only GitHub is asked.
#[tokio::test]
async fn no_relay() {
    let r = rig().await;
    let g = GitHub::new(NEW_BODY).await;
    g.publish(HELPER_HERE, "1.2.0", NEW_BODY, &r.key);
    r.set_pending(swap_to("1.1.0"));
    r.store.fail_saves("sharing violation");
    let (waits, store) = (Lines::default(), r.store.clone());
    let w = waits.clone();
    r.clock.on_sleep(move |_, d| {
        w.push(format!("{}", d.as_secs()));
        if w.get().len() == 2 {
            store.fail_saves(""); // confirmed at the second try
        }
    });
    let exits = Lines::default();
    let u = Updater::new(UpdaterDeps { github: Some(g.client()), relay: None, ..r.deps("1.1.0") });
    u.run_loop(&CancellationToken::new(), || exits.push("exit")).await;
    assert_eq!(waits.get(), ["30", "30", "60"]);
    assert_eq!(r.activity.get(), ["Updated NewHelp to 1.1.0"]);
    assert_eq!((exits.get().len(), r.pending().to.as_str()), (1, "1.2.0"));

    // Confirmed also without a key, and not before it ran for a while.
    let r = rig().await;
    r.set_pending(swap_to("1.1.0"));
    let u = Updater::new(UpdaterDeps { relay: None, key: None, ..r.deps("1.1.0") });
    u.run_loop(&CancellationToken::new(), || panic!("exit")).await;
    assert!(r.pending().confirmed && r.clock.elapsed() == HEALTHY_AFTER);
}

#[tokio::test]
async fn nothing_to_install() {
    let r = rig().await;
    for v in ["1.0.0", "0.9.9"] {
        r.publish(v);
        assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::NoUpdate, "{v}");
    }
    r.relay.publish("1.1.0", NEW_BODY, &new_key().1);
    assert!(r.check("1.0.0").await.unwrap_err().is_bad_signature());
    assert!(r.relay.downloads() == 0 && r.sys.calls().is_empty() && !r.lock.held());

    // Another file than the manifest's.
    r.relay.set(sign(&manifest_for("1.1.0", NEW_BODY), &r.key).unwrap(), &vec![b'x'; NEW_BODY.len()]);
    assert!(r.check("1.0.0").await.is_err());
    assert!(!r.path("helper.new.exe").exists() && r.sys.calls().is_empty() && !r.lock.held());
    r.is("helper.exe", OLD_BODY);
}

#[tokio::test]
async fn applies() {
    let r = rig().await;
    r.set_pending(Pending { skip: "0.9.0".into(), ..Default::default() });
    r.publish("1.1.0");
    r.clock.advance(Duration::from_secs(3600));
    fs::write(r.path("helper.new.exe"), "left over from an older try").unwrap();
    assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::Applied);
    assert_calls(
        &r.sys,
        &[
            "Remove helper.new.exe",
            "Copy helper.exe helper.old.exe",
            "Store.SaveJSON update.json",
            "StartWatchdog helper.old.exe",
        ],
    );
    assert!(r.lock.held());
    r.is("helper.new.exe", NEW_BODY);
    r.is("helper.old.exe", OLD_BODY);
    let want = Pending {
        started: Some(t0() + Duration::from_secs(3600)),
        sha256: sum(NEW_BODY),
        size: NEW_BODY.len() as u64,
        skip: "0.9.0".into(),
        ..swap_to("1.1.0")
    };
    assert_eq!(r.pending(), want);
    let json = serde_json::to_string(&want).unwrap();
    assert!(
        json.starts_with(r#"{"from":"1.0.0","to":"1.1.0","started":"2026-11-20T13:00:00Z","sha256":""#)
            && json.ends_with(r#","size":32,"skip":"0.9.0"}"#),
        "{json}"
    );
}

#[tokio::test]
async fn failed_swap_is_undone() {
    let r = rig().await;
    let skip = Pending { skip: "0.9.0".into(), ..Default::default() };
    r.set_pending(skip.clone());
    r.publish("1.1.0");
    let undone = || !r.path("helper.new.exe").exists() && r.pending() == skip && !r.lock.held();
    r.watchdog_fails.store(true, Ordering::SeqCst);
    assert!(r.check("1.0.0").await.is_err() && undone());
    r.watchdog_fails.store(false, Ordering::SeqCst);
    r.files.fail("Copy", 1);
    assert!(r.check("1.0.0").await.is_err() && undone());
    r.store.fail_saves("disk full");
    assert!(r.check("1.0.0").await.is_err() && undone());
    r.store.fail_saves("");
    assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::Applied);
}

#[tokio::test]
async fn busy() {
    let r = rig().await;
    r.publish("1.1.0");
    let _held = r.lock.try_lock().unwrap().unwrap();
    assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::Busy);
    r.is("helper.new.exe", NEW_BODY);
    assert!(r.sys.calls().is_empty());
}

#[tokio::test]
async fn confirms_once() {
    let r = rig().await;
    r.set_pending(swap_to("1.1.0"));
    let u = r.updater("1.1.0");
    r.store.fail_saves("sharing violation");
    assert!(!u.confirm() && r.activity.get().is_empty());
    r.store.fail_saves("");
    assert!(u.confirm() && u.confirm());
    assert_eq!(r.activity.get(), ["Updated NewHelp to 1.1.0"]);
    assert_eq!(r.shown.get(), ["1.1.0"]);
    assert!(r.pending().confirmed);
    // A later service of the same version logs nothing.
    r.updater("1.1.0").confirm();
    assert_eq!(r.activity.get().len(), 1);
    // The old version (not the one waited for) confirms nothing.
    r.set_pending(swap_to("1.1.0"));
    assert!(r.updater("1.0.0").confirm());
    assert!(!r.pending().confirmed && r.activity.get().len() == 1);
    Updater::new(UpdaterDeps { lang: "de".into(), ..r.deps("1.1.0") }).confirm();
    assert_eq!(r.activity.get()[1], "NewHelp auf 1.1.0 aktualisiert");
}

#[tokio::test]
async fn restored_version_reports() {
    let r = rig().await;
    r.set_pending(Pending {
        skip: "1.1.0".into(),
        failed: "1.1.0".into(),
        restored: "1.0.0".into(),
        ..Default::default()
    });
    let u = Updater::new(UpdaterDeps { lang: "de".into(), key: None, ..r.deps("1.0.0") });
    u.run_loop(&CancellationToken::new(), || {}).await;
    u.confirm();
    assert_eq!(r.activity.get(), ["Update auf 1.1.0 fehlgeschlagen; NewHelp 1.0.0 wurde wiederhergestellt"]);
    assert_eq!(r.pending(), Pending { skip: "1.1.0".into(), ..Default::default() });
}

/// The relay did not answer, so the watchdog took the version back unblamed.
#[tokio::test]
async fn undone_swap_waits() {
    let r = rig().await;
    r.publish("1.1.0");
    r.set_pending(Pending { started: Some(t0()), ..Default::default() });
    r.clock.advance(MAX_BLAME_WAIT + FIRST_CHECK);
    assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::NoUpdate);
    r.clock.advance(CHECK_INTERVAL);
    assert_eq!(r.check("1.0.0").await.unwrap(), Outcome::Applied);
}

#[tokio::test]
async fn failed_version_is_skipped() {
    let r = rig().await;
    r.set_pending(Pending { skip: "1.4.0".into(), ..Default::default() });
    for v in ["1.4.0", "1.3.5"] {
        r.publish(v);
        assert_eq!(r.check("1.3.0").await.unwrap(), Outcome::NoUpdate, "{v}");
    }
    assert_eq!(r.relay.downloads(), 0);
    r.publish("1.4.1");
    assert_eq!(r.check("1.3.0").await.unwrap(), Outcome::Applied);
    assert_eq!((r.pending().to.as_str(), r.pending().skip.as_str()), ("1.4.1", "1.4.0"));
}

#[tokio::test]
async fn unconfirmed_swap_is_left_alone() {
    let r = rig().await;
    r.publish("1.2.0");
    r.set_pending(swap_to("1.1.0"));
    r.clock.advance(Duration::from_secs(600));
    assert_eq!(r.check("1.1.0").await.unwrap(), Outcome::NoUpdate);
    assert_eq!(r.relay.downloads(), 0);
    // Long after any watchdog could still wait.
    r.clock.advance(MAX_BLAME_WAIT);
    assert_eq!(r.check("1.1.0").await.unwrap(), Outcome::Applied);
}

/// The newest valid version of GitHub and the relay is taken, and one of them
/// failing does not matter.
#[tokio::test]
async fn github_and_relay() {
    let (gh, relay): (&[u8], &[u8]) = (b"MZ github", b"MZ relay");
    // Versions ("": no manifest, "bad": wrong key), the file taken, whether
    // something is logged and whether it is an error.
    for (name, on_github, on_relay, want, logged, error) in [
        ("only github", "2.0.0", "", Some(gh), false, false),
        ("only relay", "", "2.0.0", Some(relay), false, false),
        ("github newer", "3.0.0", "2.0.0", Some(gh), false, false),
        ("relay newer", "2.0.0", "3.0.0", Some(relay), false, false),
        ("same version", "2.0.0", "2.0.0", Some(gh), false, false),
        ("github not signed by us", "bad", "2.0.0", Some(relay), true, false),
        ("older", "0.9.0", "1.0.0", None, false, false),
        ("none", "", "", None, false, true),
        ("only a bad one", "bad", "", None, true, true),
    ] {
        let r = rig().await;
        let g = GitHub::new(gh).await;
        match on_github {
            "" => {}
            "bad" => g.publish(HELPER_HERE, "9.0.0", gh, &new_key().1),
            v => g.publish(HELPER_HERE, v, gh, &r.key),
        }
        if !on_relay.is_empty() {
            r.relay.publish(on_relay, relay, &r.key);
        }
        let u = Updater::new(UpdaterDeps { github: Some(g.client()), ..r.deps("1.0.0") });
        let out = u.check(&CancellationToken::new()).await;
        assert_eq!(out.is_err(), error, "{name}");
        assert_eq!(matches!(out, Ok(Outcome::Applied)), want.is_some(), "{name}");
        if let Some(want) = want {
            r.is("helper.new.exe", want);
        }
        assert_eq!(!r.log.get().is_empty(), logged, "{name}");
    }
}

/// If GitHub's download fails, the relay's file of the same version is taken,
/// but never an older version.
#[tokio::test]
async fn download_fallback() {
    for (on_relay, ok) in [("3.0.0", true), ("2.0.0", false)] {
        let r = rig().await;
        let g = GitHub::new(b"").await; // the file is missing
        g.publish(HELPER_HERE, "3.0.0", NEW_BODY, &r.key);
        r.publish(on_relay);
        let u = Updater::new(UpdaterDeps { github: Some(g.client()), ..r.deps("1.0.0") });
        assert_eq!(u.check(&CancellationToken::new()).await.is_ok(), ok, "{on_relay}");
        assert_eq!(r.path("helper.new.exe").exists(), ok, "{on_relay}");
    }
}

#[test]
fn system_files() {
    let sys = Arc::new(FakeSystem::new());
    let s = SystemFiles { poll: Duration::from_millis(1), ..SystemFiles::new(sys.clone()) };
    sys.set_state(ServiceState::Running);
    assert!(s.wait_stopped(Duration::from_millis(20)).is_err() && s.installed().unwrap());
    s.stop(Duration::from_secs(1)).unwrap();
    s.wait_stopped(Duration::from_secs(1)).unwrap();
    assert!(s.installed().unwrap());
    sys.set_state(ServiceState::Missing);
    assert!(!s.installed().unwrap() && s.start().is_err());
    s.wait_stopped(Duration::from_secs(1)).unwrap();
    sys.fail("Service", "boom");
    assert!(s.installed().is_err() && s.wait_stopped(Duration::ZERO).is_err());

    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a"), d.path().join("b"));
    fs::write(&a, "new").unwrap();
    fs::write(&b, "old").unwrap();
    s.replace(&a, &b).unwrap();
    assert!(!a.exists() && fs::read(&b).unwrap() == b"new" && s.replace(&a, &b).is_err());
}
