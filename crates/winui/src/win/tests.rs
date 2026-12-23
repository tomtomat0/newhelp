//! The windows' behaviour, on real (mostly hidden) windows.

use super::control::Control;
use super::sys::{from_wide, rect, size, size_of, wide, WindowDc};
use super::system::{app_icon, override_palette, AppIcon};
use super::tray::{menu_id, Menu};
use super::window::{allow_taskbar_created, window_rect, work_area_of, WM_TRAY};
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
use std::collections::BTreeSet;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetBkColor, GetObjectW, RedrawWindow, LOGFONTW, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB};
use windows_sys::Win32::UI::Shell::NIF_ICON;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Replaces every monitor's work area.
pub(crate) static WORK_AREA: Mutex<Option<RECT>> = Mutex::new(None);
type Opened = Arc<dyn Fn(&Rc<DialogWindow>, PressDialog) + Send + Sync>;
/// Called on a dialog's thread when it has opened, before its loop starts; also keeps
/// dialogs hidden.
pub(crate) static DIALOG_OPENED: Mutex<Option<Opened>> = Mutex::new(None);

const TIMEOUT: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(100);

/// Lets one test run at a time (they change process-wide overrides and the focus) and
/// puts the overrides back.
struct Serial(#[allow(dead_code)] MutexGuard<'static, ()>);

fn serial() -> Serial {
    static LOCK: Mutex<()> = Mutex::new(());
    Serial(lock(&LOCK))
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

    fn hwnd(&self) -> HWND {
        self.ui.hwnd()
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

fn post(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) {
    unsafe { PostMessageW(hwnd, m, wp, lp) };
}

/// Shutting down asks first; only once it is decided the program is told.
#[test]
fn end_of_the_windows_session() {
    let _serial = serial();
    let t = start(hidden(100, 100), |w| {
        let ends = Rc::new(Cell::new(0));
        let n = ends.clone();
        w.set_on_session_end(move || n.set(n.get() + 1));
        ends
    });
    let asked = unsafe { SendMessageW(t.hwnd(), WM_QUERYENDSESSION, 0, 0) };
    send(t.hwnd(), WM_ENDSESSION, 0, 0);
    assert_eq!((asked, t.on(|ends| ends.get())), (1, 0));
    send(t.hwnd(), WM_ENDSESSION, 1, 0);
    assert_eq!(t.on(|ends| ends.get()), 1);
}

/// Presses a key in `hwnd` through its message loop.
fn key(hwnd: isize, vk: u16) {
    post(hwnd as HWND, WM_KEYDOWN, vk.into(), 0);
    post(hwnd as HWND, WM_KEYUP, vk.into(), 0xC000_0000);
    std::thread::sleep(SHORT);
}

fn send(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) {
    unsafe { SendMessageW(hwnd, m, wp, lp) };
}

/// Shows the window off-screen and makes everything on it paint at once.
fn paint_now(w: &Window) {
    w.move_to(-4000, -4000);
    w.show();
    redraw_now(w);
}

fn redraw_now(w: &Window) {
    let flags = RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN | RDW_ERASE;
    unsafe { RedrawWindow(w.hwnd(), std::ptr::null(), std::ptr::null_mut(), flags) };
}

fn button_type(c: &Control) -> i32 {
    (c.style() & 0xF) as i32
}

/// Whether Wine runs the tests: it lacks a notification area, does not draw child windows
/// with PrintWindow, never hides the focus cues and keeps the row heights of an
/// owner-drawn list.
fn on_wine() -> bool {
    super::sys::find("ntdll.dll", c"wine_get_version").is_some()
}

// --- windows, posting, state ---

#[test]
fn posted_closures_run_in_order_on_the_window_thread() {
    let _s = serial();
    let t = start(hidden(300, 200), |_| (unsafe { GetCurrentThreadId() }, RefCell::new(Vec::new())));
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let ui = t.ui.clone();
            std::thread::spawn(move || (0..50).for_each(|i| ui.post(move |s| s.1.borrow_mut().push((n, i)))))
        })
        .collect();
    threads.into_iter().for_each(|t| t.join().unwrap());
    t.on(|s| {
        assert_eq!(unsafe { GetCurrentThreadId() }, s.0);
        let ran = s.1.borrow();
        for n in 0..4 {
            let of_n: Vec<i32> = ran.iter().filter(|r| r.0 == n).map(|r| r.1).collect();
            assert_eq!(of_n, (0..50).collect::<Vec<_>>());
        }
    });
}

#[test]
fn nothing_runs_after_destroy() {
    let _s = serial();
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
    let _s = serial();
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
    let _s = serial();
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
    let _s = serial();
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
    let _s = serial();
    // Without a callback, closing destroys the window.
    let t = start(hidden(300, 200), |_| ());
    post(t.hwnd(), WM_CLOSE, 0, 0);
    assert!(wait_for(TIMEOUT, || t.ui.is_destroyed()));

    // Esc closes only with esc_closes, and then calls the callback.
    for esc_closes in [false, true] {
        let (tx, rx) = mpsc::channel();
        let t = start(Options { esc_closes, ..hidden(300, 200) }, move |w| {
            w.set_on_close(move || tx.send(()).unwrap());
        });
        key(t.hwnd() as isize, VK_ESCAPE);
        assert_eq!(rx.try_recv().is_ok(), esc_closes);
        assert!(!t.ui.is_destroyed());
    }
}

#[test]
fn timers_and_tokens() {
    let _s = serial();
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
    let _s = serial();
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
        w.send(WM_TRAY, 1, WM_LBUTTONUP as LPARAM); // a click on the tray icon
        assert!(!w.is_minimized());
        w.hide();
        assert!(!w.is_visible() && !w.is_destroyed());
    });
}

// --- layout ---

#[test]
fn layout_follows_the_dpi() {
    let _s = serial();
    *lock(&WORK_AREA) = Some(rect(0, 0, 4000, 3000));
    let t = start(hidden(300, 200), |w| {
        let resized = Rc::new(Cell::new((0, 0)));
        let r = resized.clone();
        w.set_on_resize(move |cx, cy| r.set((cx, cy)));
        (w.clone(), w.button(10, 20, 100, 30, "x"), resized)
    });
    t.on(|(w, b, resized)| {
        let dpi = w.0.dpi.get();
        let px = |r: (i32, i32, i32, i32), dpi| (scale(r.0, dpi), scale(r.1, dpi), scale(r.2, dpi), scale(r.3, dpi));
        assert_eq!(b.rect_px(), px((10, 20, 100, 30), dpi));
        assert_eq!(w.client_size(), (300, 200));
        w.set_dpi(dpi * 2, None);
        assert_eq!(b.rect_px(), px((10, 20, 100, 30), dpi * 2));
        assert_eq!(w.client_size_px(), (scale(300, dpi * 2), scale(200, dpi * 2)));
        assert_eq!(resized.get(), (300, 200));
        // A moved control keeps its new place through the next change.
        b.move_to(40, 50, 60, 20);
        w.set_dpi(dpi, None);
        assert_eq!(b.rect_px(), px((40, 50, 60, 20), dpi));
        w.set_client_size(420, 150);
        assert_eq!(w.client_size(), (420, 150));
    });
}

#[test]
fn dpi_override() {
    let _s = serial();
    testing::set_dpi(192);
    let t = start(hidden(200, 100), |w| w.clone());
    assert_eq!(t.on(|w| (w.px(10), w.px(-1), w.border())), (20, -2, 2));
}

/// A window taller than the work area (high scaling on a small screen) is shrunk and moved
/// inside it, also after a DPI change.
#[test]
fn window_fits_the_work_area() {
    let _s = serial();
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
            let r = window_rect(w.hwnd());
            assert!(r.left >= small.left && r.top >= small.top && r.right <= small.right && r.bottom <= small.bottom);
            assert!(w.client_size().1 < 546);
        };
        check();
        w.set_dpi(w.0.dpi.get() * 2, None);
        check();
        assert_eq!(resized.get(), w.client_size());
    });
}

#[test]
fn popup_and_places() {
    let _s = serial();
    *lock(&WORK_AREA) = Some(rect(0, 40, 1600, 900));
    let o = Options { popup: true, top_most: true, ..hidden(600, 44) };
    let t = start(o, |w| w.clone());
    t.on(|w| {
        let style = unsafe { GetWindowLongPtrW(w.hwnd(), GWL_STYLE) } as u32;
        let ex = unsafe { GetWindowLongPtrW(w.hwnd(), GWL_EXSTYLE) } as u32;
        assert!(style & WS_CAPTION != WS_CAPTION && style & WS_SYSMENU == 0);
        assert_eq!(ex & (WS_EX_TOOLWINDOW | WS_EX_TOPMOST), WS_EX_TOOLWINDOW | WS_EX_TOPMOST);
        w.move_top_centre();
        let r = window_rect(w.hwnd());
        assert!(r.top == 40 && ((r.left + r.right) / 2 - 800).abs() <= 1);
        w.move_centre();
        let r = window_rect(w.hwnd());
        assert!(((r.top + r.bottom) / 2 - 470).abs() <= 1 && ((r.left + r.right) / 2 - 800).abs() <= 1);
        w.move_to(-7, 60);
        assert_eq!(w.handle().position(), (-7, 60));
    });
}

#[test]
fn overlaps_are_found() {
    let _s = serial();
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
    let _s = serial();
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
    let _s = serial();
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
        assert!(list.send(LB_GETTOPINDEX, 0, 0) > 450, "not scrolled to the end");
        assert_ne!(list.style() & LBS_OWNERDRAWVARIABLE as u32, 0);
        assert_eq!(list.style() & WS_HSCROLL, 0);
    });
}

#[test]
fn list_rows() {
    let _s = serial();
    let t = start(hidden(320, 300), |w| (w.clone(), w.list_box(10, 10, 250, 200)));
    t.on(|(w, list)| {
        list.add_line("02:44  short");
        list.add_line(&format!("02:45  {}", "a long line that has to wrap ".repeat(6)));
        let height = |i| list.send(LB_GETITEMHEIGHT, i, 0) as i32;
        let (short, long) = (height(0), height(1));
        assert_eq!(short, w.px(28));
        assert!(long >= 3 * short, "{long}");
        list.move_to(10, 10, 150, 200);
        assert!(height(1) > long || on_wine());
        // Rows with different times start their text at the same x.
        let stamp = |line| list.row_layout(line).stamp_width;
        assert_eq!(stamp("14:03  Geprüft"), stamp("11:11  Geändert"));
        assert_eq!(stamp("01:11:11  Geändert"), stamp("22:22:22  Geändert"));
        assert_eq!(stamp("no time"), 0);
        paint_now(w);
    });
}

#[test]
fn clicks() {
    let _s = serial();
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
        cb.send(BM_CLICK, 0, 0);
        assert!(!cb.is_checked());
        cb.set_checked(true); // no callback for a change made by the program
        assert!(cb.is_checked());
        assert_eq!(log.take(), ["on", "off"]);
    });
}

#[test]
fn a_hidden_or_disabled_control_gives_up_the_focus() {
    let _s = serial();
    let t = start(hidden(300, 200), |w| (w.clone(), w.button(0, 0, 90, 30, "a"), w.button(100, 0, 90, 30, "b")));
    t.on(|(w, a, b)| {
        paint_now(w);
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
/// clicks the focused one; buttons stay owner-drawn whatever the dialog manager does.
#[test]
fn keyboard() {
    let _s = serial();
    let (tx, clicks) = mpsc::channel();
    let t = start(hidden(300, 100), move |w| {
        let button = |x, text: &'static str| {
            let (b, tx) = (w.button(x, 10, 100, 34, text), tx.clone());
            b.set_on_click(move || tx.send(text).unwrap());
            b
        };
        (w.clone(), button(10, "a"), button(120, "b"))
    });
    let (a, b) = t.on(|(w, a, b)| {
        paint_now(w);
        a.focus();
        (a.hwnd() as isize, b.hwnd() as isize)
    });
    let expect = |want: &[&str]| assert_eq!(clicks.try_iter().collect::<Vec<_>>(), want);
    key(a, VK_RETURN);
    key(t.hwnd() as isize, VK_RETURN);
    expect(&[]);
    key(a, VK_SPACE);
    expect(&["a"]);

    t.on(|(w, a, b)| {
        assert!(!a.is_default() && !b.is_default() && !w.has_default());
        a.set_default();
        b.set_default();
        assert!(!a.is_default() && b.is_default());
        a.enable(false); // moves the focus off the buttons
        a.enable(true);
    });
    key(t.hwnd() as isize, VK_RETURN);
    expect(&["b"]);
    // With a default button, Enter clicks the focused one instead.
    t.on(|(_, a, b)| {
        a.set_default();
        a.focus();
        assert!(!b.has_focus());
    });
    key(a, VK_TAB);
    t.on(|(_, a, b)| {
        assert!(b.has_focus(), "Tab did not move on");
        assert_eq!((button_type(a), button_type(b)), (BS_OWNERDRAW, BS_OWNERDRAW));
    });
    key(b, VK_RETURN);
    expect(&["b"]);
    t.on(|(w, _, _)| w.clear_default());
    key(b, VK_RETURN);
    expect(&[]);
}

#[test]
fn focus_ring_only_after_the_keyboard_was_used() {
    let _s = serial();
    let t =
        start(hidden(300, 120), |w| (w.clone(), w.button(10, 10, 100, 34, "a"), w.check_box(10, 60, 200, 24, "box")));
    let a = t.on(|(w, a, _)| {
        paint_now(w);
        a.focus();
        redraw_now(w);
        assert!(!a.0.drew_focus.get() || on_wine(), "a ring before any keyboard use");
        a.hwnd() as isize
    });
    key(a, VK_TAB);
    t.on(|(w, _, cb)| {
        assert!(cb.has_focus());
        redraw_now(w);
        assert!(cb.0.drew_focus.get() || on_wine(), "no ring after Tab");
    });
}

#[test]
fn button_look() {
    let _s = serial();
    let t =
        start(hidden(400, 200), |w| (w.clone(), w.button(10, 10, 300, 64, "Get help"), w.label(10, 100, 100, 20, "l")));
    t.on(|(w, b, label)| {
        assert_eq!((b.kind(), button_type(b)), (ButtonKind::Secondary, BS_OWNERDRAW));
        b.set_description("Your helper connects once.");
        b.set_shield(true);
        assert!(b.has_shield() && b.text() == "Get help", "the name is the title alone");
        label.set_kind(ButtonKind::Primary); // not a button: ignored
        label.set_glyph("x");
        assert!(label.kind() == ButtonKind::Secondary && label.0.glyph.borrow().is_empty());
        for kind in [ButtonKind::Primary, ButtonKind::Danger, ButtonKind::Choice, ButtonKind::Secondary] {
            b.set_kind(kind);
            b.0.paints.set(0);
            paint_now(w);
            assert!(b.0.paints.get() > 0, "{kind:?} never painted");
        }
        b.send(BM_SETSTYLE, BS_DEFPUSHBUTTON as WPARAM, 1);
        assert_eq!(button_type(b), BS_OWNERDRAW);
        b.send(WM_MOUSEMOVE, 0, 5 << 16 | 5);
        assert!(b.0.hover.get());
        b.send(WM_MOUSELEAVE, 0, 0);
        assert!(!b.0.hover.get());
    });
}

#[test]
fn tab_order() {
    let _s = serial();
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

fn log_font(c: &Control) -> LOGFONTW {
    unsafe {
        let mut lf: LOGFONTW = std::mem::zeroed();
        assert_ne!(GetObjectW(c.font(), size_of::<LOGFONTW>() as i32, (&raw mut lf).cast()), 0);
        lf
    }
}

#[test]
fn fonts_and_text_sizes() {
    let _s = serial();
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

        let dpi = w.0.dpi.get();
        l.set_style(TextStyle::Title);
        assert_eq!((log_font(l).lfHeight, log_font(l).lfWeight), (-scale(22, dpi), 600));
        l.set_style(TextStyle::Mono);
        assert_eq!((from_wide(&log_font(l).lfFaceName), log_font(l).lfWeight), ("Consolas".into(), 400));
        l.set_font(28, true);
        assert_eq!((log_font(l).lfHeight, log_font(l).lfWeight), (-((28 * dpi as i32 + 36) / 72), 700));
        l.set_font_face("Consolas", 10, false);
        w.set_dpi(2 * dpi, None);
        assert_eq!(log_font(l).lfHeight, -((20 * dpi as i32 + 36) / 72));
        assert_eq!(from_wide(&log_font(l).lfFaceName), "Consolas");
        l.set_font(0, false);
        assert_eq!(l.font(), w.font());

        let style = wrap.style();
        assert_eq!(style & (ES_AUTOHSCROLL as u32 | WS_HSCROLL), 0);
        let wanted = (ES_MULTILINE | ES_READONLY) as u32 | WS_VSCROLL;
        assert_eq!(style & wanted, wanted);
        wrap.flatten(false);
        assert_eq!(unsafe { GetWindowLongPtrW(wrap.hwnd(), GWL_EXSTYLE) } as u32 & WS_EX_CLIENTEDGE, 0);
    });
}

fn background_of(w: &Window, c: &Control) -> u32 {
    let dc = WindowDc::get(w.hwnd()).unwrap();
    w.control_color(dc.dc, c.hwnd());
    unsafe { GetBkColor(dc.dc) }
}

#[test]
fn a_control_on_a_card_is_drawn_on_its_colour() {
    let _s = serial();
    override_palette(Some(Palette::light()));
    let t = start(hidden(400, 300), |w| {
        let card = w.card(10, 10, 300, 100, CardKind::Accent);
        let label = |x, y| w.label(x, y, 100, 20, "l");
        (w.clone(), card, label(20, 20), label(20, 150), label(250, 20))
    });
    t.on(|(w, card, inside, outside, partly)| {
        let p = Palette::light();
        assert_eq!(background_of(w, inside), p.accent_surface);
        assert_eq!(background_of(w, outside), p.background);
        assert_eq!(background_of(w, partly), p.background);
        card.show(false);
        assert!(!card.is_visible());
        assert_eq!(background_of(w, inside), p.background);
        card.show(true);
        card.move_to(10, 140, 300, 100);
        assert_eq!(background_of(w, inside), p.background);
        assert_eq!(background_of(w, outside), p.accent_surface);
        outside.set_colors(rgb(1, 2, 3), rgb(4, 5, 6));
        assert_eq!(background_of(w, outside), rgb(4, 5, 6));
    });
}

#[test]
fn steps_spin_while_one_runs() {
    let _s = serial();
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
    let _s = serial();
    testing::set_palette(Some(Palette::light()));
    let t = start(hidden(200, 100), |w| w.clone());
    let is_dark = || t.on(|w| w.palette().dark);
    assert!(!is_dark());
    testing::set_palette(Some(Palette::dark()));
    assert!(is_dark());
    // A real change of the setting: the window reloads on its own.
    override_palette(Some(Palette::light()));
    send(t.hwnd(), WM_SETTINGCHANGE, 0, wide("Unrelated").as_ptr() as LPARAM);
    send(t.hwnd(), WM_SETTINGCHANGE, 0, 0);
    assert!(is_dark());
    send(t.hwnd(), WM_SETTINGCHANGE, 0, wide("ImmersiveColorSet").as_ptr() as LPARAM);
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
    let _s = serial();
    override_palette(Some(Palette::light()));
    let t = start(hidden(360, 200), |w| {
        w.card(10, 10, 340, 120, CardKind::Accent);
        w.button(24, 24, 120, 36, "OK");
        w.pill(200, 24, 120, 24, "Connected");
        w.clone()
    });
    let window_size = t.on(|w| {
        paint_now(w);
        w.window_size_px()
    });
    let picture = picture(&t.ui, "all");
    assert_eq!((picture.width() as i32, picture.height() as i32), window_size);
    let seen: BTreeSet<u32> = picture.pixels().map(|p| rgb(p[0], p[1], p[2])).collect();
    let p = Palette::light();
    assert!(seen.contains(&p.accent_surface), "no card");
    assert!(on_wine() || seen.contains(&p.surface) && seen.contains(&p.success_bg), "no controls");
}

/// A black window (high contrast) with nothing on its lower half is a valid picture.
#[test]
fn capture_of_a_black_window() {
    let _s = serial();
    override_palette(Some(Palette::high_contrast(|_| 0)));
    let t = start(hidden(300, 200), |w| w.show());
    picture(&t.ui, "black");
}

// --- tray ---

#[test]
fn tray_menu() {
    let _s = serial();
    let (tx, ran) = mpsc::channel();
    let t = start(hidden(300, 200), move |w| {
        let item = |text: &'static str| {
            let tx = tx.clone();
            MenuItem::new(text, move || tx.send(text).unwrap())
        };
        w.set_tray_menu(vec![item("show"), item("view").checked(true), item("end").disabled(true)]);
        w.clone()
    });
    t.on(|w| {
        let menu = Menu::new(&w.tray_menu()).unwrap();
        assert_eq!(unsafe { GetMenuItemCount(menu.0) }, 3);
        let state = |i| unsafe { GetMenuState(menu.0, menu_id(i).into(), MF_BYCOMMAND) } & (MF_GRAYED | MF_CHECKED);
        assert_eq!([state(0), state(1), state(2)], [0, MF_CHECKED, MF_GRAYED]);
    });
    // The disabled item and an unknown command do nothing.
    [0, 2, 1, 7].into_iter().for_each(|i| send(t.hwnd(), WM_COMMAND, menu_id(i).into(), 0));
    assert_eq!(ran.try_iter().collect::<Vec<_>>(), ["show", "view"]);
}

#[test]
fn tray_icon() {
    let _s = serial();
    let t = start(hidden(300, 200), |w| w.clone());
    t.on(|w| {
        // Explorer's message gets through, so the icon comes back when it restarts.
        allow_taskbar_created(w.hwnd()).unwrap();
        assert_eq!(w.tray_icon(), TrayIcon::Connected);
        let icon = || w.tray_data(NIF_ICON, "").hIcon;
        let connected = icon();
        w.set_tray_icon(TrayIcon::Idle);
        assert!(!icon().is_null() && icon() != connected);
        w.set_tray_tip("none yet");
        assert_eq!(w.tray_tip(), "");
        if w.add_tray("NewHelp test").is_err() {
            assert!(on_wine(), "no tray icon");
            // It is wanted: the tooltip is kept for when the taskbar starts.
            assert!(!w.tray_on() && w.tray_tip() == "NewHelp test");
            return w.remove_tray();
        }
        w.set_tray_tip(&"long tooltip ".repeat(20)); // cut, not overflowing
        assert!(w.tray_on());
        w.remove_tray();
        assert!(!w.tray_on());
    });
}

/// The test program has no icon resources, so the system's icons stand in.
#[test]
fn icons_without_resources() {
    assert!(!app_icon(AppIcon::App, 32).is_null());
    assert!(!app_icon(AppIcon::Connected, 16).is_null());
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
    let _s = serial();
    assert_eq!(run_dialog(None, two_buttons(), |_, press| press.press(20)), 20);
    assert_eq!(run_dialog(None, two_buttons(), |d, _| d.buttons.borrow()[0].click()), 10);
    // Esc and the close box.
    assert_eq!(run_dialog(None, two_buttons(), |d, _| post(d.w.hwnd(), WM_COMMAND, IDCANCEL as WPARAM, 0)), 99);
    assert_eq!(run_dialog(None, two_buttons(), |d, _| post(d.w.hwnd(), WM_CLOSE, 0, 0)), 99);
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
    let _s = serial();
    let result = run_dialog(None, two_buttons(), |d, press| {
        let button = d.buttons.borrow()[1].clone();
        button.focus();
        let (window, button) = (d.w.hwnd() as isize, button.hwnd() as isize);
        std::thread::spawn(move || {
            key(button, VK_RETURN);
            send(window as HWND, WM_COMMAND, IDOK as WPARAM, 0);
            key(window, VK_RETURN);
            press.press(77);
        });
    });
    assert_eq!(result, 77);
}

#[test]
fn a_dialog_disables_its_owner() {
    let _s = serial();
    let owner = start(hidden(300, 200), |w| w.move_centre());
    let enabled = {
        let hwnd = owner.hwnd() as isize;
        move || unsafe { IsWindowEnabled(hwnd as HWND) } != 0
    };
    let (tx, seen) = mpsc::channel();
    let hwnd = owner.hwnd() as isize;
    let result = run_dialog(Some(&owner.ui), two_buttons(), move |d, press| {
        let (o, r) = (window_rect(hwnd as HWND), window_rect(d.w.hwnd()));
        let off = ((o.left + o.right - r.left - r.right) / 2, (o.top + o.bottom - r.top - r.bottom) / 2);
        tx.send((enabled(), off)).unwrap();
        press.press(10);
    });
    let (during, (dx, dy)) = seen.recv().unwrap();
    assert!(result == 10 && !during && unsafe { IsWindowEnabled(owner.hwnd()) } != 0);
    assert!(dx.abs() <= 2 && dy.abs() <= 2, "not centred: {dx}, {dy}");
}

/// A dialog opened from its owner's own callback runs nested on the owner's thread;
/// destroying the owner (or the window whose callback it is) meanwhile must still end that
/// window's loop. Closures posted to it run while the dialog is open.
#[test]
fn a_nested_dialog_ends_with_its_window() {
    let _s = serial();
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
    let _s = serial();
    // (problems, scrolls, width, height px, limit px, text above buttons)
    let layout = |spec| {
        let (tx, rx) = mpsc::channel();
        run_dialog(None, spec, move |d, press| {
            let work = work_area_of(d.w.hwnd()).unwrap();
            let bottom = d.text.borrow().as_ref().map_or(0, |t| t.rect().1 + t.rect().3);
            let above = bottom < d.buttons.borrow()[0].rect().1;
            let (width, height) = (d.w.client_size().0, size(&window_rect(d.w.hwnd())).1);
            tx.send((overlaps(&d.w), d.scrolls.get(), width, height, size(&work).1 * 70 / 100, above)).unwrap();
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
    let _s = serial();
    // Closes with Esc and returns what the dialog was made of.
    fn shown<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> (R, DialogSpec) {
        let (tx, rx) = mpsc::channel();
        let r = run_with_dialog(f, move |d, _| {
            tx.send(d.spec.clone()).unwrap();
            post(d.w.hwnd(), WM_COMMAND, IDCANCEL as WPARAM, 0);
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
    let _s = serial();
    let (tx, rx) = mpsc::channel();
    testing::set_dialog_test_hook(Some(Arc::new(move |spec, press| {
        tx.send(spec.heading).unwrap();
        press.press(20);
    })));
    assert_eq!(dialog(None, two_buttons()), 20);
    assert_eq!(rx.recv().unwrap(), "Heading");
    testing::set_dialog_test_hook(None);
    testing::set_dialog_shot_hook(Some(Arc::new(|w, press| {
        assert!(!w.hwnd().is_null());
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
    let _s = serial();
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
    let _s = serial();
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
