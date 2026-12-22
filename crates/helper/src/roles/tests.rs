//! The roles with stand-ins for the service and the user.

use super::*;
use nh_core::{
    link::{typ, Conn, Reply, Status},
    transport,
};
use nh_platform::device::new_identity;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    sync::Mutex,
};

const PUBLISHED: &str = r"\\.\pipe\NewHelp.1.0123456789abcdef0123456789abcdef";
const NAMED: &str = r"\\.\pipe\NewHelp.1.ffffffffffffffffffffffffffffffff";

/// The service as a program in a session finds it.
struct FakeAccess {
    service: Mutex<fn() -> Result<u32, PipeError>>,
    published: bool,
    /// What each dial fails with in turn; then they work.
    dials: Mutex<VecDeque<PipeError>>,
    dialled: Mutex<Vec<String>>,
    supporter: &'static str,
    /// The service can't turn permanent access off.
    broken: bool,
    turned_off: Arc<AtomicBool>,
}

fn running() -> FakeAccess {
    FakeAccess {
        service: Mutex::new(|| Ok(42)),
        published: true,
        dials: Mutex::default(),
        dialled: Mutex::default(),
        supporter: "Tom\x1b",
        broken: false,
        turned_off: Arc::default(),
    }
}

fn failing(dials: impl IntoIterator<Item = PipeError>) -> FakeAccess {
    FakeAccess { dials: Mutex::new(dials.into_iter().collect()), ..running() }
}

fn wrong_server() -> PipeError {
    PipeError::WrongServer { is: 7, want: 42 }
}

#[async_trait]
impl Access for FakeAccess {
    fn service(&self) -> Result<u32, PipeError> {
        (self.service.lock().unwrap())()
    }

    fn lookup(&self) -> Result<String, PipeError> {
        self.published.then(|| PUBLISHED.into()).ok_or(PipeError::NoPipe)
    }

    async fn dial(&self, name: &str, _wait: Duration) -> Result<DynConn, PipeError> {
        self.dialled.lock().unwrap().push(name.into());
        if let Some(e) = self.dials.lock().unwrap().pop_front() {
            return Err(e);
        }
        let (part, service) = transport::pipe();
        let (conn, broken, turned_off) = (Conn::new(service), self.broken, self.turned_off.clone());
        let status = Status { supporter: self.supporter.into(), ..Default::default() };
        tokio::spawn(async move {
            let sender = conn.clone();
            conn.run(|env| {
                let (sender, status, turned_off) = (sender.clone(), status.clone(), turned_off.clone());
                async move {
                    match env.typ.as_str() {
                        typ::PART_HELLO => {
                            tokio::spawn(async move { sender.notify(typ::STATUS, Some(&status)).await });
                            None
                        }
                        typ::TURN_OFF if broken => Some(Reply::error("no")),
                        typ::TURN_OFF => {
                            turned_off.store(true, SeqCst);
                            Some(Reply::ack())
                        }
                        _ => None,
                    }
                }
            })
            .await
        });
        Ok(part)
    }
}

#[derive(Default)]
struct User {
    yes: bool,
    asked: Mutex<Vec<String>>,
    told: Mutex<Vec<String>>,
}

impl Prompt for User {
    fn ask(&self, text: &str) -> bool {
        self.asked.lock().unwrap().push(text.into());
        self.yes
    }
    fn tell(&self, text: &str, _: DialogIcon) {
        self.told.lock().unwrap().push(text.into());
    }
}

/// Runs turn-off; returns the exit code, the questions and the messages.
async fn run_turn_off(lang: &'static str, access: &FakeAccess, yes: bool) -> (i32, Vec<String>, Vec<String>) {
    let user = Arc::new(User { yes, ..User::default() });
    let code = turn_off(lang, access, user.clone()).await;
    let take = |texts: &Mutex<Vec<String>>| std::mem::take(&mut *texts.lock().unwrap());
    (code, take(&user.asked), take(&user.told))
}

#[tokio::test]
async fn turning_off() {
    let access = running();
    let (code, asked, told) = run_turn_off("en", &access, true).await;
    let question = "Turn off permanent access for Tom? Tom will no longer be able to connect to this PC without you.";
    assert_eq!((code, asked, told), (0, vec![question.into()], vec!["Permanent access is off.".into()]));
    assert!(access.turned_off.load(SeqCst));
    assert_eq!(*access.dialled.lock().unwrap(), [PUBLISHED]);

    let access = FakeAccess { supporter: "", ..running() };
    let (code, asked, told) = run_turn_off("en", &access, false).await;
    assert!(asked[0].starts_with("Turn off permanent access for Your supporter? Your supporter will"), "{asked:?}");
    assert!(code == 0 && told.is_empty() && !access.turned_off.load(SeqCst));

    let access = FakeAccess { broken: true, ..running() };
    let (code, _, told) = run_turn_off("en", &access, true).await;
    assert_eq!((code, told), (1, vec!["Permanent access could not be turned off. Try again in a minute.".into()]));
}

#[tokio::test]
async fn turning_off_without_the_service() {
    let access = FakeAccess { service: Mutex::new(|| Err(PipeError::NoService)), ..running() };
    assert_eq!(run_turn_off("en", &access, true).await, (0, vec![], vec!["Permanent access is not on.".into()]));
    // Installed but not running.
    let access = FakeAccess { service: Mutex::new(|| Err(anyhow::anyhow!("not running").into())), ..running() };
    let not_responding = "NewHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal.";
    assert_eq!(run_turn_off("de", &access, true).await, (1, vec![], vec![not_responding.into()]));
    assert!(access.dialled.lock().unwrap().is_empty());

    // It runs but can't be reached: the message says why.
    for (access, dialled, reason) in [
        (failing([wrong_server()]), 1, "another program answered instead of the service"),
        (FakeAccess { published: false, ..running() }, 0, "the service has no connection ready for this session"),
        (failing([PipeError::TimedOut]), 1, "the service has no connection ready for this session"),
        (failing([anyhow::anyhow!("access denied").into()]), 1, "the service did not answer"),
    ] {
        let want = tf("en", "turn_off_unreachable", &[&reason]);
        assert_eq!(run_turn_off("en", &access, true).await, (1, vec![], vec![want]));
        assert_eq!(access.dialled.lock().unwrap().len(), dialled);
    }
}

/// Runs `connect_part`; returns whether it connected, the names it dialled,
/// and the fallback icon's reason if it was shown (it is gone then). While it
/// shows, `meanwhile` runs.
async fn run_connect(
    access: &FakeAccess,
    pipe: Option<&str>,
    meanwhile: impl Fn(&FakeAccess) + Send + Sync,
) -> (bool, Vec<String>, Option<String>) {
    struct Shown(Arc<AtomicBool>);
    impl Drop for Shown {
        fn drop(&mut self) {
            self.0.store(false, SeqCst);
        }
    }
    let (on, mut why) = (Arc::new(AtomicBool::new(false)), None);
    let (icon, reason) = (on.clone(), &mut why);
    let fallback: Fallback = Box::new(move |text| {
        *reason = Some(text.to_string());
        icon.store(true, SeqCst);
        meanwhile(access);
        Ok(Box::new(Shown(icon)))
    });
    let conn = connect_part("en", access, pipe.map(String::from), fallback, Duration::from_millis(1)).await;
    assert!(!on.load(SeqCst), "the fallback icon stayed");
    let dialled = access.dialled.lock().unwrap().clone();
    (conn.is_some(), dialled, why)
}

#[tokio::test]
async fn connecting_the_part() {
    let nothing = |_: &FakeAccess| ();
    // The name from the command line, else the published one.
    assert_eq!(run_connect(&running(), Some(NAMED), nothing).await, (true, vec![NAMED.into()], None));
    assert_eq!(run_connect(&running(), None, nothing).await, (true, vec![PUBLISHED.into()], None));
    // No service: nothing to show.
    let access = FakeAccess { service: Mutex::new(|| Err(PipeError::NoService)), ..failing([PipeError::TimedOut]) };
    assert_eq!(run_connect(&access, None, nothing).await, (false, vec![PUBLISHED.into()], None));

    // Another program holds the pipe: the icon says so until the service
    // answers under its new name.
    let access = failing([wrong_server(), wrong_server(), wrong_server()]);
    let (connected, dialled, why) = run_connect(&access, Some(NAMED), nothing).await;
    assert!(connected);
    assert_eq!(dialled, [NAMED, PUBLISHED, PUBLISHED, PUBLISHED]);
    assert_eq!(why.as_deref(), Some("another program answered instead of the service"));

    // The service is removed meanwhile.
    let access = FakeAccess { published: false, ..running() };
    let removed = |a: &FakeAccess| *a.service.lock().unwrap() = || Err(PipeError::NoService);
    let why = "the service has no connection ready for this session";
    assert_eq!(run_connect(&access, None, removed).await, (false, vec![], Some(why.into())));

    // The icon can't be shown.
    let access = failing([PipeError::TimedOut]);
    let fallback: Fallback = Box::new(|_| Err(io::Error::other("no window")));
    assert!(connect_part("en", &access, None, fallback, Duration::ZERO).await.is_none());
}

#[test]
fn service_collaborators() {
    assert_eq!(service(), 2, "not started by the service manager");
    let (device_id, key) = new_identity();
    let state = |lang: &str| State {
        device_id: device_id.clone(),
        key: key.clone(),
        relay_url: String::new(),
        lang: lang.into(),
        pairing: None,
        last_client_end: None,
        registration: Default::default(),
        no_lan: false,
    };
    assert_eq!(service_lang(Ok(state("de"))), "de");
    assert_eq!(service_lang(Ok(state("en"))), "en");
    assert_eq!(service_lang(Ok(state("fr"))), detect());
    assert_eq!(service_lang(Err(device::Error::NoState)), detect());

    let nothing: LogFn = Arc::new(|_| ());
    let names = Arc::new(PipeTable::new(Arc::new(RegistryPipes::default()), None));
    let d = service_deps(FileStore::new(), names, "de", nothing.clone(), nothing);
    let info = (d.info)("de");
    assert_eq!((info.user.as_str(), info.lang.as_str()), (r"NT AUTHORITY\SYSTEM", "de"));
    assert!(!info.computer.is_empty());
    assert!(d.lan.is_some() && d.updates.is_some() && d.open_firewall.is_some());
}
