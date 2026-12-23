//! The windows, most of them hidden.

use super::{
    approval_dialog::{self, Dialog, Open},
    feed_window::{self, Action, Controls, FeedWindow, TestOptions, Work},
};
use crate::{
    approval::{approval_note, approval_title, write_body, Action as Change, Approval, PermanentRequest},
    feed::{op, Feed, FeedEvent},
    testing::{helpful, Desk, Human},
};
use nh_core::{
    proto::{typ, Mode},
    CancellationToken,
};
use nh_winui::{rgb, testing, ButtonKind, Palette, Ui, WindowHandle};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

const SOON: Duration = Duration::from_secs(10);

/// The windows' test settings are the process's.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a person does to a window.
#[cfg(windows)]
mod user {
    use nh_winui::WindowHandle;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SendMessageW, IDCANCEL, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WM_KEYUP,
    };

    pub const RETURN: usize = 0x0D;
    pub const ESCAPE: usize = 0x1B;

    fn post(w: &WindowHandle, message: u32, wp: usize) {
        // SAFETY: these messages carry no pointers.
        unsafe { PostMessageW(w.hwnd(), message, wp, 0) };
    }

    pub fn close(w: &WindowHandle) {
        post(w, WM_CLOSE, 0);
    }

    pub fn press(w: &WindowHandle, key: usize) {
        post(w, WM_KEYDOWN, key);
        post(w, WM_KEYUP, key);
    }

    pub fn cancel(w: &WindowHandle) {
        post(w, WM_COMMAND, IDCANCEL as usize);
    }

    pub fn default_button(w: &WindowHandle) -> bool {
        // SAFETY: DM_GETDEFID carries no pointers.
        unsafe { SendMessageW(w.hwnd(), 0x0400, 0, 0) >> 16 != 0 }
    }
}

/// What a person does to a window. Keys are not here: the windows take none
/// that are made up.
#[cfg(not(windows))]
mod user {
    use nh_winui::WindowHandle;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask},
        rust_connection::RustConnection,
    };

    /// As the window manager does it when its close button is clicked. The
    /// window is found by a title that no other one has.
    pub fn close(w: &WindowHandle) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let title = format!("close me {}", NEXT.fetch_add(1, Ordering::Relaxed));
        w.call({
            let title = title.clone();
            move |w| w.set_title(&title)
        });
        let (c, screen) = RustConnection::connect(None).unwrap();
        let root = c.setup().roots[screen].root;
        let named = |id: &u32| {
            let name = c.get_property(false, *id, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 64).unwrap().reply();
            name.is_ok_and(|n| n.value == title.as_bytes())
        };
        let id = c.query_tree(root).unwrap().reply().unwrap().children.into_iter().find(named).expect("no window");
        let atom = |name: &str| c.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
        let close = ClientMessageEvent::new(32, id, atom("WM_PROTOCOLS"), [atom("WM_DELETE_WINDOW"), 0, 0, 0, 0]);
        c.send_event(false, id, EventMask::NO_EVENT, close).unwrap().check().unwrap();
    }
}

fn run(body: &str) -> Approval {
    Approval {
        session_id: "s1".into(),
        computer: "OMA-PC".into(),
        body: body.into(),
        reason: "it restarts a service".into(),
        ..Approval::default()
    }
}

fn lines(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("Write-Output {i}")).collect()
}

fn open(a: &Approval, delay: Duration) -> Open {
    approval_dialog::open(a.clone(), delay, true).unwrap()
}

fn look<R: Send + 'static>(d: &Open, f: impl FnOnce(&Dialog) -> R + Send + 'static) -> R {
    d.ui.call(|d| f(d)).expect("the dialog is gone")
}

async fn answer(d: Open) -> anyhow::Result<bool> {
    let w = d.ui.clone();
    let answer = timeout(SOON, d.wait()).await.expect("no answer");
    timeout(SOON, w.destroyed().cancelled()).await.expect("the dialog is still open");
    answer
}

#[test]
fn approving_a_change() {
    if !nh_winui::testing::screen() {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut script = lines(70);
    script[3] = "Get-Date \u{202e}etad-teG".into();
    let a = run(&script.join("\n"));
    let d = open(&a, Duration::from_millis(700));
    script[3] = r"Get-Date \u202eetad-teG".into();
    look(&d, move |d| {
        assert_eq!(
            d.header.text(),
            "The AI agent wants to run a PowerShell script on OMA-PC (session s1).\nReason: it restarts a service"
        );
        assert_eq!(d.body.text(), script.join("\n"), "the whole script, escaped");
        assert!(!d.warning.is_visible());
        assert_eq!(d.title.text(), approval_title(&a));
        assert!(d.title.text().starts_with("Script (70 lines, "));
        assert_eq!(d.w.tab_order()[2..], ["Decline"], "Approve is disabled at first");
        assert!(!d.w.has_default());
        for c in [&d.decline, &d.approve] {
            assert_eq!(c.kind(), ButtonKind::Secondary);
        }
        d.approve.click(); // too early
        assert!(!d.w.is_destroyed());
    });
    std::thread::sleep(Duration::from_millis(900));
    look(&d, |d| {
        assert_eq!(d.w.tab_order()[2..], ["Decline", "Approve"]);
        d.approve.click();
    });
    assert!(rt.block_on(answer(d)).unwrap());
}

/// Decline, the close box and Esc decline, also once Approve is enabled; Enter
/// answers nothing.
#[test]
fn declining_a_change() {
    if !nh_winui::testing::screen() {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let decline: &[fn(&Open)] = &[
        |d| look(d, |d| d.decline.click()),
        |d| user::close(&d.ui),
        #[cfg(windows)]
        |d| user::press(&d.ui, user::ESCAPE),
        #[cfg(windows)]
        |d| user::cancel(&d.ui),
    ];
    for f in decline {
        let d = open(&run("Restart-Service Spooler"), Duration::ZERO);
        assert!(look(&d, |d| d.approve.is_enabled()));
        #[cfg(windows)]
        {
            user::press(&d.ui, user::RETURN);
            std::thread::sleep(Duration::from_millis(100));
            assert!(!d.ui.is_destroyed(), "Enter answered");
            assert!(!user::default_button(&d.ui), "a default button");
        }
        f(&d);
        assert!(!rt.block_on(answer(d)).unwrap());
    }
    // A window that goes away without an answer is no yes, either.
    let d = open(&run("x"), Duration::ZERO);
    d.ui.destroy();
    assert!(rt.block_on(answer(d)).is_err());
}

#[test]
fn dropping_the_question_closes_it() {
    if !nh_winui::testing::screen() {
        return;
    }
    let d = open(&run("x"), Duration::ZERO);
    let w = d.ui.clone();
    drop(d);
    w.wait_destroyed();
}

/// A body over 256 KiB is cut, with a warning above it.
#[test]
fn a_long_file() {
    if !nh_winui::testing::screen() {
        return;
    }
    let a = Approval {
        action: Change::Write,
        path: r"C:\Users\Public\x.bat".into(),
        body: write_body("echo hi\r\n".repeat(40_000).as_bytes()),
        ..run("")
    };
    look(&open(&a, Duration::ZERO), |d| {
        let warning = d.warning.text();
        assert!(d.warning.is_visible() && d.warning.is_danger());
        assert!(
            warning.starts_with("Only the first 256 KiB") && warning.ends_with("reviewed the full file."),
            "{warning}"
        );
        assert_eq!(d.title.text(), "File (40003 lines, 351.6 KB):");
        assert!(d.header.text().ends_with("\nPath: C:\\Users\\Public\\x.bat"));
        let body = d.body.text();
        assert!(body.starts_with("Size: 360000 bytes\n\necho hi\n") && body.ends_with("\n… (truncated)"));
        assert!(body.len() < (256 << 10) + 20);
        let (_, y, _, cy) = d.body.rect();
        assert!(cy >= 150 && y + cy <= d.decline.rect().1);
    });
}

/// However long a path, the destination is the header's third line; every
/// further line of a field starts with the marker, and nothing is lost.
#[test]
fn a_long_path() {
    if !nh_winui::testing::screen() {
        return;
    }
    let path = format!(
        r"C:\Users\Public\{}{}Windows\System32\drivers\etc\hosts",
        r"Ordner-mit-einem-sehr-langen-Namen\".repeat(30),
        r"..\".repeat(32)
    );
    let a = Approval {
        action: Change::Write,
        path: path.clone(),
        body: write_body(b"x"),
        note: "Notiz ".repeat(30),
        ..run("")
    };
    let (text, widest) = look(&open(&a, Duration::ZERO), |d| {
        let text = d.header.text();
        let widest = text.split('\n').map(|l| d.header.text_width(l)).max();
        (text, widest.unwrap() - (d.header.rect().2 - 40))
    });
    assert!(widest <= 0, "a line is {widest} DIPs too wide");
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[2], r"Destination: C:\Windows\System32\drivers\etc\hosts");
    assert!(lines.len() > 8, "{text}");
    let rest = lines[3..].join("\n").replace("\n  ↳ ", "");
    assert_eq!(rest, format!("As sent: {path}\nAgent's note: {}", approval_note(&a.note)));
}

/// A run of blanks cannot hide the rest of a line.
#[test]
fn long_blanks_are_collapsed() {
    if !nh_winui::testing::screen() {
        return;
    }
    let a = run(&format!(r#"Write-Output "ok"{}; Remove-Item C:\ -Recurse -Force"#, " ".repeat(3000)));
    let body = look(&open(&a, Duration::ZERO), |d| d.body.text());
    assert_eq!(body, r#"Write-Output "ok"[3000 spaces]; Remove-Item C:\ -Recurse -Force"#);
}

#[test]
fn nothing_overlaps() {
    if !nh_winui::testing::screen() {
        return;
    }
    let _one = one_at_a_time();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _rt = rt.enter();
    let a = Approval { note: "Notiz ".repeat(50), ..run(&lines(70).join("\n")) };
    for dpi in [96, 192] {
        testing::set_dpi(dpi);
        let d = open(&a, Duration::ZERO);
        let f = feed_window::open(FakeControls::new(&["s1"]).0, TestOptions { hidden: true, ..Default::default() })
            .unwrap();
        testing::set_dpi(0);
        assert_eq!(look(&d, |d| nh_winui::overlaps(&d.w)), [""; 0], "{dpi} DPI");
        assert_eq!(f.call(|f| nh_winui::overlaps(&f.w)).unwrap(), [""; 0], "{dpi} DPI");
        f.destroy();
    }
}

/// Closing a question gives the safe answer, and dropping it closes it.
#[test]
fn yes_no_questions() {
    if !nh_winui::testing::screen() {
        return;
    }
    let _one = one_at_a_time();
    let (tx, mut opened) = mpsc::unbounded_channel();
    testing::set_dialog_test_hook(Some(Arc::new(move |spec, press| drop(tx.send((spec, press))))));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for (result, want) in [(super::YES, Mode::Supervised), (super::NO, Mode::Auto), (0, Mode::Supervised)] {
            let asked = tokio::spawn(super::choose_mode());
            let (spec, press) = timeout(SOON, opened.recv()).await.unwrap().unwrap();
            assert!(spec.text.starts_with("Start this session in Supervised mode?") && spec.top_most);
            press.press(if result == 0 { spec.cancel_result } else { result });
            assert_eq!(timeout(SOON, asked).await.unwrap().unwrap().unwrap(), want);
        }
        let r = PermanentRequest {
            session_id: "s1".into(),
            computer: "OMA-PC".into(),
            pc_name: "Oma".into(),
            ..Default::default()
        };
        for yes in [true, false] {
            let r = r.clone();
            let asked = tokio::spawn(async move { super::confirm_permanent(&r).await });
            let (spec, press) = timeout(SOON, opened.recv()).await.unwrap().unwrap();
            assert!(spec.text.starts_with("Set up permanent access to OMA-PC (session s1) as \"Oma\"?"));
            press.press(if yes { super::YES } else { spec.cancel_result });
            assert_eq!(timeout(SOON, asked).await.unwrap().unwrap().unwrap(), yes);
        }
        // Dropped: the token closes the window.
        let asked = tokio::spawn(super::choose_mode());
        let (spec, _press) = timeout(SOON, opened.recv()).await.unwrap().unwrap();
        asked.abort();
        timeout(SOON, spec.close.unwrap().cancelled()).await.unwrap();
    });
    testing::set_dialog_test_hook(None);
}

/// Stands in for the manager behind the feed window.
struct FakeControls {
    open: Mutex<Vec<String>>,
    stop_error: Mutex<Option<&'static str>>,
    calls: mpsc::UnboundedSender<String>,
}

impl FakeControls {
    fn new(ids: &[&str]) -> (Arc<FakeControls>, mpsc::UnboundedReceiver<String>) {
        let (calls, rx) = mpsc::unbounded_channel();
        let c = Arc::new(FakeControls { open: Mutex::default(), stop_error: Mutex::default(), calls });
        c.set_open(ids);
        (c, rx)
    }

    fn set_open(&self, ids: &[&str]) {
        *self.open.lock().unwrap() = ids.iter().map(|s| s.to_string()).collect();
    }
}

impl Controls for FakeControls {
    fn open(&self) -> Vec<String> {
        self.open.lock().unwrap().clone()
    }

    fn act(self: Arc<Self>, _cancel: CancellationToken, action: Action, id: String) -> Work {
        Box::pin(async move {
            // First: once the call is seen, the test may set another one.
            let error = *self.stop_error.lock().unwrap();
            let _ = self.calls.send(format!("{action:?} {id}"));
            match (action, error) {
                (Action::Stop, Some(e)) => anyhow::bail!(e),
                _ => Ok(()),
            }
        })
    }
}

fn event(id: &str, op: &'static str, detail: &str, outcome: &str) -> FeedEvent {
    FeedEvent {
        time: chrono::Local::now(),
        session_id: id.into(),
        computer: format!("PC-{id}"),
        op,
        detail: detail.into(),
        outcome: outcome.into(),
        mode: Mode::Auto,
        ended: false,
    }
}

fn connect(id: &str) -> FeedEvent {
    event(id, op::CONNECT, "", "connected (auto)")
}

struct FeedTest {
    feed: Arc<Feed>,
    controls: Arc<FakeControls>,
    calls: mpsc::UnboundedReceiver<String>,
    opened: mpsc::UnboundedReceiver<Ui<FeedWindow>>,
    notices: mpsc::UnboundedReceiver<String>,
    stop: CancellationToken,
    done: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl FeedTest {
    fn start(ids: &[&str]) -> FeedTest {
        let (controls, calls) = FakeControls::new(ids);
        let ((notice, notices), (open, opened)) = (mpsc::unbounded_channel(), mpsc::unbounded_channel());
        let test = TestOptions {
            hidden: true,
            notice: Some(Arc::new(move |s| drop(notice.send(s)))),
            opened: Some(Arc::new(move |w| drop(open.send(w)))),
        };
        let (feed, stop) = (Arc::new(Feed::default()), CancellationToken::new());
        let done = tokio::spawn(feed_window::run(feed.clone(), controls.clone(), stop.clone(), test));
        FeedTest { feed, controls, calls, opened, notices, stop, done }
    }

    async fn window(&mut self) -> Ui<FeedWindow> {
        next(&mut self.opened).await
    }

    async fn no_call(&mut self) {
        assert!(timeout(Duration::from_millis(100), self.calls.recv()).await.is_err());
    }
}

async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(SOON, rx.recv()).await.expect("nothing came").unwrap()
}

async fn on<R: Send + 'static>(w: &Ui<FeedWindow>, f: impl FnOnce(&FeedWindow) -> R + Send + 'static) -> R {
    timeout(SOON, w.call_async(|w| f(w))).await.unwrap().expect("the feed window is gone")
}

async fn wait_lines(w: &Ui<FeedWindow>, n: usize, last: &str) -> Vec<String> {
    for _ in 0..500 {
        let lines = on(w, |w| w.list.lines()).await;
        if lines.len() == n && lines[n - 1].contains(last) {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{:?}, want {n} lines ending in {last}", on(w, |w| w.list.lines()).await);
}

/// The window opens with the first connect, shows each event, keeps the last
/// 500 lines, is minimised when closed and shown again by the next connect.
#[tokio::test(flavor = "multi_thread")]
async fn feed_lines() {
    if !nh_winui::testing::screen() {
        return;
    }
    let mut t = FeedTest::start(&["s1"]);
    assert!(timeout(Duration::from_millis(100), t.opened.recv()).await.is_err(), "open before a session connected");
    let script = "Get-Service\n\x1b[2JRemove-Item C:\\x";
    let events = [connect("s1"), event("s1", "run", script, "running"), event("s1", "run", script, "exit 1")];
    events.iter().for_each(|e| t.feed.publish(e.clone()));
    let w = t.window().await;
    let lines = wait_lines(&w, 3, "exit 1").await;
    assert_eq!(lines, events.each_ref().map(FeedEvent::line));
    assert!(lines[1].contains(r"run  Get-Service ⏎ \x1b[2JRemove-Item C:\x  → running"), "{}", lines[1]);
    on(&w, |w| {
        let (cx, cy) = w.w.client_size();
        assert!((300..=feed_window::WIDTH).contains(&cx) && (200..=feed_window::HEIGHT).contains(&cy));
        let (_, y, _, h) = w.list.rect();
        assert!(h >= 200 && y + h <= w.stop.rect().1);
        assert_eq!((w.shown.get(), w.minimized.get()), (1, 0));
    })
    .await;

    user::close(&w);
    t.feed.publish(event("s1", op::STOP, "", "nothing to stop"));
    wait_lines(&w, 4, "nothing to stop").await;
    assert_eq!(on(&w, |w| (w.shown.get(), w.minimized.get())).await, (1, 1));
    t.feed.publish(connect("s2"));
    wait_lines(&w, 5, "s2").await;
    assert_eq!(on(&w, |w| w.shown.get()).await, 2);

    for i in 0..600 {
        t.feed.publish(event(&format!("s{i}"), "list_dir", &i.to_string(), "ok"));
    }
    let lines = wait_lines(&w, 500, "s599").await;
    assert!(lines[0].contains("s100"), "{}", lines[0]);
    let sessions = on(&w, |w| w.sessions.borrow().clone()).await;
    assert_eq!((sessions.len(), &*sessions[0], &*sessions[499]), (500, "s100", "s599"));

    t.stop.cancel();
    timeout(SOON, t.done).await.unwrap().unwrap().unwrap();
    assert!(w.is_destroyed());
}

/// The buttons act on the selected line's session, or on the only open one;
/// never on another than the supporter meant.
#[tokio::test(flavor = "multi_thread")]
async fn feed_buttons() {
    if !nh_winui::testing::screen() {
        return;
    }
    let mut t = FeedTest::start(&["s1"]);
    t.feed.publish(connect("s1"));
    let w = t.window().await;
    on(&w, |w| w.stop.click()).await;
    assert_eq!(next(&mut t.calls).await, "Stop s1");

    t.controls.set_open(&["s1", "s2"]);
    t.feed.publish(connect("s2"));
    t.feed.publish(event("s1", "run", "Get-Date", "running"));
    wait_lines(&w, 3, "Get-Date").await;
    on(&w, |w| w.stop.click()).await;
    assert_eq!(next(&mut t.notices).await, "Several sessions are open. Select a line of the session first.");
    t.no_call().await;

    on(&w, |w| {
        w.list.select(Some(1));
        w.stop.click();
        w.supervise.click();
        w.end.click();
    })
    .await;
    let mut calls = [next(&mut t.calls).await, next(&mut t.calls).await, next(&mut t.calls).await];
    calls.sort();
    assert_eq!(calls, ["End s2", "Stop s2", "Supervise s2"]);

    // A failure gets a line of its own.
    *t.controls.stop_error.lock().unwrap() = Some("session s1: session ended: idle");
    on(&w, |w| {
        w.list.select(Some(2));
        w.stop.click();
    })
    .await;
    assert_eq!(next(&mut t.calls).await, "Stop s1");
    let lines = wait_lines(&w, 4, "failed").await;
    assert!(lines[3].ends_with("  s1  Stop current command failed: session s1: session ended: idle"), "{}", lines[3]);

    // The selected session has ended: nothing happens to the other one.
    *t.controls.stop_error.lock().unwrap() = None;
    for open in [&["s2"][..], &["s2", "s3"]] {
        t.controls.set_open(open);
        on(&w, |w| {
            w.list.select(Some(0));
            w.stop.click();
        })
        .await;
        assert_eq!(next(&mut t.notices).await, "Session s1 has ended. Select a line of an open session.");
        t.no_call().await;
    }
    t.controls.set_open(&["s2"]);
    on(&w, |w| {
        w.list.select(None);
        w.stop.click();
    })
    .await;
    assert_eq!(next(&mut t.calls).await, "Stop s2");
    t.controls.set_open(&[]);
    on(&w, |w| w.end.click()).await;
    assert_eq!(next(&mut t.notices).await, "No session is open.");

    // Without its future there is no window.
    t.done.abort();
    timeout(SOON, w.destroyed().cancelled()).await.unwrap();
}

/// A switch to Supervised that the PC never answers is given up, and the audit
/// log says so.
#[tokio::test]
async fn unanswered_buttons() {
    let desk = Desk::new(Human::new(Mode::Auto, true));
    let mut answers = helpful();
    let (m, s, _pc) = desk.session(move |e| answers(e).filter(|_| e.typ != typ::SET_MODE)).await;
    tokio::time::pause();
    let e = feed_window::act(m, Action::Supervise, "s1".into()).await.unwrap_err();
    assert_eq!(e.to_string(), "timed out");
    let lines = desk.log.lines("set_mode");
    assert!(lines.len() == 1 && lines[0]["error"].is_string() && s.hello().mode == Mode::Auto, "{lines:?}");
}

/// Closing the shown window minimises it, so its buttons stay one click away;
/// the next connect restores it.
#[tokio::test(flavor = "multi_thread")]
async fn feed_window_is_minimised_not_closed() {
    if !nh_winui::testing::screen() {
        return;
    }
    let (feed, stop) = (Arc::new(Feed::default()), CancellationToken::new());
    let (tx, mut opened) = mpsc::unbounded_channel();
    let test = TestOptions { opened: Some(Arc::new(move |w| drop(tx.send(w)))), ..Default::default() };
    let done = tokio::spawn(feed_window::run(feed.clone(), FakeControls::new(&["s1"]).0, stop.clone(), test));
    feed.publish(connect("s1"));
    let w = next(&mut opened).await;
    wait_lines(&w, 1, "s1").await;
    let state = |w: &FeedWindow| (w.w.is_visible(), w.w.is_minimized());
    assert_eq!(on(&w, state).await, (true, false));
    user::close(&w);
    for _ in 0..500 {
        if on(&w, state).await.1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(on(&w, state).await, (true, true));
    feed.publish(connect("s2"));
    wait_lines(&w, 2, "s2").await;
    assert_eq!(on(&w, state).await, (true, false));
    stop.cancel();
    timeout(SOON, done).await.unwrap().unwrap().unwrap();
}

/// Writes pictures of the approval dialog (Approve enabled and not yet) and the
/// feed window in light, dark and high contrast at 100 % and 200 % to
/// `$NH_SHOTS_DIR/supporter-<state>-<palette>-<dpi>.png`.
#[test]
#[ignore = "for looking at; run it alone with NH_SHOTS_DIR set"]
fn shots() {
    if !nh_winui::testing::screen() {
        return;
    }
    let dir = std::path::PathBuf::from(std::env::var_os("NH_SHOTS_DIR").expect("NH_SHOTS_DIR is not set"));
    std::fs::create_dir_all(&dir).unwrap();
    let _one = one_at_a_time();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _rt = rt.enter();
    nh_winui::init_dpi();
    // Stands in for a high-contrast theme: its colours by GetSysColor index.
    let high_contrast = Palette::high_contrast(|i| match i {
        8 => rgb(255, 255, 255),
        13 => rgb(0x1A, 0xEB, 0xFF),
        17 => rgb(0x3F, 0xF2, 0x3F),
        _ => 0,
    });
    let script = "$svc = Get-Service -Name Spooler\nif ($svc.Status -ne 'Running') {\n    \
                  Restart-Service -Name Spooler -Force\n}\nGet-Service Spooler | Select-Object Name, Status";
    let change = Approval {
        reason: "the printer does not respond".into(),
        note: "Ich starte den Druckerdienst neu, damit der Drucker wieder reagiert.".into(),
        ..run(script)
    };
    for (palette, colors) in [("light", Palette::light()), ("dark", Palette::dark()), ("hc", high_contrast)] {
        for dpi in [96, 192] {
            testing::set_palette(Some(colors));
            testing::set_dpi(dpi);
            let shoot = |state: &str, w: &WindowHandle| {
                std::thread::sleep(Duration::from_millis(100));
                nh_winui::capture(w, &dir.join(format!("supporter-{state}-{palette}-{dpi}.png"))).unwrap();
            };
            for (state, delay) in [("approval", Duration::ZERO), ("approval-wait", Duration::from_secs(3600))] {
                let d = approval_dialog::open(change.clone(), delay, false).unwrap();
                shoot(state, &d.ui);
            }
            let w = feed_window::open(FakeControls::new(&["s1"]).0, TestOptions::default()).unwrap();
            w.post(|w| {
                w.show(&event("s1", op::CONNECT, "", "connected (supervised)"));
                w.show(&event("s1", "run", "Get-Service Spooler", "running"));
                w.show(&event("s1", "run", "Get-Service Spooler", "exit 0"));
                w.show(&event("s1", "run", "Restart-Service Spooler -Force", "exit 1"));
                w.list.select(Some(2));
            });
            shoot("feed", &w);
            w.destroy();
        }
    }
    testing::set_palette(None);
    testing::set_dpi(0);
}

/// The questions open by themselves, so typing goes on in the program that has the
/// keyboard, and what is typed there answers none of them.
#[cfg(not(windows))]
#[test]
fn questions_leave_the_keyboard_alone() {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, CreateWindowAux, InputFocus, WindowClass},
        rust_connection::RustConnection,
    };
    if !nh_winui::testing::screen() {
        return;
    }
    let _one = one_at_a_time();
    let (c, screen) = RustConnection::connect(None).unwrap();
    let (root, other) = (c.setup().roots[screen].root, c.generate_id().unwrap());
    let class = WindowClass::INPUT_OUTPUT;
    c.create_window(0, other, root, 0, 0, 100, 100, 0, class, 0, &CreateWindowAux::new()).unwrap().check().unwrap();
    c.map_window(other).unwrap().check().unwrap();
    c.set_input_focus(InputFocus::PARENT, other, x11rb::CURRENT_TIME).unwrap().check().unwrap();
    let focus = || c.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus(), other);

    let d = approval_dialog::open(run("systemctl restart cups"), Duration::ZERO, false).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(look(&d, |d| d.w.is_visible() && d.decline.has_focus()));
    assert_eq!(focus(), other, "the approval took the keyboard");
    drop(d);

    let (tx, mut opened) = mpsc::unbounded_channel();
    testing::set_dialog_shot_hook(Some(Arc::new(move |_, press| drop(tx.send(press)))));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mode = tokio::spawn(super::choose_mode());
        let permanent = tokio::spawn(async { super::confirm_permanent(&Default::default()).await });
        let presses = [opened.recv().await.unwrap(), opened.recv().await.unwrap()];
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(focus(), other, "a question took the keyboard");
        presses.iter().for_each(|p| p.press(super::NO));
        assert_eq!(mode.await.unwrap().unwrap(), Mode::Auto);
        assert!(!permanent.await.unwrap().unwrap());
    });
    testing::set_dialog_shot_hook(None);
}
