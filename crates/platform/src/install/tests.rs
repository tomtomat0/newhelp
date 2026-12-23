use std::sync::Mutex as StdMutex;

use chrono::{DateTime, TimeZone, Utc};
use ed25519_dalek::VerifyingKey;
use nh_core::proto::{PairRequest, PairResult};
use nh_core::CancellationToken;

use super::*;
use crate::device::{new_identity, Pairing, Registration};
use crate::testing::{FakeSystem, MemStore, Shortcut};

const THIS_EXE: &str = r"C:\Users\u\Downloads\helper.exe";
const EXE: &str = r"C:\Program Files\NewHelp\helper.exe";
const MENU: &str = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs";
const DE: &str = "NewHelp – Zugriff beenden";
const EN: &str = "NewHelp – Turn off access";

const LINUX_EXE: &str = "/opt/newhelp/bin/helper";

fn main_lnk() -> String {
    format!(r"{MENU}\NewHelp.lnk")
}

fn lnk(name: &str) -> String {
    format!(r"{MENU}\{name}.lnk")
}

fn install_as(sys: &FakeSystem, version: &str, relay: &str) -> Result<Installed> {
    install(sys, Path::new(THIS_EXE), version, relay, true, &mut |_| {})
}

/// The calls of an install after the copy.
fn install_tail() -> Vec<String> {
    vec![
        format!("FileSize {EXE}"),
        format!("CreateShortcut {} {EXE}  NewHelp", main_lnk()),
        "SetUninstallEntry".into(),
        "FirewallClean".into(),
        format!("FirewallAllow NewHelp (local network) {EXE}"),
    ]
}

#[track_caller]
fn check_calls(sys: &FakeSystem, head: &[&str], tail: Vec<String>) {
    let want: Vec<String> = head.iter().map(|s| s.to_string()).chain(tail).collect();
    assert_eq!(sys.calls(), want);
}

#[track_caller]
fn check_err<T>(r: Result<T>, text: &str) {
    match r {
        Ok(_) => panic!("no error, want {text}"),
        Err(e) => assert!(format!("{e:#}").contains(text), "{e:#}"),
    }
}

fn copy_call() -> String {
    format!("CopyFile {THIS_EXE} {EXE}")
}

fn same_call() -> String {
    format!("SameFile {THIS_EXE} {EXE}")
}

#[test]
fn names() {
    let sys = FakeSystem::new();
    assert_eq!(exe_path(&sys), Path::new(EXE));
    assert_eq!(turn_off_shortcut(&sys, "de"), Path::new(&lnk(DE)));
    assert_eq!(turn_off_shortcut(&sys, "en"), Path::new(&lnk(EN)));
    assert_eq!(turn_off_shortcut(&sys, "fr"), Path::new(&lnk(EN)));
    let linux = FakeSystem::linux();
    assert_eq!(exe_path(&linux), Path::new(LINUX_EXE));
    assert!(is_installed_program(&linux, Path::new("/opt/newhelp/bin/../bin/./helper")));
    for other in
        ["/opt/newhelp/bin/Helper", "/opt/newhelp/bin/helper.old", "/opt/newhelp/helper", "opt/newhelp/bin/helper"]
    {
        assert!(!is_installed_program(&linux, Path::new(other)), "{other}");
    }
    // Only the program in its place is the installed one, whatever is in it.
    sys.set_same(true);
    assert!(is_installed_program(&sys, Path::new(r"c:\PROGRAM FILES\NewHelp\.\Helper.exe")));
    assert!(!is_installed_program(&sys, Path::new(THIS_EXE)));
}

#[test]
fn install_fresh() {
    let sys = FakeSystem::new();
    sys.set_size(9 << 20);
    let mut steps = Vec::new();
    let done = install(&sys, Path::new(THIS_EXE), "1.2.3", "", true, &mut |s| steps.push(s)).unwrap();
    assert!(done.firewall_error.is_none());
    check_calls(&sys, &[&same_call(), "InstalledVersion", "Service", &copy_call()], install_tail());
    assert_eq!(steps, [InstallStep::Copy, InstallStep::Shortcut, InstallStep::Entry]);
    let want = UninstallEntry {
        display_name: "NewHelp".into(),
        display_version: "1.2.3".into(),
        publisher: "NewHelp".into(),
        install_location: r"C:\Program Files\NewHelp".into(),
        display_icon: EXE.into(),
        uninstall_string: format!("\"{EXE}\" uninstall"),
        estimated_size_kb: 9 << 10,
    };
    assert_eq!(sys.entry(), Some(want));
    let sc = Shortcut { target: EXE.into(), args: String::new(), desc: "NewHelp".into() };
    assert_eq!(sys.shortcuts()[Path::new(&main_lnk())], sc);
    assert_eq!(sys.firewall_rules()["NewHelp (local network)"], Path::new(EXE));

    set_display_version(&sys, "1.3.0").unwrap();
    assert_eq!(sys.entry().unwrap().display_version, "1.3.0");
}

#[test]
fn install_same_file_copies_nothing() {
    let sys = FakeSystem::new();
    sys.set_same(true);
    sys.set_state(ServiceState::Running);
    let mut steps = 0;
    let _ = install(&sys, Path::new(EXE), "1.2.3", "", true, &mut |_| steps += 1).unwrap();
    check_calls(&sys, &[&format!("SameFile {EXE} {EXE}")], install_tail());
    assert_eq!((sys.state(), steps), (ServiceState::Running, 3));
}

#[test]
fn install_with_service() {
    // A running one is stopped for the copy and started again.
    let sys = FakeSystem::new();
    sys.set_state(ServiceState::Running);
    let _ = install_as(&sys, "1.2.3", "").unwrap();
    let head = [&same_call(), "InstalledVersion", "Service", "StopService", &copy_call(), "StartService"];
    check_calls(&sys, &head, install_tail());
    assert_eq!(sys.state(), ServiceState::Running);

    // Also when the copy fails; both errors are told.
    sys.reset();
    sys.remove_uninstall_entry().unwrap();
    sys.reset();
    sys.fail("CopyFile", "disk full");
    check_err(install_as(&sys, "1.2.3", ""), "disk full");
    check_calls(&sys, &head, vec![]);
    assert_eq!(sys.entry(), None);
    sys.fail("StartService", "no start");
    let e = format!("{:#}", install_as(&sys, "1.2.3", "").unwrap_err());
    assert!(e.contains("disk full") && e.contains("no start"), "{e}");

    // A stopped one stays stopped.
    let sys = FakeSystem::new();
    sys.set_state(ServiceState::Stopped);
    let _ = install_as(&sys, "1.2.3", "").unwrap();
    check_calls(&sys, &[&same_call(), "InstalledVersion", "Service", &copy_call()], install_tail());
}

#[test]
fn install_failed_step_ends_it() {
    let sys = FakeSystem::new();
    sys.fail("CreateShortcut", "no lnk");
    let mut steps = Vec::new();
    check_err(
        install(&sys, Path::new(THIS_EXE), "1.2.3", "", true, &mut |s| steps.push(s)),
        "Start menu entry: no lnk",
    );
    assert_eq!(steps, [InstallStep::Copy]);
    assert_eq!(sys.entry(), None);
}

#[test]
fn install_goes_on_without_firewall() {
    let sys = FakeSystem::new();
    sys.fail("FirewallAllow", "firewall off");
    let mut steps = 0;
    let done = install(&sys, Path::new(THIS_EXE), "1.2.3", "", true, &mut |_| steps += 1).unwrap();
    assert_eq!(done.firewall_error.unwrap().to_string(), "firewall off");
    assert_eq!(steps, 3);
}

#[test]
fn install_keeps_newer_program() {
    let sys = FakeSystem::new();
    sys.set_state(ServiceState::Running);
    let _ = install_as(&sys, "1.4.0", "").unwrap();
    sys.reset();
    // An older one-time helper (the installed 1.4.0 came from an update, say).
    let _ = install_as(&sys, "1.3.9", "").unwrap();
    check_calls(&sys, &[&same_call(), "InstalledVersion", &format!("FileSize {EXE}")], install_tail());
    assert_eq!(sys.entry().unwrap().display_version, "1.4.0");
    assert_eq!(sys.state(), ServiceState::Running);
}

#[test]
fn install_replaces_same_or_older_version() {
    for installed in ["1.4.0", "1.3.0", "0.0.0", "not a version"] {
        let sys = FakeSystem::new();
        sys.set_uninstall_entry(&UninstallEntry { display_version: installed.into(), ..Default::default() }).unwrap();
        let _ = install_as(&sys, "1.4.0", "").unwrap();
        assert!(sys.calls().contains(&copy_call()), "{installed}");
        assert_eq!(sys.entry().unwrap().display_version, "1.4.0");
    }
    // A newer version in the entry, but the program is gone.
    let sys = FakeSystem::new();
    sys.set_uninstall_entry(&UninstallEntry { display_version: "9.0.0".into(), ..Default::default() }).unwrap();
    sys.fail("FileSize", "not found");
    assert!(install_as(&sys, "1.4.0", "").is_err());
    assert!(sys.calls().contains(&copy_call()));
}

/// The installing helper's relay goes into the Start menu entry, so the
/// installed helper reaches it too, also after an update to a program with no
/// relay built in.
#[test]
fn install_shortcut_relay() {
    let sys = FakeSystem::new();
    let args = || sys.shortcuts()[Path::new(&main_lnk())].args.clone();
    let _ = install_as(&sys, "1.2.3", "ws://10.0.0.5:8080").unwrap();
    assert_eq!(args(), r#"--relay "ws://10.0.0.5:8080""#);
    let _ = install_as(&sys, "1.2.3", "").unwrap();
    assert_eq!(args(), "");
    // --no-lan is passed on, and the firewall is left alone.
    sys.reset();
    for (relay, want) in [("ws://r", r#"--relay "ws://r" --no-lan"#), ("", "--no-lan")] {
        let _ = install(&sys, Path::new(THIS_EXE), "1.2.3", relay, false, &mut |_| {}).unwrap();
        assert_eq!(args(), want);
    }
    assert!(!sys.calls().iter().any(|c| c.starts_with("Firewall")));
    // An address that can't be quoted is refused before anything is done.
    for bad in ["ws://x\" --evil \"", "ws://x\n", "ws://x\x7f"] {
        let sys = FakeSystem::new();
        assert!(install_as(&sys, "1.2.3", bad).is_err());
        assert!(sys.calls().is_empty());
    }
}

#[test]
fn install_on_linux() {
    let sys = FakeSystem::linux();
    let this = Path::new("/home/u/Downloads/NewHelp-linux-amd64");
    let _ = install(&sys, this, "1.2.3", "wss://r.example/a b?c=$1&d=50%", true, &mut |_| {}).unwrap();
    let menu = "/usr/local/share/applications";
    let args = r#"--relay "wss://r.example/a b?c=\\$1&d=50%%""#;
    let want = [
        format!("SameFile {} {LINUX_EXE}", this.display()),
        "InstalledVersion".into(),
        "Service".into(),
        format!("CopyFile {} {LINUX_EXE}", this.display()),
        format!("FileSize {LINUX_EXE}"),
        format!("CreateShortcut {menu}/newhelp.desktop {LINUX_EXE} {args} NewHelp"),
        "SetUninstallEntry".into(),
        "FirewallClean".into(),
        format!("FirewallAllow NewHelp (local network) {LINUX_EXE}"),
    ];
    assert_eq!(sys.calls(), want);

    // One turn-off entry has both languages, and it stays when that changes.
    let store = MemStore::new();
    for lang in ["de", "en"] {
        enable_permanent(&sys, &store, &test_state(lang)).unwrap();
        assert_eq!(sys.shortcuts().len(), 2);
    }
    // The program folder goes too: nothing is left for finish_uninstall.
    sys.reset();
    uninstall(&sys, &store, None, &mut |_| {}).unwrap();
    let want = [
        "Service".to_string(),
        "StopService".into(),
        "DeleteService".into(),
        format!("RemoveFile {menu}/newhelp.desktop"),
        format!("RemoveFile {menu}/newhelp-turn-off.desktop"),
        "FirewallRemove NewHelp (local network)".into(),
        "FirewallClean".into(),
        "RemoveUninstallEntry".into(),
        "RemoveAll /opt/newhelp".into(),
    ];
    assert_eq!(sys.calls(), want);
    assert!(sys.shortcuts().is_empty());
}

#[test]
fn desktop_quoting() {
    for (arg, want) in [
        ("ws://10.0.0.5:8080", "ws://10.0.0.5:8080"),
        ("wss://müller.example/x_y-z", "wss://müller.example/x_y-z"),
        ("50%", "50%%"),
        ("", r#""""#),
        ("a b;c", r#""a b;c""#),
        ("a`b", r#""a\\`b""#),
        (r"a\b", r#""a\\\\b""#),
    ] {
        assert_eq!(desktop_quote(arg), want, "{arg}");
    }
}

fn test_state(lang: &str) -> State {
    let (device_id, key) = new_identity();
    State {
        device_id,
        key,
        relay_url: "wss://relay.test".into(),
        lang: lang.into(),
        pairing: Some(Pairing {
            supporter_name: "Anna".into(),
            supporter_key: new_identity().1.verifying_key(),
            screen_away: false,
            paired: None,
        }),
        last_client_end: None,
        registration: Registration::Known,
        no_lan: false,
    }
}

fn fakes() -> (Arc<FakeSystem>, Arc<MemStore>) {
    let sys = Arc::new(FakeSystem::new());
    let store = Arc::new(MemStore::with_log(sys.clone()));
    (sys, store)
}

#[test]
fn enable_permanent_order() {
    let turn_off = |on: &str, off: &str| {
        vec![
            format!("CreateShortcut {} {EXE} agent --turn-off {on}", lnk(on)),
            format!("RemoveFile {}", lnk(off)),
            "Service".into(),
        ]
    };
    for (state, lang, mut calls, tail) in [
        (ServiceState::Missing, "de", turn_off(DE, EN), vec![format!("CreateService {EXE}"), "StartService".into()]),
        (ServiceState::Running, "en", turn_off(EN, DE), vec!["StopService".into(), "StartService".into()]),
        (ServiceState::Stopped, "en", turn_off(EN, DE), vec!["StartService".into()]),
    ] {
        let (sys, store) = fakes();
        sys.set_state(state);
        let st = test_state(lang);
        enable_permanent(&*sys, &*store, &st).unwrap();
        calls.extend(tail);
        check_calls(&sys, &["Store.Save"], calls);
        assert_eq!(store.state(), Some(st));
        assert_eq!(sys.state(), ServiceState::Running);
    }

    let (sys, store) = fakes();
    store.fail_saves("access denied");
    check_err(enable_permanent(&*sys, &*store, &test_state("en")), "access denied");
    check_calls(&sys, &["Store.Save"], vec![]);
}

fn uninstall_tail() -> Vec<String> {
    vec![
        "Store.Delete".into(),
        "Store.Remove summaries.json".into(),
        "Store.Remove session.lock".into(),
        "Store.Remove update.json".into(),
        format!("RemoveFile {}", main_lnk()),
        format!("RemoveFile {}", lnk(DE)),
        format!("RemoveFile {}", lnk(EN)),
        "FirewallRemove NewHelp (local network)".into(),
        "FirewallClean".into(),
        "RemoveUninstallEntry".into(),
    ]
}

const ALL_GROUPS: [UninstallStep; 4] =
    [UninstallStep::Service, UninstallStep::Access, UninstallStep::Shortcuts, UninstallStep::Entry];

fn recording_forget(sys: &Arc<FakeSystem>, result: Result<(), &'static str>) -> Forget {
    let sys = sys.clone();
    Arc::new(move |st| {
        let sys = sys.clone();
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(1)).await; // needs a runtime
            sys.record(format!("Forget {}", st.device_id));
            result.map_err(|e| anyhow!(e))
        })
    })
}

#[test]
fn uninstall_order() {
    let (sys, store) = fakes();
    let _ = install_as(&sys, "1.2.3", "").unwrap();
    sys.set_state(ServiceState::Running);
    sys.reset();
    let st = test_state("de");
    store.set_state(Some(st.clone()));
    let mut steps = Vec::new();
    // A relay that can't be reached doesn't stop it.
    let forget = recording_forget(&sys, Err("relay down"));
    uninstall(&*sys, &*store, Some(&forget), &mut |s| steps.push(s)).unwrap();
    let forgot = format!("Forget {}", st.device_id);
    check_calls(&sys, &["Service", "StopService", "DeleteService", &forgot], uninstall_tail());
    assert_eq!(steps, ALL_GROUPS);
    assert_eq!((sys.state(), store.state(), sys.entry()), (ServiceState::Missing, None, None));
    assert!(sys.shortcuts().is_empty() && sys.firewall_rules().is_empty());
}

#[test]
fn uninstall_forgets_only_with_a_relay_and_a_state() {
    let (sys, store) = fakes();
    let forget = recording_forget(&sys, Ok(()));
    uninstall(&*sys, &*store, Some(&forget), &mut |_| {}).unwrap();
    check_calls(&sys, &["Service"], uninstall_tail());

    sys.reset();
    sys.set_state(ServiceState::Stopped);
    store.set_state(Some(State { relay_url: String::new(), ..test_state("en") }));
    uninstall(&*sys, &*store, Some(&forget), &mut |_| {}).unwrap();
    check_calls(&sys, &["Service", "DeleteService"], uninstall_tail());
}

#[test]
fn uninstall_goes_on_after_errors() {
    let (sys, store) = fakes();
    sys.set_state(ServiceState::Running);
    sys.fail("StopService", "stop timed out");
    sys.fail("DeleteService", "scm says no");
    // These leave nothing behind that matters.
    sys.fail("FirewallRemove", "the firewall does not run");
    sys.fail("FirewallClean", "the firewall does not run");
    let mut steps = Vec::new();
    let e = format!("{:#}", uninstall(&*sys, &*store, None, &mut |s| steps.push(s)).unwrap_err());
    assert_eq!(e, "uninstall: stop the service: stop timed out\nuninstall: delete the service: scm says no");
    check_calls(&sys, &["Service", "StopService", "DeleteService"], uninstall_tail());
    assert_eq!(steps, ALL_GROUPS);
}

/// A forget that never ends is given up, wherever uninstall is called from.
#[tokio::test(start_paused = true)]
async fn forget_from_within_a_runtime() {
    let (sys, store) = fakes();
    store.set_state(Some(test_state("en")));
    let forget = recording_forget(&sys, Ok(()));
    uninstall(&*sys, &*store, Some(&forget), &mut |_| {}).unwrap();
    assert!(sys.calls().iter().any(|c| c.starts_with("Forget ")));
}

#[test]
fn finish_uninstall_calls() {
    let sys = FakeSystem::new();
    let dir = r"C:\Program Files\NewHelp";
    let me = std::env::current_exe().unwrap();
    let tail = vec![format!("RemoveAll {dir}"), format!("DeleteAtReboot {}", me.display())];
    finish_uninstall(&sys, dir, 4242).unwrap();
    check_calls(&sys, &["WaitProcess 4242 30s"], tail.clone());

    // It still removes what it can.
    sys.reset();
    sys.fail("WaitProcess", "still running");
    check_err(finish_uninstall(&sys, dir, 4242), "still running");
    check_calls(&sys, &["WaitProcess 4242 30s"], tail);
}

#[test]
fn finish_uninstall_only_program_dir() {
    let sys = FakeSystem::new();
    for dir in [
        r"C:\Windows",
        r"C:\Program Files",
        r"C:\Program Files\NewHelp\..",
        r"C:\Program Files\NewHelp\x",
        "",
        r"\\C:\Program Files\NewHelp",
    ] {
        assert!(finish_uninstall(&sys, dir, 4242).is_err(), "{dir}");
    }
    assert!(sys.calls().is_empty());
    for dir in [r"c:\program files\newhelp\", "C:/Program Files/x/../NewHelp/."] {
        finish_uninstall(&sys, dir, 4242).unwrap();
    }
    let linux = FakeSystem::linux();
    assert!(finish_uninstall(&linux, "/opt/newhelp/bin", 4242).is_err() && linux.calls().is_empty());
}

/// The service removing itself at turn-off: both turn-off entries and the
/// service (marked for deletion; it is still running), and nothing else.
#[test]
fn remove_permanent_calls() {
    let sys = FakeSystem::new();
    let calls = [format!("RemoveFile {}", lnk(DE)), format!("RemoveFile {}", lnk(EN)), "DeleteService".into()];
    sys.set_state(ServiceState::Running);
    remove_permanent(&sys).unwrap();
    assert_eq!(sys.calls(), calls);
    sys.reset();
    sys.fail("RemoveFile", "locked");
    check_err(remove_permanent(&sys), "locked");
    assert_eq!(sys.calls(), calls);
}

// Permanent access.

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 26, 9, 30, 0).unwrap()
}

/// [`PairDeps`] over the fakes whose ask and forget record what they got.
struct Fixture {
    sys: Arc<FakeSystem>,
    store: Arc<MemStore>,
    deps: PairDeps,
    asked: Arc<StdMutex<Vec<Question>>>,
    forgot: Arc<StdMutex<Vec<State>>>,
}

fn fixture(answer: Answer) -> Fixture {
    fixture_with(move || Box::pin(async move { answer }))
}

fn fixture_with(answer: impl Fn() -> BoxFuture<'static, Answer> + Send + Sync + 'static) -> Fixture {
    let (sys, store) = fakes();
    let (asked, forgot): (Arc<StdMutex<Vec<_>>>, Arc<StdMutex<Vec<_>>>) = Default::default();
    let (asked2, forgot2) = (asked.clone(), forgot.clone());
    let deps = PairDeps {
        sys: sys.clone(),
        store: store.clone(),
        this_exe: THIS_EXE.into(),
        version: "0.0.0".into(),
        relay_url: "wss://relay.test".into(),
        lan: true,
        lang: "de".into(),
        ask: Arc::new(move |q| {
            asked2.lock().unwrap().push(q);
            answer()
        }),
        forget: Some(Arc::new(move |st| {
            forgot2.lock().unwrap().push(st);
            Box::pin(async { Err(anyhow!("relay down")) }) // best effort
        })),
        now,
        log: None,
        busy: Default::default(),
    };
    Fixture { sys, store, deps, asked, forgot }
}

const YES: Answer = Answer { allow: true, screen_away: false };

fn request(key: &VerifyingKey) -> PairRequest {
    PairRequest {
        pc_name: "Müller office".into(),
        supporter_key: key.to_bytes().to_vec(),
        note: "for the printer".into(),
    }
}

fn supporter_key() -> VerifyingKey {
    new_identity().1.verifying_key()
}

impl Fixture {
    async fn pair(&self, name: &str, key: &VerifyingKey) -> Result<PairResult> {
        pair(&CancellationToken::new(), &self.deps, name, true, &request(key)).await
    }

    /// Stores a state paired with `key` under `name`.
    fn paired(&self, name: &str, key: VerifyingKey) -> State {
        let mut st = test_state("en");
        st.relay_url = "wss://old.relay".into();
        st.last_client_end = Some(now());
        st.pairing =
            Some(Pairing { supporter_name: name.into(), supporter_key: key, screen_away: false, paired: Some(now()) });
        self.store.set_state(Some(st.clone()));
        st
    }

    /// Checks that the PC was installed and set up for `key`.
    #[track_caller]
    fn check_set_up(&self, res: &PairResult, key: VerifyingKey, name: &str, screen_away: bool) -> State {
        let st = self.store.state().expect("no state saved");
        let want = PairResult {
            allowed: true,
            device_id: st.device_id.clone(),
            device_key: st.key.verifying_key().to_bytes().to_vec(),
            screen_away,
        };
        assert_eq!(*res, want);
        let pairing = Pairing { supporter_name: name.into(), supporter_key: key, screen_away, paired: Some(now()) };
        assert_eq!(st.pairing, Some(pairing));
        assert_eq!((&*st.lang, st.last_client_end, st.registration), ("de", None, Registration::New));
        assert_eq!(st.no_lan, !self.deps.lan);
        assert!(self.sys.entry().is_some() && self.sys.shortcuts().contains_key(Path::new(&lnk(DE))));
        assert_eq!(self.sys.state(), ServiceState::Running);
        st
    }

    fn asked(&self) -> Vec<Question> {
        self.asked.lock().unwrap().clone()
    }

    fn forgot(&self) -> Vec<State> {
        self.forgot.lock().unwrap().clone()
    }

    fn main_args(&self) -> String {
        self.sys.shortcuts()[Path::new(&main_lnk())].args.clone()
    }
}

#[tokio::test]
async fn pair_first_time() {
    let f = fixture(YES);
    let key = supporter_key();
    let res = f.pair("Anna", &key).await.unwrap();
    let st = f.check_set_up(&res, key, "Anna", false);
    assert_eq!(st.relay_url, "wss://relay.test");
    let q = Question {
        supporter: "Anna".into(),
        verified: true,
        pc_name: "Müller office".into(),
        note: "for the printer".into(),
        replaces: String::new(),
    };
    assert_eq!(f.asked(), [q]);
    assert!(f.forgot().is_empty());
    assert_eq!(f.main_args(), r#"--relay "wss://relay.test""#);
}

#[tokio::test]
async fn pair_same_supporter_keeps_identity() {
    let f = fixture(Answer { allow: true, screen_away: true });
    let key = supporter_key();
    let old = f.paired("Anna", key);
    let res = f.pair("Anna B.", &key).await.unwrap();
    let st = f.check_set_up(&res, key, "Anna B.", true);
    assert_eq!((&st.device_id, &st.key, &*st.relay_url), (&old.device_id, &old.key, "wss://relay.test"));
    assert_eq!(f.asked()[0].replaces, "");
    assert!(f.forgot().is_empty());
}

/// A helper without a relay does not take away the one the supporter reaches
/// the PC through; another supporter starts without it.
#[tokio::test]
async fn pair_without_a_relay_keeps_the_old_one() {
    let mut f = fixture(YES);
    (f.deps.relay_url, f.deps.lan) = (String::new(), false);
    let key = supporter_key();
    f.paired("Anna", key);
    let res = f.pair("Anna", &key).await.unwrap();
    assert_eq!(f.check_set_up(&res, key, "Anna", false).relay_url, "wss://old.relay");
    assert_eq!(f.main_args(), r#"--relay "wss://old.relay" --no-lan"#);
    f.deps.lan = true;
    let key = supporter_key();
    let res = f.pair("Eve", &key).await.unwrap();
    assert_eq!(f.check_set_up(&res, key, "Eve", false).relay_url, "");
    assert_eq!(f.main_args(), "");
}

#[tokio::test]
async fn pair_new_supporter_new_identity() {
    let f = fixture(YES);
    let old = f.paired("Old Helper", supporter_key());
    let key = supporter_key();
    let res = f.pair("Anna", &key).await.unwrap(); // the relay not answering is fine
    let st = f.check_set_up(&res, key, "Anna", false);
    assert!(st.device_id != old.device_id && st.key != old.key);
    assert_eq!(f.asked()[0].replaces, "Old Helper");
    assert_eq!(f.forgot(), [old]);
}

/// Without a relay there is nothing to forget and nothing to pass on.
#[tokio::test]
async fn pair_in_the_local_network() {
    let mut f = fixture(YES);
    f.deps.relay_url = String::new();
    let old = f.paired("Old Helper", supporter_key());
    f.store.set_state(Some(State { relay_url: String::new(), ..old }));
    let key = supporter_key();
    let res = pair(&CancellationToken::new(), &f.deps, "Anna", false, &request(&key)).await.unwrap();
    f.check_set_up(&res, key, "Anna", false); // the state has the plain name
    assert!(f.forgot().is_empty());
    assert_eq!(f.main_args(), "");
    assert_eq!(f.asked()[0].label("en"), i18n::tf("en", "via_lan", &[&"Anna"]));
    let nobody = Question { supporter: "?".into(), ..f.asked()[0].clone() };
    assert_eq!(nobody.label("de"), i18n::t("de", "someone_lan"));
    assert_eq!(Question { verified: true, ..nobody }.label("de"), "?");
}

#[tokio::test]
async fn pair_denied() {
    let f = fixture(Answer { allow: false, screen_away: true });
    let old = f.paired("Old Helper", supporter_key());
    assert_eq!(f.pair("Anna", &supporter_key()).await.unwrap(), PairResult::default());
    assert!(f.sys.calls().is_empty() && f.forgot().is_empty());
    assert_eq!(f.store.state(), Some(old));
}

#[tokio::test(start_paused = true)]
async fn pair_no_answer_is_no() {
    let f = fixture_with(|| {
        Box::pin(async {
            tokio::time::sleep(ASK_TIMEOUT).await; // an Allow too late
            YES
        })
    });
    let start = tokio::time::Instant::now();
    assert_eq!(f.pair("Anna", &supporter_key()).await.unwrap(), PairResult::default());
    assert_eq!(start.elapsed().as_secs(), 120);
    assert!(f.sys.calls().is_empty());
}

/// The supporter stops the request while the helpee is asked: not allowed, no
/// error, nothing changes, even if the answer comes in late as an Allow.
#[tokio::test]
async fn pair_cancelled() {
    for late_allow in [false, true] {
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        let f = fixture_with(move || {
            let c = c.clone();
            Box::pin(async move {
                c.cancel();
                if !late_allow {
                    std::future::pending::<()>().await;
                }
                YES
            })
        });
        let res = pair(&cancel, &f.deps, "Anna", true, &request(&supporter_key())).await.unwrap();
        assert_eq!(res, PairResult::default());
        assert!(f.sys.calls().is_empty());
        assert!(f.deps.busy.try_lock().is_ok());
    }
}

#[tokio::test]
async fn pair_one_at_a_time() {
    let f = fixture_with(|| Box::pin(std::future::pending()));
    let key = supporter_key();
    let mut first = Box::pin(f.pair("Anna", &key));
    while f.asked().is_empty() {
        tokio::select! {
            _ = &mut first => panic!("answered"),
            _ = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
    }
    check_err(f.pair("Eve", &key).await, "already being set up");
    assert_eq!(f.asked().len(), 1);
    drop(first);
    assert!(f.deps.busy.try_lock().is_ok());
}

/// Nobody is asked for what can't be done.
#[tokio::test]
async fn pair_without_systemd() {
    let f = fixture(YES);
    f.sys.set_services(false);
    check_err(f.pair("Anna", &supporter_key()).await, i18n::t("de", "no_systemd"));
    assert!(f.asked().is_empty() && f.sys.calls().is_empty() && f.store.state().is_none());
}

#[tokio::test]
async fn pair_bad_supporter_key() {
    let f = fixture(YES);
    let mut r = request(&supporter_key());
    r.supporter_key.pop();
    check_err(pair(&CancellationToken::new(), &f.deps, "Anna", true, &r).await, "invalid supporter key");
    assert!(f.asked().is_empty());
}

#[tokio::test]
async fn pair_install_fails() {
    let f = fixture(YES);
    f.sys.fail("CopyFile", "access denied");
    check_err(f.pair("Anna", &supporter_key()).await, "access denied");
    assert_eq!(f.store.state(), None);
    assert!(!f.sys.calls().contains(&"Store.Save".to_string()));
}

#[tokio::test]
async fn pair_logs_firewall_failure() {
    let mut f = fixture(YES);
    let log: Arc<StdMutex<Vec<String>>> = Default::default();
    let log2 = log.clone();
    f.deps.log = Some(Arc::new(move |s| log2.lock().unwrap().push(s.into())));
    f.sys.fail("FirewallAllow", "firewall off");
    let key = supporter_key();
    let res = f.pair("Anna", &key).await.unwrap();
    f.check_set_up(&res, key, "Anna", false);
    assert_eq!(*log.lock().unwrap(), ["install: firewall rule: firewall off"]);
}

/// The calls after the last one that starts with `prefix`.
fn calls_after(calls: &[String], prefix: &str) -> Vec<String> {
    let i = calls.iter().rposition(|c| c.starts_with(prefix)).expect(prefix);
    calls[i + 1..].to_vec()
}

/// When turning permanent access on fails after the new state was saved, what
/// was there is put back: no state and no service made here, or the old
/// pairing (whose device ID is then not forgotten).
#[tokio::test]
async fn pair_enable_fails() {
    let gone = ["Store.Delete".to_string(), format!("RemoveFile {}", lnk(DE)), format!("RemoveFile {}", lnk(EN))];

    // First pairing, the service can't be created.
    let f = fixture(YES);
    f.sys.fail("CreateService", "scm says no");
    check_err(f.pair("Anna", &supporter_key()).await, "scm says no");
    assert_eq!(calls_after(&f.sys.calls(), "CreateService"), gone);
    assert_eq!(f.store.state(), None);
    assert_eq!(f.sys.shortcuts().len(), 1); // NewHelp.lnk stays

    // First pairing, it can't be started.
    let f = fixture(YES);
    f.sys.fail("StartService", "scm says no");
    check_err(f.pair("Anna", &supporter_key()).await, "scm says no");
    let calls = calls_after(&f.sys.calls(), "StartService");
    assert_eq!(calls[..2], ["StopService", "DeleteService"]);
    assert_eq!(calls[2..], gone);
    assert_eq!((f.store.state(), f.sys.state()), (None, ServiceState::Missing));

    // Another supporter had access: the English state, the new setup is German.
    let f = fixture(YES);
    f.sys.set_same(true);
    f.sys.set_state(ServiceState::Running);
    let old = f.paired("Old Helper", supporter_key());
    f.sys.fail("StartService", "scm says no");
    check_err(f.pair("Anna", &supporter_key()).await, "scm says no");
    assert_eq!(f.store.state(), Some(old));
    assert!(f.forgot().is_empty());
    assert!(!f.sys.calls().iter().any(|c| c.starts_with("DeleteService") || c.starts_with("CreateService")));
    let want = [
        "StartService".to_string(), // the one that fails
        "Store.Save".into(),
        format!("CreateShortcut {} {EXE} agent --turn-off {EN}", lnk(EN)),
        format!("RemoveFile {}", lnk(DE)),
        "Service".into(),
        "StartService".into(),
    ];
    assert_eq!(calls_after(&f.sys.calls(), "StopService"), want);
    assert_eq!(f.sys.shortcuts().len(), 2);

    // The new state can't be saved.
    let f = fixture(YES);
    let old = f.paired("Old Helper", supporter_key());
    f.store.fail_saves("scm says no");
    check_err(f.pair("Anna", &supporter_key()).await, "scm says no");
    assert!(calls_after(&f.sys.calls(), "Store.Save").is_empty());
    assert_eq!(f.store.state(), Some(old));
    assert!(f.forgot().is_empty());
}

/// The supporter's texts are made printable and cut before the helpee sees
/// them, and the name is stored that way.
#[tokio::test]
async fn pair_sanitises() {
    let f = fixture(YES);
    f.paired("Old\x1b[2J \u{202E}Helper", supporter_key());
    let long = "ä".repeat(100);
    let key = supporter_key();
    let r = PairRequest {
        pc_name: format!("\u{2066}PC\x07 {long}"),
        supporter_key: key.to_bytes().to_vec(),
        note: format!("\tbecause\u{200F} {long}"),
    };
    let name = format!("  Ev\x1b[31mil\u{202E}\r\n{long}");
    let res = pair(&CancellationToken::new(), &f.deps, &name, true, &r).await.unwrap();
    let want = Question {
        supporter: format!("Ev[31mil{}", "ä".repeat(72)),
        verified: true,
        pc_name: format!("PC {}", "ä".repeat(37)),
        note: format!("because {}", "ä".repeat(72)),
        replaces: "Old[2J Helper".into(),
    };
    f.check_set_up(&res, key, &want.supporter, false);
    assert_eq!(f.asked(), [want]);

    let f = fixture(YES);
    f.pair("\x1b\u{202E} ", &key).await.unwrap();
    assert_eq!(f.asked()[0].supporter, "?");
}
