//! The windows' behaviour, on real windows of an X server without a screen.

use super::control::Control;
use super::desktop::override_palette;
use super::keyboard::{Code, Key};
use super::raster::{rect, size, Rect};
use super::*;
use crate::button::ButtonKind;
use crate::dialog::{DialogWindow, PressDialog, DIALOG_WIDTH, IDNO, IDOK, IDYES};
use crate::handle::lock;
use crate::metrics::scale;
use crate::surface::{CardKind, StepState};
use crate::theme::{rgb, Palette, TextStyle};
use crate::*;
use nh_core::CancellationToken;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, ImageFormat, InputFocus, KeyButMask, KeyPressEvent, WindowClass, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

/// Replaces every monitor's work area.
pub(crate) static WORK_AREA: Mutex<Option<Rect>> = Mutex::new(None);
type Opened = Arc<dyn Fn(&Rc<DialogWindow>, PressDialog) + Send + Sync>;
/// Called on a dialog's thread when it has opened, before its loop starts; also keeps
/// dialogs hidden.
pub(crate) static DIALOG_OPENED: Mutex<Option<Opened>> = Mutex::new(None);

const TIMEOUT: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(100);

/// Lets one test run at a time (they change process-wide overrides and the focus) and
/// puts the overrides back.
struct Serial(#[allow(dead_code)] MutexGuard<'static, ()>);

/// `None` if there is no X server for the tests: they are skipped then.
fn serial() -> Option<Serial> {
    static LOCK: Mutex<()> = Mutex::new(());
    static READY: OnceLock<bool> = OnceLock::new();
    let lock = lock(&LOCK);
    let ready = *READY.get_or_init(|| {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", NO_BUS);
        std::env::remove_var("GDK_SCALE");
        if let Some((_, display)) = xvfb(&["-terminate"]) {
            std::env::set_var("DISPLAY", display);
            // The server ends with the last connection: this one ends with the tests.
            std::mem::forget(RustConnection::connect(None).expect("the X server for the tests"));
        }
        has_display()
    });
    if !ready {
        println!("skipped: this test needs Xvfb (or a screen)");
    }
    ready.then_some(Serial(lock))
}

/// An address without a session bus.
const NO_BUS: &str = "unix:path=/nonexistent/bus";

/// Starts an X server without a screen, if this PC has one: its process and address.
fn xvfb(options: &[&str]) -> Option<(Child, String)> {
    let screen = ["-displayfd", "1", "-screen", "0", "1600x1200x24", "-nolisten", "tcp", "-noreset"];
    let screen = if options.is_empty() { &screen[..] } else { &screen[..7] };
    let (mut child, number) = start_server(Command::new("Xvfb").args(screen).args(options))?;
    if number.is_empty() {
        let _ = child.wait();
        return None;
    }
    Some((child, format!(":{number}")))
}

/// Starts a server and returns it with the first line it prints.
fn start_server(command: &mut Command) -> Option<(Child, String)> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
    Some((child, line.trim().into()))
}

impl Drop for Serial {
    fn drop(&mut self) {
        *lock(&WORK_AREA) = None;
        *lock(&DIALOG_OPENED) = None;
        testing::set_dialog_test_hook(None);
        testing::set_dialog_shot_hook(None);
        testing::set_dpi(0);
        override_palette(None);
        set_language("");
    }
}

/// A window on a thread of its own, destroyed at the end of the test.
struct Test<T: 'static> {
    ui: Ui<T>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn hidden(width: i32, height: i32) -> Options {
    Options { hidden: true, ..Options::new("test", width, height) }
}

fn start<T: 'static>(o: Options, setup: impl FnOnce(&Window) -> T + Send + 'static) -> Test<T> {
    let (ui, thread) = Window::start(o, |w| Rc::new(setup(w))).expect("no window");
    Test { ui, thread: Some(thread) }
}

impl<T> Test<T> {
    /// Runs `f` on the window's thread; a panic there fails the test here.
    #[track_caller]
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&T) -> R + Send + 'static) -> R {
        self.on_rc(|s| f(s))
    }

    #[track_caller]
    fn on_rc<R: Send + 'static>(&self, f: impl FnOnce(&Rc<T>) -> R + Send + 'static) -> R {
        match self.ui.call(|s| catch_unwind(AssertUnwindSafe(|| f(s)))).expect("the window is gone") {
            Ok(r) => r,
            Err(e) => resume_unwind(e),
        }
    }
}

impl<T> Drop for Test<T> {
    fn drop(&mut self) {
        self.ui.destroy();
        if let Some(t) = self.thread.take() {
            let ended = wait_for(TIMEOUT, || t.is_finished());
            assert!(ended || std::thread::panicking(), "the loop did not return after destroy");
        }
    }
}

fn wait_for(time: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + time;
    while !done() {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// A key press as the window gets it.
fn pressed(code: Code) -> Key {
    Key { code, raw: 0, shift: false, ctrl: false, alt: false, held: false }
}

/// Shows the window, laid out and drawn, in front and with the keyboard.
fn bring_up<T>(t: &Test<T>) {
    t.ui.handle().post(Window::restore);
    let drawn = || t.ui.handle().call(|w| w.0.paints.get() > 0 && w.focus_is_here()).unwrap();
    assert!(wait_for(TIMEOUT, drawn), "the window does not show");
}

impl<T> Ui<T> {
    fn handle(&self) -> &WindowHandle {
        self
    }
}

impl Window {
    /// Whether the X server sends the keyboard's input to the window.
    fn focus_is_here(&self) -> bool {
        let focus = self.0.display.conn.get_input_focus().unwrap().reply().unwrap().focus;
        focus == self.xid()
    }
}

/// The user's mouse and keyboard.
struct User {
    conn: RustConnection,
    root: u32,
}

const TAB: u32 = 0xFF09;
const RETURN: u32 = 0xFF0D;
const ESCAPE: u32 = 0xFF1B;
const SPACE: u32 = 0x20;
const SHIFT: u32 = 0xFFE1;
const CONTROL: u32 = 0xFFE3;
const DOWN: u32 = 0xFF54;
const END: u32 = 0xFF57;
const PAGE_DOWN: u32 = 0xFF56;

impl User {
    fn new() -> User {
        let (conn, screen) = RustConnection::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        User { conn, root }
    }

    fn fake(&self, kind: u8, detail: u8, x: i32, y: i32) {
        self.conn.xtest_fake_input(kind, detail, 0, self.root, x as i16, y as i16, 0).unwrap().check().unwrap();
    }

    /// The key that has `sym`, and whether with Shift.
    fn key_of(&self, sym: u32) -> u8 {
        let (first, last) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
        let map = self.conn.get_keyboard_mapping(first, last - first + 1).unwrap().reply().unwrap();
        let row = map.keysyms.chunks(map.keysyms_per_keycode.into()).position(|k| k[0] == sym);
        first + row.expect("no such key") as u8
    }

    fn down(&self, sym: u32) {
        self.fake(KEY_PRESS_EVENT, self.key_of(sym), 0, 0);
    }

    fn up(&self, sym: u32) {
        self.fake(KEY_RELEASE_EVENT, self.key_of(sym), 0, 0);
    }

    fn key(&self, sym: u32) {
        self.down(sym);
        self.up(sym);
        std::thread::sleep(SHORT);
    }

    fn chord(&self, with: u32, sym: u32) {
        self.down(with);
        self.key(sym);
        self.up(with);
        std::thread::sleep(SHORT);
    }

    fn move_to(&self, x: i32, y: i32) {
        self.fake(MOTION_NOTIFY_EVENT, 0, x, y);
    }

    fn button(&self, down: bool, button: u8) {
        self.fake(if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT }, button, 0, 0);
    }

    fn click(&self, (x, y): (i32, i32), button: u8) {
        self.move_to(x, y);
        self.button(true, button);
        self.button(false, button);
        std::thread::sleep(SHORT);
    }
}

/// The program the user is typing in: a window of another client that has the keyboard.
struct OtherProgram(User, u32);

impl OtherProgram {
    fn start() -> OtherProgram {
        let user = User::new();
        let (c, id) = (&user.conn, user.conn.generate_id().unwrap());
        let class = WindowClass::INPUT_OUTPUT;
        c.create_window(0, id, user.root, 0, 0, 300, 200, 0, class, 0, &CreateWindowAux::new()).unwrap();
        c.map_window(id).unwrap().check().unwrap();
        let other = OtherProgram(user, id);
        // A window manager puts it into its frame first.
        let focus = || other.0.conn.set_input_focus(InputFocus::PARENT, id, x11rb::CURRENT_TIME).unwrap().check();
        assert!(wait_for(TIMEOUT, || focus().is_ok()));
        std::thread::sleep(SHORT);
        assert!(focus().is_ok() && other.has_keyboard());
        other
    }

    fn has_keyboard(&self) -> bool {
        self.0.conn.get_input_focus().unwrap().reply().unwrap().focus == self.1
    }
}

/// An X server of its own with a window manager. The tests' own one has none.
struct Managed {
    own: std::ffi::OsString,
    server: Child,
    manager: Child,
}

impl Managed {
    /// `None` if this PC has no openbox.
    fn start() -> Option<Managed> {
        let (mut server, display) = xvfb(&[])?;
        let mut openbox = Command::new("openbox");
        openbox.env("DISPLAY", &display).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let Ok(manager) = openbox.spawn() else {
            println!("skipped: this test needs openbox");
            let _ = server.kill();
            let _ = server.wait();
            return None;
        };
        let own = std::env::var_os("DISPLAY").unwrap();
        std::env::set_var("DISPLAY", display);
        let managed = Managed { own, server, manager };
        let up = || super::display::Display::get().is_ok_and(|d| d.managed.get());
        assert!(wait_for(TIMEOUT, up), "the window manager does not start");
        Some(managed)
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        std::env::set_var("DISPLAY", &self.own);
        for p in [&mut self.manager, &mut self.server] {
            let _ = p.kill();
            let _ = p.wait();
        }
    }
}

/// The middle of a control on the screen.
fn middle(c: &Control) -> (i32, i32) {
    let ((x, y), r) = (c.window().handle().position(), c.area());
    (x + (r.left + r.right) / 2, y + (r.top + r.bottom) / 2)
}

// --- windows, posting, state ---

#[test]
fn posted_closures_run_in_order_on_the_window_thread() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |_| (std::thread::current().id(), RefCell::new(Vec::new())));
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let ui = t.ui.clone();
            std::thread::spawn(move || (0..50).for_each(|i| ui.post(move |s| s.1.borrow_mut().push((n, i)))))
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    t.on(|s| {
        assert_eq!(std::thread::current().id(), s.0);
        let ran = s.1.borrow();
        for n in 0..4 {
            let of_n: Vec<i32> = ran.iter().filter(|r| r.0 == n).map(|r| r.1).collect();
            assert_eq!(of_n, (0..50).collect::<Vec<_>>());
        }
    });
}

#[test]
fn nothing_runs_after_destroy() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |_| ());
    assert_eq!(t.ui.call(|_| 7), Some(7));
    t.ui.destroy(); // from another thread
    t.ui.wait_destroyed();
    assert!(t.ui.is_destroyed() && wait_for(TIMEOUT, || t.ui.destroyed().is_cancelled()));
    let (tx, rx) = mpsc::channel();
    t.ui.post(move |_| tx.send(()).unwrap());
    assert!(rx.recv().is_err(), "a closure posted after destroy ran");
    assert_eq!(t.ui.call(|_| 7), None);
    t.ui.destroy(); // again
}

#[test]
fn closures_waiting_at_destroy_are_dropped() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| w.clone());
    let (tx, rx) = mpsc::channel();
    let (ui, dropped) = (t.ui.clone(), t.ui.clone());
    t.ui.post(move |w| {
        // What a closure owns may use the window when it is dropped.
        struct OnDrop(Ui<Window>, mpsc::Sender<()>);
        impl Drop for OnDrop {
            fn drop(&mut self) {
                self.0.post(|_| {});
                self.0.destroy();
                self.1.send(()).unwrap();
            }
        }
        let owned = OnDrop(dropped, tx);
        ui.post(move |_| {
            let _owned = owned;
            panic!("ran after destroy");
        });
        w.destroy();
    });
    rx.recv_timeout(TIMEOUT).unwrap();
}

#[test]
fn a_destroyed_window_lets_go_of_its_owner() {
    let Some(_s) = serial() else { return };
    struct OnDrop(mpsc::Sender<()>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    struct Owner {
        w: Window,
        _on_drop: OnDrop,
    }
    let (tx, rx) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| Owner { w: w.clone(), _on_drop: OnDrop(tx) });
    t.on_rc(|o| {
        // Every callback refers back to the owner.
        let w = &o.w;
        let owner = || o.clone();
        let o = owner();
        w.button(0, 0, 90, 30, "x").set_on_click(move || o.w.destroy());
        let o = owner();
        w.check_box(0, 40, 90, 30, "x").set_on_change(move |_| o.w.destroy());
        let o = owner();
        w.set_on_close(move || o.w.destroy());
        let o = owner();
        w.set_on_resize(move |_, _| o.w.hide());
        let o = owner();
        w.after(Duration::from_secs(3600), move || o.w.hide());
        let o = owner();
        w.on_cancelled(&CancellationToken::new(), move || o.w.hide());
        let o = owner();
        w.set_tray_menu(vec![MenuItem::new("x", move || o.w.hide())]);
        w.steps(0, 80, 200, &["x"]).set(0, StepState::Running);
        w.card(0, 0, 100, 100, CardKind::Surface);
    });
    assert!(rx.try_recv().is_err());
    t.ui.destroy();
    rx.recv_timeout(TIMEOUT).expect("the owner's state was kept");
}

#[test]
fn a_callback_may_destroy_its_window_or_replace_itself() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| (w.clone(), w.button(0, 0, 100, 40, "x")));
    t.on(|(w, b)| {
        let clicks = Rc::new(Cell::new(0));
        b.set_on_click({
            let (w, b, clicks) = (w.clone(), b.clone(), clicks.clone());
            move || {
                clicks.set(clicks.get() + 1);
                let w = w.clone();
                b.set_on_click(move || w.destroy());
            }
        });
        b.click();
        assert_eq!((clicks.get(), w.is_destroyed()), (1, false));
        b.click();
        assert!(w.is_destroyed());
        // Whatever is called now does nothing.
        b.click();
        b.set_text("x");
        w.show();
        w.after(Duration::ZERO, || panic!("ran after destroy"));
        assert_eq!(w.client_size(), (0, 0));
    });
}

#[test]
fn close_and_esc() {
    let Some(_s) = serial() else { return };
    // Without a callback, closing destroys the window.
    let t = start(hidden(300, 200), |_| ());
    t.ui.handle().post(Window::close_requested);
    assert!(wait_for(TIMEOUT, || t.ui.is_destroyed()));

    // Esc closes only with esc_closes, and then calls the callback.
    for esc_closes in [false, true] {
        let (tx, rx) = mpsc::channel();
        let t = start(Options { esc_closes, ..hidden(300, 200) }, move |w| {
            w.set_on_close(move || tx.send(()).unwrap());
        });
        t.ui.handle().call(|w| w.key(pressed(Code::Escape))).unwrap();
        assert_eq!(rx.try_recv().is_ok(), esc_closes);
        assert!(!t.ui.is_destroyed());
    }
}

#[test]
fn timers_and_tokens() {
    let Some(_s) = serial() else { return };
    let (tx, rx) = mpsc::channel();
    let token = CancellationToken::new();
    let (cancelled, started) = (token.clone(), Instant::now());
    let _t = start(hidden(300, 200), move |w| {
        let send = |what| {
            let tx = tx.clone();
            move || tx.send((what, started.elapsed())).unwrap()
        };
        w.after(Duration::from_millis(200), send("late"));
        w.after(Duration::ZERO, send("at once"));
        w.on_cancelled(&cancelled, send("cancelled"));
        let already = CancellationToken::new();
        already.cancel();
        w.on_cancelled(&already, send("already"));
    });
    let mut first = [rx.recv_timeout(TIMEOUT).unwrap().0, rx.recv_timeout(TIMEOUT).unwrap().0];
    first.sort();
    assert_eq!(first, ["already", "at once"]);
    let (what, at) = rx.recv_timeout(TIMEOUT).unwrap();
    assert!(what == "late" && at >= Duration::from_millis(200), "{what} after {at:?}");
    assert!(rx.recv_timeout(SHORT).is_err(), "a timer or token fired twice, or without cause");
    token.cancel();
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap().0, "cancelled");
}

#[test]
fn show_hide_minimize() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| w.clone());
    t.on(|w| {
        assert!(!w.is_visible());
        w.flash(); // a hidden window is left alone
        assert!(!w.is_visible());
        w.show();
        assert!(w.is_visible() && !w.is_minimized());
        w.minimize();
        assert!(w.is_visible() && w.is_minimized());
        w.show();
        assert!(w.is_visible() && !w.is_minimized());
        w.minimize();
        w.tray_clicked(rect(0, 0, 1, 1)); // a click on the tray icon
        assert!(!w.is_minimized());
        w.hide();
        assert!(!w.is_visible() && !w.is_destroyed());
    });
}

// --- layout ---

#[test]
fn layout_follows_the_dpi() {
    let Some(_s) = serial() else { return };
    *lock(&WORK_AREA) = Some(rect(0, 0, 4000, 3000));
    let t = start(hidden(300, 200), |w| {
        let resized = Rc::new(Cell::new((0, 0)));
        let r = resized.clone();
        w.set_on_resize(move |cx, cy| r.set((cx, cy)));
        (w.clone(), w.button(10, 20, 100, 30, "x"), resized)
    });
    t.on(|(w, b, resized)| {
        let dpi = w.0.dpi.get();
        let at = |c: &Control| {
            let (r, s) = (c.area(), size(&c.area()));
            (r.left, r.top, s.0, s.1)
        };
        let px = |r: (i32, i32, i32, i32), dpi| (scale(r.0, dpi), scale(r.1, dpi), scale(r.2, dpi), scale(r.3, dpi));
        assert_eq!(at(b), px((10, 20, 100, 30), dpi));
        assert_eq!(w.client_size(), (300, 200));
        w.set_dpi(dpi * 2);
        assert_eq!(at(b), px((10, 20, 100, 30), dpi * 2));
        assert_eq!(w.client_size_px(), (scale(300, dpi * 2), scale(200, dpi * 2)));
        assert_eq!(resized.get(), (300, 200));
        // A moved control keeps its new place through the next change.
        b.move_to(40, 50, 60, 20);
        w.set_dpi(dpi);
        assert_eq!(at(b), px((40, 50, 60, 20), dpi));
        w.set_client_size(420, 150);
        assert_eq!(w.client_size(), (420, 150));
    });
}

#[test]
fn dpi_override() {
    let Some(_s) = serial() else { return };
    testing::set_dpi(192);
    let t = start(hidden(200, 100), |w| w.clone());
    assert_eq!(t.on(|w| (w.px(10), w.px(-1), w.border())), (20, -2, 2));
}

/// A window taller than the work area (high scaling on a small screen) is shrunk and moved
/// inside it, also after a DPI change.
#[test]
fn window_fits_the_work_area() {
    let Some(_s) = serial() else { return };
    let small = rect(100, 50, 900, 450);
    *lock(&WORK_AREA) = Some(small);
    let t = start(hidden(460, 546), |w| {
        let resized = Rc::new(Cell::new((0, 0)));
        let r = resized.clone();
        w.set_on_resize(move |cx, cy| r.set((cx, cy)));
        (w.clone(), resized)
    });
    t.on(move |(w, resized)| {
        let check = || {
            let r = w.handle().place().0;
            assert!(r.left >= small.left && r.top >= small.top && r.right <= small.right && r.bottom <= small.bottom);
            assert!(w.client_size().1 < 546);
        };
        check();
        w.set_dpi(w.0.dpi.get() * 2);
        check();
        assert_eq!(resized.get(), w.client_size());
    });
}

#[test]
fn popup_and_places() {
    let Some(_s) = serial() else { return };
    *lock(&WORK_AREA) = Some(rect(0, 40, 1600, 900));
    let o = Options { popup: true, top_most: true, ..hidden(600, 44) };
    let t = start(o, |w| w.clone());
    t.on(|w| {
        w.move_top_centre();
        let r = w.handle().place().0;
        assert!(r.top == 40 && ((r.left + r.right) / 2 - 800).abs() <= 1);
        w.move_centre();
        let r = w.handle().place().0;
        assert!(((r.top + r.bottom) / 2 - 470).abs() <= 1 && ((r.left + r.right) / 2 - 800).abs() <= 1);
        w.move_to(-7, 60);
        assert_eq!(w.handle().position(), (-7, 60));
    });
}

#[test]
fn overlaps_are_found() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 200), |w| {
        for (x, y, text) in [(10, 10, "A"), (110, 10, "B"), (10, 100, "H"), (10, 100, "C")] {
            w.button(x, y, 100, 34, text).show(text != "H");
        }
        w.clone()
    });
    t.on(|w| {
        assert!(overlaps(w).is_empty(), "side by side, or a hidden one");
        w.button(350, 10, 100, 34, "Far");
        w.button(10, 10, 100, 34, "D");
        assert_eq!(overlaps(w), ["A|D", "Far|window"]);
    });
}

// --- controls ---

#[test]
fn control_texts() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 400), |w| {
        let label = w.label(10, 10, 200, 20, "first");
        (label, w.text_box(10, 40, 200, 24, false, false), w.text_box(10, 70, 200, 100, true, true))
    });
    t.on(|(label, single, multi)| {
        assert_eq!(label.text(), "first");
        for s in ["Größe & Co ● 100 %", "", "a\0b"] {
            label.set_text(s);
            assert_eq!(label.text(), s.replace('\0', ""));
        }
        single.set_text("abc");
        assert_eq!(single.text(), "abc");
        multi.set_text("line 1\nline 2\r\nline 3");
        assert_eq!(multi.text(), "line 1\nline 2\nline 3");
        multi.set_text(&"x".repeat(100_000)); // more than the default limit of 32K
        assert_eq!(multi.text().len(), 100_000);
    });
}

#[test]
fn list_box_lines_and_selection() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 400), |w| w.list_box(10, 180, 200, 150));
    t.on(|list| {
        assert_eq!((list.selected(), list.lines().len()), (None, 0));
        list.add_line("02:44 Geprüft: x");
        list.add_line("02:45  two spaces");
        assert_eq!(list.lines(), ["02:44 Geprüft: x", "02:45  two spaces"]);
        assert_eq!(list.selected(), None);
        list.select(Some(1));
        assert_eq!(list.selected(), Some(1));
        list.select(None);
        assert_eq!(list.selected(), None);
        (0..505).for_each(|i| list.add_line(&format!("line {i}")));
        let lines = list.lines();
        assert_eq!((lines.len(), &*lines[0], &*lines[499]), (500, "line 5", "line 504"));
        let (heights, y) = list.list_view();
        assert_eq!(y + size(&list.area()).1, heights.iter().sum::<i32>(), "not scrolled to the end");
    });
}

#[test]
fn list_rows() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(320, 300), |w| (w.clone(), w.list_box(10, 10, 250, 200)));
    t.on(|(w, list)| {
        list.add_line("02:44  short");
        list.add_line(&format!("02:45  {}", "a long line that has to wrap ".repeat(6)));
        let height = |i| list.list_view().0[i];
        let (short, long) = (height(0), height(1));
        assert_eq!(short, w.px(28));
        assert!(long >= 3 * short, "{long}");
        list.move_to(10, 10, 150, 200);
        assert!(height(1) > long);
        // Rows with different times start their text at the same x.
        let stamp = |line| list.row_layout(line).stamp_width;
        assert_eq!(stamp("14:03  Geprüft"), stamp("11:11  Geändert"));
        assert_eq!(stamp("01:11:11  Geändert"), stamp("22:22:22  Geändert"));
        assert_eq!(stamp("no time"), 0);
        w.picture();
    });
}

#[test]
fn clicks() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| {
        let log = Rc::new(RefCell::new(Vec::new()));
        let (b, cb) = (w.button(10, 10, 100, 30, "Go"), w.check_box(10, 50, 200, 24, "Check"));
        let l = log.clone();
        b.set_on_click(move || l.borrow_mut().push("go"));
        let l = log.clone();
        cb.set_on_change(move |on| l.borrow_mut().push(if on { "on" } else { "off" }));
        (b, cb, log)
    });
    t.on(|(b, cb, log)| {
        b.click();
        assert_eq!(log.take(), ["go"]);
        b.enable(false);
        b.click();
        b.enable(true);
        b.show(false);
        b.click();
        assert!(!b.is_visible() && log.take().is_empty(), "click on a disabled or hidden button");
        assert!(!cb.is_checked());
        cb.click();
        assert!(cb.is_checked());
        cb.click();
        assert!(!cb.is_checked());
        cb.set_checked(true); // no callback for a change made by the program
        assert!(cb.is_checked());
        assert_eq!(log.take(), ["on", "off"]);
    });
}

#[test]
fn a_hidden_or_disabled_control_gives_up_the_focus() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| (w.clone(), w.button(0, 0, 90, 30, "a"), w.button(100, 0, 90, 30, "b")));
    t.on(|(_, a, b)| {
        a.focus();
        assert!(a.has_focus());
        a.enable(false);
        assert!(!a.has_focus());
        b.focus();
        b.show(false);
        assert!(!b.has_focus());
    });
}

/// Enter clicks nothing unless there is a default button, not even a focused one; Space
/// clicks the focused one.
#[test]
fn keyboard() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let t = start(hidden(300, 100), move |w| {
        let button = |x, text: &'static str| {
            let (b, tx) = (w.button(x, 10, 100, 34, text), tx.clone());
            b.set_on_click(move || tx.send(text).unwrap());
            b
        };
        (w.clone(), button(10, "a"), button(120, "b"))
    });
    bring_up(&t);
    let user = User::new();
    let expect = |want: &[&str]| assert_eq!(clicks.try_iter().collect::<Vec<_>>(), want);
    user.key(RETURN);
    t.on(|(_, a, _)| a.focus());
    user.key(RETURN);
    expect(&[]);
    user.key(SPACE);
    expect(&["a"]);
    // The click comes with the release of the key, and not if the focus moved meanwhile.
    user.down(SPACE);
    std::thread::sleep(SHORT);
    expect(&[]);
    t.on(|(w, a, _)| assert!(w.is_pressed(a.id())));
    user.key(TAB);
    user.up(SPACE);
    std::thread::sleep(SHORT);
    expect(&[]);

    t.on(|(w, a, b)| {
        assert!(!a.is_default() && !b.is_default() && !w.has_default());
        a.set_default();
        b.set_default();
        assert!(!a.is_default() && b.is_default());
        w.set_focus(None);
    });
    user.key(RETURN);
    expect(&["b"]);
    // With a default button, Enter clicks the focused one instead.
    t.on(|(_, a, b)| {
        a.set_default();
        a.focus();
        assert!(!b.has_focus());
    });
    user.key(TAB);
    t.on(|(_, _, b)| assert!(b.has_focus(), "Tab did not move on"));
    user.key(RETURN);
    expect(&["b"]);
    user.chord(SHIFT, TAB);
    t.on(|(w, a, _)| {
        assert!(a.has_focus(), "Shift+Tab did not move back");
        w.clear_default();
    });
    user.key(RETURN);
    expect(&[]);
}

/// A key that was down before the window got the keyboard is not meant for it.
#[test]
fn held_keys_click_nothing() {
    let Some(_s) = serial() else { return };
    let user = User::new();
    let (tx, clicks) = mpsc::channel();
    let t = start(hidden(300, 100), move |w| {
        let b = w.button(10, 10, 100, 34, "a");
        b.set_on_click(move || tx.send(()).unwrap());
        b.set_default();
        b.focus();
    });
    for key in [RETURN, SPACE] {
        user.down(key);
        bring_up(&t);
        std::thread::sleep(Duration::from_millis(900)); // it repeats
        user.up(key);
        std::thread::sleep(SHORT);
        assert!(clicks.try_recv().is_err());
        t.ui.handle().call(Window::hide).unwrap();
    }
}

#[test]
fn the_mouse() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| {
        let (b, cb) = (w.button(10, 10, 100, 34, "a"), w.check_box(10, 60, 200, 24, "box"));
        b.set_on_click(move || tx.send(()).unwrap());
        (b, cb)
    });
    bring_up(&t);
    let user = User::new();
    let (b, cb) = t.on(|(b, cb)| (middle(b), middle(cb)));
    user.click(b, 1);
    assert_eq!(clicks.try_iter().count(), 1);
    t.on(|(b, _)| assert!(b.has_focus() && b.window().is_hovered(b.id())));
    user.click(b, 3);
    assert_eq!(clicks.try_iter().count(), 0, "a click with the right button");
    // Pulling the pointer away before the button goes up takes the click back.
    user.move_to(b.0, b.1);
    user.button(true, 1);
    std::thread::sleep(SHORT);
    t.on(|(b, _)| assert!(b.window().is_pressed(b.id())));
    user.move_to(cb.0, cb.1);
    std::thread::sleep(SHORT);
    t.on(|(b, _)| assert!(!b.window().is_pressed(b.id())));
    user.button(false, 1);
    std::thread::sleep(SHORT);
    assert_eq!(clicks.try_iter().count(), 0);
    t.on(|(_, cb)| assert!(!cb.is_checked()));
    user.click(cb, 1);
    t.on(|(_, cb)| assert!(cb.is_checked()));
    t.on(|(b, _)| b.enable(false));
    user.click(b, 1);
    assert_eq!(clicks.try_iter().count(), 0, "a click on a disabled button");
}

/// A press is over when its button is disabled, hidden or no longer on the screen: the
/// release does not click what the button stands for by then.
#[test]
fn a_press_ends_with_its_button() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| {
        let b = w.button(10, 10, 100, 34, "a");
        b.set_on_click(move || tx.send(()).unwrap());
        b
    });
    bring_up(&t);
    let user = User::new();
    let at = t.on(middle);
    let gone_and_back: [fn(&Control); 4] = [
        |b| {
            b.enable(false);
            b.enable(true);
        },
        |b| {
            b.show(false);
            b.show(true);
        },
        |b| b.window().hide(),
        |b| b.window().minimize(),
    ];
    for f in gone_and_back {
        user.move_to(at.0, at.1);
        user.button(true, 1);
        assert!(wait_for(TIMEOUT, || t.on(|b| b.window().is_pressed(b.id()))));
        t.on(move |b| f(b));
        std::thread::sleep(SHORT);
        t.on(|b| assert!(!b.window().is_pressed(b.id())));
        if t.on(|b| b.window().is_visible() && !b.window().is_minimized()) {
            user.button(false, 1);
        } else {
            // The release goes elsewhere, and so does a new press beside the button.
            user.button(false, 1);
            t.on(|b| b.window().show());
            bring_up(&t);
            user.move_to(at.0 + 150, at.1 + 100);
            user.button(true, 1);
            user.move_to(at.0, at.1);
            user.button(false, 1);
        }
        std::thread::sleep(SHORT);
        assert_eq!(clicks.try_iter().count(), 0);
    }
    user.click(at, 1);
    clicks.recv_timeout(TIMEOUT).expect("a whole click");
}

/// Another program may send made-up key presses and clicks: they answer nothing.
#[test]
fn made_up_input_is_ignored() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let t = start(Options { esc_closes: true, ..hidden(300, 200) }, move |w| {
        let b = w.button(10, 10, 100, 34, "a");
        b.set_on_click(move || tx.send(()).unwrap());
        b.set_default();
        b.focus();
        b
    });
    bring_up(&t);
    let user = User::new();
    let xid = t.ui.xid();
    let ((x, y), space, enter, escape) = (t.on(middle), user.key_of(SPACE), user.key_of(RETURN), user.key_of(ESCAPE));
    let send = |kind: u8, detail: u8| {
        // Key and button events have the same layout.
        let e = KeyPressEvent {
            response_type: kind,
            detail,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: user.root,
            event: xid,
            child: x11rb::NONE,
            root_x: x as i16,
            root_y: y as i16,
            event_x: 60,
            event_y: 27,
            state: KeyButMask::default(),
            same_screen: true,
        };
        user.conn.send_event(false, xid, EventMask::NO_EVENT, e).unwrap().check().unwrap();
    };
    for key in [space, enter, escape] {
        send(KEY_PRESS_EVENT, key);
        send(KEY_RELEASE_EVENT, key);
    }
    send(BUTTON_PRESS_EVENT, 1);
    send(BUTTON_RELEASE_EVENT, 1);
    // Nor do they complete a real one.
    user.move_to(x, y);
    user.button(true, 1);
    send(BUTTON_RELEASE_EVENT, 1);
    std::thread::sleep(SHORT);
    assert!(clicks.try_recv().is_err() && !t.ui.is_destroyed());
    user.button(false, 1);
    clicks.recv_timeout(TIMEOUT).expect("a real click");
}

#[test]
fn focus_ring_only_after_the_keyboard_was_used() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 120), |w| (w.button(10, 10, 100, 34, "a"), w.check_box(10, 60, 200, 24, "box")));
    t.on(|(a, _)| a.focus());
    bring_up(&t);
    t.on(|(a, _)| {
        a.window().picture();
        assert!(!a.0.drew_focus.get(), "a ring before any keyboard use");
    });
    User::new().key(TAB);
    t.on(|(a, cb)| {
        assert!(cb.has_focus());
        a.window().picture();
        assert!(cb.0.drew_focus.get() && !a.0.drew_focus.get(), "no ring after Tab");
    });
}

#[test]
fn text_is_selected_and_copied() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 300), |w| {
        let one = w.text_box(10, 10, 200, 24, false, false);
        let log = w.text_box(10, 50, 300, 100, true, true);
        one.set_text("größe eins");
        log.set_text("read only\nzweite Zeile");
        (one, log)
    });
    bring_up(&t);
    let user = User::new();
    // Tab selects all of a single line; typing replaces it.
    user.key(TAB);
    assert_eq!(t.on(|(one, _)| one.edit_view().2), 0.."größe eins".len());
    user.chord(CONTROL, 'c'.into());
    user.chord(SHIFT, 'a'.into());
    user.key('b'.into());
    assert_eq!(t.on(|(one, _)| one.text()), "Ab");
    user.chord(CONTROL, 'v'.into());
    assert!(wait_for(TIMEOUT, || t.on(|(one, _)| one.text() == "Abgröße eins")));
    // A read-only one can only be copied from: a double click takes a word.
    let word = t.on(|(_, log)| {
        let ((x, y), r) = (log.window().handle().position(), log.area());
        (x + r.left + 12, y + r.top + 8)
    });
    user.move_to(word.0, word.1);
    for _ in 0..2 {
        user.button(true, 1);
        user.button(false, 1);
    }
    std::thread::sleep(SHORT);
    assert_eq!(t.on(|(_, log)| log.edit_view().2), 0..4);
    user.key('x'.into());
    user.chord(CONTROL, 'v'.into());
    assert_eq!(t.on(|(_, log)| log.text()), "read only\nzweite Zeile");
    user.chord(CONTROL, 'c'.into());
    assert_eq!(
        t.on(|(_, log)| log.window().0.display.copied.borrow().values().cloned().collect::<BTreeSet<_>>()),
        ["read".to_string()].into()
    );
    user.chord(CONTROL, 'a'.into());
    assert_eq!(t.on(|(_, log)| log.edit_view().2), 0..22);
}

#[test]
fn scrolling() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 400), |w| {
        let text = w.text_box(10, 10, 300, 150, true, true);
        text.set_text(&(0..200).map(|i| format!("line {i}\n")).collect::<String>());
        let list = w.list_box(10, 180, 300, 200);
        (0..50).for_each(|i| list.add_line(&format!("row {i}")));
        (text, list)
    });
    bring_up(&t);
    let user = User::new();
    let y =
        |which: usize| t.on(move |(text, list)| if which == 0 { text.edit_view().1 .1 } else { list.list_view().1 });
    let (text, list) = t.on(|(text, list)| (middle(text), middle(list)));
    assert_eq!(y(0), 0);
    user.click(text, 5);
    let wheel = y(0);
    assert!(wheel > 0);
    user.click(text, 4);
    assert_eq!(y(0), 0);
    user.click(text, 1);
    user.key(PAGE_DOWN);
    assert!(y(0) > wheel);
    user.key(END);
    let end = y(0);
    assert!(end > 2000);
    // Its thumb, dragged from the end to the start.
    let (x, top, bottom) = t.on(|(text, _)| {
        let ((x, y), r) = (text.window().handle().position(), text.area());
        (x + r.right - 11, y + r.top, y + r.bottom)
    });
    user.move_to(x, bottom - 12);
    user.button(true, 1);
    user.move_to(x, (top + bottom) / 2);
    std::thread::sleep(SHORT);
    let half = y(0);
    assert!(half > end / 4 && half < end * 3 / 4, "{half} of {end}");
    user.move_to(x, top - 300);
    user.button(false, 1);
    std::thread::sleep(SHORT);
    assert_eq!(y(0), 0);

    let at_end = y(1);
    user.click(list, 4);
    assert!(y(1) < at_end);
    user.click(list, 1);
    let row = t.on(|(_, list)| list.selected()).expect("a click selects");
    user.key(DOWN);
    assert_eq!(t.on(|(_, list)| list.selected()), Some(row + 1));
    user.key(END);
    assert_eq!((t.on(|(_, list)| list.selected()), y(1)), (Some(49), at_end));
}

#[test]
fn button_look() {
    let Some(_s) = serial() else { return };
    let t =
        start(hidden(400, 200), |w| (w.clone(), w.button(10, 10, 300, 64, "Get help"), w.label(10, 100, 100, 20, "l")));
    t.on(|(w, b, label)| {
        assert_eq!(b.kind(), ButtonKind::Secondary);
        b.set_description("Your helper connects once.");
        b.set_shield(true);
        assert!(b.has_shield() && b.text() == "Get help", "the name is the title alone");
        label.set_kind(ButtonKind::Primary); // not a button: ignored
        label.set_glyph("x");
        assert!(label.kind() == ButtonKind::Secondary && label.0.glyph.borrow().is_empty());
        for kind in [ButtonKind::Primary, ButtonKind::Danger, ButtonKind::Choice, ButtonKind::Secondary] {
            b.set_kind(kind);
            b.0.paints.set(0);
            w.picture();
            assert!(b.0.paints.get() > 0, "{kind:?} never painted");
        }
    });
}

#[test]
fn tab_order() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 200), |w| {
        w.label(10, 0, 100, 20, "a label");
        for text in ["one", "hidden", "two", "disabled"] {
            let b = w.button(10, 20, 80, 30, text);
            b.show(text != "hidden");
            b.enable(text != "disabled");
        }
        w.check_box(10, 100, 200, 24, "box");
        w.clone()
    });
    assert_eq!(t.on(|w| w.tab_order()), ["one", "two", "box"]);
}

#[test]
fn text_sizes() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(400, 400), |w| {
        (w.clone(), w.label(10, 20, 200, 30, "short"), w.wrap_text_box(10, 60, 200, 100, true))
    });
    t.on(|(w, l, wrap)| {
        assert_eq!(l.rect(), (10, 20, 200, 30));
        let one = l.text_height();
        l.set_text(&"word ".repeat(60));
        assert!(one > 0 && l.text_height() >= 3 * one);
        assert!(l.text_width("WWWWWWWWWW") > l.text_width("iiiiiiiiii"));
        assert_eq!(l.text_width(""), 0);
        let body = l.text_width("Text");
        l.set_style(TextStyle::Title);
        assert!(l.text_width("Text") > body);
        l.set_font_face("Consolas", 10, false);
        assert_eq!(l.text_width("WWWW"), l.text_width("iiii"));
        let line = l.font().line;
        w.set_dpi(2 * w.0.dpi.get());
        assert!((l.font().line - 2 * line).abs() <= 2);
        l.set_font(0, false);
        assert!(std::ptr::eq(l.font(), w.font()));

        // It wraps instead of scrolling sideways, and stays at its place when it grows.
        wrap.flatten(false);
        wrap.set_text(&"word ".repeat(60));
        let (lines, (x, _), _) = wrap.edit_view();
        assert!(lines > 5 && x == 0);
        wrap.set_text(&"word ".repeat(120));
        assert!(wrap.edit_view().0 > lines);
    });
}

fn background_of(c: &Control) -> u32 {
    c.text_colors(&c.window().palette()).1
}

#[test]
fn a_control_on_a_card_is_drawn_on_its_colour() {
    let Some(_s) = serial() else { return };
    override_palette(Some(Palette::light()));
    let t = start(hidden(400, 300), |w| {
        let card = w.card(10, 10, 300, 100, CardKind::Accent);
        let label = |x, y| w.label(x, y, 100, 20, "l");
        (w.clone(), card, label(20, 20), label(20, 150), label(250, 20))
    });
    t.on(|(_, card, inside, outside, partly)| {
        let p = Palette::light();
        assert_eq!(background_of(inside), p.accent_surface);
        assert_eq!(background_of(outside), p.background);
        assert_eq!(background_of(partly), p.background);
        card.show(false);
        assert!(!card.is_visible());
        assert_eq!(background_of(inside), p.background);
        card.show(true);
        card.move_to(10, 140, 300, 100);
        assert_eq!(background_of(inside), p.background);
        assert_eq!(background_of(outside), p.accent_surface);
        outside.set_colors(rgb(1, 2, 3), rgb(4, 5, 6));
        assert_eq!(background_of(outside), rgb(4, 5, 6));
    });
}

#[test]
fn steps_spin_while_one_runs() {
    let Some(_s) = serial() else { return };
    let t = start(hidden(300, 200), |w| w.steps(10, 10, 250, &["one", "two", "three"]));
    t.on(|s| {
        assert!((0..3).all(|i| s.state(i) == StepState::Todo) && s.len() == 3);
        s.set(1, StepState::Running);
        assert_eq!((s.state(0), s.state(1), s.spinner()), (StepState::Todo, StepState::Running, (true, 0)));
        s.set(7, StepState::Done); // ignored
        assert_eq!(s.state(7), StepState::Todo);
    });
    std::thread::sleep(Duration::from_millis(400));
    t.on(|s| {
        assert!(s.spinner().1 > 0, "the spinner stands still");
        s.set(1, StepState::Done);
        s.set(2, StepState::Running);
        assert!(s.spinner().0);
        s.set(2, StepState::Failed);
        assert!(!s.spinner().0);
        assert_eq!((s.state(1), s.state(2)), (StepState::Done, StepState::Failed));
    });
}

// --- theme and pictures ---

#[test]
fn theme_changes_reach_the_window() {
    let Some(_s) = serial() else { return };
    testing::set_palette(Some(Palette::light()));
    let t = start(hidden(200, 100), |w| w.clone());
    let is_dark = || t.on(|w| w.palette().dark);
    assert!(!is_dark());
    testing::set_palette(Some(Palette::dark()));
    assert!(is_dark());
    testing::set_palette(Some(Palette::light()));
    assert!(!is_dark());
}

fn picture(w: &WindowHandle, name: &str) -> image::RgbaImage {
    let path = std::env::temp_dir().join(format!("winui-test-{}-{name}.png", std::process::id()));
    capture(w, &path).unwrap();
    let picture = image::open(&path).unwrap().into_rgba8();
    std::fs::remove_file(path).unwrap();
    picture
}

#[test]
fn capture_draws_the_whole_window() {
    let Some(_s) = serial() else { return };
    override_palette(Some(Palette::light()));
    let t = start(hidden(360, 200), |w| {
        w.card(10, 10, 340, 120, CardKind::Accent);
        w.button(24, 24, 120, 36, "OK");
        w.pill(200, 24, 120, 24, "Connected");
        w.clone()
    });
    let window_size = t.on(|w| w.client_size_px());
    let picture = picture(&t.ui, "all");
    assert_eq!((picture.width() as i32, picture.height() as i32), window_size);
    let seen: BTreeSet<u32> = picture.pixels().map(|p| rgb(p[0], p[1], p[2])).collect();
    let p = Palette::light();
    assert!(seen.contains(&p.accent_surface), "no card");
    assert!(seen.contains(&p.surface) && seen.contains(&p.success_bg), "no controls");
}

/// A black window (high contrast) with nothing on its lower half is a valid picture.
#[test]
fn capture_of_a_black_window() {
    let Some(_s) = serial() else { return };
    override_palette(Some(Palette::high_contrast(|_| 0)));
    let t = start(hidden(300, 200), |w| w.show());
    picture(&t.ui, "black");
}

/// What reaches the screen is what `capture` shows, however little was drawn anew.
#[test]
fn the_screen_shows_the_window() {
    let Some(_s) = serial() else { return };
    override_palette(Some(Palette::light()));
    let t = start(Options { popup: true, ..hidden(300, 200) }, |w| {
        w.move_to(50, 60);
        (w.button(10, 10, 100, 34, "OK"), w.label(10, 60, 200, 20, "before"), w.list_box(10, 90, 200, 80))
    });
    bring_up(&t);
    t.on(|(b, l, list)| {
        l.set_text("Größe");
        b.set_kind(ButtonKind::Primary);
        list.add_line("14:03  Connected");
    });
    std::thread::sleep(SHORT);
    let user = User::new();
    let on_screen = user.conn.get_image(ImageFormat::Z_PIXMAP, user.root, 50, 60, 300, 200, !0).unwrap();
    let on_screen = on_screen.reply().unwrap().data;
    let wanted = t.on(|(b, ..)| b.window().picture().pixels);
    let shown: Vec<u32> = on_screen.as_chunks::<4>().0.iter().map(|p| u32::from_le_bytes(*p) & 0xFF_FFFF).collect();
    assert!(shown == wanted);
}

/// The desktop session ends: every window is told, its loop returns, and nothing aborts.
#[test]
fn a_lost_x_server_closes_the_windows() {
    let Some(_s) = serial() else { return };
    let Some((mut server, display)) = xvfb(&[]) else { return };
    let own = std::env::var_os("DISPLAY").unwrap();
    std::env::set_var("DISPLAY", display);
    let (tx, ended) = mpsc::channel();
    let windows: Vec<_> = (0..2)
        .map(|i| {
            let tx = tx.clone();
            start(Options { hidden: i == 0, ..hidden(200, 100) }, move |w| {
                w.set_on_session_end(move || tx.send(i).unwrap());
                w.label(0, 0, 90, 20, "x")
            })
        })
        .collect();
    std::env::set_var("DISPLAY", own);
    // One has a dialog open.
    let handle = windows[1].ui.handle().clone();
    let (tx, answer) = mpsc::channel();
    windows[1].ui.handle().post(move |_| {
        tx.send(ask_yes_no(Some(&handle), "t", "text", DialogIcon::Info, false)).unwrap();
    });
    std::thread::sleep(SHORT);
    server.kill().unwrap();
    server.wait().unwrap();
    let mut told = [ended.recv_timeout(TIMEOUT).unwrap(), ended.recv_timeout(TIMEOUT).unwrap()];
    told.sort();
    assert_eq!(told, [0, 1]);
    assert_eq!(answer.recv_timeout(TIMEOUT), Ok(false));
    for w in &windows {
        assert!(wait_for(TIMEOUT, || w.ui.is_destroyed()));
    }
}

#[test]
fn no_display_is_an_error() {
    let Some(_s) = serial() else { return };
    let own = std::env::var_os("DISPLAY").unwrap();
    for bad in ["", ":4711", "nonsense"] {
        std::env::set_var("DISPLAY", bad);
        assert!(!has_display(), "{bad}");
        assert!(Window::start(hidden(100, 100), |_| Rc::new(())).is_err());
        // They fall back to the terminal.
        assert!(!ask_yes_no(None, "Title", "question", DialogIcon::Question, false));
    }
    std::env::set_var("DISPLAY", own);
    assert!(has_display());
}

/// On Windows a panic cannot leave a window procedure; here it must end the program as
/// well, or a dead window would stay on the screen while the session goes on.
#[test]
fn a_panic_in_a_window_ends_the_program() {
    const CHILD: &str = "NH_TEST_PANIC";
    if std::env::var_os(CHILD).is_some() {
        let (ui, _thread) = Window::start(hidden(100, 100), |_| Rc::new(())).unwrap();
        ui.post(|_| panic!("on purpose"));
        std::thread::sleep(TIMEOUT);
        return; // no signal
    }
    let Some(_s) = serial() else { return };
    let mut me = Command::new(std::env::current_exe().unwrap());
    me.args(["--exact", "x11::tests::a_panic_in_a_window_ends_the_program"]).env(CHILD, "1");
    let status = me.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(6), "{status}");
}

#[test]
fn no_font_is_an_error() {
    let Some(_s) = serial() else { return };
    assert!(has_font());
    testing::set_no_fonts(true);
    let made = Window::start(hidden(100, 100), |_| Rc::new(())).map(drop);
    let (screen, font) = (has_display(), has_font());
    testing::set_no_fonts(false);
    assert!(made.unwrap_err().to_string().contains("no font") && screen && !font);
}

// --- windows that open by themselves ---

/// A quiet window comes up without taking the keyboard from the program the user types in,
/// with a window manager and without one; a click gives it the keyboard.
#[test]
fn a_quiet_window_leaves_the_keyboard_alone() {
    let Some(_s) = serial() else { return };
    for managed in [false, true] {
        let desktop = managed.then(Managed::start);
        if matches!(desktop, Some(None)) {
            return;
        }
        for quiet in [true, false] {
            let other = OtherProgram::start();
            let (tx, clicks) = mpsc::channel();
            let o = Options { quiet, top_most: true, hidden: false, ..hidden(300, 200) };
            let t = start(o, move |w| {
                let b = w.button(10, 10, 100, 34, "a");
                b.set_on_click(move || tx.send(()).unwrap());
                b
            });
            assert!(wait_for(TIMEOUT, || t.on(|b| b.window().0.paints.get() > 0)));
            t.on(|b| b.window().flash());
            std::thread::sleep(3 * SHORT);
            assert_eq!(other.has_keyboard(), quiet, "managed: {managed}");
            if !quiet {
                continue;
            }
            other.0.key(TAB);
            other.0.key(SPACE);
            assert!(clicks.try_recv().is_err(), "typed for the other program");
            other.0.click(t.on(middle), 1);
            clicks.recv_timeout(TIMEOUT).expect("a click");
            assert!(wait_for(TIMEOUT, || t.on(|b| b.window().focus_is_here())), "managed: {managed}");
        }
    }
}

/// Even if the window manager gives it the keyboard, the Space bar clicks nothing in a
/// quiet window while the user is typing.
#[test]
fn typing_clicks_nothing_in_a_quiet_window() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let t = start(Options { quiet: true, ..hidden(300, 100) }, move |w| {
        for (x, text) in [(10, "a"), (120, "b")] {
            let tx = tx.clone();
            w.button(x, 10, 100, 34, text).set_on_click(move || tx.send(text).unwrap());
        }
    });
    bring_up(&t);
    let user = User::new();
    for key in [TAB, SPACE, DOWN, SPACE, SPACE] {
        user.key(key);
    }
    assert!(clicks.try_recv().is_err());
    std::thread::sleep(Duration::from_millis(1100));
    user.key(SPACE);
    assert_eq!(clicks.try_iter().collect::<Vec<_>>(), ["b"]);
}

// --- tray ---

/// A session bus of its own with a tray that notes what it is told.
struct Bus {
    server: Child,
    conn: zbus::Connection,
    items: Arc<Mutex<Vec<String>>>,
}

struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: &str) {
        lock(&self.0).push(service.into());
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
}

const WATCHER: &str = "org.kde.StatusNotifierWatcher";

impl Bus {
    async fn start() -> Option<Bus> {
        let (server, address) =
            start_server(Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address"]))?;
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
        let items = Arc::<Mutex<Vec<String>>>::default();
        let conn = zbus::connection::Builder::address(&*address).unwrap();
        let conn = conn.serve_at("/StatusNotifierWatcher", Watcher(items.clone())).unwrap().build().await.unwrap();
        Some(Bus { server, conn, items })
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", NO_BUS);
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

type Properties = HashMap<String, zbus::zvariant::OwnedValue>;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // the tests run one after another
async fn the_tray_icon_on_the_bus() {
    let Some(_s) = serial() else { return };
    let Some(bus) = Bus::start().await else {
        println!("skipped: this test needs dbus-daemon");
        return;
    };
    let (tx, ran) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| {
        let item = |text: &'static str| {
            let tx = tx.clone();
            MenuItem::new(text, move || tx.send(text).unwrap())
        };
        w.set_tray_menu(vec![item("show_it"), item("view").checked(true), item("end").disabled(true)]);
        w.clone()
    });
    let hosted =
        |want: bool| wait_for(TIMEOUT, || t.on(move |w| w.tray_hosted() == want && w.tray_chip().is_none() == want));
    // No tray yet: the button stands in for it.
    t.on(|w| {
        w.add_tray("tip").unwrap();
        assert!(w.tray_on() && !w.tray_hosted());
    });
    assert!(hosted(false), "no button");
    bus.conn.request_name(WATCHER).await.unwrap();
    assert!(hosted(true), "the tray that came was not noticed");
    let name = lock(&bus.items).pop().expect("not registered");

    let item = zbus::proxy::Builder::<zbus::Proxy>::new(&bus.conn).destination(&*name).unwrap();
    let item = item.path("/StatusNotifierItem").unwrap().interface("org.kde.StatusNotifierItem").unwrap();
    let item = item.cache_properties(zbus::proxy::CacheProperties::No).build().await.unwrap();
    assert_eq!(item.get_property::<String>("Title").await.unwrap(), "tip");
    let icon: Vec<(i32, i32, Vec<u8>)> = item.get_property("IconPixmap").await.unwrap();
    assert!(icon.iter().all(|i| i.2.len() as i32 == i.0 * i.1 * 4) && icon.len() > 3);
    t.on(|w| {
        w.set_tray_icon(TrayIcon::Idle);
        w.set_tray_tip("another");
    });
    let menu: zbus::zvariant::OwnedObjectPath = item.get_property("Menu").await.unwrap();
    let menu = zbus::Proxy::new(&bus.conn, name.clone(), menu, "com.canonical.dbusmenu").await.unwrap();
    let ids = || async {
        let (_, root): (u32, (i32, Properties, Vec<zbus::zvariant::OwnedValue>)) =
            menu.call("GetLayout", &(0, -1, Vec::<&str>::new())).await.unwrap();
        let of =
            |v: zbus::zvariant::OwnedValue| <(i32, Properties, Vec<zbus::zvariant::OwnedValue>)>::try_from(v).unwrap();
        root.2.into_iter().map(of).map(|i| (i.0, i.1)).collect::<Vec<_>>()
    };
    let items = ids().await;
    let has = |i: usize, name: &str| items[i].1.contains_key(name);
    assert_eq!(<&str>::try_from(&items[0].1["label"]).unwrap(), "show__it");
    assert_eq!(
        [has(0, "toggle-state"), has(1, "toggle-state"), has(0, "enabled"), has(2, "enabled")],
        [false, true, false, true]
    );
    let click = |id: i32| {
        let menu = &menu;
        async move { menu.call::<_, _, ()>("Event", &(id, "clicked", zbus::zvariant::Value::from(0), 0u32)).await.unwrap() }
    };
    // The disabled item and an unknown one do nothing.
    for id in [items[0].0, items[2].0, items[1].0, 0, -7, 9999] {
        click(id).await;
    }
    t.on(|w| {
        // The menu changes while it is open.
        w.set_tray_menu(vec![MenuItem::new("other", || panic!("not chosen"))]);
    });
    click(items[1].0).await;
    t.on(|_| ());
    assert_eq!(ran.try_iter().collect::<Vec<_>>(), ["show_it", "view", "view"]);
    assert_ne!(ids().await[0].0, items[0].0);
    assert_eq!(item.get_property::<String>("Title").await.unwrap(), "another");

    // The tray goes and comes back.
    bus.conn.release_name(WATCHER).await.unwrap();
    assert!(hosted(false));
    bus.conn.request_name(WATCHER).await.unwrap();
    assert!(hosted(true));
    assert_eq!(lock(&bus.items).pop().as_deref(), Some(&*name));
    t.on(|w| w.remove_tray());
    let there = async || {
        let dbus = zbus::fdo::DBusProxy::new(&bus.conn).await.unwrap();
        dbus.name_has_owner((&*name).try_into().unwrap()).await.unwrap()
    };
    let end = Instant::now() + TIMEOUT;
    while there().await {
        assert!(Instant::now() < end, "the icon was not removed");
        tokio::time::sleep(SHORT).await;
    }
}

/// Without a session bus there is the button; it opens the menu.
#[test]
fn the_button_that_stands_in_for_the_tray() {
    let Some(_s) = serial() else { return };
    let (tx, ran) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| {
        w.set_tray_menu(vec![
            MenuItem::new("one", || panic!("disabled")).disabled(true),
            MenuItem::new("two", move || tx.send(()).unwrap()),
        ]);
        assert!(w.add_tray("tip").is_err() && !w.tray_on() && !w.tray_hosted() && w.tray_tip() == "tip");
        assert!(w.add_tray("tip").is_err());
        w.clone()
    });
    let user = User::new();
    let chip = || t.on(|w| w.tray_chip().filter(|c| c.0.paints.get() > 0).map(|c| middle(&c.controls()[0])));
    assert!(wait_for(TIMEOUT, || chip().is_some()));
    let at = chip().unwrap();
    let open = || t.on(|w| w.0.display.menu.borrow().is_some());
    user.click(at, 1);
    assert!(wait_for(TIMEOUT, open));
    let items = t.on(|w| [0, 1].map(|i| w.0.display.menu.borrow().as_ref().unwrap().middle_of(i)));
    user.click(items[0], 1);
    assert!(open(), "a disabled item closed the menu");
    user.click(items[1], 1);
    ran.recv_timeout(TIMEOUT).unwrap();
    assert!(!open());
    // By keyboard, and closed by a click elsewhere.
    user.click(at, 1);
    user.key(DOWN);
    user.key(RETURN);
    ran.recv_timeout(TIMEOUT).unwrap();
    user.click(at, 1);
    assert!(wait_for(TIMEOUT, open));
    user.click((5, 5), 1);
    assert!(!open() && ran.try_recv().is_err());
    // The user can put it elsewhere, without opening the menu.
    user.move_to(at.0, at.1);
    user.button(true, 1);
    user.move_to(at.0 - 60, at.1 - 90);
    user.move_to(at.0 - 200, at.1 - 100);
    user.button(false, 1);
    std::thread::sleep(SHORT);
    assert_eq!(chip().unwrap(), (at.0 - 200, at.1 - 100));
    assert!(!open());
    t.on(|w| w.remove_tray());
    assert!(chip().is_none());
}

/// The window manager may move its frame after it has put the window into it, without
/// telling: the window knows its place all the same.
#[test]
fn places_under_a_window_manager() {
    let Some(_s) = serial() else { return };
    let Some(_desktop) = Managed::start() else { return };
    // Where the server says it is, and where it believes to be.
    let places = |w: &Window| {
        let d = &w.0.display;
        let at = d.conn.translate_coordinates(w.xid(), d.root, 0, 0).unwrap().reply().unwrap();
        ((i32::from(at.dst_x), i32::from(at.dst_y)), w.handle().position())
    };
    let window = |w: &Window| {
        assert!(w.add_tray("tip").is_err());
        w.clone()
    };
    let all: Vec<_> = (0..12).map(|_| start(hidden(300, 200), window)).collect();
    for t in all {
        let shown = || t.on(|w| w.tray_chip().is_some_and(|c| c.0.paints.get() > 0));
        assert!(wait_for(TIMEOUT, shown));
        std::thread::sleep(2 * SHORT);
        let (is, believed) = t.on(move |w| places(&w.tray_chip().unwrap()));
        assert_eq!(is, believed);
        assert!(is.0 > 800 && is.1 > 600, "not at the bottom right: {is:?}");
    }
    // Whatever it believes, a click tells.
    let t = start(Options { popup: true, ..hidden(300, 200) }, |w| w.button(10, 10, 100, 34, "a"));
    bring_up(&t);
    std::thread::sleep(2 * SHORT);
    let at = t.on(middle);
    t.on(|b| b.window().lose_place());
    User::new().click(at, 1);
    let (is, believed) = t.on(move |b| places(b.window()));
    assert_eq!(is, believed);
}

// --- dialogs ---

/// Runs a dialog on a thread of its own, with `opened` called on it before its loop
/// starts, and returns its result.
fn run_dialog(
    owner: Option<&WindowHandle>,
    spec: DialogSpec,
    opened: impl Fn(&Rc<DialogWindow>, PressDialog) + Send + Sync + 'static,
) -> i32 {
    run_with_dialog(
        {
            let owner = owner.cloned();
            move || dialog(owner.as_ref(), spec)
        },
        opened,
    )
}

fn run_with_dialog<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
    opened: impl Fn(&Rc<DialogWindow>, PressDialog) + Send + Sync + 'static,
) -> R {
    *lock(&DIALOG_OPENED) = Some(Arc::new(opened));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(f()));
    let r = rx.recv_timeout(TIMEOUT).expect("the dialog did not close");
    *lock(&DIALOG_OPENED) = None;
    r
}

fn two_buttons() -> DialogSpec {
    DialogSpec {
        title: "t".into(),
        heading: "Heading".into(),
        text: "Some text".into(),
        icon: DialogIcon::Warning,
        buttons: vec![
            DialogButton::new("No", ButtonKind::Secondary, 10),
            DialogButton::new("Yes", ButtonKind::Primary, 20),
        ],
        cancel_result: 99,
        ..DialogSpec::default()
    }
}

#[test]
fn dialog_results() {
    let Some(_s) = serial() else { return };
    assert_eq!(run_dialog(None, two_buttons(), |_, press| press.press(20)), 20);
    assert_eq!(run_dialog(None, two_buttons(), |d, _| d.buttons.borrow()[0].click()), 10);
    // Esc and the close box.
    assert_eq!(run_dialog(None, two_buttons(), |d, _| d.w.handle().post(|w| w.key(pressed(Code::Escape)))), 99);
    assert_eq!(run_dialog(None, two_buttons(), |d, _| d.w.handle().post(Window::close_requested)), 99);
    // What it asks about is gone, now or already.
    for already in [false, true] {
        let close = CancellationToken::new();
        if already {
            close.cancel();
        }
        let spec = DialogSpec { close: Some(close.clone()), ..two_buttons() };
        assert_eq!(run_dialog(None, spec, move |_, _| close.cancel()), 99);
    }
}

#[test]
fn enter_answers_no_dialog() {
    let Some(_s) = serial() else { return };
    let result = run_dialog(None, two_buttons(), |d, press| {
        d.buttons.borrow()[1].focus();
        d.w.handle().post(move |w| {
            w.key(pressed(Code::Enter));
            w.set_focus(None);
            w.key(pressed(Code::Enter));
            press.press(77);
        });
    });
    assert_eq!(result, 77);
}

/// In a quiet dialog only the button that does what closing it does works from the start,
/// and it has the focus.
#[test]
fn a_quiet_dialog_waits() {
    let Some(_s) = serial() else { return };
    let started = Instant::now();
    let spec = DialogSpec { quiet: true, cancel_result: 10, ..two_buttons() };
    let result = run_dialog(None, spec, |d, _| {
        let [no, yes] = &d.buttons.borrow()[..] else { panic!() };
        assert!(no.has_focus() && no.is_enabled() && !yes.is_enabled());
        yes.click(); // ignored
        let yes = yes.clone();
        let w = d.w.clone();
        d.w.set_timer(d.w.new_timer_id(), SHORT / 10, move || {
            if yes.is_enabled() && !w.is_destroyed() {
                yes.click();
            }
        });
    });
    assert_eq!(result, 20);
    assert!(started.elapsed() >= crate::dialog::QUIET_DELAY);
    assert_eq!(run_dialog(None, two_buttons(), |d, _| d.buttons.borrow()[1].click()), 20);
}

/// While a dialog is open, its owner takes no input and cannot be closed.
#[test]
fn a_dialog_disables_its_owner() {
    let Some(_s) = serial() else { return };
    let (tx, clicks) = mpsc::channel();
    let owner = start(hidden(300, 200), move |w| {
        w.move_centre();
        let b = w.button(10, 10, 100, 34, "a");
        b.set_on_click(move || tx.send(()).unwrap());
        b.set_default();
    });
    let handle = owner.ui.handle().clone();
    let (tx, seen) = mpsc::channel();
    let result = run_dialog(Some(&owner.ui), two_buttons(), move |d, press| {
        let (o, r) = (handle.place().0, d.w.handle().place().0);
        let off = ((o.left + o.right - r.left - r.right) / 2, (o.top + o.bottom - r.top - r.bottom) / 2);
        let blocked = handle.blocked_by().is_some();
        handle
            .call(|w| {
                w.key(pressed(Code::Enter));
                w.close_requested();
            })
            .unwrap();
        tx.send((blocked, off)).unwrap();
        press.press(10);
    });
    let (during, (dx, dy)) = seen.recv().unwrap();
    assert!(result == 10 && during && owner.ui.blocked_by().is_none());
    assert!(dx.abs() <= 2 && dy.abs() <= 2, "not centred: {dx}, {dy}");
    assert!(clicks.try_recv().is_err() && !owner.ui.is_destroyed());
    owner.ui.handle().call(|w| w.key(pressed(Code::Enter))).unwrap();
    clicks.recv_timeout(TIMEOUT).unwrap();
}

/// A dialog opened from its owner's own callback runs nested on the owner's thread;
/// destroying the owner (or the window whose callback it is) meanwhile must still end that
/// window's loop. Closures posted to it run while the dialog is open.
#[test]
fn a_nested_dialog_ends_with_its_window() {
    let Some(_s) = serial() else { return };
    for owned in [true, false] {
        let (tx, opened) = mpsc::channel();
        *lock(&DIALOG_OPENED) = Some(Arc::new(move |_, _| tx.send(()).unwrap()));
        let window = start(hidden(300, 200), |w| w.clone());
        window.ui.post(move |w| {
            let owner = owned.then(|| w.handle());
            assert!(!ask_yes_no(owner, "t", "text", DialogIcon::Info, false));
        });
        opened.recv_timeout(TIMEOUT).unwrap();
        window.on(|w| w.set_title("still alive"));
        window.ui.destroy();
        // Test::drop checks that the loop returned.
    }
}

#[test]
fn dialog_layout() {
    let Some(_s) = serial() else { return };
    // (problems, scrolls, width, height px, limit px, text above buttons)
    let layout = |spec| {
        let (tx, rx) = mpsc::channel();
        run_dialog(None, spec, move |d, press| {
            let (place, work) = d.w.handle().place();
            let bottom = d.text.borrow().as_ref().map_or(0, |t| t.rect().1 + t.rect().3);
            let above = bottom < d.buttons.borrow()[0].rect().1;
            let (width, height) = (d.w.client_size().0, size(&place).1);
            tx.send((overlaps(&d.w), d.scrolls.get(), width, height, size(&work.unwrap()).1 * 70 / 100, above))
                .unwrap();
            press.press(1);
        });
        rx.recv().unwrap()
    };
    let (problems, scrolls, width, _, _, above) = layout(two_buttons());
    assert!(problems.is_empty() && !scrolls && width == DIALOG_WIDTH && above, "{problems:?} {width}");

    // Too much text scrolls instead of making the dialog leave the screen.
    for dpi in [96, 192] {
        testing::set_dpi(dpi);
        let (problems, scrolls, _, height, limit, _) =
            layout(DialogSpec { text: "Wort Satz lang. ".repeat(312), ..two_buttons() });
        assert!(problems.is_empty() && scrolls && height <= limit, "{dpi}: {problems:?} {height} > {limit}");
    }
    testing::set_dpi(0);

    // Buttons that need more room make the dialog wider.
    let buttons = ["Abbrechen", "Beenden und dauerhaften Zugang ausschalten", "Sitzung beenden"];
    let buttons = buttons.map(|b| DialogButton::new(b, ButtonKind::Secondary, 1)).into();
    let (problems, _, width, ..) = layout(DialogSpec { text: String::new(), buttons, ..two_buttons() });
    assert!(problems.is_empty() && width > DIALOG_WIDTH, "{problems:?} {width}");
}

#[test]
fn messages_and_questions() {
    let Some(_s) = serial() else { return };
    // Closes with Esc and returns what the dialog was made of.
    fn shown<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> (R, DialogSpec) {
        let (tx, rx) = mpsc::channel();
        let r = run_with_dialog(f, move |d, _| {
            tx.send(d.spec.clone()).unwrap();
            d.w.handle().post(|w| w.key(pressed(Code::Escape)));
        });
        (r, rx.recv().unwrap())
    }
    for (lang, no, yes) in [("de", "Nein", "Ja"), ("en", "No", "Yes")] {
        set_language(lang);
        let (answer, s) = shown(|| ask_yes_no(None, "Title", "Body", DialogIcon::Warning, false));
        assert!(!answer && s.cancel_result == IDNO);
        let buttons =
            [DialogButton::new(no, ButtonKind::Secondary, IDNO), DialogButton::new(yes, ButtonKind::Primary, IDYES)];
        assert_eq!(s.buttons, buttons);
        assert_eq!((&*s.title, &*s.text, s.icon, s.top_most), ("Title", "Body", DialogIcon::Warning, false));
    }
    let yes = || ask_yes_no(None, "Title", "Body", DialogIcon::Question, false);
    assert!(run_with_dialog(yes, |_, press| press.press(IDYES)));
    let ((), s) = shown(|| message(None, "Title", "Body", DialogIcon::Error, true));
    assert_eq!(s.buttons, [DialogButton::new("OK", ButtonKind::Primary, IDOK)]);
    assert!(s.icon == DialogIcon::Error && s.top_most);
}

#[test]
fn dialog_hooks() {
    let Some(_s) = serial() else { return };
    let (tx, rx) = mpsc::channel();
    testing::set_dialog_test_hook(Some(Arc::new(move |spec, press| {
        tx.send(spec.heading).unwrap();
        press.press(20);
    })));
    assert_eq!(dialog(None, two_buttons()), 20);
    assert_eq!(rx.recv().unwrap(), "Heading");
    testing::set_dialog_test_hook(None);
    testing::set_dialog_shot_hook(Some(Arc::new(|w, press| {
        assert!(w.xid() != 0);
        press.press(5);
    })));
    assert_eq!(run_dialog(None, two_buttons(), |_, _| {}), 5);
}

// --- questions ---

struct Info {
    name: &'static str,
    answered: Arc<Mutex<Vec<bool>>>,
}

fn info(name: &'static str) -> Info {
    Info { name, answered: Arc::default() }
}

struct AskWindow {
    prompt: Control,
    allow: Control,
    deny: Control,
    changed: Cell<u32>,
    asker: Asker<Info>,
}

fn ask_window() -> (Test<AskWindow>, AskerHandle<Info>) {
    let t = start(hidden(300, 200), |w| {
        let prompt = w.label(10, 10, 200, 20, "");
        prompt.show(false);
        let (deny, allow) = (w.button(110, 40, 80, 30, "Deny"), w.button(10, 40, 80, 30, "Allow"));
        let list = w.list_box(10, 80, 200, 60);
        let asker = Asker::new(w, &allow, &deny, Some(&list));
        AskWindow { prompt, allow, deny, changed: Cell::new(0), asker }
    });
    let handle = t.on_rc(|s| {
        let me = || s.clone();
        let (show, hide, changed) = (me(), me(), me());
        s.asker.set_hooks(AskerHooks {
            show: Box::new(move |i| {
                show.prompt.set_text(i.name);
                show.prompt.show(true);
            }),
            hide: Box::new(move |_| hide.prompt.show(false)),
            on_answer: Box::new(|i, yes| lock(&i.answered).push(yes)),
            changed: Box::new(move || changed.changed.set(changed.changed.get() + 1)),
        });
        s.asker.handle().clone()
    });
    (t, handle)
}

fn ask(h: &AskerHandle<Info>, info: Info, delay: Duration) -> tokio::task::JoinHandle<bool> {
    let h = h.clone();
    tokio::spawn(async move { h.ask(info, delay).await })
}

async fn wait_open(t: &Test<AskWindow>, name: &str) {
    for _ in 0..1000 {
        if t.on(|s| s.asker.current().map(|q| q.name)) == Some(name) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("question {name} not open");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)] // the tests run one after another
async fn questions_are_answered_by_the_buttons() {
    let Some(_s) = serial() else { return };
    assert_eq!(ALLOW_DELAY, Duration::from_secs(1));
    let (t, asker) = ask_window();
    for yes in [true, false] {
        let q = info("q");
        let answered = q.answered.clone();
        let answer = ask(&asker, q, Duration::ZERO);
        wait_open(&t, "q").await;
        t.on(move |s| {
            assert!(s.prompt.is_visible() && s.allow.is_visible() && s.deny.is_visible() && s.allow.is_enabled());
            assert!(!s.allow.is_default() && !s.deny.is_default());
            if yes { &s.allow } else { &s.deny }.click();
        });
        assert_eq!(answer.await.unwrap(), yes);
        assert_eq!(*lock(&answered), [yes]);
        t.on(|s| {
            assert!(!s.prompt.is_visible() && !s.allow.is_visible() && !s.deny.is_visible());
            assert_eq!(s.changed.take(), 2);
        });
    }
}

/// Allow stays disabled for the delay; giving up closes the question; a new question denies
/// the open one; cancel denies it; so does the end of the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn question_delay_and_ends() {
    let Some(_s) = serial() else { return };
    let (t, asker) = ask_window();
    let one = ask(&asker, info("one"), Duration::from_secs(3600));
    wait_open(&t, "one").await;
    t.on(|s| {
        assert!(!s.allow.is_enabled());
        s.allow.click(); // ignored
        assert!(s.asker.current().is_some());
    });
    one.abort();
    assert!(one.await.unwrap_err().is_cancelled());
    let closed = || t.on(|s| s.asker.current().is_none() && !s.allow.is_visible());
    assert!(wait_for(TIMEOUT, closed));

    // Only this question's delay enables Allow.
    let opened = Instant::now();
    let short = ask(&asker, info("short"), Duration::from_millis(300));
    wait_open(&t, "short").await;
    let long = ask(&asker, info("long"), Duration::from_secs(3600));
    assert!(!short.await.unwrap(), "a replaced question was allowed");
    wait_open(&t, "long").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!t.on(|s| s.allow.is_enabled()));
    t.on(|s| s.asker.cancel());
    assert!(!long.await.unwrap());
    let delayed = ask(&asker, info("delayed"), Duration::from_millis(300));
    wait_open(&t, "delayed").await;
    let start = Instant::now();
    assert!(wait_for(TIMEOUT, || t.on(|s| s.allow.is_enabled())));
    assert!(start.elapsed() > SHORT && opened.elapsed() > Duration::from_millis(800));
    t.on(|s| s.asker.answer(true));
    assert!(delayed.await.unwrap());

    // On the window's thread.
    let answer = t.on(|s| s.asker.open(info("local"), Duration::ZERO));
    t.on(|s| s.allow.click());
    assert!(answer.wait().await);
    drop(t.on(|s| s.asker.open(info("dropped"), Duration::ZERO)));
    assert!(wait_for(TIMEOUT, || t.on(|s| s.asker.current().is_none())));

    let last = ask(&asker, info("last"), Duration::ZERO);
    wait_open(&t, "last").await;
    t.ui.destroy();
    assert!(!last.await.unwrap());
    assert!(!asker.ask(info("too late"), Duration::ZERO).await);
}

/// Neither a mouse press made for the question before nor what is typed for another
/// program allows a question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::await_holding_lock)]
async fn a_question_is_not_answered_by_accident() {
    let Some(_s) = serial() else { return };
    let (t, asker) = ask_window();
    bring_up(&t);
    let user = User::new();
    let one = ask(&asker, info("one"), Duration::ZERO);
    wait_open(&t, "one").await;
    let at = t.on(|s| middle(&s.allow));
    user.move_to(at.0, at.1);
    user.button(true, 1);
    assert!(wait_for(TIMEOUT, || t.on(|s| s.allow.window().is_pressed(s.allow.id()))));
    let two = ask(&asker, info("two"), Duration::from_millis(200));
    assert!(!one.await.unwrap());
    wait_open(&t, "two").await;
    assert!(wait_for(TIMEOUT, || t.on(|s| s.allow.is_enabled())));
    user.button(false, 1);
    std::thread::sleep(SHORT);
    assert!(t.on(|s| s.asker.current().is_some()), "answered by the press made for the first question");

    // From the list over Deny to Allow.
    user.key(TAB);
    user.key(TAB);
    user.key(SPACE);
    assert!(t.on(|s| s.allow.has_focus() && s.asker.current().is_some()));
    std::thread::sleep(Duration::from_millis(1100));
    user.key(SPACE);
    assert!(two.await.unwrap());
}
