//! Top-level windows: their X window, their place, the user's input and the
//! drawing of what changed.
//!
//! A [`Window`] is one X window. Its controls are not windows of their own: they are
//! drawn into a picture in memory, and only what changed of it goes to the server,
//! so nothing flickers.

use super::control::{Control, Kind};
use super::desktop::current_palette;
use super::display::{as_display_user, failed, Display, Waker, WM_CLASS};
use super::icon::{app_icon, AppIcon};
use super::keyboard::{Code, Key};
use super::raster::{rect, size, Canvas, Rect, EMPTY};
use super::surfaces::Card;
use super::text::{self, Font};
use super::tray::Tray;
use crate::handle::{lock, Options, States, WindowHandle};
use crate::metrics::scale;
use crate::theme::Palette;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::properties::{WmHints, WmHintsState, WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

/// How long the window manager may take to agree to a size before the one it insists
/// on (a tiling one does) is accepted.
const SIZE_DISPUTE: Duration = Duration::from_millis(150);
/// How long it may take to minimise a window.
const MINIMIZE_TIME: Duration = Duration::from_millis(700);
/// How long the user must not have typed before the Space bar clicks a careful button.
const TYPING_PAUSE: Duration = Duration::from_secs(1);
/// The timers for the first two.
const SIZE_TIMER: usize = 1;
const MINIMIZE_TIMER: usize = 2;
/// The height of a title bar in DIPs, until the window manager has told.
const TITLE_BAR: i32 = 32;

/// Gets ready for windows: reads the PC's fonts and the desktop's theme in the
/// background. Call it before creating any window. (On Windows it makes the process
/// aware of the scaling.)
pub fn init_dpi() {
    text::preload();
    super::desktop::watch();
}

/// The DPI new windows use instead of the desktop's, if not 0.
static DPI_FOR_TEST: AtomicU32 = AtomicU32::new(0);

/// Makes windows created from now on use `dpi` (for example 192 for 200 % scaling)
/// instead of the desktop's scaling; 0 clears it.
pub fn set_dpi(dpi: u32) {
    DPI_FOR_TEST.store(dpi, Ordering::SeqCst);
}

pub(crate) fn dpi_for_test() -> u32 {
    DPI_FOR_TEST.load(Ordering::SeqCst)
}

/// Where a window is, in pixels on the screen.
#[derive(Clone, Copy)]
struct Place {
    client: Rect,
    /// How far the window manager's frame reaches beyond the client area on each side.
    frame: Rect,
    /// The part of its monitor without panels.
    work: Rect,
    minimized: bool,
}

impl Place {
    fn outer(&self) -> Rect {
        let (c, f) = (&self.client, &self.frame);
        rect(c.left - f.left, c.top - f.top, c.right + f.right, c.bottom + f.bottom)
    }
}

/// The part of a [`WindowHandle`] that knows X11.
pub(crate) struct Native {
    /// Never used again, unlike an X window ID.
    id: u64,
    xid: u32,
    thread: ThreadId,
    waker: Arc<Waker>,
    place: Mutex<Place>,
    /// The open dialogs that keep the user from using the window, the newest last.
    dialogs: Mutex<Vec<WindowHandle>>,
}

impl Native {
    /// Has the window's thread run the queued closures.
    pub fn wake(&self) {
        self.waker.wake();
    }

    pub fn on_thread(&self) -> bool {
        std::thread::current().id() == self.thread
    }

    /// The window, if it still exists and this is its thread.
    pub fn window(&self) -> Option<Window> {
        WINDOWS.try_with(|m| m.borrow().get(&self.id).cloned()).ok().flatten()
    }

    /// Destroys the window, on its thread.
    pub fn destroy(&self) {
        if let Some(w) = self.window() {
            w.tear_down();
        }
    }
}

impl WindowHandle {
    /// The window's top-left corner in pixels (screen coordinates).
    pub fn position(&self) -> (i32, i32) {
        let r = lock(&self.0.native.place).outer();
        (r.left, r.top)
    }

    pub(crate) fn is_minimized(&self) -> bool {
        lock(&self.0.native.place).minimized
    }

    /// Lets the user use the window, or not while its dialog `by` is open.
    pub(crate) fn enable(&self, on: bool, by: &WindowHandle) {
        let mut dialogs = lock(&self.0.native.dialogs);
        dialogs.retain(|d| d.0.native.id != by.0.native.id);
        if !on {
            dialogs.push(by.clone());
        }
    }

    /// The open dialog that keeps the user from using the window.
    pub(crate) fn blocked_by(&self) -> Option<WindowHandle> {
        lock(&self.0.native.dialogs).iter().rev().find(|d| !d.is_destroyed()).cloned()
    }

    /// The window's rectangle on the screen and its monitor's work area, in pixels.
    pub(crate) fn place(&self) -> (Rect, Option<Rect>) {
        let p = lock(&self.0.native.place);
        (p.outer(), Some(p.work))
    }

    pub(crate) fn xid(&self) -> u32 {
        self.0.native.xid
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

/// The user drags the window.
#[derive(Clone, Copy)]
struct Drag {
    /// Where the pointer and the window were when the button went down.
    pointer: (i32, i32),
    window: (i32, i32),
    /// The pointer has moved since: it is no click.
    moving: bool,
}

struct Timer {
    f: Rc<dyn Fn()>,
    every: Duration,
    due: Instant,
}

// No RefCell here may stay borrowed while a callback runs: callbacks use them again.
pub(crate) struct Inner {
    handle: WindowHandle,
    pub display: Rc<Display>,
    options: Options,
    /// The wanted client size in DIPs.
    client: Cell<(i32, i32)>,
    /// The client size in pixels everything is laid out for: the wanted one, unless
    /// the screen is too small or the window manager gave another.
    agreed: Cell<(i32, i32)>,
    /// The size the X window has.
    actual: Cell<(i32, i32)>,
    /// The size asked for and the one given when they last stayed different.
    disputed: Cell<Option<[(i32, i32); 2]>>,
    pub dpi: Cell<u32>,
    /// The font of controls without their own.
    font: Cell<&'static Font>,
    palette: Cell<Palette>,
    /// Never removed from; a control's ID is its index + FIRST_CONTROL.
    pub controls: RefCell<Vec<Control>>,
    pub cards: RefCell<Vec<Card>>,
    /// The default button's ID, 0 for none.
    pub default_id: Cell<u16>,
    pub tray: Tray,
    on_close: Callback<dyn Fn()>,
    on_session_end: Callback<dyn Fn()>,
    on_resize: Callback<dyn Fn(i32, i32)>,
    timers: RefCell<HashMap<usize, Timer>>,
    next_timer: Cell<usize>,
    /// What `bind` keeps.
    pub states: States,
    /// Run when the window is gone.
    on_destroy: RefCell<Vec<Box<dyn FnOnce()>>>,

    owned: Cell<bool>,
    visible: Cell<bool>,
    /// Bring it to the front and give it the keyboard once the server shows it.
    activate_on_map: Cell<bool>,
    /// The program chose a place, so the window manager does not.
    placed: Cell<bool>,
    /// The window manager put it into a frame.
    framed: Cell<bool>,
    /// Its place must be asked for: the server told it relative to the frame.
    moved: Cell<bool>,
    /// It has the keyboard focus among the desktop's windows.
    active: Cell<bool>,
    urgent: Cell<bool>,

    /// The control with the keyboard focus.
    focus: Cell<Option<u16>>,
    /// The keyboard was used to move around, so the focus is shown.
    pub show_focus: Cell<bool>,
    /// When the window got the keyboard, or a key other than one that clicks a button.
    typed: Cell<Instant>,
    /// The button the Space bar holds down, and the key.
    space_down: Cell<Option<(u16, u8)>>,
    /// The control the mouse is over, and the one its left button went down on.
    hovered: Cell<Option<u16>>,
    captured: Cell<Option<u16>>,
    text_pointer: Cell<bool>,
    /// The user can drag the window by its button.
    pub draggable: Cell<bool>,
    drag: Cell<Option<Drag>>,

    canvas: RefCell<Canvas>,
    /// The part of the canvas that must be drawn again.
    dirty: Cell<Rect>,
    /// How often something was drawn (for tests).
    pub paints: Cell<u32>,
}

thread_local! {
    /// This thread's windows by [`Native::id`].
    static WINDOWS: RefCell<HashMap<u64, Window>> = RefCell::default();
}

/// Every window of the process.
static ALL_WINDOWS: Mutex<BTreeMap<u64, WindowHandle>> = Mutex::new(BTreeMap::new());

pub(crate) fn windows() -> Vec<WindowHandle> {
    lock(&ALL_WINDOWS).values().cloned().collect()
}

/// The frame of the last window that got one: a guess for the next.
static LAST_FRAME: Mutex<Option<Rect>> = Mutex::new(None);

/// The primary monitor's work area (the screen less the panels) in pixels.
pub(crate) fn primary_work_area() -> Option<Rect> {
    Some(Display::get().ok()?.primary_monitor().work)
}

impl Window {
    /// Creates a window, hidden until [`Window::run`] shows it. Add its controls
    /// (Tab moves in the order they are made), set the callbacks, then call `run`
    /// on the same thread.
    pub fn new(o: Options) -> io::Result<Window> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let display = Display::get()?;
        let dpi = match dpi_for_test() {
            0 => display.dpi(),
            d => d,
        };
        let font = window_font(dpi).ok_or_else(|| {
            let why = "there is no font on this PC to write with: install one, such as DejaVu Sans (fonts-dejavu-core)";
            io::Error::new(io::ErrorKind::NotFound, why)
        })?;
        let palette = current_palette();
        let xid = display.conn.generate_id().map_err(failed)?;
        let events = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE
            | EventMask::FOCUS_CHANGE
            | EventMask::KEYMAP_STATE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW;
        let aux = CreateWindowAux::new()
            .event_mask(events)
            .bit_gravity(Gravity::NORTH_WEST)
            .background_pixel(display.pixel(palette.background))
            .cursor(display.arrow_cursor.get());
        let class = WindowClass::INPUT_OUTPUT;
        let created =
            display.conn.create_window(display.depth, xid, display.root, 0, 0, 8, 8, 0, class, display.visual, &aux);
        created.map_err(failed)?.check().map_err(failed)?;

        let native = Native {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            xid,
            thread: std::thread::current().id(),
            waker: display.waker.clone(),
            place: Mutex::new(Place { client: EMPTY, frame: EMPTY, work: EMPTY, minimized: false }),
            dialogs: Mutex::default(),
        };
        let id = native.id;
        let w = Window(Rc::new(Inner {
            handle: WindowHandle::new(native),
            client: Cell::new((o.width, o.height)),
            agreed: Cell::default(),
            actual: Cell::new((8, 8)),
            disputed: Cell::default(),
            dpi: Cell::new(dpi),
            font: Cell::new(font),
            palette: Cell::new(palette),
            controls: RefCell::default(),
            cards: RefCell::default(),
            default_id: Cell::new(0),
            tray: Tray::default(),
            on_close: RefCell::default(),
            on_session_end: RefCell::default(),
            on_resize: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::new(MINIMIZE_TIMER + 1),
            states: RefCell::default(),
            on_destroy: RefCell::default(),
            owned: Cell::default(),
            visible: Cell::default(),
            activate_on_map: Cell::default(),
            placed: Cell::default(),
            framed: Cell::default(),
            moved: Cell::default(),
            active: Cell::default(),
            urgent: Cell::default(),
            focus: Cell::default(),
            show_focus: Cell::default(),
            typed: Cell::new(Instant::now()),
            space_down: Cell::default(),
            hovered: Cell::default(),
            captured: Cell::default(),
            text_pointer: Cell::default(),
            draggable: Cell::default(),
            drag: Cell::default(),
            canvas: RefCell::new(Canvas::new(8, 8)),
            dirty: Cell::new(EMPTY),
            paints: Cell::default(),
            display: display.clone(),
            options: o,
        }));
        WINDOWS.with(|m| m.borrow_mut().insert(id, w.clone()));
        display.add_window(xid, &w);
        lock(&ALL_WINDOWS).insert(id, w.handle().clone());
        w.describe();
        // In the middle of the screen, unless the window manager places it.
        let work = display.primary_monitor().work;
        let frame = w.guess_frame();
        let ((cx, cy), (ww, wh)) = ((w.px(w.0.client.get().0), w.px(w.0.client.get().1)), size(&work));
        let (x, y) = (work.left + ((ww - cx) / 2).max(0), work.top + frame.top + ((wh - cy - frame.top) / 2).max(0));
        w.set_place(|p| *p = Place { client: rect(x, y, x + 8, y + 8), frame, work, minimized: false });
        w.resize();
        w.configure(w.place().client, work, true);
        Ok(w)
    }

    /// Tells the window manager what kind of window it is.
    fn describe(&self) {
        let (d, xid, o) = (&self.0.display, self.xid(), &self.0.options);
        let (c, a) = (&d.conn, &d.atoms);
        // A failure shows in the loop as a lost connection.
        let class = format!("{WM_CLASS}\0{WM_CLASS}\0");
        let _ = c.change_property8(PropMode::REPLACE, xid, AtomEnum::WM_CLASS, AtomEnum::STRING, class.as_bytes());
        let protocols = [a.WM_DELETE_WINDOW, a._NET_WM_PING];
        let _ = c.change_property32(PropMode::REPLACE, xid, a.WM_PROTOCOLS, AtomEnum::ATOM, &protocols);
        let host = rustix::system::uname();
        let host = host.nodename().to_bytes();
        let _ = c.change_property8(PropMode::REPLACE, xid, AtomEnum::WM_CLIENT_MACHINE, AtomEnum::STRING, host);
        let pid = [std::process::id()];
        let _ = c.change_property32(PropMode::REPLACE, xid, a._NET_WM_PID, AtomEnum::CARDINAL, &pid);
        self.set_type();
        // Functions and decorations of Motif, which window managers still follow.
        let (functions, decorations) = match (o.popup, o.no_minimize) {
            (true, _) => (0, 0),
            (_, true) => (4 | 32, 2 | 8 | 16),  // move, close; border, title, menu
            _ => (4 | 8 | 32, 2 | 8 | 16 | 32), // and minimise
        };
        let flags = if o.popup { 2 } else { 1 | 2 };
        let hints = [flags, functions, decorations, 0, 0];
        let _ = c.change_property32(PropMode::REPLACE, xid, a._MOTIF_WM_HINTS, a._MOTIF_WM_HINTS, &hints);
        self.set_hints();
        let icon = app_icon(AppIcon::App);
        let mut data = Vec::new();
        for picture in icon.iter().filter(|i| i.size < 100 || c.maximum_request_bytes() > 1 << 20) {
            data.extend([picture.size as u32, picture.size as u32]);
            let px = picture.rgba.as_chunks::<4>().0.iter();
            data.extend(px.map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]])));
        }
        let _ = c.change_property32(PropMode::REPLACE, xid, a._NET_WM_ICON, AtomEnum::CARDINAL, &data);
        self.set_title(&o.title);
    }

    fn set_type(&self) {
        let (d, dialog) = (&self.0.display, self.0.owned.get() || self.0.options.no_minimize);
        let a = &d.atoms;
        let kind = [if dialog { a._NET_WM_WINDOW_TYPE_DIALOG } else { a._NET_WM_WINDOW_TYPE_NORMAL }];
        let name = a._NET_WM_WINDOW_TYPE;
        let _ = d.conn.change_property32(PropMode::REPLACE, self.xid(), name, AtomEnum::ATOM, &kind);
    }

    fn set_hints(&self) {
        let hints = WmHints {
            input: Some(true),
            initial_state: Some(WmHintsState::Normal),
            urgent: self.0.urgent.get(),
            ..WmHints::new()
        };
        let _ = hints.set(&self.0.display.conn, self.xid());
    }

    /// Shows the window (unless [`Options::hidden`]) and handles its events until
    /// it is destroyed.
    pub fn run(&self) {
        thread_local! {
            /// The windows whose loops run on this thread, the innermost last.
            static RUNNING: RefCell<Vec<WindowHandle>> = RefCell::default();
        }
        if !self.0.options.hidden && !self.is_destroyed() {
            let quiet = self.0.options.quiet;
            if quiet {
                self.set_urgent(true);
            }
            self.show_window(!quiet);
        }
        RUNNING.with(|r| r.borrow_mut().push(self.handle().clone()));
        /// On Windows a panic cannot leave a window procedure: it ends the program. It must
        /// here, too, or the window would stay on the screen, dead, and what its buttons
        /// can end would go on.
        struct EndProgram;
        impl Drop for EndProgram {
            fn drop(&mut self) {
                std::process::abort();
            }
        }
        let on_panic = EndProgram;
        // A loop around this one whose window is gone must return, so this one does.
        self.0.display.clone().run_until(&|| RUNNING.with(|r| r.borrow().iter().any(WindowHandle::is_destroyed)));
        std::mem::forget(on_panic);
        RUNNING.with(|r| r.borrow_mut().pop());
    }

    /// The handle other threads reach the window with.
    pub fn handle(&self) -> &WindowHandle {
        &self.0.handle
    }

    pub(crate) fn xid(&self) -> u32 {
        self.handle().xid()
    }

    /// Sets what happens when the user closes the window (the close box, Alt+F4,
    /// or Esc with [`Options::esc_closes`]). The window stays until `destroy`.
    /// Without this, closing destroys the window.
    pub fn set_on_close(&self, f: impl Fn() + 'static) {
        let old = self.0.on_close.replace(Some(Rc::new(f)));
        drop(old); // not while borrowed
    }

    /// Sets what happens when the desktop session ends (the X server is gone). The
    /// window is destroyed after it, so [`Window::run`] returns.
    pub fn set_on_session_end(&self, f: impl Fn() + 'static) {
        let old = self.0.on_session_end.replace(Some(Rc::new(f)));
        drop(old);
    }

    /// Sets what is called with the new client size in DIPs when it changes because
    /// of the scaling, or because the window manager gives the window another size.
    pub fn set_on_resize(&self, f: impl Fn(i32, i32) + 'static) {
        let old = self.0.on_resize.replace(Some(Rc::new(f)));
        drop(old);
    }

    /// Makes the window an owned one: it stays above `owner` and goes with it.
    pub(crate) fn set_owner(&self, owner: &WindowHandle) {
        let d = &self.0.display;
        self.0.owned.set(true);
        self.set_type();
        let (name, kind) = (AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW);
        let _ = d.conn.change_property32(PropMode::REPLACE, self.xid(), name, kind, &[owner.xid()]);
        let w = Rc::downgrade(&self.0);
        self.on_cancelled(owner.destroyed(), move || {
            if let Some(w) = w.upgrade() {
                Window(w).destroy();
            }
        });
    }

    /// Ends the message loop around this window's. Here that loop sees by itself that
    /// its window is gone.
    pub(crate) fn quit_outer_loop(&self) {}

    /// Runs `f` when the window is destroyed.
    pub(crate) fn on_destroy(&self, f: impl FnOnce() + 'static) {
        self.0.on_destroy.borrow_mut().push(Box::new(f));
    }

    // --- timers ---

    pub(crate) fn new_timer_id(&self) -> usize {
        self.0.next_timer.replace(self.0.next_timer.get() + 1)
    }

    /// Calls `f` every `interval` until `kill_timer`.
    pub(crate) fn set_timer(&self, id: usize, interval: Duration, f: impl Fn() + 'static) {
        let old = (!self.is_destroyed()).then(|| {
            let timer = Timer { f: Rc::new(f), every: interval, due: due_in(interval) };
            self.0.timers.borrow_mut().insert(id, timer)
        });
        drop(old);
    }

    pub(crate) fn arm_timer(&self, id: usize, interval: Duration) {
        if let Some(t) = self.0.timers.borrow_mut().get_mut(&id) {
            (t.every, t.due) = (interval, due_in(interval));
        }
    }

    pub(crate) fn kill_timer(&self, id: usize) {
        let old = self.0.timers.borrow_mut().remove(&id);
        drop(old);
    }

    /// When the next timer is due.
    pub(crate) fn next_timer(&self) -> Option<Instant> {
        self.0.timers.borrow().values().map(|t| t.due).min()
    }

    pub(crate) fn run_due_timers(&self) {
        let now = Instant::now();
        let due = |t: &Timer| t.due <= now;
        let ids: Vec<_> = self.0.timers.borrow().iter().filter(|(_, t)| due(t)).map(|(id, _)| *id).collect();
        for id in ids {
            // An earlier one may have changed it.
            let f = self.0.timers.borrow_mut().get_mut(&id).filter(|t| due(t)).map(|t| {
                t.due = now + t.every;
                t.f.clone()
            });
            if let Some(f) = f {
                f();
            }
        }
    }

    // --- size and place ---

    fn place(&self) -> Place {
        *lock(&self.handle().0.native.place)
    }

    fn set_place(&self, change: impl FnOnce(&mut Place)) {
        change(&mut lock(&self.handle().0.native.place));
    }

    /// The frame the window manager will likely give the window.
    fn guess_frame(&self) -> Rect {
        if self.0.options.popup || !self.0.display.managed.get() {
            return EMPTY;
        }
        lock(&LAST_FRAME).unwrap_or(rect(0, self.px(TITLE_BAR), 0, 0))
    }

    /// Sets the window's size so its client area is the wanted size at the current DPI,
    /// shrunk if needed so the window fits in its monitor's work area (the screen less
    /// the panels), and moves it inside that area.
    fn resize(&self) {
        let (w, h) = self.0.client.get();
        let p = self.place();
        let (l, t, r, b) = (p.frame.left, p.frame.top, p.frame.right, p.frame.bottom);
        let work = self.0.display.monitor_of(&p.client).work;
        let cx = self.px(w).min(work.right - work.left - l - r).max(1);
        let cy = self.px(h).min(work.bottom - work.top - t - b).max(1);
        let x = p.client.left.min(work.right - r - cx).max(work.left + l);
        let y = p.client.top.min(work.bottom - b - cy).max(work.top + t);
        self.0.agreed.set((cx, cy));
        self.configure(rect(x, y, x + cx, y + cy), work, false);
        self.invalidate_all();
    }

    /// Asks for the client area `to`. `place` asks for its place even if the window seems
    /// to be there: the server may still be moving it.
    fn configure(&self, to: Rect, work: Rect, place: bool) {
        if self.is_destroyed() {
            return;
        }
        let from = self.place();
        self.set_place(|p| (p.client, p.work) = (to, work));
        self.set_size_hints();
        let ((w, h), old) = (size(&to), size(&from.client));
        let (moves, sizes) = (
            place || (to.left, to.top) != (from.client.left, from.client.top),
            (w, h) != old || (w, h) != self.0.actual.get(),
        );
        let mut aux = ConfigureWindowAux::new();
        if moves {
            // With a window manager, the place of the frame.
            aux = aux.x(to.left - from.frame.left).y(to.top - from.frame.top);
        }
        if sizes {
            aux = aux.width(w as u32).height(h as u32);
        }
        if moves || sizes {
            let _ = self.0.display.conn.configure_window(self.xid(), &aux);
        }
    }

    fn set_size_hints(&self) {
        let (p, (w, h)) = (self.place().outer(), self.0.agreed.get());
        let mut hints = WmSizeHints {
            min_size: Some((w, h)),
            max_size: Some((w, h)),
            win_gravity: Some(Gravity::NORTH_WEST),
            ..WmSizeHints::new()
        };
        if self.0.placed.get() {
            // As if the user had chosen it: window managers doubt a program's choice.
            hints.position = Some((WmSizeHintsSpecification::UserSpecified, p.left, p.top));
        }
        let _ = hints.set_normal_hints(&self.0.display.conn, self.xid());
    }

    /// Moves the window's top-left corner to `x`, `y` pixels (screen coordinates,
    /// negative on a monitor left of or above the primary one), keeping its size.
    pub fn move_to(&self, x: i32, y: i32) {
        self.0.placed.set(true);
        let p = self.place();
        let ((w, h), l, t) = (self.0.agreed.get(), x + p.frame.left, y + p.frame.top);
        let to = rect(l, t, l + w, t + h);
        self.configure(to, self.0.display.monitor_of(&to).work, true);
    }

    /// Moves the window to the top centre of the primary monitor's work area,
    /// keeping its size.
    pub fn move_top_centre(&self) {
        let work = self.0.display.primary_monitor().work;
        let (cx, _) = self.window_size_px();
        self.move_to(work.left + (work.right - work.left - cx) / 2, work.top);
    }

    /// Moves the window to the centre of the primary monitor's work area, keeping
    /// its size.
    pub fn move_centre(&self) {
        let work = self.0.display.primary_monitor().work;
        let ((cx, cy), (ww, wh)) = (self.window_size_px(), size(&work));
        self.move_to(work.left + (ww - cx) / 2, work.top + ((wh - cy) / 2).max(0));
    }

    /// Makes the client area `cx` x `cy` DIPs (shrunk to fit the work area, as at
    /// creation). It does not move the controls.
    pub fn set_client_size(&self, cx: i32, cy: i32) {
        self.0.client.set((cx, cy));
        self.resize();
    }

    /// The size of the client area in DIPs. It is the wanted size unless the window had
    /// to be made smaller to fit the screen, or the window manager gave it another.
    pub fn client_size(&self) -> (i32, i32) {
        let (cx, cy) = self.client_size_px();
        let dpi = self.0.dpi.get() as i32;
        (cx * 96 / dpi, cy * 96 / dpi)
    }

    pub(crate) fn client_size_px(&self) -> (i32, i32) {
        if self.is_destroyed() {
            return (0, 0);
        }
        self.0.agreed.get()
    }

    /// The size of the whole window (frame included) in pixels.
    pub(crate) fn window_size_px(&self) -> (i32, i32) {
        size(&self.place().outer())
    }

    /// DIPs in pixels at the window's DPI.
    pub(crate) fn px(&self, dips: i32) -> i32 {
        scale(dips, self.0.dpi.get())
    }

    /// The width of a 1 DIP border in pixels.
    pub(crate) fn border(&self) -> i32 {
        self.px(1).max(1)
    }

    /// Lays the window out again for `dpi`: it resizes the window and gives every
    /// control its place and font for it.
    pub(crate) fn set_dpi(&self, dpi: u32) {
        self.0.dpi.set(dpi);
        if let Some(font) = window_font(dpi) {
            self.0.font.set(font);
        }
        self.resize();
        for c in self.controls() {
            c.layout_changed();
        }
        self.resized();
    }

    /// Tells the program the client size.
    fn resized(&self) {
        self.invalidate_all();
        let on_resize = self.0.on_resize.borrow().clone();
        if let Some(f) = on_resize {
            let (cx, cy) = self.client_size();
            f(cx, cy);
        }
    }

    /// The server placed the X window; `true_place` if it is told on the screen, not
    /// within a frame.
    pub(crate) fn configured(&self, e: &ConfigureNotifyEvent, true_place: bool) {
        let (w, h) = (i32::from(e.width), i32::from(e.height));
        if true_place || !self.0.framed.get() {
            self.moved_to(e.x.into(), e.y.into());
        } else {
            self.0.moved.set(true);
        }
        if true_place {
            return; // the server itself tells the size, in another event
        }
        if self.0.actual.replace((w, h)) != (w, h) {
            self.0.canvas.replace(Canvas::new(w, h));
            self.invalidate_all();
        }
        if (w, h) == self.0.agreed.get() {
            return self.kill_timer(SIZE_TIMER);
        }
        let me = Rc::downgrade(&self.0);
        self.set_timer(SIZE_TIMER, SIZE_DISPUTE, move || {
            if let Some(w) = me.upgrade() {
                Window(w).accept_size();
            }
        });
    }

    /// The window manager keeps the window at another size than the wanted: it is laid
    /// out for that one.
    fn accept_size(&self) {
        self.kill_timer(SIZE_TIMER);
        let (asked, given) = (self.0.agreed.get(), self.0.actual.get());
        if asked == given {
            return;
        }
        self.0.agreed.set(given);
        self.set_place(|p| {
            p.client = rect(p.client.left, p.client.top, p.client.left + given.0, p.client.top + given.1)
        });
        // The program may ask for its size again, in vain: it is told once.
        if self.0.disputed.replace(Some([asked, given])) != Some([asked, given]) {
            self.resized();
        }
    }

    fn moved_to(&self, x: i32, y: i32) {
        let ((w, h), old) = (self.0.agreed.get(), self.place());
        if (old.client.left, old.client.top) == (x, y) {
            return;
        }
        let client = rect(x, y, x + w, y + h);
        let work = self.0.display.monitor_of(&client).work;
        self.set_place(|p| (p.client, p.work) = (client, work));
    }

    /// Makes the window believe it is somewhere else, for tests.
    #[cfg(test)]
    pub(crate) fn lose_place(&self) {
        self.moved_to(0, 0);
    }

    pub(crate) fn reparented(&self, parent: u32) {
        self.0.framed.set(parent != self.0.display.root);
        self.0.moved.set(true);
    }

    /// Asks where the window is, once for many moves.
    fn update_place(&self) {
        if self.0.moved.replace(false) {
            let d = &self.0.display;
            let at = d.conn.translate_coordinates(self.xid(), d.root, 0, 0).ok().and_then(|c| c.reply().ok());
            if let Some(at) = at {
                self.moved_to(at.dst_x.into(), at.dst_y.into());
            }
        }
    }

    pub(crate) fn panels_changed(&self) {
        let work = self.0.display.monitor_of(&self.place().client).work;
        self.set_place(|p| p.work = work);
        if self.0.draggable.get() {
            // The button that stands in for the tray must stay in reach.
            let (r, (cx, cy)) = (self.handle().place().0, self.window_size_px());
            let x = r.left.min(work.right - cx).max(work.left);
            let y = r.top.min(work.bottom - cy).max(work.top);
            if (x, y) != (r.left, r.top) {
                self.move_to(x, y);
            }
        }
    }

    pub(crate) fn property_changed(&self, name: u32) {
        let (d, a) = (&self.0.display, &self.0.display.atoms);
        if name == a._NET_FRAME_EXTENTS {
            if let [l, r, t, b] = d.property(self.xid(), name)[..] {
                let of = |v: u32| i32::try_from(v).unwrap_or(0).min(1000);
                let frame = rect(of(l), of(t), of(r), of(b));
                self.set_place(|p| p.frame = frame);
                if !self.0.options.popup && frame.top > 0 {
                    *lock(&LAST_FRAME) = Some(frame);
                }
            }
        } else if name == a.WM_STATE {
            self.check_minimized();
        }
    }

    /// Reads from the window manager whether the window is minimised.
    fn check_minimized(&self) {
        match self.0.display.property(self.xid(), self.0.display.atoms.WM_STATE).first() {
            Some(3) => self.set_place(|p| p.minimized = true),
            Some(1) => self.set_place(|p| p.minimized = false),
            _ => {} // hidden
        }
    }

    // --- showing ---

    pub fn set_title(&self, s: &str) {
        if self.is_destroyed() {
            return;
        }
        let (d, xid) = (&self.0.display, self.xid());
        let (c, a) = (&d.conn, &d.atoms);
        let s = s.replace('\0', "");
        for name in [a._NET_WM_NAME, a._NET_WM_ICON_NAME] {
            let _ = c.change_property8(PropMode::REPLACE, xid, name, a.UTF8_STRING, s.as_bytes());
        }
        // For old programs, which know Latin-1 only.
        let latin: Vec<u8> = s.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect();
        let _ = c.change_property8(PropMode::REPLACE, xid, AtomEnum::WM_NAME, AtomEnum::STRING, &latin);
    }

    pub(crate) fn title(&self) -> String {
        let (d, a) = (&self.0.display, &self.0.display.atoms);
        let reply = d.conn.get_property(false, self.xid(), a._NET_WM_NAME, a.UTF8_STRING, 0, 1024).ok();
        reply.and_then(|r| r.reply().ok()).map(|r| String::from_utf8_lossy(&r.value).into_owned()).unwrap_or_default()
    }

    /// Draws the user's attention: it restores the window if it is minimised, tries to
    /// bring it to the front and marks it in the taskbar until it is in front. A hidden
    /// window is left alone, and an [`Options::quiet`] one does not take the keyboard.
    pub fn flash(&self) {
        if !self.is_visible() {
            return;
        }
        if self.is_minimized() {
            self.show_window(false);
        }
        if !self.0.active.get() {
            self.set_urgent(true);
        }
        if !self.0.options.quiet {
            self.activate();
        } else if !self.0.display.managed.get() {
            self.raise();
        }
    }

    fn set_urgent(&self, on: bool) {
        if self.0.urgent.replace(on) == on {
            return;
        }
        self.set_hints();
        let a = &self.0.display.atoms;
        let data = [on.into(), a._NET_WM_STATE_DEMANDS_ATTENTION, 0, 1, 0];
        self.0.display.tell_manager(self.xid(), a._NET_WM_STATE, data);
    }

    /// Puts the window above the others.
    fn raise(&self) {
        let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        let _ = self.0.display.conn.configure_window(self.xid(), &above);
    }

    /// Asks for the window to come to the front and get the keyboard.
    pub(crate) fn activate(&self) {
        let d = &self.0.display;
        if d.managed.get() {
            d.tell_manager(self.xid(), d.atoms._NET_ACTIVE_WINDOW, [1, d.time.get(), 0, 0, 0]);
            return;
        }
        self.raise();
        // An error if the window is not on the screen yet; `mapped` tries again.
        let _ = d.conn.set_input_focus(InputFocus::PARENT, self.xid(), x11rb::CURRENT_TIME);
    }

    /// Gives the keyboard to `dialog`, which the user must answer first, and shows it in
    /// front. The user has just done something in this window.
    fn pass_focus(&self, dialog: &WindowHandle) {
        let time = self.0.display.time.get();
        dialog.post(move |w| {
            let d = &w.0.display;
            d.time.set(time);
            w.flash();
            // Window managers may refuse to change the active window, but a program may pass
            // the keyboard on among its own windows.
            w.raise();
            let _ = d.conn.set_input_focus(InputFocus::PARENT, w.xid(), x11rb::CURRENT_TIME);
        });
    }

    /// The server shows the window.
    pub(crate) fn mapped(&self) {
        // The window manager may have moved its frame since it put the window into it, which
        // the window is not told.
        self.0.moved.set(true);
        if self.0.activate_on_map.replace(false) {
            self.activate();
        }
    }

    fn show_window(&self, activate: bool) {
        if self.is_destroyed() {
            return;
        }
        let d = &self.0.display;
        let (c, a, xid, o) = (&d.conn, &d.atoms, self.xid(), &self.0.options);
        let shown = self.0.visible.replace(true);
        if shown && !self.is_minimized() {
            if activate {
                self.activate();
            }
            return;
        }
        self.kill_timer(MINIMIZE_TIMER);
        self.set_place(|p| p.minimized = false);
        if !shown {
            // The window manager forgets the state of a hidden window.
            let mut state = Vec::new();
            if o.top_most {
                state.push(a._NET_WM_STATE_ABOVE);
            }
            if o.popup {
                state.extend([a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER, a._NET_WM_STATE_STICKY]);
                // On every desktop.
                let _ = c.change_property32(PropMode::REPLACE, xid, a._NET_WM_DESKTOP, AtomEnum::CARDINAL, &[!0]);
            }
            if self.0.owned.get() {
                state.push(a._NET_WM_STATE_MODAL);
            }
            if self.0.urgent.get() {
                state.push(a._NET_WM_STATE_DEMANDS_ATTENTION);
            }
            let _ = c.change_property32(PropMode::REPLACE, xid, a._NET_WM_STATE, AtomEnum::ATOM, &state);
            self.set_size_hints();
        }
        if activate {
            let _ = c.delete_property(xid, a._NET_WM_USER_TIME);
        } else {
            // Zero: the window does not want the keyboard when it appears.
            let _ = c.change_property32(PropMode::REPLACE, xid, a._NET_WM_USER_TIME, AtomEnum::CARDINAL, &[0]);
        }
        self.0.activate_on_map.set(activate);
        if !d.managed.get() {
            self.raise();
        }
        let _ = c.map_window(xid);
        let _ = c.flush();
    }

    /// Shows the window, restoring it if it is minimised, without taking the
    /// keyboard focus from the window that has it.
    pub fn show(&self) {
        self.show_window(false);
    }

    /// Hides the window; it stays until `destroy`, and `show` shows it again.
    pub fn hide(&self) {
        if self.is_destroyed() || !self.0.visible.replace(false) {
            return;
        }
        self.set_place(|p| p.minimized = false);
        self.unmap();
    }

    fn unmap(&self) {
        let (d, xid) = (&self.0.display, self.xid());
        let _ = d.conn.unmap_window(xid);
        // Tells a window manager that had the window minimised (and so unmapped).
        let gone = UnmapNotifyEvent {
            response_type: UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event: d.root,
            window: xid,
            from_configure: false,
        };
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = d.conn.send_event(false, d.root, mask, gone);
        let _ = d.conn.flush();
        self.set_active(false);
        self.pointer_left();
    }

    /// Minimises the window (it stays on the taskbar) and activates the next one;
    /// `show` restores it.
    pub fn minimize(&self) {
        if self.is_destroyed() {
            return;
        }
        if !self.is_visible() {
            self.show_window(false);
        }
        self.set_place(|p| p.minimized = true);
        let d = &self.0.display;
        if !d.managed.get() {
            let _ = d.conn.unmap_window(self.xid());
            return self.set_active(false);
        }
        d.tell_manager(self.xid(), d.atoms.WM_CHANGE_STATE, [3, 0, 0, 0, 0]);
        let _ = d.conn.flush();
        // Not every window manager can.
        let me = Rc::downgrade(&self.0);
        self.set_timer(MINIMIZE_TIMER, MINIMIZE_TIME, move || {
            if let Some(w) = me.upgrade().map(Window) {
                w.kill_timer(MINIMIZE_TIMER);
                w.check_minimized();
            }
        });
    }

    pub fn is_minimized(&self) -> bool {
        self.handle().is_minimized()
    }

    /// Whether the window is shown (even if minimised).
    pub fn is_visible(&self) -> bool {
        self.0.visible.get() && !self.is_destroyed()
    }

    /// Shows the window in front again, for a click on the tray icon.
    pub(crate) fn restore(&self) {
        self.show_window(true);
    }

    // --- controls ---

    /// The controls, in the order they were made.
    pub(crate) fn controls(&self) -> Vec<Control> {
        self.0.controls.borrow().clone()
    }

    pub(crate) fn control(&self, id: u16) -> Option<Control> {
        self.0.controls.borrow().iter().find(|c| c.id() == id).cloned()
    }

    /// Leaves the window without a default button: Enter clicks nothing.
    pub fn clear_default(&self) {
        self.0.default_id.set(0);
    }

    /// Whether the window has a default button.
    pub fn has_default(&self) -> bool {
        self.0.default_id.get() != 0
    }

    /// The controls Tab moves through, in order.
    fn tab_stops(&self) -> Vec<Control> {
        self.controls().into_iter().filter(Control::takes_focus).collect()
    }

    /// The texts of the controls Tab moves through, in order: the visible, enabled
    /// controls with a tab stop, in the order they were made. For tests.
    pub fn tab_order(&self) -> Vec<String> {
        self.tab_stops().iter().map(Control::text).collect()
    }

    /// The font of controls without their own.
    pub(crate) fn font(&self) -> &'static Font {
        self.0.font.get()
    }

    // --- the keyboard focus ---

    pub(crate) fn focused(&self) -> Option<Control> {
        self.control(self.0.focus.get()?)
    }

    pub(crate) fn focus_id(&self) -> Option<u16> {
        self.0.focus.get()
    }

    /// Whether the user sees which control has the focus.
    pub(crate) fn focus_shown(&self) -> bool {
        self.0.show_focus.get() && self.0.active.get()
    }

    pub(crate) fn set_focus(&self, c: Option<&Control>) {
        let (old, id) = (self.focused(), c.map(Control::id));
        if self.0.focus.replace(id) == id {
            return;
        }
        self.0.space_down.set(None);
        for c in old.iter().chain(c) {
            c.redraw();
        }
    }

    /// Moves the focus to the next or previous control; past the last comes the first.
    fn move_focus(&self, forward: bool) {
        let stops = self.tab_stops();
        let n = stops.len();
        let at = stops.iter().position(|c| Some(c.id()) == self.0.focus.get());
        let next = match (at, forward) {
            _ if n == 0 => return,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.use_keyboard();
        self.set_focus(Some(&stops[next]));
        stops[next].focused_by_tab();
    }

    /// Shows the focus from now on.
    fn use_keyboard(&self) {
        if !self.0.show_focus.replace(true) {
            if let Some(c) = self.focused() {
                c.redraw();
            }
        }
    }

    /// The window got or lost the keyboard focus of the desktop.
    pub(crate) fn set_active(&self, on: bool) {
        if self.0.active.replace(on) == on {
            return;
        }
        if on {
            self.set_urgent(false);
            self.0.typed.set(Instant::now());
        }
        self.0.space_down.set(None);
        if let Some(c) = self.focused() {
            c.redraw();
        }
    }

    // --- the user's input ---

    /// Notes the time of the user's last action, by which window managers judge which
    /// window may come to the front.
    fn user_acted(&self) {
        let (d, time) = (&self.0.display, [self.0.display.time.get()]);
        let name = d.atoms._NET_WM_USER_TIME;
        let _ = d.conn.change_property32(PropMode::REPLACE, self.xid(), name, AtomEnum::CARDINAL, &time);
    }

    /// The control the user may use; none while a dialog is open.
    fn usable(&self, id: Option<u16>) -> Option<Control> {
        self.control(id?).filter(|c| c.is_visible() && c.is_enabled())
    }

    pub(crate) fn key(&self, k: Key) {
        self.user_acted();
        if let Some(dialog) = self.handle().blocked_by() {
            return self.pass_focus(&dialog);
        }
        if k.alt {
            // The window manager does it, except for a window without a frame.
            if k.code == Code::F4 && self.0.options.popup {
                self.close();
            }
            return;
        }
        let c = self.usable(self.0.focus.get());
        let kind = c.as_ref().map(|c| c.0.kind);
        let on_button = matches!(kind, Some(Kind::Button | Kind::CheckBox));
        let paused = self.0.typed.get().elapsed() >= TYPING_PAUSE;
        if !(on_button && k.code == Code::Char(' ')) {
            self.0.typed.set(Instant::now());
        }
        match k.code {
            Code::Tab if !k.ctrl => return self.move_focus(!k.shift),
            Code::Escape if !k.held && self.0.options.esc_closes => return self.close(),
            Code::Escape => return,
            Code::Enter if !c.as_ref().is_some_and(Control::wants_enter) => {
                if k.held || !self.has_default() {
                    return;
                }
                // The button with the focus, else the default one.
                let button = c.filter(|c| c.0.kind == Kind::Button).or_else(|| self.control(self.0.default_id.get()));
                if let Some(c) = button {
                    c.clicked();
                }
                return;
            }
            Code::Char(' ') if on_button => {
                // The click comes when the key goes up again. A key that was down before
                // the window got the focus was not meant for it.
                let careful = |c: &Control| c.0.careful.get() || self.0.options.quiet;
                if let Some(c) = c.filter(|c| !k.held && (paused || !careful(c))) {
                    self.0.space_down.set(Some((c.id(), k.raw)));
                    c.redraw();
                }
                return;
            }
            Code::Right | Code::Down if on_button => return self.move_focus(true),
            Code::Left | Code::Up if on_button => return self.move_focus(false),
            _ => {}
        }
        if let Some(c) = c {
            if matches!(k.code, Code::Up | Code::Down | Code::Home | Code::End | Code::PageUp | Code::PageDown) {
                self.use_keyboard();
            }
            c.key(k);
        }
    }

    pub(crate) fn key_up(&self, raw: u8) {
        let Some((id, _)) = self.0.space_down.get().filter(|d| d.1 == raw) else { return };
        self.0.space_down.set(None);
        if self.handle().blocked_by().is_some() {
            return;
        }
        if let Some(c) = self.usable(Some(id)) {
            c.redraw();
            c.click();
        }
    }

    /// Whether the button is held down, by the mouse over it or the Space bar.
    pub(crate) fn is_pressed(&self, id: u16) -> bool {
        self.0.space_down.get().is_some_and(|d| d.0 == id)
            || self.0.captured.get() == Some(id) && self.0.hovered.get() == Some(id)
    }

    /// The topmost visible control at a point of the client area.
    fn control_at(&self, x: i32, y: i32) -> Option<Control> {
        self.0.controls.borrow().iter().rev().find(|c| c.is_visible() && c.area().contains(x, y)).cloned()
    }

    pub(crate) fn press(&self, e: &ButtonPressEvent) {
        self.user_acted();
        let (x, y) = (i32::from(e.event_x), i32::from(e.event_y));
        // Not every window manager tells where it moved the window.
        self.moved_to(i32::from(e.root_x) - x, i32::from(e.root_y) - y);
        if e.detail == 1 {
            self.forget_press(None);
            let d = &self.0.display;
            if !d.managed.get() && !self.0.active.get() {
                // Nobody else gives a window the keyboard when it is clicked.
                let _ = d.conn.set_input_focus(InputFocus::PARENT, self.xid(), x11rb::CURRENT_TIME);
            }
        }
        if let Some(dialog) = self.handle().blocked_by() {
            if e.detail <= 3 {
                self.pass_focus(&dialog);
            }
            return;
        }
        let Some(c) = self.control_at(x, y).filter(Control::is_enabled) else { return };
        match e.detail {
            1 => {
                self.0.captured.set(Some(c.id()));
                self.set_hovered(Some(&c));
                if self.0.draggable.get() {
                    let pointer = (e.root_x.into(), e.root_y.into());
                    self.0.drag.set(Some(Drag { pointer, window: self.handle().position(), moving: false }));
                }
                if c.takes_focus() {
                    self.set_focus(Some(&c));
                }
                c.pressed_at(x, y, e.state.contains(KeyButMask::SHIFT), e.time);
            }
            2 => c.paste_selection(x, y),
            4 | 5 => c.wheel(0, if e.detail == 4 { -1 } else { 1 }),
            6 | 7 => c.wheel(if e.detail == 6 { -1 } else { 1 }, 0),
            _ => {}
        }
    }

    /// Forgets that the mouse button went down on control `id`, or on any: its release
    /// clicks nothing.
    pub(crate) fn forget_press(&self, id: Option<u16>) {
        if id.is_some() && id != self.0.captured.get() {
            return;
        }
        self.0.drag.set(None);
        if let Some(c) = self.0.captured.take().and_then(|id| self.control(id)) {
            c.redraw();
            c.released();
        }
    }

    pub(crate) fn release(&self, e: &ButtonReleaseEvent) {
        if e.detail != 1 {
            return;
        }
        let dragged = self.0.drag.take().is_some_and(|d| d.moving);
        let Some(id) = self.0.captured.take() else { return };
        let Some(c) = self.control(id) else { return };
        c.redraw();
        c.released();
        let (x, y) = (e.event_x.into(), e.event_y.into());
        if dragged || self.handle().blocked_by().is_some() || !c.area().contains(x, y) {
            return;
        }
        if matches!(c.0.kind, Kind::Button | Kind::CheckBox) {
            c.click();
        }
    }

    pub(crate) fn motion(&self, x: i32, y: i32, (root_x, root_y): (i32, i32)) {
        if let Some(mut drag) = self.0.drag.get() {
            let (dx, dy) = (root_x - drag.pointer.0, root_y - drag.pointer.1);
            if drag.moving || dx.abs().max(dy.abs()) > self.px(4) {
                drag.moving = true;
                self.0.drag.set(Some(drag));
                self.move_to(drag.window.0 + dx, drag.window.1 + dy);
            }
            return;
        }
        let at = self.control_at(x, y);
        self.set_hovered(at.as_ref());
        if let Some(c) = self.0.captured.get().and_then(|id| self.control(id)) {
            c.dragged_to(x, y);
        }
        let on_text = at.is_some_and(|c| c.is_enabled() && c.on_text(x, y));
        if self.0.text_pointer.replace(on_text) != on_text {
            let d = &self.0.display;
            let cursor = if on_text { d.text_cursor.get() } else { d.arrow_cursor.get() };
            let aux = ChangeWindowAttributesAux::new().cursor(cursor);
            let _ = d.conn.change_window_attributes(self.xid(), &aux);
        }
    }

    pub(crate) fn pointer_left(&self) {
        self.set_hovered(None);
    }

    fn set_hovered(&self, c: Option<&Control>) {
        let id = c.map(Control::id);
        let old = self.0.hovered.replace(id);
        if old != id {
            for c in old.and_then(|id| self.control(id)).iter().chain(c) {
                c.redraw();
            }
        }
    }

    pub(crate) fn is_hovered(&self, id: u16) -> bool {
        self.0.hovered.get() == Some(id)
    }

    /// Text arrived that a text box asked for.
    pub(crate) fn pasted(&self, property: u32) {
        let (d, a) = (&self.0.display, &self.0.display.atoms);
        if property != a.NEWHELP_PASTE {
            return;
        }
        let reply = d.conn.get_property(true, self.xid(), property, a.UTF8_STRING, 0, 1 << 18);
        let Some(reply) = reply.ok().and_then(|c| c.reply().ok()).filter(|r| r.type_ == a.UTF8_STRING) else { return };
        if let Some(c) = self.usable(self.0.focus.get()) {
            c.insert(&String::from_utf8_lossy(&reply.value));
        }
    }

    // --- theme and drawing ---

    /// The palette the window is drawn in. It is read again when the desktop reports a
    /// theme change.
    pub fn palette(&self) -> Palette {
        self.0.palette.get()
    }

    /// Reloads the palette and repaints the window and its controls.
    pub(crate) fn theme_changed(&self) {
        let p = current_palette();
        if self.0.palette.replace(p) == p {
            return;
        }
        let back = ChangeWindowAttributesAux::new().background_pixel(self.0.display.pixel(p.background));
        let _ = self.0.display.conn.change_window_attributes(self.xid(), &back);
        self.invalidate_all();
    }

    /// Repaints the window, its cards and every control.
    pub(crate) fn repaint_all(&self) {
        self.invalidate_all();
    }

    fn invalidate_all(&self) {
        let (w, h) = self.0.actual.get();
        self.0.dirty.set(rect(0, 0, w, h));
    }

    /// Has a part of the client area (pixels) drawn again.
    pub(crate) fn invalidate(&self, r: &Rect) {
        self.0.dirty.set(self.0.dirty.get().union(r));
    }

    /// Draws the window's content into `canvas`, inside its clip rectangle.
    pub(crate) fn draw(&self, canvas: &mut Canvas) {
        let all = canvas.clip();
        canvas.fill(&all, self.palette().background);
        self.draw_cards(canvas);
        for c in self.controls().iter().filter(|c| c.is_visible()) {
            c.draw(canvas, &all);
            canvas.set_clip(&all);
        }
        if self.0.options.popup {
            let (w, h) = self.client_size_px();
            canvas.stroke_round_rect(&rect(0, 0, w, h), 0, self.border(), self.palette().border);
        }
    }

    /// Draws what changed and sends it to the server.
    pub(crate) fn paint_dirty(&self) {
        self.update_place();
        if !self.is_visible() || self.is_minimized() {
            return; // kept until it is shown
        }
        let dirty = self.0.dirty.replace(EMPTY);
        if dirty.is_empty() {
            return;
        }
        let mut canvas = self.0.canvas.borrow_mut();
        canvas.set_clip(&dirty);
        self.draw(&mut canvas);
        self.0.paints.set(self.0.paints.get() + 1);
        self.0.display.put(self.xid(), &canvas, &dirty);
    }

    /// The server lost a part of the window's picture.
    pub(crate) fn expose(&self, r: &Rect) {
        let dirty = self.0.dirty.get();
        if dirty.intersect(r) == *r {
            return; // drawn soon
        }
        self.0.display.put(self.xid(), &self.0.canvas.borrow(), r);
    }

    // --- closing ---

    /// The user closes the window with its close box.
    pub(crate) fn close_requested(&self) {
        match self.handle().blocked_by() {
            Some(dialog) => self.pass_focus(&dialog),
            None => self.close(),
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

    /// The desktop is gone.
    pub(crate) fn session_ended(&self) {
        let f = self.0.on_session_end.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }

    /// Destroys the window: it stops `post`, removes the tray icon and lets go of
    /// everything that may refer back to the window.
    fn tear_down(&self) {
        let (handle, d) = (self.handle(), &self.0.display);
        let jobs = handle.close_queue();
        self.remove_tray();
        let id = handle.0.native.id;
        let own = WINDOWS.with(|m| m.borrow_mut().remove(&id));
        lock(&ALL_WINDOWS).remove(&id);
        d.remove_window(self.xid());
        if !d.is_broken() {
            let _ = d.conn.destroy_window(self.xid());
            let _ = d.conn.flush();
        }
        lock(&handle.0.native.dialogs).clear();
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
        drop((jobs, controls, callbacks, states, own));
        handle.announce_gone();
        // The loops around may belong to it.
        d.waker.wake();
    }
}

/// Whether the PC has a font; without one no window can be made.
pub fn has_font() -> bool {
    window_font(96).is_some()
}

/// The font of controls without their own, 9 points as in message boxes on Windows.
fn window_font(dpi: u32) -> Option<&'static Font> {
    text::font(text::Family::Sans, 400, scale(12, dpi))
}

fn due_in(interval: Duration) -> Instant {
    let now = Instant::now();
    // A year is as good as never.
    now + interval.min(Duration::from_secs(365 * 24 * 3600))
}

/// Runs `f` on a new thread with the rights of the desktop's user for as long as it
/// lives ([`super::display::set_display_user`]).
pub(crate) fn spawn_as_user(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let run = move || {
        let _ = as_display_user(f); // refused: then as if the desktop had no bus
    };
    std::thread::Builder::new().name(name.into()).spawn(run).map(drop)
}
