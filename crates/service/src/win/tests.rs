use super::{
    launch::{part_command_line, UserProc},
    pipe::{pipe_sddl, serve_pipes, ClientCheck, PipeOpts},
    registry::{RegistryPipes, PIPES_KEY_SDDL},
    scm::pid_of,
    svc::parent_program,
    wts::{session_info, TokenOwner},
    *,
};
use crate::{
    deps::{Launcher, Proc, Sessions},
    pipe_names::{tests::MemDir, *},
};
use nh_core::{transport::DynConn, CancellationToken};
use nh_platform::{
    install::SERVICE_NAME,
    winutil::{RegKey, Root},
};
use std::{
    io::{BufRead, BufReader, Read},
    os::windows::io::{AsRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::windows::named_pipe::ServerOptions,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};
use windows_sys::Win32::System::{
    LibraryLoader::{GetModuleHandleA, GetProcAddress},
    RemoteDesktop::WTSGetActiveConsoleSessionId,
    Threading::{GetCurrentProcess, OpenProcessToken},
};

const LONG: Duration = Duration::from_secs(5);

/// Wine keeps no access lists of pipes and keys, has no user sessions, and does
/// not know the first instance of a pipe from others.
fn is_wine() -> bool {
    // SAFETY: the names are NUL-terminated, and ntdll is always loaded.
    unsafe {
        GetProcAddress(GetModuleHandleA(c"ntdll.dll".as_ptr().cast()), c"wine_get_version".as_ptr().cast()).is_some()
    }
}

fn own_token() -> TokenOwner {
    // SAFETY: the pseudo handle is always valid, h the place for the result.
    let h = owned_handle(|h| unsafe {
        OpenProcessToken(GetCurrentProcess(), windows_sys::Win32::Security::TOKEN_QUERY, h)
    })
    .unwrap();
    TokenOwner::of(h.as_raw_handle()).unwrap()
}

fn own_sid() -> String {
    own_token().sid().unwrap()
}

fn is_system() -> bool {
    own_sid() == "S-1-5-18"
}

fn random() -> String {
    hex::encode(rand::random::<[u8; 8]>())
}

fn test_pipe() -> String {
    format!(r"\\.\pipe\NewHelp.test.{}", random())
}

fn own_pid() -> Result<u32, PipeError> {
    Ok(std::process::id())
}

fn own_exe() -> PathBuf {
    std::env::current_exe().unwrap()
}

/// This process.
fn us() -> ClientCheck {
    ClientCheck { session: own_session().unwrap(), image: own_exe().to_str().unwrap().into() }
}

/// One name, tried again when it is taken.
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

fn serve(names: impl PipeNames + 'static, who: ClientCheck) -> Server {
    let (tx, conns) = mpsc::unbounded_channel();
    let problems = Arc::new(Mutex::new(vec![]));
    let (p, cancel) = (problems.clone(), CancellationToken::new());
    let opts = PipeOpts {
        retry: Duration::from_millis(50),
        close_wait: Duration::from_millis(200),
        diag: Some(Arc::new(move |l: &str| p.lock().unwrap().push(l.into()))),
    };
    let c = cancel.clone();
    let run = tokio::spawn(async move {
        // The test user may make more instances, as SYSTEM can in production.
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{})", own_sid());
        serve_pipes(&c, &names, &sddl, &who, &opts, |conn| drop(tx.send(conn))).await.unwrap();
    });
    Server { conns, problems, cancel, run }
}

impl Server {
    async fn conn(&mut self) -> DynConn {
        timeout(LONG, self.conns.recv()).await.expect("no connection").unwrap()
    }

    async fn none(&mut self) {
        sleep(Duration::from_millis(200)).await;
        assert!(self.conns.try_recv().is_err(), "a connection was served");
    }

    async fn stop(self) {
        self.cancel.cancel();
        timeout(LONG, self.run).await.expect("still serving").unwrap();
    }
}

async fn dial(name: &str) -> Result<DynConn, PipeError> {
    dial_pipe(name, own_pid, LONG).await
}

async fn exchange(a: &DynConn, b: &DynConn, msg: &str) {
    a.write(msg.as_bytes()).await.unwrap();
    assert_eq!(timeout(LONG, b.read()).await.unwrap().unwrap(), msg.as_bytes());
}

#[tokio::test]
async fn pipe_serves_and_closes() {
    let name = test_pipe();
    // The server may come later than the client.
    let (server, dialed) = tokio::join!(
        async {
            sleep(Duration::from_millis(200)).await;
            serve(Fixed(name.clone()), us())
        },
        dial(&name)
    );
    let (mut server, c1) = (server, dialed.unwrap());
    let s1 = server.conn().await;
    exchange(&c1, &s1, r#"{"type":"part_hello"}"#).await;
    exchange(&s1, &c1, &"x".repeat(1 << 20)).await;
    // Another client while the first is connected.
    let c2 = dial(&name).await.unwrap();
    let s2 = server.conn().await;
    exchange(&c2, &s2, "two").await;
    exchange(&c1, &s1, "one again").await;

    // What was written before the close arrives, then the end.
    s1.write(b"off").await.unwrap();
    s1.close().await;
    assert_eq!(timeout(LONG, c1.read()).await.unwrap().unwrap(), b"off");
    assert!(timeout(LONG, c1.read()).await.unwrap().is_err());
    assert!(s1.write(b"x").await.is_err());
    // Closing ends a waiting read, on both sides.
    for (near, far) in [(&c2, &s2), (&dial(&name).await.unwrap(), &server.conn().await)] {
        let n = near.clone();
        let reading = tokio::spawn(async move { n.read().await });
        sleep(Duration::from_millis(50)).await;
        near.close().await;
        assert!(timeout(LONG, reading).await.unwrap().unwrap().is_err());
        assert!(timeout(LONG, far.read()).await.unwrap().is_err());
    }
    // The end of the server closes those that nobody closed.
    let c3 = dial(&name).await.unwrap();
    let _held = server.conn().await;
    server.stop().await;
    assert!(timeout(LONG, c3.read()).await.unwrap().is_err());
    let gone = dial_pipe(&name, own_pid, Duration::from_millis(150)).await;
    assert!(matches!(gone, Err(PipeError::TimedOut)), "{:?}", gone.err());
}

#[tokio::test]
async fn pipe_checks_both_ends() {
    // Clients that run something else or somewhere else.
    for who in
        [ClientCheck { image: r"C:\other.exe".into(), ..us() }, ClientCheck { session: us().session + 1, ..us() }]
    {
        let name = test_pipe();
        let mut server = serve(Fixed(name.clone()), who);
        let c = dial(&name).await.unwrap();
        assert!(timeout(LONG, c.read()).await.unwrap().is_err());
        server.none().await;
        assert!(server.problems.lock().unwrap()[0].contains("not the session part"));
        server.stop().await;
    }
    // The program's path in other letters.
    let name = test_pipe();
    let mut server = serve(Fixed(name.clone()), ClientCheck { image: us().image.to_uppercase() + r"\.\", ..us() });
    dial(&name).await.unwrap();
    server.conn().await;

    // A server that is not the service gets nothing.
    let wrong = dial_pipe(&name, || Ok(std::process::id() + 4), LONG).await;
    assert!(matches!(wrong, Err(PipeError::WrongServer { .. })), "{:?}", wrong.err());
    assert!(timeout(LONG, server.conn().await.read()).await.unwrap().is_err());
    let none = dial_pipe(&name, || Err(PipeError::NoService), LONG).await;
    assert!(matches!(none, Err(PipeError::NoService)));
}

/// Runs one of the tests below, that does something only if asked to by an
/// environment variable, in a process of its own.
fn other_process(test: &str, var: &str, value: &str, stdout: Stdio) -> Child {
    Command::new(own_exe())
        .args([&format!("win::tests::{test}"), "--exact", "--nocapture"])
        .env(var, value)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .spawn()
        .unwrap()
}

/// Lets another process hold the pipe `name` until its input closes.
fn squat(name: &str) -> Child {
    let mut p = other_process("squatter_process", "NEWHELP_SQUAT", name, Stdio::piped());
    let mut out = BufReader::new(p.stdout.take().unwrap()).lines();
    assert!(out.any(|l| l.unwrap().contains("squatting")), "the other process does not hold the pipe");
    std::thread::spawn(move || out.count()); // it may write more
    p
}

#[test]
fn squatter_process() {
    let Ok(name) = std::env::var("NEWHELP_SQUAT") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        // Wine lets anyone join a pipe, also if they want to be the first. With
        // room for one instance only it still fails.
        let room = if is_wine() { 1 } else { 100 };
        let mut pipe = ServerOptions::new().first_pipe_instance(true).max_instances(room).create(&name).unwrap();
        println!("squatting");
        let stdin = tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut vec![]));
        let answer = async {
            loop {
                pipe.connect().await.unwrap();
                let _ = pipe.read(&mut [0]).await; // the client goes
                pipe.disconnect().unwrap();
            }
        };
        tokio::select! {
            _ = stdin => {}
            _ = answer => {}
        }
    });
}

fn release(mut squatter: Child) {
    drop(squatter.stdin.take());
    squatter.wait().unwrap();
}

/// A name that someone else holds is tried again; the client refuses that
/// server, and reaches ours once the name is free.
#[tokio::test]
async fn pipe_name_held_by_someone_else() {
    let name = test_pipe();
    let squatter = squat(&name);
    let mut server = serve(Fixed(name.clone()), us());
    sleep(Duration::from_millis(100)).await;
    assert!(server.problems.lock().unwrap()[0].contains(&name));
    assert!(matches!(dial(&name).await, Err(PipeError::WrongServer { .. })));
    server.none().await;
    release(squatter);
    let c = dial(&name).await.unwrap();
    exchange(&c, &server.conn().await, "ours").await;
}

/// A session's pipe never joins an instance that someone else made: it gets
/// another name, which is published.
#[tokio::test]
async fn session_pipe_name_held_by_someone_else() {
    let session = 4_000_000_000 + rand::random::<u16>() as u32; // no real service has its names
    let dir = Arc::new(MemDir::default());
    let table = Arc::new(PipeTable::new(dir.clone(), None));
    let taken = table.fresh(session);
    let squatter = squat(&taken);
    let mut server = serve(SessionPipe { table: table.clone(), session }, us());
    let name = timeout(LONG, async {
        loop {
            match dir.lookup(session) {
                Ok(name) => return name,
                Err(_) => sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .expect("nothing published");
    assert!(name != taken && valid_pipe_name(session, &name));
    assert_eq!(table.name(session).as_ref(), Some(&name));
    let c = dial(&name).await.unwrap();
    exchange(&c, &server.conn().await, "ours").await;
    server.stop().await;
    assert!(dir.lookup(session).is_err());
    release(squatter);
}

/// The text of an access list in a security descriptor of `h`.
fn access_of(
    h: windows_sys::Win32::Foundation::HANDLE,
    kind: windows_sys::Win32::Security::Authorization::SE_OBJECT_TYPE,
) -> String {
    use windows_sys::Win32::Security::{Authorization::*, DACL_SECURITY_INFORMATION};
    let (mut sd, mut text) = (null_mut(), null_mut());
    // SAFETY: h is open; the results are strings and blocks that are valid until
    // freed, which a test does not bother with.
    unsafe {
        let err = GetSecurityInfo(
            h,
            kind,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        );
        assert_eq!(err, 0);
        let what = DACL_SECURITY_INFORMATION;
        assert_ne!(
            ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, what, &mut text, null_mut()),
            0
        );
        nh_platform::winutil::from_wide_ptr(text).into_string().unwrap()
    }
}

#[tokio::test]
async fn pipe_access() {
    use windows_sys::Win32::Security::Authorization::SE_KERNEL_OBJECT;
    assert_eq!(pipe_sddl("S-1-5-21-1"), "D:P(A;;GA;;;SY)(A;;0x12019b;;;S-1-5-21-1)");
    if is_wine() {
        return;
    }
    let sd = nh_platform::winutil::SecurityDescriptor::parse(&pipe_sddl(&own_sid())).unwrap();
    let mut attributes = sd.attributes();
    // SAFETY: attributes and sd outlive the call.
    let pipe =
        unsafe { ServerOptions::new().create_with_security_attributes_raw(test_pipe(), (&raw mut attributes).cast()) }
            .unwrap();
    let access = access_of(pipe.as_raw_handle(), SE_KERNEL_OBJECT);
    assert!(access.starts_with("D:P(A;;FA;;;SY)(A;;0x12019b;;;") && access.matches("(A;").count() == 2, "{access}");
}

#[test]
fn registry_directory() {
    use windows_sys::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_SET_VALUE};
    let d = RegistryPipes::default();
    assert_eq!((d.root, &*d.path, &*d.sddl), (Root::LocalMachine, r"SOFTWARE\NewHelp\Pipes", PIPES_KEY_SDDL));
    let base = format!(r"Software\NewHelpTest-{}", random());
    let d = RegistryPipes {
        root: Root::CurrentUser,
        path: format!(r"{base}\Pipes"),
        sddl: format!("{PIPES_KEY_SDDL}(A;OICI;KA;;;{})", own_sid()),
    };
    let none = |session| matches!(d.lookup(session), Err(PipeError::NoPipe));
    assert!(none(2));
    d.unpublish(2, "x").unwrap();
    d.clear().unwrap();
    let name = new_pipe_name(2);
    d.publish(2, &name).unwrap();
    assert_eq!(d.lookup(2).unwrap(), name);
    assert!(none(3));
    // Another name's end does not take it away.
    d.unpublish(2, "other").unwrap();
    assert_eq!(d.lookup(2).unwrap(), name);
    d.unpublish(2, &name).unwrap();
    assert!(none(2));
    // A value that is no pipe name of the session is refused.
    RegKey::open(d.root, &d.path, KEY_SET_VALUE).unwrap().set_string("2", r"\\.\pipe\NewHelp.2").unwrap();
    assert!(matches!(d.lookup(2), Err(PipeError::Other(_))));
    if !is_wine() {
        use windows_sys::Win32::Security::Authorization::SE_REGISTRY_KEY;
        use windows_sys::Win32::System::Registry::{RegOpenKeyExW, HKEY_CURRENT_USER, KEY_READ};
        let (path, mut key) = (nh_platform::winutil::wide(&d.path).unwrap(), null_mut());
        // SAFETY: path is NUL-terminated, key the place for the result.
        assert_eq!(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) }, 0);
        let access = access_of(key, SE_REGISTRY_KEY);
        assert!(access.starts_with("D:P") && access.contains("KR;;;BU)") && !access.contains("KA;;;BU"), "{access}");
    }
    d.publish(2, &name).unwrap();
    d.clear().unwrap();
    for path in [&d.path, &base] {
        assert_eq!(
            RegKey::open(Root::CurrentUser, path, KEY_QUERY_VALUE).err().unwrap().kind(),
            io::ErrorKind::NotFound,
            "{path}"
        );
    }
}

#[test]
fn own_user_and_session() {
    let u = own_token().console_user().unwrap();
    let name = std::env::var("USERNAME").unwrap_or_default();
    assert!(u.sid.starts_with("S-1-5-"), "{u:?}");
    assert!(
        name.is_empty() || u.name.to_lowercase().ends_with(&format!(r"\{}", name.to_lowercase())),
        "{u:?}, not {name}"
    );
    if is_wine() {
        return;
    }
    let home = std::env::var("USERPROFILE").unwrap();
    assert_eq!(u.profile.to_lowercase(), home.to_lowercase());
    let own = own_session().unwrap();
    let info = session_info(own).unwrap();
    let sessions = WtsSessions::default();
    assert!(!sessions.interactive().contains(&0), "session 0 is for services");
    // SAFETY: it only returns a number.
    if own == unsafe { WTSGetActiveConsoleSessionId() } && !info.user.is_empty() {
        assert_eq!(sessions.console(), Some(own));
        assert!(sessions.interactive().contains(&own));
    }
    if !is_system() {
        assert!(sessions.user(own).is_err(), "it takes SYSTEM");
    }
}

#[test]
fn part_command() {
    let pipe = r"\\.\pipe\NewHelp.1.0123456789abcdef0123456789abcdef";
    assert_eq!(
        part_command_line(Path::new(r"C:\Program Files\NewHelp\helper.exe"), pipe),
        *format!(r#""C:\Program Files\NewHelp\helper.exe" agent --pipe {pipe}"#)
    );
    // Without a pipe it fails before it does anything.
    let names = Arc::new(PipeTable::new(Arc::new(MemDir::default()), None));
    let launcher = UserLauncher { exe: own_exe(), names: names.clone() };
    assert!(launcher.launch(1).err().unwrap().to_string().contains("no pipe"));
    if !is_system() && !is_wine() {
        let own = own_session().unwrap();
        names.fresh(own);
        assert!(launcher.launch(own).is_err(), "it takes SYSTEM");
    }
}

#[test]
fn sleeper_process() {
    if std::env::var("NEWHELP_SLEEP").is_ok() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[tokio::test]
async fn part_process() {
    let child = other_process("sleeper_process", "NEWHELP_SLEEP", "1", Stdio::null());
    let p = UserProc::watch(OwnedHandle::from(child)).unwrap();
    assert!(timeout(Duration::from_millis(100), p.wait()).await.is_err());
    p.kill();
    timeout(LONG, p.wait()).await.expect("still running");
    p.kill(); // nothing
}

#[test]
fn service_process() {
    assert!(matches!(pid_of("NewHelp-no-such-service-7f3a"), Err(PipeError::NoService)));
    assert_ne!(pid_of("EventLog").unwrap(), 0);
    assert!(!is_windows_service());
}

/// Under Wine, the tests also run as a real service: this process installs the
/// tests' program as one, starts it and stops it.
#[test]
fn runs_as_a_service() {
    if !is_wine() {
        return; // it could be a PC with the real service
    }
    let sc = |args: &[&str]| Command::new("sc").args(args).stdout(Stdio::null()).status().unwrap().success();
    let log = service_log();
    let _ = std::fs::remove_file(&log);
    let wait_for = |line: &str| {
        for _ in 0..500 {
            if std::fs::read_to_string(&log).unwrap_or_default().contains(line) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no {line:?} in {:?}", std::fs::read_to_string(&log));
    };
    sc(&["delete", SERVICE_NAME]); // left by a run that failed
    let command = format!("\"{}\" win::tests::the_service --exact --nocapture", own_exe().display());
    assert!(sc(&["create", SERVICE_NAME, "binPath=", &command]) && sc(&["start", SERVICE_NAME]));
    wait_for("up");
    assert_ne!(service_pid().unwrap(), std::process::id());
    assert!(sc(&["stop", SERVICE_NAME]));
    wait_for("returned true");
    assert!(sc(&["delete", SERVICE_NAME]));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("started by services.exe") && text.contains("closing"), "{text}");
    std::fs::remove_file(&log).unwrap();
}

fn service_log() -> PathBuf {
    own_exe().with_extension("service.log")
}

/// What `runs_as_a_service` starts.
#[test]
fn the_service() {
    use std::io::Write;
    let note = |line: &str| {
        let mut f = std::fs::File::options().create(true).append(true).open(service_log()).unwrap();
        writeln!(f, "{line}").unwrap();
    };
    if !is_wine() || std::env::args().nth(1).as_deref() != Some("win::tests::the_service") {
        return;
    }
    note(&format!("started by {}", parent_program().unwrap()));
    let names = Arc::new(PipeTable::new(Arc::new(MemDir::default()), None));
    let d = crate::service::tests::service_deps(Arc::new(move |line: &str| note(line)));
    let ok = run_service(d, names, Some(Box::new(move || note("closing"))));
    note(&format!("returned {} {ok:?}", ok.is_ok()));
}
