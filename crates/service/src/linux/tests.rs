use super::{
    launch::{as_user, desktop, parse_environ, runs_as, Candidate, UserProc},
    logind::{at_the_pc, changes, graphical, session_number, Logind, Session, Snapshot},
    socket::{dial, serve_pipes, session_of_user, ClientCheck, PipeOpts, Program},
    systemd::in_unit,
    users::{groups, parse_groups, parse_passwd, Passwd},
    *,
};
use crate::{
    deps::{Launcher, Proc, Sessions},
    pipe_names::{PipeDirectory, PipeError, PipeNames, PipeTable},
    shell::{Change, Control},
};
use nh_core::{transport::DynConn, CancellationToken};
use std::{
    collections::HashMap,
    fs::{self, Permissions},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};
use zbus::zvariant::{OwnedValue, Value};

const LONG: Duration = Duration::from_secs(5);

fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// This process.
fn us() -> ClientCheck {
    ClientCheck { uid: own_uid(), program: Arc::new(Program::installed().unwrap()) }
}

struct Fixed(String);

impl PipeNames for Fixed {
    fn first(&self) -> String {
        self.0.clone()
    }
    fn taken(&self, _: &str) -> String {
        self.0.clone()
    }
    fn ready(&self, _: &str) {}
    fn gone(&self, _: &str) {}
}

struct Server {
    conns: mpsc::UnboundedReceiver<DynConn>,
    problems: Arc<Mutex<Vec<String>>>,
    cancel: CancellationToken,
    run: JoinHandle<()>,
}

fn serve(name: &str, who: ClientCheck) -> Server {
    let (tx, conns) = mpsc::unbounded_channel();
    let problems = Arc::new(Mutex::new(vec![]));
    let (p, cancel, name) = (problems.clone(), CancellationToken::new(), Fixed(name.into()));
    let opts = PipeOpts {
        retry: Duration::from_millis(50),
        close_wait: Duration::from_millis(200),
        diag: Some(Arc::new(move |l: &str| p.lock().unwrap().push(l.into()))),
    };
    let c = cancel.clone();
    let run = tokio::spawn(async move { serve_pipes(&c, &name, &who, &opts, |conn| drop(tx.send(conn))).await });
    Server { conns, problems, cancel, run }
}

impl Server {
    async fn conn(&mut self) -> DynConn {
        timeout(LONG, self.conns.recv()).await.expect("no connection").unwrap()
    }

    async fn stop(self) {
        self.cancel.cancel();
        timeout(LONG, self.run).await.expect("still serving").unwrap();
    }
}

/// A folder for sockets, and the name of one in it.
fn socket() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let name = dir.path().join("newhelp/2.sock").to_str().unwrap().to_string();
    (dir, name)
}

async fn dial_us(name: &str) -> Result<DynConn, PipeError> {
    dial(name, own_uid(), || Ok(1), LONG).await
}

async fn exchange(a: &DynConn, b: &DynConn, msg: &str) {
    // At once: a long message does not fit into the socket.
    let (sent, got) = timeout(LONG, async { tokio::join!(a.write(msg.as_bytes()), b.read()) }).await.unwrap();
    sent.unwrap();
    assert!(got.unwrap() == msg.as_bytes());
}

#[tokio::test]
async fn socket_serves_and_closes() {
    let (_dir, name) = socket();
    // The server may come later than the client.
    let (server, dialed) = tokio::join!(
        async {
            sleep(Duration::from_millis(200)).await;
            serve(&name, us())
        },
        dial_us(&name)
    );
    let (mut server, c1) = (server, dialed.unwrap());
    let s1 = server.conn().await;
    exchange(&c1, &s1, r#"{"type":"part_hello"}"#).await;
    exchange(&s1, &c1, &"x".repeat(1 << 20)).await;
    // Another client while the first is connected.
    let c2 = dial_us(&name).await.unwrap();
    let s2 = server.conn().await;
    exchange(&c2, &s2, "two").await;
    exchange(&c1, &s1, "one again").await;

    // What was written before the close arrives, then the end.
    s1.write(b"off").await.unwrap();
    s1.close().await;
    assert_eq!(timeout(LONG, c1.read()).await.unwrap().unwrap(), b"off");
    assert!(timeout(LONG, c1.read()).await.unwrap().is_err());
    // Closing ends a waiting read, on both sides.
    for (near, far) in [(&c2, &s2), (&dial_us(&name).await.unwrap(), &server.conn().await)] {
        let n = near.clone();
        let reading = tokio::spawn(async move { n.read().await });
        sleep(Duration::from_millis(50)).await;
        near.close().await;
        assert!(timeout(LONG, reading).await.unwrap().unwrap().is_err());
        assert!(timeout(LONG, far.read()).await.unwrap().is_err());
    }
    // The end of the server closes those that nobody closed, and the socket is
    // gone.
    let c3 = dial_us(&name).await.unwrap();
    let _held = server.conn().await;
    server.stop().await;
    assert!(timeout(LONG, c3.read()).await.unwrap().is_err());
    assert!(!Path::new(&name).exists());
    let gone = dial(&name, own_uid(), || Ok(1), Duration::from_millis(150)).await;
    assert!(matches!(gone, Err(PipeError::TimedOut)), "{:?}", gone.err());
}

#[tokio::test]
async fn socket_checks_both_ends() {
    // Another user, and another program.
    let other = Program { path: "/bin/sh".into(), own: (0, 0) };
    for who in [ClientCheck { uid: own_uid() + 1, ..us() }, ClientCheck { program: Arc::new(other), ..us() }] {
        let (_dir, name) = socket();
        let mut server = serve(&name, who);
        // Not root can't give the socket away: then it is not made at all.
        if let Ok(c) = dial(&name, own_uid(), || Ok(1), Duration::from_millis(500)).await {
            assert!(timeout(LONG, c.read()).await.unwrap().is_err());
            assert!(server.problems.lock().unwrap()[0].contains("not the session part"));
        } else {
            assert_ne!(own_uid(), 0);
        }
        assert!(server.conns.try_recv().is_err(), "a connection was served");
        server.stop().await;
    }

    // A server that is not the service gets nothing.
    let (_dir, name) = socket();
    let mut server = serve(&name, us());
    let wrong = dial(&name, own_uid() + 1, || Ok(7), LONG).await;
    assert!(matches!(wrong, Err(PipeError::WrongServer { is, want: 7 }) if is == std::process::id()));
    assert!(timeout(LONG, server.conn().await.read()).await.unwrap().is_err());
    let none = dial(&name, own_uid() + 1, || Err(PipeError::NoService), LONG).await;
    assert!(matches!(none, Err(PipeError::NoService)));
}

/// The socket is the user's alone, in a folder that only the service can
/// change, and what lies in its place is not used.
#[tokio::test]
async fn socket_files() {
    let (dir, name) = socket();
    let (folder, victim) = (Path::new(&name).parent().unwrap(), dir.path().join("victim"));
    fs::create_dir(folder).unwrap();
    fs::set_permissions(folder, Permissions::from_mode(0o777)).unwrap();
    fs::write(&victim, "x").unwrap();
    fs::set_permissions(&victim, Permissions::from_mode(0o644)).unwrap();
    symlink(&victim, &name).unwrap();
    let mut server = serve(&name, us());
    let deadline = tokio::time::Instant::now() + LONG;
    while !fs::symlink_metadata(&name).is_ok_and(|m| m.mode() & 0o7777 == 0o600) {
        assert!(tokio::time::Instant::now() < deadline, "{:?}", server.problems.lock().unwrap());
        sleep(Duration::from_millis(10)).await;
    }
    dial_us(&name).await.unwrap();
    server.conn().await;
    assert_eq!(fs::metadata(folder).unwrap().mode() & 0o7777, 0o755);
    let m = fs::metadata(&victim).unwrap();
    assert_eq!((m.mode() & 0o7777, m.len()), (0o644, 1), "the link was followed");
    assert_eq!(session_of_user(folder, own_uid()), Some(2));
    assert_eq!(session_of_user(folder, own_uid() + 1), None);
    server.stop().await;

    // A folder that is a link is refused.
    fs::remove_dir(folder).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, folder).unwrap();
    let server = serve(&name, us());
    sleep(Duration::from_millis(100)).await;
    assert!(server.problems.lock().unwrap()[0].contains("not a folder of the service"));
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    server.stop().await;
}

#[test]
fn socket_names() {
    let name = SessionPipes::default().new_name(7);
    assert_eq!(name, "/run/newhelp/7.sock");
    assert!(valid_pipe_name(7, &name) && !valid_pipe_name(8, &name));
    assert!(!valid_pipe_name(7, "/run/newhelp/../7.sock") && !valid_pipe_name(7, ""));
}

#[test]
fn session_numbers() {
    assert_eq!(session_number("2"), 2);
    assert_eq!(session_number("c1"), (1 << 31) + 1);
    // Always the same, and never one of the others.
    let odd = ["", "02", "+2", "c", "c01", "c-1", "x", "4294967295", "2147483648", "c2000000000"];
    let numbers: std::collections::HashSet<_> = odd.iter().map(|id| session_number(id)).collect();
    assert!(numbers.len() == odd.len() && numbers.iter().all(|n| *n >= 3 << 30), "{numbers:?}");
}

fn session(id: &str) -> Session {
    Session {
        id: id.into(),
        uid: 1001,
        user: "oma".into(),
        active: true,
        locked: false,
        seat: "seat0".into(),
        wayland: false,
        display: String::new(),
    }
}

fn snapshot(sessions: &[Session]) -> Snapshot {
    sessions.iter().map(|s| (session_number(&s.id), s.clone())).collect()
}

#[test]
fn only_graphical_sessions_of_people_count() {
    let props = |change: &[(&str, Value<'static>)]| {
        let mut p: HashMap<String, Value> = [
            ("Class", Value::from("user")),
            ("Type", "x11".into()),
            ("State", "active".into()),
            ("Name", "oma".into()),
            ("Active", true.into()),
            ("LockedHint", false.into()),
            ("Display", ":0".into()),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into();
        p.extend(change.iter().map(|(k, v)| (k.to_string(), v.try_clone().unwrap())));
        p.into_iter().map(|(k, v)| (k, OwnedValue::try_from(v).unwrap())).collect::<HashMap<_, _>>()
    };
    let get = |change: &[(&str, Value<'static>)]| graphical("2", 1001, "seat0", &props(change));
    assert_eq!(get(&[]), Some(Session { display: ":0".into(), ..session("2") }));
    let s = get(&[("Type", "wayland".into()), ("Active", false.into()), ("LockedHint", true.into())]).unwrap();
    assert!(s.wayland && !s.active && s.locked);
    for no in
        [("Class", "greeter"), ("Class", "manager"), ("Type", "tty"), ("Type", "unspecified"), ("State", "closing")]
    {
        assert_eq!(get(&[(no.0, no.1.into())]), None, "{no:?}");
    }
    // Properties that are missing or of another type.
    assert_eq!(graphical("2", 1001, "seat0", &HashMap::new()), None);
    assert!(!get(&[("Active", "yes".into())]).unwrap().active);
}

#[test]
fn what_changed() {
    let (a, b) = (session("2"), session("c1"));
    let off = |s: &Session| Session { active: false, ..s.clone() };
    let locked = |s: &Session| Session { locked: true, ..s.clone() };
    let b_nr = session_number("c1");
    let all = |s: &[&Session]| snapshot(&s.iter().map(|s| (*s).clone()).collect::<Vec<_>>());
    let check = |old: &[&Session], new: &[&Session], want: &[(Change, u32)]| {
        assert_eq!(changes(&all(old), &all(new)), want);
    };
    check(&[], &[&a, &off(&b)], &[(Change::Logon, 2)]);
    check(&[&a], &[&a], &[]);
    // The user is switched, and back.
    check(&[&a, &off(&b)], &[&off(&a), &b], &[(Change::Disconnect, 2), (Change::Connect, b_nr)]);
    check(&[&a], &[&locked(&a)], &[(Change::Lock, 2)]);
    check(&[&locked(&a)], &[&a], &[(Change::Unlock, 2)]);
    check(&[&a, &b], &[&a], &[(Change::Logoff, b_nr)]);
    // Another user's session with the same name, as after a restart of logind.
    let other = Session { uid: 1002, ..a.clone() };
    check(&[&a], &[&other], &[(Change::Logoff, 2), (Change::Logon, 2)]);
}

#[test]
fn sessions_from_a_snapshot() {
    let l = Arc::new(Logind::default());
    let sessions = LogindSessions::of(l.clone());
    let away = Session { active: false, uid: 1002, user: "opa".into(), ..session("3") };
    let remote = Session { seat: String::new(), ..session("4") };
    l.update(snapshot(&[session("2"), away.clone(), remote]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    l.listen(tx);
    assert_eq!((sessions.interactive(), sessions.console()), (vec![2, 4], Some(2)));
    assert_eq!((sessions.locked(2), sessions.locked(3), sessions.locked(9)), (false, true, true));
    let u = sessions.user(3).unwrap();
    assert_eq!((&*u.name, &*u.sid), ("opa", "1002"));
    assert!(sessions.user(9).is_err());

    // The login screen comes up for another user: nobody is at the PC.
    l.update(snapshot(&[Session { active: false, ..session("2") }, away]));
    assert_eq!((sessions.interactive(), sessions.console()), (vec![], None));

    // Nor is anyone when only remote desktops are used, unless there is one.
    let remote = |id| Session { seat: String::new(), ..session(id) };
    let login = Session { active: false, ..session("2") };
    let console = |all: &[Session]| at_the_pc(&snapshot(all));
    assert_eq!(console(&[login.clone(), remote("4")]), Some(4));
    assert_eq!(console(&[login, remote("4"), remote("5")]), None);
    assert_eq!(console(&[session("9"), remote("4"), remote("5")]), Some(9));
    assert_eq!(console(&[Session { seat: "seat1".into(), ..session("2") }]), None);
    let mut told = vec![];
    while let Ok(Control::SessionChange { change, session }) = rx.try_recv() {
        told.push((change, session));
    }
    assert_eq!(told, [(Change::Logoff, 4), (Change::Disconnect, 2)]);
}

fn candidate(session: Option<&str>, vars: &[(&str, &str)]) -> Candidate {
    let environ: Vec<u8> = vars.iter().flat_map(|(k, v)| format!("{k}={v}\0").into_bytes()).collect();
    Candidate { session: session.map(Into::into), vars: parse_environ(&environ).0 }
}

#[test]
fn environ_of_a_program() {
    let long = format!("LANG={}", "x".repeat(5000));
    let environ = [
        "DISPLAY=:0",
        "LD_PRELOAD=/tmp/evil.so",
        "PATH=/tmp",
        "XDG_SESSION_ID=2",
        "XAUTHORITY=",
        "DISPLAY=:9",
        "nothing",
        "LC_ALL=a=b",
        &long,
    ]
    .join("\0");
    let (vars, session) = parse_environ(environ.as_bytes());
    assert_eq!(vars, HashMap::from([("DISPLAY", ":0".into()), ("LC_ALL", "a=b".into())]));
    assert_eq!(session.as_deref(), Some("2"));
    assert_eq!(parse_environ(&[0xff, 0, b'=']), (HashMap::new(), None));
}

#[test]
fn finds_the_desktop() {
    let s = session("2");
    let display = |s: &Session, alone, all| desktop(s, alone, all).map(|v| v["DISPLAY"].to_str().unwrap().to_string());
    // The X server is not there yet.
    assert_eq!(display(&s, true, vec![candidate(Some("2"), &[("LANG", "de_DE.UTF-8")])]), None);
    // The user's SSH session with a forwarded display, and their other desktop.
    let elsewhere =
        || vec![candidate(Some("5"), &[("DISPLAY", "localhost:10.0")]), candidate(Some("7"), &[("DISPLAY", ":1")])];
    assert_eq!(display(&s, false, elsewhere()), None);
    let mut all = elsewhere();
    all.push(candidate(Some("2"), &[("DISPLAY", ":0")]));
    all.push(candidate(Some("2"), &[("DISPLAY", ":0"), ("XAUTHORITY", "/x"), ("DBUS_SESSION_BUS_ADDRESS", "b")]));
    all.push(candidate(Some("2"), &[("DISPLAY", "localhost:11.0"), ("XAUTHORITY", "/y")]));
    let found = desktop(&s, false, all).unwrap();
    assert_eq!((found["DISPLAY"].to_str(), found["XAUTHORITY"].to_str()), (Some(":0"), Some("/x")));
    // Programs that belong to no one session, as all of GNOME does.
    let shared = || vec![candidate(None, &[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0")])];
    let wayland = Session { wayland: true, ..s.clone() };
    assert_eq!(desktop(&wayland, true, shared()).unwrap()["WAYLAND_DISPLAY"], "wayland-0");
    assert_eq!(display(&wayland, false, shared()), None, "it may be the other session's");
    assert_eq!(display(&Session { display: ":0".into(), ..s }, false, shared()).unwrap(), ":0");
}

#[test]
fn proc_files() {
    let status = "Name:\tx\nUid:\t1001\t1001\t1001\t1001\nGid:\t1\t1\t1\t1\n";
    assert!(runs_as(status, 1001) && !runs_as(status, 1002));
    assert!(!runs_as("Uid:\t1001\t0\t0\t0\n", 1001), "sudo is not the user's");
    assert!(!runs_as("", 0) && !runs_as("Uid:\n", 0));
    let v1 = "9:name=systemd:/user.slice/user-1001.slice/session-c3.scope\n0::/user.slice\n";
    assert_eq!(session_of_cgroup(v1).as_deref(), Some("c3"));
    assert_eq!(session_of_cgroup("0::/user.slice/user-1001.slice/user@1001.service/app.slice/x.scope\n"), None);
    assert!(in_unit("0::/system.slice/newhelp.service\n", "newhelp.service"));
    assert!(!in_unit("0::/user.slice/session-2.scope/newhelp.service.x\n", "newhelp.service"));
}

#[test]
fn accounts() {
    let passwd = "root:x:0:0:root:/root:/bin/bash\nbroken:x:1001\noma:x:1001:1001:Oma,,,:/home/oma:/bin/bash\n";
    let oma = parse_passwd(passwd, 1001).unwrap();
    let want = Passwd { name: "oma".into(), uid: 1001, gid: 1001, home: "/home/oma".into(), shell: "/bin/bash".into() };
    assert_eq!(oma, want);
    assert_eq!(parse_passwd(passwd, 7), None);
    let group = "sudo:x:27:opa,oma\nomas:x:30:omama\noma:x:1001:\nvideo:x:44:oma\nodd:x:y:oma\n";
    assert_eq!(parse_groups(group, "oma"), [27, 44]);
    // This PC's own.
    let own = users::account(own_uid()).unwrap();
    assert!(own.home.starts_with('/') && groups(&own)[0] == own.gid);
    assert_eq!(users::account(3_999_999_999), None);
}

/// What the part has of the service's rights: nothing.
#[test]
fn a_part_has_only_the_users_rights() {
    if own_uid() != 0 {
        return; // it takes root
    }
    let user = Passwd { name: "nobody-here".into(), uid: 54321, gid: 54322, home: "/".into(), shell: String::new() };
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o777)).unwrap();
    let out = dir.path().join("out");
    // A file that would be inherited.
    let secret = fs::File::open("/etc/passwd").unwrap();
    rustix::io::fcntl_setfd(&secret, rustix::io::FdFlags::empty()).unwrap();
    let script =
        format!("cat /proc/self/status /proc/self/oom_score_adj > {0}; ls -l /proc/$$/fd >> {0}", out.display());
    let mut c = Command::new("/bin/sh");
    c.args(["-c", &script]).env_clear().env("PATH", users::SAFE_PATH);
    as_user(&mut c, &user).unwrap();
    assert!(c.status().unwrap().success());
    let text = fs::read_to_string(&out).unwrap();
    for line in [
        "Uid:\t54321\t54321\t54321\t54321\n",
        "Gid:\t54322\t54322\t54322\t54322\n",
        "Groups:\t54322 \n",
        "CapInh:\t0000000000000000\n",
        "CapPrm:\t0000000000000000\n",
        "CapEff:\t0000000000000000\n",
        "CapAmb:\t0000000000000000\n",
    ] {
        assert!(text.contains(line), "no {line:?} in {text}");
    }
    assert!(!text.contains("/etc/passwd"), "{text}");
}

#[tokio::test]
async fn part_process() {
    let child = Command::new("sleep").arg("60").stdin(Stdio::null()).spawn().unwrap();
    let p = UserProc::watch(child).unwrap();
    assert!(timeout(Duration::from_millis(100), p.wait()).await.is_err());
    p.kill();
    timeout(LONG, p.wait()).await.expect("still running");
    p.kill(); // nothing
}

/// Without a socket it fails before it does anything.
#[test]
fn launch_takes_a_socket() {
    let names = Arc::new(PipeTable::new(Arc::new(SessionPipes::default()), None));
    let launcher = UserLauncher { exe: PathBuf::from("/bin/true"), names };
    assert!(launcher.launch(1).err().unwrap().to_string().contains("no socket"));
}

#[test]
fn this_is_not_the_service() {
    assert!(!is_service());
    // Asking the bus works in a runtime too, and fails where there is none.
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(async { on_bus(|| async { anyhow::bail!("no bus") as Result<()> }) }).is_err());
}
