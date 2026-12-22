//! Top-level windows, their message loop, and posting to their thread.

use super::control::Control;
use super::surfaces::Card;
use super::sys::{from_wide_ptr, rect, size, size_of, system_fn, wide, Gdi, EMPTY};
use super::system::{app_icon, current_palette, enable_visual_styles, message_font, small_icon_size, AppIcon};
use super::tray::Tray;
use crate::theme::{frame_attrs, Palette};
use nh_core::CancellationToken;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ffi::c_void;
use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::pin::Pin;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    FillRect, GetMonitorInfoW, GetSysColorBrush, InvalidateRect, MonitorFromWindow, RedrawWindow, COLOR_WINDOW, HDC,
    HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

system_fn! {
    set_process_dpi_awareness_context = "user32.dll", c"SetProcessDpiAwarenessContext", fn(isize) -> i32;
    get_dpi_for_window = "user32.dll", c"GetDpiForWindow", fn(HWND) -> u32;
    adjust_window_rect_ex_for_dpi = "user32.dll", c"AdjustWindowRectExForDpi", fn(*mut RECT, u32, i32, u32, u32) -> i32;
    dwm_set_window_attribute = "dwmapi.dll", c"DwmSetWindowAttribute", fn(HWND, u32, *const c_void, u32) -> i32;
}

/// Run the closures queued by [`WindowHandle::post`].
const WM_RUN: u32 = WM_APP + 1;
/// A mouse event on the tray icon.
pub(crate) const WM_TRAY: u32 = WM_APP + 2;
const DM_GETDEFID: u32 = 0x0400;
const DC_HASDEFID: isize = 0x534B;
const CLASS_NAME: &str = "NewHelpWindow";
const UIS_SET: usize = 1;
const UISF_HIDEFOCUS: usize = 0x1;
const UISF_HIDEACCEL: usize = 0x2;

/// The value in `m`, also after a panic of another thread.
pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Makes the process per-monitor DPI aware (version 2), so windows are drawn
/// sharp at every scaling and follow a move to another monitor. Call it before
/// creating any window. Errors (older Windows, or awareness already set) are
/// ignored.
pub fn init_dpi() {
    const PER_MONITOR_AWARE_V2: isize = -4;
    if let Some(set) = set_process_dpi_awareness_context() {
        // SAFETY: a documented context value.
        unsafe { set(PER_MONITOR_AWARE_V2) };
    }
}

/// `v` DIPs in pixels at `dpi`, rounded like MulDiv.
pub(crate) fn scale(v: i32, dpi: u32) -> i32 {
    let n = v * dpi as i32;
    (if n >= 0 { n + 48 } else { n - 48 }) / 96
}

/// Describes a new window.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub title: String,
    /// The size of the client area in DIPs. It is smaller when the screen's work
    /// area is, so lay out from [`Window::client_size`].
    pub width: i32,
    pub height: i32,
    /// Keeps the window above other windows.
    pub top_most: bool,
    /// Makes Esc act like the close box.
    pub esc_closes: bool,
    /// Keeps the window hidden when [`Window::run`] starts.
    pub hidden: bool,
    /// Makes a window without title bar, close box or taskbar button, with a
    /// thin border: a banner. Alt+F4 still closes it.
    pub popup: bool,
    /// Leaves out the minimize box (a dialog).
    pub no_minimize: bool,
}

impl Options {
    pub fn new(title: impl Into<String>, width: i32, height: i32) -> Options {
        Options { title: title.into(), width, height, ..Options::default() }
    }
}

type Job = Box<dyn FnOnce(&Window) + Send>;

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    destroyed: bool,
}

struct Shared {
    hwnd: isize,
    thread: u32,
    queue: Mutex<Queue>,
    destroyed: CancellationToken,
    gone: Condvar, // with queue: destroyed was set
}

/// Reaches a [`Window`] from any thread or async task.
#[derive(Clone)]
pub struct WindowHandle(Arc<Shared>);

impl WindowHandle {
    /// Runs `f` on the window's thread. Closures posted from one thread run in
    /// order. Once the window is destroyed this does nothing, and closures still
    /// waiting then are dropped.
    pub fn post(&self, f: impl FnOnce(&Window) + Send + 'static) {
        {
            let mut q = lock(&self.0.queue);
            if q.destroyed {
                drop(q); // f may run code when dropped
                return;
            }
            q.jobs.push_back(Box::new(f));
        }
        // SAFETY: no pointers; fails if the window is gone, whose jobs are
        // dropped then.
        unsafe { PostMessageW(self.hwnd(), WM_RUN, 0, 0) };
    }

    /// Runs `f` on the window's thread and waits for its result; `None` means the
    /// window is gone and `f` did not finish. On the window's thread it runs `f`
    /// at once. Don't call it from async code: see [`WindowHandle::call_async`].
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&Window) -> R + Send + 'static) -> Option<R> {
        if self.on_window_thread() {
            return self.window().map(|w| f(&w));
        }
        let (tx, rx) = mpsc::channel();
        self.post(move |w| {
            let _ = tx.send(f(w));
        });
        // If f is dropped without running, so is its sender.
        rx.recv().ok()
    }

    /// Runs `f` on the window's thread and waits for its result; `None` means the
    /// window is gone and `f` did not finish. If the future is dropped, `f` still
    /// runs.
    pub async fn call_async<R: Send + 'static>(&self, f: impl FnOnce(&Window) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        self.post(move |w| {
            let _ = tx.send(f(w));
        });
        rx.await.ok()
    }

    /// Closes the window for good; [`Window::run`] then returns. It may be called
    /// more than once.
    pub fn destroy(&self) {
        if !self.on_window_thread() {
            return self.post(|w| w.destroy());
        }
        if !self.is_destroyed() {
            // SAFETY: our own thread's window.
            unsafe { DestroyWindow(self.hwnd()) };
        }
    }

    pub fn is_destroyed(&self) -> bool {
        lock(&self.0.queue).destroyed
    }

    /// A token that is cancelled once the window is destroyed.
    pub fn destroyed(&self) -> &CancellationToken {
        &self.0.destroyed
    }

    /// Blocks until the window is destroyed. Don't call it on its thread.
    pub fn wait_destroyed(&self) {
        let mut q = lock(&self.0.queue);
        while !q.destroyed {
            q = self.0.gone.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The window's HWND, for Win32 calls this crate does not wrap.
    pub fn hwnd(&self) -> HWND {
        self.0.hwnd as HWND
    }

    /// The window's top-left corner in pixels (screen coordinates).
    pub fn position(&self) -> (i32, i32) {
        let r = window_rect(self.hwnd());
        (r.left, r.top)
    }

    pub(crate) fn on_window_thread(&self) -> bool {
        // SAFETY: always succeeds.
        unsafe { GetCurrentThreadId() == self.0.thread }
    }

    /// The window, if it still exists and this is its thread.
    fn window(&self) -> Option<Window> {
        window_of(self.hwnd())
    }

    pub(crate) fn is_minimized(&self) -> bool {
        // SAFETY: an invalid hwnd gives 0.
        unsafe { IsIconic(self.hwnd()) != 0 }
    }
}

/// Reaches the state a window's owner keeps on it ([`Window::bind`]) from any
/// thread or async task: a [`WindowHandle`] (to which it dereferences) whose
/// closures get the state.
pub struct Ui<T: 'static> {
    handle: WindowHandle,
    slot: usize,
    state: PhantomData<fn(&T)>,
}

impl<T> Clone for Ui<T> {
    fn clone(&self) -> Self {
        Ui { handle: self.handle.clone(), slot: self.slot, state: PhantomData }
    }
}

impl<T> std::ops::Deref for Ui<T> {
    type Target = WindowHandle;
    fn deref(&self) -> &WindowHandle {
        &self.handle
    }
}

impl<T: 'static> Ui<T> {
    /// Runs `f` with the state on the window's thread, as [`WindowHandle::post`].
    pub fn post(&self, f: impl FnOnce(&Rc<T>) + Send + 'static) {
        let slot = self.slot;
        self.handle.post(move |w| {
            if let Some(state) = w.state::<T>(slot) {
                f(&state);
            }
        });
    }

    /// Runs `f` with the state on the window's thread and waits for its result, as
    /// [`WindowHandle::call`].
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&Rc<T>) -> R + Send + 'static) -> Option<R> {
        let slot = self.slot;
        self.handle.call(move |w| w.state::<T>(slot).map(|s| f(&s))).flatten()
    }

    /// Runs `f` with the state on the window's thread and waits for its result, as
    /// [`WindowHandle::call_async`].
    pub async fn call_async<R: Send + 'static>(&self, f: impl FnOnce(&Rc<T>) -> R + Send + 'static) -> Option<R> {
        let slot = self.slot;
        self.handle.call_async(move |w| w.state::<T>(slot).map(|s| f(&s))).await.flatten()
    }
}

/// A top-level window and its controls, on the thread that made it. Cloning
/// gives another reference to the same window; dropping them does not close it.
///
/// The window keeps callbacks and state that refer back to it until it is
/// destroyed, and lets go of all of them then.
#[derive(Clone)]
pub struct Window(pub(crate) Rc<Inner>);

/// A callback, cloned out of the cell before it runs (it may replace itself).
pub(crate) type Callback<F> = RefCell<Option<Rc<F>>>;

// No RefCell here may stay borrowed while something is called that can run a
// callback or send a message (nearly every Win32 call): callbacks and messages
// use them again. Callbacks are cloned out before they run.
pub(crate) struct Inner {
    handle: WindowHandle,
    hidden: bool,
    esc_closes: bool,
    style: u32,
    ex_style: u32,
    /// The wanted client size in DIPs.
    client: Cell<(i32, i32)>,
    pub dpi: Cell<u32>,
    /// The message font at `dpi`, for controls without their own.
    font: RefCell<Gdi>,
    palette: Cell<Palette>,
    /// A brush in the palette's background.
    background: RefCell<Gdi>,
    /// Never removed from; a control's ID is its index + FIRST_CONTROL.
    pub controls: RefCell<Vec<Control>>,
    pub cards: RefCell<Vec<Card>>,
    /// Brushes for controls on a card, kept until the window is gone.
    pub card_brushes: RefCell<HashMap<u32, Gdi>>,
    /// The default button's ID, 0 for none.
    pub default_id: Cell<u16>,
    pub tray: Tray,
    on_close: Callback<dyn Fn()>,
    on_session_end: Callback<dyn Fn()>,
    on_resize: Callback<dyn Fn(i32, i32)>,
    /// WM_TIMER handlers by timer ID.
    timers: RefCell<HashMap<usize, Rc<dyn Fn()>>>,
    next_timer: Cell<usize>,
    /// What `bind` keeps.
    states: RefCell<Vec<Rc<dyn Any>>>,
    /// Run when the window is gone.
    on_destroy: RefCell<Vec<Box<dyn FnOnce()>>>,
}

thread_local! {
    /// This thread's windows, for the window procedure.
    static WINDOWS: RefCell<HashMap<isize, Window>> = RefCell::default();
}

/// Every window of the process.
static ALL_WINDOWS: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

pub(crate) fn windows() -> Vec<isize> {
    lock(&ALL_WINDOWS).iter().copied().collect()
}

/// This thread's window `hwnd`.
fn window_of(hwnd: HWND) -> Option<Window> {
    WINDOWS.try_with(|m| m.borrow().get(&(hwnd as isize)).cloned()).ok().flatten()
}

/// The DPI new windows use instead of their monitor's, if not 0.
static DPI_FOR_TEST: AtomicU32 = AtomicU32::new(0);

/// Makes windows created from now on use `dpi` (for example 192 for 200 %
/// scaling) instead of the monitor's DPI; 0 clears it.
pub fn set_dpi(dpi: u32) {
    DPI_FOR_TEST.store(dpi, Ordering::SeqCst);
}

pub(crate) fn dpi_for_window(hwnd: HWND) -> u32 {
    // SAFETY: an invalid hwnd gives 0.
    get_dpi_for_window().map(|f| unsafe { f(hwnd) }).filter(|&d| d != 0).unwrap_or(96)
}

/// Registers the window class once and returns the message Explorer broadcasts
/// when the taskbar is (re)created, so tray icons can be added again (0 if there
/// is none).
fn register_class() -> io::Result<u32> {
    static CLASS: OnceLock<Result<u32, i32>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            enable_visual_styles();
            let name = wide(CLASS_NAME);
            // SAFETY: the name outlives the calls; Windows copies it.
            unsafe {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>(),
                    style: 0,
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: GetModuleHandleW(std::ptr::null()),
                    hIcon: app_icon(AppIcon::App, 32),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: name.as_ptr(),
                    hIconSm: app_icon(AppIcon::App, small_icon_size(96)),
                };
                if RegisterClassExW(&wc) == 0 {
                    return Err(io::Error::last_os_error().raw_os_error().unwrap_or(0));
                }
                Ok(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()))
            }
        })
        .map_err(io::Error::from_raw_os_error)
}

/// The last Win32 error, or `what` failed if there is none.
pub(crate) fn last_error(what: &str) -> io::Error {
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(0) => io::Error::other(format!("{what} failed")),
        _ => err,
    }
}

/// Lets Explorer's TaskbarCreated message through to `hwnd`. UIPI drops it for
/// an elevated window (Explorer runs at a lower integrity level), and without it
/// the tray icon would not come back after Explorer restarts.
pub(crate) fn allow_taskbar_created(hwnd: HWND) -> io::Result<()> {
    let message = register_class().unwrap_or(0);
    // SAFETY: no pointers.
    if message == 0 || unsafe { ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, null_mut()) } != 0 {
        return Ok(());
    }
    Err(last_error("ChangeWindowMessageFilterEx"))
}

impl Window {
    /// Creates a window, hidden until [`Window::run`] shows it. Add its controls
    /// (Tab moves in the order they are made), set the callbacks, then call `run`
    /// on the same thread.
    pub fn new(o: Options) -> io::Result<Window> {
        register_class()?;
        let style = WS_CLIPCHILDREN
            | if o.popup {
                WS_POPUP | WS_BORDER
            } else if o.no_minimize {
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU
            } else {
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX
            };
        let ex_style = if o.top_most { WS_EX_TOPMOST } else { 0 } | if o.popup { WS_EX_TOOLWINDOW } else { 0 };
        // SAFETY: NUL-terminated strings; the class is registered.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                wide(CLASS_NAME).as_ptr(),
                wide(&o.title).as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                null_mut(),
                null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(last_error("CreateWindowEx"));
        }
        let dpi = match DPI_FOR_TEST.load(Ordering::SeqCst) {
            0 => dpi_for_window(hwnd),
            d => d,
        };
        let w = Window(Rc::new(Inner {
            handle: WindowHandle(Arc::new(Shared {
                hwnd: hwnd as isize,
                // SAFETY: always succeeds.
                thread: unsafe { GetCurrentThreadId() },
                queue: Mutex::default(),
                destroyed: CancellationToken::new(),
                gone: Condvar::new(),
            })),
            hidden: o.hidden,
            esc_closes: o.esc_closes,
            style,
            ex_style,
            client: Cell::new((o.width, o.height)),
            dpi: Cell::new(dpi),
            font: RefCell::new(Gdi::font(&message_font(dpi))),
            palette: Cell::new(current_palette()),
            background: RefCell::new(Gdi(null_mut())),
            controls: RefCell::default(),
            cards: RefCell::default(),
            card_brushes: RefCell::default(),
            default_id: Cell::new(0),
            tray: Tray::default(),
            on_close: RefCell::default(),
            on_session_end: RefCell::default(),
            on_resize: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::new(1),
            states: RefCell::default(),
            on_destroy: RefCell::default(),
        }));
        WINDOWS.with(|m| m.borrow_mut().insert(hwnd as isize, w.clone()));
        lock(&ALL_WINDOWS).insert(hwnd as isize);
        // Without it only the tray icon's return is lost.
        let _ = allow_taskbar_created(hwnd);
        // Focus rings and access-key underlines start hidden, as for a dialog
        // opened with the mouse; IsDialogMessage shows them once the keyboard is
        // used (Tab, arrows, Alt).
        w.send(WM_UPDATEUISTATE, UIS_SET | (UISF_HIDEFOCUS | UISF_HIDEACCEL) << 16, 0);
        w.load_theme();
        w.resize();
        Ok(w)
    }

    /// Makes a window on a thread of its own: it creates the window, calls
    /// `setup` there to add the controls and callbacks, binds the state `setup`
    /// returns and runs the message loop. It returns once `setup` has run, with
    /// the handle to the state and the thread, which ends once the window is
    /// destroyed.
    pub fn start<T: 'static>(
        o: Options,
        setup: impl FnOnce(&Window) -> Rc<T> + Send + 'static,
    ) -> io::Result<(Ui<T>, std::thread::JoinHandle<()>)> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("window".into()).spawn(move || {
            let w = match Window::new(o) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let ui = w.bind(setup(&w));
            let _ = tx.send(Ok(ui));
            w.run();
        })?;
        let ui = rx.recv().map_err(|_| io::Error::other("the window's thread ended"))??;
        Ok((ui, thread))
    }

    /// Shows the window (unless [`Options::hidden`]) and handles its messages until
    /// it is destroyed.
    pub fn run(&self) {
        // SAFETY: (whole loop) valid message structure; stale handles fail.
        unsafe {
            if !self.0.hidden && !self.is_destroyed() {
                ShowWindow(self.hwnd(), SW_SHOWNORMAL);
                SetForegroundWindow(self.hwnd());
            }
            let mut m: MSG = std::mem::zeroed();
            // 0 is WM_QUIT, -1 an error.
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                // IsDialogMessage gives Tab between controls, Enter for the
                // default button (if any) and Esc as IDCANCEL.
                if !self.is_destroyed() && IsDialogMessageW(self.hwnd(), &m) != 0 {
                    continue;
                }
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }

    /// Keeps `state` with the window until it is destroyed and returns a handle
    /// that gives closures from other threads access to it.
    pub fn bind<T: 'static>(&self, state: Rc<T>) -> Ui<T> {
        let mut states = self.0.states.borrow_mut();
        states.push(state);
        Ui { handle: self.handle().clone(), slot: states.len() - 1, state: PhantomData }
    }

    fn state<T: 'static>(&self, slot: usize) -> Option<Rc<T>> {
        let state = self.0.states.borrow().get(slot)?.clone();
        state.downcast().ok()
    }

    /// The handle other threads reach the window with.
    pub fn handle(&self) -> &WindowHandle {
        &self.0.handle
    }

    /// Closes the window for good; `run` then returns.
    pub fn destroy(&self) {
        self.handle().destroy();
    }

    pub fn is_destroyed(&self) -> bool {
        self.handle().is_destroyed()
    }

    /// Sets what happens when the user closes the window (the close box, Alt+F4,
    /// or Esc with [`Options::esc_closes`]). The window stays until `destroy`.
    /// Without this, closing destroys the window.
    pub fn set_on_close(&self, f: impl Fn() + 'static) {
        let old = self.0.on_close.replace(Some(Rc::new(f)));
        drop(old); // not while borrowed
    }

    /// Sets what happens when Windows shuts down or the user logs off. Windows
    /// ends the process as soon as `f` returns, or after about 5 seconds, so
    /// [`Window::run`] does not return then.
    pub fn set_on_session_end(&self, f: impl Fn() + 'static) {
        let old = self.0.on_session_end.replace(Some(Rc::new(f)));
        drop(old);
    }

    /// Sets what is called with the new client size in DIPs when it changes
    /// because of the scaling (a move to another monitor).
    pub fn set_on_resize(&self, f: impl Fn(i32, i32) + 'static) {
        let old = self.0.on_resize.replace(Some(Rc::new(f)));
        drop(old);
    }

    /// Runs `f` when the window is destroyed.
    pub(crate) fn on_destroy(&self, f: impl FnOnce() + 'static) {
        self.0.on_destroy.borrow_mut().push(Box::new(f));
    }

    /// Runs `f` once on this thread after `delay` (never before it). It is
    /// dropped if the window is destroyed first.
    pub fn after(&self, delay: Duration, f: impl FnOnce() + 'static) {
        let Some(due) = Instant::now().checked_add(delay) else { return };
        let f = Cell::new(Some(f));
        let (w, id) = (Rc::downgrade(&self.0), self.new_timer_id());
        self.set_timer(id, delay, move || {
            let Some(w) = w.upgrade().map(Window) else { return };
            let left = due.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                w.arm_timer(id, left);
                return;
            }
            w.kill_timer(id);
            if let Some(f) = f.take() {
                f();
            }
        });
    }

    /// Runs `f` once on this thread when `token` is cancelled (at once, from the
    /// message loop, if it is already). It is dropped if the window is destroyed
    /// first.
    pub fn on_cancelled(&self, token: &CancellationToken, f: impl FnOnce() + 'static) {
        struct Watch {
            cancelled: RefCell<Pin<Box<dyn Future<Output = ()>>>>,
            waker: RefCell<Option<Waker>>,
            f: Cell<Option<Box<dyn FnOnce()>>>,
        }
        impl Watch {
            fn check(&self) {
                let Some(waker) = self.waker.borrow().clone() else { return };
                let done = self.cancelled.borrow_mut().as_mut().poll(&mut Context::from_waker(&waker)).is_ready();
                if done {
                    self.waker.take();
                    if let Some(f) = self.f.take() {
                        f();
                    }
                }
            }
        }
        /// Has the watch look again on the window's thread.
        struct Notify(Ui<Watch>);
        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                self.0.post(|w| w.check());
            }
        }
        let watch = Rc::new(Watch {
            cancelled: RefCell::new(Box::pin(token.clone().cancelled_owned())),
            waker: RefCell::default(),
            f: Cell::new(Some(Box::new(f))),
        });
        let notify = Arc::new(Notify(self.bind(watch.clone())));
        watch.waker.replace(Some(notify.clone().into()));
        notify.wake();
    }

    pub(crate) fn new_timer_id(&self) -> usize {
        self.0.next_timer.replace(self.0.next_timer.get() + 1)
    }

    /// Calls `f` every `interval` until `kill_timer`.
    pub(crate) fn set_timer(&self, id: usize, interval: Duration, f: impl Fn() + 'static) {
        self.0.timers.borrow_mut().insert(id, Rc::new(f));
        self.arm_timer(id, interval);
    }

    fn arm_timer(&self, id: usize, interval: Duration) {
        let ms = interval.as_nanos().div_ceil(1_000_000).min(USER_TIMER_MAXIMUM.into()) as u32;
        // SAFETY: our window; no callback.
        unsafe { SetTimer(self.hwnd(), id, ms, None) };
    }

    pub(crate) fn kill_timer(&self, id: usize) {
        // SAFETY: as above.
        unsafe { KillTimer(self.hwnd(), id) };
        let old = self.0.timers.borrow_mut().remove(&id);
        drop(old);
    }

    // --- size and place ---

    /// Sets the window's size so its client area is the wanted size at the current
    /// DPI, shrunk if needed so the window fits in its monitor's work area (the
    /// screen less the taskbar), and moves it inside that area.
    fn resize(&self) {
        let (w, h) = self.0.client.get();
        let mut r = rect(0, 0, self.px(w), self.px(h));
        let (style, ex_style) = (self.0.style, self.0.ex_style);
        // SAFETY: a valid rectangle.
        unsafe {
            match adjust_window_rect_ex_for_dpi() {
                // The frame is drawn at the monitor's DPI.
                Some(adjust) => adjust(&mut r, style, 0, ex_style, dpi_for_window(self.hwnd())),
                None => AdjustWindowRectEx(&mut r, style, 0, ex_style),
            };
        }
        let (mut cx, mut cy) = size(&r);
        let at = window_rect(self.hwnd());
        let (mut x, mut y) = (at.left, at.top);
        if let Some(work) = work_area_of(self.hwnd()) {
            cx = cx.min(work.right - work.left);
            cy = cy.min(work.bottom - work.top);
            x = x.min(work.right - cx).max(work.left);
            y = y.min(work.bottom - cy).max(work.top);
        }
        // SAFETY: no pointers.
        unsafe { SetWindowPos(self.hwnd(), null_mut(), x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// Moves the window's top-left corner to `x`, `y` pixels (screen coordinates,
    /// negative on a monitor left of or above the primary one), keeping its size.
    pub fn move_to(&self, x: i32, y: i32) {
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: no pointers.
        unsafe { SetWindowPos(self.hwnd(), null_mut(), x, y, 0, 0, flags) };
    }

    /// Moves the window to the top centre of the primary monitor's work area,
    /// keeping its size.
    pub fn move_top_centre(&self) {
        if let Some(work) = primary_work_area() {
            let (cx, _) = self.window_size_px();
            self.move_to(work.left + (work.right - work.left - cx) / 2, work.top);
        }
    }

    /// Moves the window to the centre of the primary monitor's work area, keeping
    /// its size.
    pub fn move_centre(&self) {
        if let Some(work) = primary_work_area() {
            let ((cx, cy), (ww, wh)) = (self.window_size_px(), size(&work));
            self.move_to(work.left + (ww - cx) / 2, work.top + ((wh - cy) / 2).max(0));
        }
    }

    /// Makes the client area `cx` x `cy` DIPs (shrunk to fit the work area, as at
    /// creation). It does not move the controls.
    pub fn set_client_size(&self, cx: i32, cy: i32) {
        self.0.client.set((cx, cy));
        self.resize();
    }

    /// The size of the client area in DIPs. It is the wanted size unless the
    /// window had to be made smaller to fit the screen.
    pub fn client_size(&self) -> (i32, i32) {
        let (cx, cy) = self.client_size_px();
        let dpi = self.0.dpi.get() as i32;
        (cx * 96 / dpi, cy * 96 / dpi)
    }

    pub(crate) fn client_size_px(&self) -> (i32, i32) {
        size(&self.client_rect())
    }

    fn client_rect(&self) -> RECT {
        let mut r = EMPTY;
        // SAFETY: a valid out pointer.
        unsafe { GetClientRect(self.hwnd(), &mut r) };
        r
    }

    /// The size of the whole window (frame included) in pixels.
    pub(crate) fn window_size_px(&self) -> (i32, i32) {
        size(&window_rect(self.hwnd()))
    }

    /// DIPs in pixels at the window's DPI.
    pub(crate) fn px(&self, dips: i32) -> i32 {
        scale(dips, self.0.dpi.get())
    }

    /// The width of a 1 DIP border in pixels.
    pub(crate) fn border(&self) -> i32 {
        self.px(1).max(1)
    }

    /// Lays the window out again for `dpi`: it moves the window to `suggested` (the
    /// rectangle Windows proposes with WM_DPICHANGED), if given, resizes it, then
    /// moves and resizes every control and gives it a font for the new DPI.
    pub(crate) fn set_dpi(&self, dpi: u32, suggested: Option<RECT>) {
        self.0.dpi.set(dpi);
        if let Some(r) = suggested {
            // Move to where Windows suggests (the new monitor), then size from the
            // wanted size and fit that monitor's work area.
            let (cx, cy) = size(&r);
            // SAFETY: no pointers.
            unsafe { SetWindowPos(self.hwnd(), null_mut(), r.left, r.top, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE) };
        }
        self.resize();
        let old = self.0.font.replace(Gdi::font(&message_font(dpi)));
        for c in self.controls() {
            c.layout();
        }
        drop(old); // no control uses it any more
        self.repaint_all();
        let on_resize = self.0.on_resize.borrow().clone();
        if let Some(f) = on_resize {
            let (cx, cy) = self.client_size();
            f(cx, cy);
        }
    }

    // --- showing ---

    pub fn set_title(&self, s: &str) {
        // SAFETY: a NUL-terminated string.
        unsafe { SetWindowTextW(self.hwnd(), wide(s).as_ptr()) };
    }

    /// Draws the user's attention: it restores the window if it is minimised,
    /// tries to bring it to the front and flashes its taskbar button until it is
    /// in front. A hidden window is left alone.
    pub fn flash(&self) {
        if !self.is_visible() {
            return;
        }
        if self.is_minimized() {
            self.show_window(SW_SHOWNOACTIVATE);
        }
        let fi = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>(),
            hwnd: self.hwnd(),
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        // SAFETY: a valid structure.
        unsafe {
            SetForegroundWindow(self.hwnd());
            FlashWindowEx(&fi);
        }
    }

    fn show_window(&self, cmd: SHOW_WINDOW_CMD) {
        // SAFETY: no pointers.
        unsafe { ShowWindow(self.hwnd(), cmd) };
    }

    /// Shows the window, restoring it if it is minimised, without taking the
    /// keyboard focus from the window that has it.
    pub fn show(&self) {
        self.show_window(SW_SHOWNOACTIVATE);
    }

    /// Hides the window; it stays until `destroy`, and `show` shows it again.
    pub fn hide(&self) {
        self.show_window(SW_HIDE);
    }

    /// Minimises the window (it stays on the taskbar) and activates the next one;
    /// `show` restores it.
    pub fn minimize(&self) {
        self.show_window(SW_MINIMIZE);
    }

    pub fn is_minimized(&self) -> bool {
        self.handle().is_minimized()
    }

    /// Whether the window is shown (even if minimised).
    pub fn is_visible(&self) -> bool {
        // SAFETY: an invalid hwnd gives 0.
        unsafe { IsWindowVisible(self.hwnd()) != 0 }
    }

    /// Shows the window in front again, for a click on the tray icon.
    pub(crate) fn restore(&self) {
        self.show_window(if self.is_minimized() { SW_RESTORE } else { SW_SHOW });
        // SAFETY: no pointers.
        unsafe { SetForegroundWindow(self.hwnd()) };
    }

    // --- controls ---

    /// The controls, in the order they were made.
    pub(crate) fn controls(&self) -> Vec<Control> {
        self.0.controls.borrow().clone()
    }

    /// The control with this ID, if it is `hwnd`.
    pub(crate) fn control(&self, id: u16, hwnd: HWND) -> Option<Control> {
        self.0.controls.borrow().iter().find(|c| c.id() == id && c.hwnd() == hwnd).cloned()
    }

    /// Leaves the window without a default button: Enter clicks nothing.
    pub fn clear_default(&self) {
        self.0.default_id.set(0);
    }

    /// Whether the window has a default button.
    pub fn has_default(&self) -> bool {
        self.0.default_id.get() != 0
    }

    /// The texts of the controls Tab moves through, in order: the visible, enabled
    /// controls with a tab stop, in the order they were made. For tests.
    pub fn tab_order(&self) -> Vec<String> {
        self.controls()
            .iter()
            .filter(|c| c.style() & WS_TABSTOP != 0 && c.is_visible() && c.is_enabled())
            .map(Control::text)
            .collect()
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.handle().hwnd()
    }

    /// The font of controls without their own.
    pub(crate) fn font(&self) -> HFONT {
        self.0.font.borrow().0
    }

    pub(crate) fn send(&self, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: only used with messages whose parameters are no pointers.
        unsafe { SendMessageW(self.hwnd(), m, wp, lp) }
    }

    // --- theme ---

    /// The palette the window is drawn in. It is read again when Windows reports a
    /// theme change.
    pub fn palette(&self) -> Palette {
        self.0.palette.get()
    }

    /// Reads the current palette, makes the background brush for it and sets the
    /// Windows 11 frame attributes. Windows 10 (or any failure) just keeps the
    /// standard frame.
    fn load_theme(&self) {
        let p = current_palette();
        self.0.palette.set(p);
        self.0.background.replace(Gdi::brush(p.background));
        if let Some(set) = dwm_set_window_attribute() {
            for (attr, value) in frame_attrs(&p) {
                // SAFETY: a 4-byte value, as these attributes have.
                unsafe { set(self.hwnd(), attr, (&raw const value).cast(), 4) };
            }
        }
    }

    /// Reloads the palette and repaints the window and its controls.
    fn theme_changed(&self) {
        self.load_theme();
        // SAFETY: a null rectangle is the whole client area.
        unsafe { InvalidateRect(self.hwnd(), std::ptr::null(), 1) };
        for c in self.controls() {
            c.apply_list_theme();
            c.invalidate();
        }
    }

    /// Repaints the window, its cards and every control.
    pub(crate) fn repaint_all(&self) {
        // SAFETY: null for the whole window.
        unsafe {
            RedrawWindow(self.hwnd(), std::ptr::null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN)
        };
    }

    /// Fills the client area with the palette's background and draws the cards.
    fn erase_background(&self, hdc: HDC) {
        // SAFETY: a valid rectangle and brush.
        unsafe { FillRect(hdc, &self.client_rect(), self.background()) };
        self.paint_surfaces(hdc);
    }

    /// A brush in the palette's background.
    pub(crate) fn background(&self) -> *mut c_void {
        self.0.background.borrow().0
    }

    // --- messages ---

    /// Runs the closures posted so far. They are taken one by one, so when one
    /// runs a nested message loop (a dialog) the ones after it run there.
    fn run_queue(&self) {
        let queue = &self.handle().0.queue;
        let mut n = lock(queue).jobs.len();
        while n > 0 {
            let Some(f) = lock(queue).jobs.pop_front() else { return };
            f(self);
            n -= 1;
        }
    }

    /// Handles the user closing the window.
    fn close(&self) {
        let on_close = self.0.on_close.borrow().clone();
        match on_close {
            Some(f) => f(),
            None => self.destroy(),
        }
    }

    /// Runs when the window is gone: it stops `post`, removes the tray icon and
    /// lets go of everything that may refer back to the window.
    fn cleanup(&self) {
        let shared = &self.handle().0;
        let jobs = {
            let mut q = lock(&shared.queue);
            q.destroyed = true;
            std::mem::take(&mut q.jobs)
        };
        self.remove_tray();
        WINDOWS.with(|m| m.borrow_mut().remove(&shared.hwnd));
        lock(&ALL_WINDOWS).remove(&shared.hwnd);
        // From here on code runs that may use the window: nothing is borrowed.
        for f in self.0.on_destroy.take() {
            f();
        }
        let controls = self.0.controls.take();
        for c in &controls {
            c.release();
        }
        let callbacks = (
            (self.0.on_close.take(), self.0.on_session_end.take(), self.0.on_resize.take()),
            (self.0.timers.take(), self.0.cards.take()),
        );
        self.0.tray.release();
        let states = self.0.states.take();
        drop((jobs, controls, callbacks, states));
        shared.destroyed.cancel();
        shared.gone.notify_all();
    }

    /// Handles a message; `None` leaves it to DefWindowProc.
    fn message(&self, m: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match m {
            WM_RUN => {
                self.run_queue();
                return Some(0);
            }
            WM_COMMAND => {
                let id = wp as u16;
                if lp == 0 && self.run_tray_item(id) {
                    return Some(0);
                }
                match i32::from(id) {
                    IDCANCEL if self.0.esc_closes => self.close(), // Esc
                    IDCANCEL | IDOK => {}                          // IDOK: Enter with no default button
                    _ if (wp >> 16) as u16 == BN_CLICKED as u16 => {
                        let c = self.0.controls.borrow().iter().find(|c| c.id() == id).cloned();
                        if let Some(c) = c {
                            c.clicked();
                        }
                    }
                    _ => {}
                }
                return Some(0);
            }
            DM_GETDEFID => {
                return Some(match self.0.default_id.get() {
                    0 => 0,
                    id => DC_HASDEFID << 16 | id as isize,
                });
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                return Some(self.control_color(wp as HDC, lp as HWND) as LRESULT);
            }
            // SAFETY: (these three) lp points to the message's structure.
            WM_DRAWITEM if self.draw_item(unsafe { &*(lp as *const _) }) => return Some(1),
            WM_MEASUREITEM if self.measure_item(unsafe { &mut *(lp as *mut _) }) => return Some(1),
            WM_NOTIFY => {
                if let Some(r) = unsafe { self.custom_draw(lp as *const _) } {
                    return Some(r);
                }
            }
            WM_TIMER => {
                let f = self.0.timers.borrow().get(&wp).cloned();
                if let Some(f) = f {
                    f();
                }
                return Some(0);
            }
            WM_ERASEBKGND => {
                self.erase_background(wp as HDC);
                return Some(1);
            }
            WM_SETTINGCHANGE => {
                // SAFETY: lp is null or the name of the changed setting.
                let theme = wp == SPI_SETHIGHCONTRAST as usize
                    || lp != 0 && unsafe { from_wide_ptr(lp as *mut u16) } == "ImmersiveColorSet";
                if theme {
                    self.theme_changed();
                }
            }
            WM_SYSCOLORCHANGE | WM_THEMECHANGED => self.theme_changed(),
            WM_CLOSE => {
                self.close();
                return Some(0);
            }
            // 0: it was only asked for, and a program objected.
            WM_ENDSESSION if wp != 0 => {
                let f = self.0.on_session_end.borrow().clone();
                if let Some(f) = f {
                    f();
                }
                return Some(0);
            }
            WM_DPICHANGED => {
                // SAFETY: lp points to the suggested rectangle.
                let suggested = unsafe { *(lp as *const RECT) };
                self.set_dpi(u32::from(wp as u16), Some(suggested));
                return Some(0);
            }
            WM_TRAY => {
                self.tray_event(u32::from(lp as u16));
                return Some(0);
            }
            WM_NCDESTROY => {
                self.cleanup();
                // SAFETY: always succeeds.
                unsafe { PostQuitMessage(0) };
            }
            _ if m >= 0xC000 && register_class().is_ok_and(|taskbar_created| m == taskbar_created) => {
                self.taskbar_created();
            }
            _ => {}
        }
        None
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match window_of(hwnd).and_then(|w| w.message(m, wp, lp)) {
        Some(r) => r,
        // SAFETY: the message as it came.
        None => unsafe { DefWindowProcW(hwnd, m, wp, lp) },
    }
}

/// A window's rectangle on the screen in pixels.
pub(crate) fn window_rect(hwnd: HWND) -> RECT {
    let mut r = EMPTY;
    // SAFETY: a valid out pointer; an invalid hwnd fails.
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

/// The work area of the monitor nearest to the window, in pixels.
pub(crate) fn work_area_of(hwnd: HWND) -> Option<RECT> {
    #[cfg(test)]
    if let Some(r) = *lock(&super::tests::WORK_AREA) {
        return Some(r);
    }
    // SAFETY: a structure of the size it says.
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>();
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        (!monitor.is_null() && GetMonitorInfoW(monitor, &mut mi) != 0).then_some(mi.rcWork)
    }
}

/// The primary monitor's work area (the screen less the taskbar) in pixels.
pub(crate) fn primary_work_area() -> Option<RECT> {
    #[cfg(test)]
    if let Some(r) = *lock(&super::tests::WORK_AREA) {
        return Some(r);
    }
    let mut r = EMPTY;
    // SAFETY: SPI_GETWORKAREA writes a RECT.
    (unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0) } != 0).then_some(r)
}
