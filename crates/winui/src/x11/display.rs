//! The connection to the X server, one for each thread that has windows, and
//! the loop that handles its events.

use super::keyboard::Keymap;
use super::menu::PopupMenu;
use super::raster::{rect, Canvas, Rect, EMPTY};
use super::window::Window;
use crate::handle::lock;
use rustix::event::{eventfd, poll, EventfdFlags, PollFd, PollFlags, Timespec};
use rustix::process::{getuid, Gid, Uid};
use rustix::thread::{set_thread_res_gid, set_thread_res_uid};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::ConnectError;
use x11rb::image::{BitsPerPixel, ColorComponent, Image, ImageOrder, PixelLayout, ScanlinePad};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    pub(crate) Atoms: AtomsCookie {
        UTF8_STRING,
        TEXT,
        TARGETS,
        TIMESTAMP,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        CLIPBOARD,
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        WM_CHANGE_STATE,
        WM_STATE,
        WM_CLIENT_LEADER,
        _MOTIF_WM_HINTS,
        _NET_ACTIVE_WINDOW,
        _NET_FRAME_EXTENTS,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_DESKTOP,
        _NET_WM_ICON,
        _NET_WM_ICON_NAME,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_PING,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_STICKY,
        _NET_WM_USER_TIME,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WORKAREA,
        NEWHELP_PASTE,
    }
}

/// The program's name for window managers (WM_CLASS) and connections.
pub(crate) const WM_CLASS: &str = "newhelp";

/// Whose X server and session bus it is, if not the process's user.
static DISPLAY_USER: Mutex<Option<(u32, u32)>> = Mutex::new(None);

/// Tells whose desktop the windows belong on when the program runs as root: the
/// connection to it is made with that user's rights, since a desktop may let only
/// its own user in. Call it before anything else of this crate.
pub fn set_display_user(uid: u32, gid: u32) {
    *lock(&DISPLAY_USER) = Some((uid, gid));
}

/// Whether there is a screen to show windows on: an X server (XWayland on a Wayland
/// desktop) that lets this program in.
pub fn has_display() -> bool {
    connect().is_ok()
}

/// Gives this thread its own rights back when dropped.
struct OwnRights;

impl Drop for OwnRights {
    fn drop(&mut self) {
        // Its real and saved IDs are still root's, so this cannot be refused. If it
        // were, the thread would only have fewer rights.
        let _ = set_thread_res_uid(None, Uid::ROOT, None);
        let _ = set_thread_res_gid(None, Gid::ROOT, None);
    }
}

/// Runs `f` with the rights of the desktop's user, if [`set_display_user`] named one
/// and this is root. Only this thread's rights change.
pub(crate) fn as_display_user<R>(f: impl FnOnce() -> R) -> io::Result<R> {
    let user = *lock(&DISPLAY_USER);
    let Some((uid, gid)) = user.filter(|_| getuid().is_root()) else { return Ok(f()) };
    if uid == u32::MAX || gid == u32::MAX {
        return Err(io::Error::from(io::ErrorKind::InvalidInput)); // "no change" to the kernel
    }
    let _rights = OwnRights;
    // The group first: without root's rights it could not be changed any more.
    set_thread_res_gid(None, Gid::from_raw(gid), None)?;
    set_thread_res_uid(None, Uid::from_raw(uid), None)?;
    Ok(f())
}

const HUNG_UP: [io::ErrorKind; 3] =
    [io::ErrorKind::ConnectionReset, io::ErrorKind::BrokenPipe, io::ErrorKind::UnexpectedEof];

fn connect() -> io::Result<(RustConnection, usize)> {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "there is no screen to show windows on (DISPLAY is not set)",
        ));
    }
    let mut tries = 0;
    loop {
        match as_display_user(|| RustConnection::connect(None))? {
            Ok(c) => return Ok(c),
            // A server that starts anew after its last program left hangs up on the next.
            Err(ConnectError::IoError(e)) if tries < 5 && HUNG_UP.contains(&e.kind()) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(io::Error::new(io::ErrorKind::NotConnected, format!("cannot reach the X server: {e}")))
            }
        }
    }
}

/// Wakes the loop of a thread with windows, from any thread.
pub(crate) struct Waker(OwnedFd);

impl Waker {
    pub fn wake(&self) {
        // It fails only when the counter is full: then the loop wakes anyway.
        let _ = rustix::io::write(&self.0, &1u64.to_ne_bytes());
    }

    fn clear(&self) {
        let _ = rustix::io::read(&self.0, &mut [0u8; 8]);
    }
}

/// A part of the desktop, in pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Monitor {
    pub area: Rect,
    /// The area without panels.
    pub work: Rect,
    primary: bool,
    /// Its height in millimetres, 0 if it does not tell.
    mm: u32,
}

/// The connection of a thread to the X server and what its windows share.
pub(crate) struct Display {
    pub conn: RustConnection,
    pub root: u32,
    pub visual: u32,
    pub depth: u8,
    pub layout: PixelLayout,
    pub gc: u32,
    pub atoms: Atoms,
    pub waker: Arc<Waker>,
    /// The connection is lost.
    broken: Cell<bool>,
    /// This thread's windows by X window ID.
    windows: RefCell<HashMap<u32, Window>>,
    /// The popup menu that is open.
    pub menu: RefCell<Option<Rc<PopupMenu>>>,
    pub keymap: RefCell<Keymap>,
    /// The keys that are down, as KeymapNotify gives them.
    pub keys: Cell<[u8; 32]>,
    /// The server's time at the last event of the user, for requests that need one.
    pub time: Cell<u32>,
    pub text_cursor: Cell<u32>,
    pub arrow_cursor: Cell<u32>,
    /// What the clipboard and the selection hold while they are ours.
    pub copied: RefCell<HashMap<u32, String>>,
    /// Whether a window manager runs.
    pub managed: Cell<bool>,
}

thread_local! {
    static DISPLAY: RefCell<Weak<Display>> = const { RefCell::new(Weak::new()) };
}

/// Our pictures' pixels: 0x00RRGGBB.
fn own_layout() -> PixelLayout {
    let part = |shift| ColorComponent::new(8, shift).expect("8 bits fit");
    PixelLayout::new(part(16), part(8), part(0))
}

pub(crate) fn failed(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("X server: {e}"))
}

impl Display {
    /// This thread's connection; it is made if there is none.
    pub fn get() -> io::Result<Rc<Display>> {
        if let Some(d) = DISPLAY.with(|d| d.borrow().upgrade()).filter(|d| !d.broken.get()) {
            return Ok(d);
        }
        let d = Rc::new(Display::open()?);
        DISPLAY.with(|s| *s.borrow_mut() = Rc::downgrade(&d));
        Ok(d)
    }

    fn open() -> io::Result<Display> {
        let (conn, screen) = connect()?;
        let atoms = Atoms::new(&conn).map_err(failed)?;
        let setup = conn.setup();
        let screen = setup.roots.get(screen).ok_or_else(|| failed("there is no such screen"))?;
        let (root, visual, depth) = (screen.root, screen.root_visual, screen.root_depth);
        let kind = screen.allowed_depths.iter().flat_map(|d| &d.visuals).find(|v| v.visual_id == visual);
        let layout = kind.and_then(|v| PixelLayout::from_visual_type(*v).ok());
        let layout = layout.ok_or_else(|| failed("the screen has too few colours"))?;
        let gc = conn.generate_id().map_err(failed)?;
        conn.create_gc(gc, root, &CreateGCAux::new().graphics_exposures(0)).map_err(failed)?;
        // Changes of the scaling, the panels and the window manager.
        let watch = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.change_window_attributes(root, &watch).map_err(failed)?;
        let keymap = Keymap::read(&conn).map_err(failed)?;
        // Has the server report a key that is held as repeated presses, without releases.
        if let Ok(cookie) = conn.xkb_use_extension(1, 0) {
            let _ = cookie.reply();
            let repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
            let none = xkb::BoolCtrl::default();
            if let Ok(c) = conn.xkb_per_client_flags(xkb::ID::USE_CORE_KBD.into(), repeat, repeat, none, none, none) {
                let _ = c.reply();
            }
        }
        let waker = Waker(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?);
        let d = Display {
            root,
            visual,
            depth,
            layout,
            gc,
            atoms: atoms.reply().map_err(failed)?,
            waker: Arc::new(waker),
            broken: Cell::new(false),
            windows: RefCell::default(),
            menu: RefCell::default(),
            keymap: RefCell::new(keymap),
            keys: Cell::default(),
            time: Cell::new(x11rb::CURRENT_TIME),
            text_cursor: Cell::new(x11rb::NONE),
            arrow_cursor: Cell::new(x11rb::NONE),
            copied: RefCell::default(),
            managed: Cell::new(false),
            conn,
        };
        d.load_cursors();
        d.find_manager();
        Ok(d)
    }

    /// Loads the pointers: the theme's, but as root (which reads no files of a user) the
    /// server's own. Without them the pointer stays as it is.
    fn load_cursors(&self) {
        let themed = || {
            let db = x11rb::resource_manager::new_from_default(&self.conn).ok()?;
            let handle = x11rb::cursor::Handle::new(&self.conn, 0, &db).ok()?.reply().ok()?;
            let load = |name| handle.load_cursor(&self.conn, name).ok();
            Some((load("left_ptr")?, load("xterm")?))
        };
        let plain = || {
            let font = self.conn.generate_id().ok()?;
            self.conn.open_font(font, b"cursor").ok()?;
            let load = |glyph: u16| {
                let id = self.conn.generate_id().ok()?;
                self.conn.create_glyph_cursor(id, font, font, glyph, glyph + 1, 0, 0, 0, !0, !0, !0).ok()?;
                Some(id)
            };
            Some((load(68)?, load(152)?)) // XC_left_ptr, XC_xterm
        };
        if let Some((arrow, text)) = if getuid().is_root() { plain() } else { themed() } {
            self.arrow_cursor.set(arrow);
            self.text_cursor.set(text);
        }
    }

    /// A property's 32-bit values.
    pub fn property(&self, window: u32, name: u32) -> Vec<u32> {
        let cookie = self.conn.get_property(false, window, name, AtomEnum::ANY, 0, 1024).ok();
        let reply = cookie.and_then(|c| c.reply().ok());
        reply.and_then(|r| Some(r.value32()?.collect())).unwrap_or_default()
    }

    /// Looks whether a window manager runs.
    fn find_manager(&self) {
        let check = self.property(self.root, self.atoms._NET_SUPPORTING_WM_CHECK);
        let alive = |&w: &u32| self.property(w, self.atoms._NET_SUPPORTING_WM_CHECK).first() == Some(&w);
        self.managed.set(check.first().is_some_and(alive));
    }

    // --- the screen ---

    /// The monitors and their work areas. There is always one.
    pub fn monitors(&self) -> Vec<Monitor> {
        let screen = || {
            let g = self.conn.get_geometry(self.root).ok()?.reply().ok()?;
            Some(Monitor { area: rect(0, 0, g.width.into(), g.height.into()), work: EMPTY, primary: true, mm: 0 })
        };
        let monitors = || {
            let reply = self.conn.randr_get_monitors(self.root, true).ok()?.reply().ok()?;
            let of = |m: &x11rb::protocol::randr::MonitorInfo| {
                let (x, y) = (i32::from(m.x), i32::from(m.y));
                let area = rect(x, y, x + i32::from(m.width), y + i32::from(m.height));
                Monitor { area, work: EMPTY, primary: m.primary, mm: m.height_in_millimeters }
            };
            Some(reply.monitors.iter().map(of).filter(|m| !m.area.is_empty()).collect::<Vec<_>>())
        };
        let mut all = monitors().unwrap_or_default();
        if all.is_empty() {
            all.extend(screen());
        }
        if all.is_empty() {
            all.push(Monitor { area: rect(0, 0, 1024, 768), work: EMPTY, primary: true, mm: 0 });
        }
        // One area for all monitors: what is left of each inside it.
        let work = match self.property(self.root, self.atoms._NET_WORKAREA)[..] {
            [x, y, w, h, ..] => {
                rect(x as i32, y as i32, (x as i32).saturating_add(w as i32), (y as i32).saturating_add(h as i32))
            }
            _ => EMPTY,
        };
        for m in &mut all {
            let left = m.area.intersect(&work);
            m.work = if left.is_empty() { m.area } else { left };
            #[cfg(test)]
            if let Some(r) = *lock(&super::tests::WORK_AREA) {
                m.work = r;
            }
        }
        all
    }

    /// The monitor that shows most of `r`, else the nearest.
    pub fn monitor_of(&self, r: &Rect) -> Monitor {
        let far = |m: &Monitor| {
            let shared = m.area.intersect(r);
            if !shared.is_empty() {
                let (w, h) = super::raster::size(&shared);
                return -i64::from(w) * i64::from(h);
            }
            let gap = |a0: i32, a1: i32, b0: i32, b1: i32| i64::from((b0 - a1).max(a0 - b1).max(0));
            gap(m.area.left, m.area.right, r.left, r.right) + gap(m.area.top, m.area.bottom, r.top, r.bottom)
        };
        let all = self.monitors();
        all.iter().copied().min_by_key(far).unwrap_or(all[0])
    }

    pub fn primary_monitor(&self) -> Monitor {
        let all = self.monitors();
        all.iter().copied().find(|m| m.primary).unwrap_or(all[0])
    }

    /// The scaling as a DPI (96 for 100 %): what the desktop tells X programs, else a
    /// guess from the size of the monitor.
    pub fn dpi(&self) -> u32 {
        let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0);
        let db = self.conn.get_property(false, self.root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 20);
        let db = db.ok().and_then(|c| c.reply().ok()).map(|r| r.value).unwrap_or_default();
        let db = String::from_utf8_lossy(&db);
        let xft = db.lines().find_map(|l| number(l.strip_prefix("Xft.dpi:")?));
        let scale = std::env::var("GDK_SCALE").ok().and_then(|s| number(&s));
        let dpi = match (xft, scale) {
            (Some(dpi), scale) => dpi.max(96.0 * scale.unwrap_or(1.0)),
            (None, Some(scale)) => 96.0 * scale,
            (None, None) => {
                let m = self.primary_monitor();
                96.0 * guess_scale(m.area.bottom - m.area.top, m.mm)
            }
        };
        dpi.round().clamp(72.0, 480.0) as u32
    }

    // --- windows ---

    pub fn add_window(&self, xid: u32, w: &Window) {
        self.windows.borrow_mut().insert(xid, w.clone());
    }

    pub fn remove_window(&self, xid: u32) {
        let old = self.windows.borrow_mut().remove(&xid);
        drop(old); // not while borrowed
    }

    pub fn windows(&self) -> Vec<Window> {
        self.windows.borrow().values().cloned().collect()
    }

    fn window(&self, xid: u32) -> Option<Window> {
        self.windows.borrow().get(&xid).cloned()
    }

    /// Copies `part` of `canvas` to the same place in the X window `to`.
    pub fn put(&self, to: u32, canvas: &Canvas, part: &Rect) {
        let part = part.intersect(&rect(0, 0, canvas.width, canvas.height));
        if part.is_empty() {
            return;
        }
        let (w, h) = super::raster::size(&part);
        let mut data = Vec::with_capacity(w as usize * h as usize * 4);
        for y in part.top..part.bottom {
            let row = y as usize * canvas.width as usize;
            for px in &canvas.pixels[row + part.left as usize..row + part.right as usize] {
                data.extend_from_slice(&px.to_le_bytes());
            }
        }
        // A failure shows in the loop as a lost connection.
        let (pad, bits, order) = (ScanlinePad::Pad32, BitsPerPixel::B32, ImageOrder::LsbFirst);
        let Ok(image) = Image::new(w as u16, h as u16, pad, 24, bits, order, data.into()) else { return };
        let Ok(image) = image.reencode(own_layout(), self.layout, self.conn.setup()) else { return };
        let _ = image.put(&self.conn, to, self.gc, part.left as i16, part.top as i16);
    }

    /// A COLORREF as the server's pixel.
    pub fn pixel(&self, color: u32) -> u32 {
        let part = |shift: u32| (color >> shift & 0xFF) as u16 * 0x101;
        self.layout.encode((part(0), part(8), part(16)))
    }

    /// Sends the window manager a message about `window`.
    pub fn tell_manager(&self, window: u32, kind: u32, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, window, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = self.conn.send_event(false, self.root, mask, event);
    }

    // --- the loop ---

    /// Handles events until `done`.
    pub fn run_until(self: &Rc<Self>, done: &dyn Fn() -> bool) {
        while !done() {
            self.waker.clear();
            for w in self.windows() {
                w.run_queue();
            }
            // One by one: each may run a nested loop, or end this one.
            while !done() {
                match self.conn.poll_for_event() {
                    Ok(Some(e)) => self.handle(e),
                    Ok(None) => break,
                    Err(_) => return self.lost(),
                }
            }
            for w in self.windows() {
                w.run_due_timers();
            }
            if done() {
                return;
            }
            for w in self.windows() {
                w.paint_dirty();
            }
            if self.conn.flush().is_err() {
                return self.lost();
            }
            // Drawing may have read events the socket no longer announces.
            match self.conn.poll_for_event() {
                Ok(Some(e)) => self.handle(e),
                Ok(None) => self.wait(),
                Err(_) => return self.lost(),
            }
        }
    }

    /// Waits for the server, a posted closure or the next timer.
    fn wait(&self) {
        let due = self.windows().iter().filter_map(Window::next_timer).min();
        let timeout = due.map(|due| {
            // Rounded up: a timer never fires early, and the loop does not spin.
            let left = due.saturating_duration_since(Instant::now()) + Duration::from_micros(999);
            Timespec { tv_sec: left.as_secs() as i64, tv_nsec: i64::from(left.subsec_millis()) * 1_000_000 }
        });
        let ready = PollFlags::IN | PollFlags::ERR | PollFlags::HUP;
        let mut fds =
            [PollFd::from_borrowed_fd(self.conn.stream().as_fd(), ready), PollFd::new(&self.waker.0, PollFlags::IN)];
        let _ = poll(&mut fds, timeout.as_ref()); // a signal: look again
    }

    /// The desktop session ended, or the server: tells the windows of this thread and
    /// lets go of them.
    fn lost(&self) {
        self.broken.set(true);
        self.menu.take();
        let windows = self.windows();
        for w in &windows {
            w.session_ended();
        }
        for w in windows {
            w.handle().destroy();
        }
    }

    pub fn is_broken(&self) -> bool {
        self.broken.get()
    }

    fn handle(self: &Rc<Self>, e: Event) {
        // Another program can make up key presses and clicks and send them; the server
        // marks them. Here they could answer a question in the user's place.
        let made_up = e.sent_event();
        match e {
            Event::KeyPress(_) | Event::KeyRelease(_) | Event::ButtonPress(_) if made_up => {}
            Event::ButtonRelease(_) | Event::MotionNotify(_) | Event::EnterNotify(_) if made_up => {}
            Event::KeyPress(e) => {
                self.time.set(e.time);
                let held = self.key_down(e.detail, true);
                let key = self.keymap.borrow().key(e.detail, e.state.into(), held);
                let menu = self.menu.borrow().clone();
                match (menu, key) {
                    (Some(menu), Some(key)) => menu.key(key),
                    (None, Some(key)) => {
                        if let Some(w) = self.window(e.event) {
                            w.key(key);
                        }
                    }
                    _ => {}
                }
            }
            Event::KeyRelease(e) => {
                self.key_down(e.detail, false);
                if let Some(w) = self.window(e.event) {
                    w.key_up(e.detail);
                }
            }
            Event::KeymapNotify(e) => {
                let mut keys = [0; 32];
                keys[1..].copy_from_slice(&e.keys);
                self.keys.set(keys);
            }
            Event::ButtonPress(e) => {
                self.time.set(e.time);
                let menu = self.menu.borrow().clone();
                match menu {
                    Some(menu) => menu.press(e.detail, e.root_x.into(), e.root_y.into()),
                    None => {
                        if let Some(w) = self.window(e.event) {
                            w.press(&e);
                        }
                    }
                }
            }
            Event::ButtonRelease(e) => {
                self.time.set(e.time);
                let menu = self.menu.borrow().clone();
                match menu {
                    Some(menu) => menu.release(e.detail, e.root_x.into(), e.root_y.into()),
                    None => {
                        if let Some(w) = self.window(e.event) {
                            w.release(&e);
                        }
                    }
                }
            }
            Event::MotionNotify(e) => {
                let menu = self.menu.borrow().clone();
                match menu {
                    Some(menu) => menu.motion(e.root_x.into(), e.root_y.into()),
                    None => {
                        if let Some(w) = self.window(e.event) {
                            w.motion(e.event_x.into(), e.event_y.into(), (e.root_x.into(), e.root_y.into()));
                        }
                    }
                }
            }
            Event::EnterNotify(e) => {
                if let Some(w) = self.window(e.event) {
                    w.motion(e.event_x.into(), e.event_y.into(), (e.root_x.into(), e.root_y.into()));
                }
            }
            Event::LeaveNotify(e) => {
                if let Some(w) = self.window(e.event) {
                    w.pointer_left();
                }
            }
            Event::FocusIn(e) | Event::FocusOut(e) => {
                // Not for a grab, nor for the pointer being over a window without focus.
                let real = !matches!(e.mode, NotifyMode::GRAB | NotifyMode::UNGRAB)
                    && !matches!(e.detail, NotifyDetail::POINTER | NotifyDetail::POINTER_ROOT);
                if let Some(w) = self.window(e.event).filter(|_| real) {
                    w.set_active(e.response_type & 0x7F == FOCUS_IN_EVENT);
                }
            }
            Event::Expose(e) => {
                let (x, y) = (i32::from(e.x), i32::from(e.y));
                let r = rect(x, y, x + i32::from(e.width), y + i32::from(e.height));
                let menu = self.menu.borrow().clone().filter(|m| m.xid == e.window);
                if let Some(menu) = menu {
                    menu.expose(&r);
                } else if let Some(w) = self.window(e.window) {
                    w.expose(&r);
                }
            }
            Event::ConfigureNotify(e) => {
                if let Some(w) = self.window(e.window) {
                    w.configured(&e, made_up);
                }
            }
            Event::ReparentNotify(e) => {
                if let Some(w) = self.window(e.window) {
                    w.reparented(e.parent);
                }
            }
            Event::MapNotify(e) => {
                if let Some(w) = self.window(e.window) {
                    w.mapped();
                }
            }
            Event::UnmapNotify(e) => {
                if let Some(w) = self.window(e.window) {
                    // The server ends the mouse's grab: the release never comes.
                    w.forget_press(None);
                }
            }
            Event::DestroyNotify(e) => {
                // By another program (xkill): it is gone for good.
                if let Some(w) = self.window(e.window) {
                    w.handle().destroy();
                }
            }
            Event::PropertyNotify(e) => {
                if e.window != self.root {
                    if let Some(w) = self.window(e.window) {
                        w.property_changed(e.atom);
                    }
                } else if e.atom == u32::from(AtomEnum::RESOURCE_MANAGER) {
                    self.scaling_changed();
                } else if e.atom == self.atoms._NET_SUPPORTING_WM_CHECK {
                    self.find_manager();
                } else if e.atom == self.atoms._NET_WORKAREA {
                    for w in self.windows() {
                        w.panels_changed();
                    }
                }
            }
            Event::ClientMessage(e) => {
                let Some(w) = self.window(e.window) else { return };
                let data = e.data.as_data32();
                if e.type_ != self.atoms.WM_PROTOCOLS || e.format != 32 {
                    return;
                }
                if data[0] == self.atoms.WM_DELETE_WINDOW {
                    if data[1] != x11rb::CURRENT_TIME {
                        self.time.set(data[1]);
                    }
                    w.close_requested();
                } else if data[0] == self.atoms._NET_WM_PING {
                    // Tells the window manager that the window still answers.
                    self.tell_manager(self.root, self.atoms.WM_PROTOCOLS, data);
                }
            }
            Event::MappingNotify(_) => {
                if let Ok(keymap) = Keymap::read(&self.conn) {
                    self.keymap.replace(keymap);
                }
            }
            Event::SelectionRequest(e) => self.give_copied(&e),
            Event::SelectionClear(e) => {
                self.copied.borrow_mut().remove(&e.selection);
            }
            Event::SelectionNotify(e) => {
                if let Some(w) = self.window(e.requestor) {
                    w.pasted(e.property);
                }
            }
            _ => {}
        }
    }

    /// Notes that a key went down or up; whether it was down before.
    fn key_down(&self, code: u8, down: bool) -> bool {
        let mut keys = self.keys.get();
        let (byte, bit) = (usize::from(code / 8), 1 << (code % 8));
        let was = keys[byte] & bit != 0;
        keys[byte] = if down { keys[byte] | bit } else { keys[byte] & !bit };
        self.keys.set(keys);
        was
    }

    fn scaling_changed(&self) {
        if super::window::dpi_for_test() != 0 {
            return;
        }
        let dpi = self.dpi();
        for w in self.windows() {
            if w.0.dpi.get() != dpi {
                w.set_dpi(dpi);
            }
        }
    }

    // --- the clipboard ---

    /// Makes `text` what `selection` (the clipboard, or what the middle button pastes)
    /// holds, for as long as the window `owner` lives.
    pub fn copy(&self, owner: u32, selection: u32, text: &str) {
        self.copied.borrow_mut().insert(selection, text.into());
        let _ = self.conn.set_selection_owner(owner, selection, self.time.get());
    }

    /// Answers a program that pastes what was copied here.
    fn give_copied(&self, e: &SelectionRequestEvent) {
        let a = &self.atoms;
        let text = self.copied.borrow().get(&e.selection).cloned();
        let property = if e.property == x11rb::NONE { e.target } else { e.property };
        let to = e.requestor;
        let bytes = |kind: u32, data: &[u8]| {
            // Larger ones would have to go in pieces; nothing here is that long.
            if data.len() + 64 > self.conn.maximum_request_bytes() {
                return false;
            }
            self.conn.change_property8(PropMode::REPLACE, to, property, kind, data).is_ok()
        };
        let done = text.is_some_and(|text| {
            if e.target == a.TARGETS {
                let string = AtomEnum::STRING.into();
                let kinds = [a.TARGETS, a.TIMESTAMP, a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.TEXT, string];
                self.conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::ATOM, &kinds).is_ok()
            } else if e.target == a.TIMESTAMP {
                let time = [self.time.get()];
                self.conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::INTEGER, &time).is_ok()
            } else if [a.UTF8_STRING, a.TEXT_PLAIN_UTF8].contains(&e.target) {
                bytes(e.target, text.as_bytes())
            } else if e.target == a.TEXT {
                bytes(a.UTF8_STRING, text.as_bytes())
            } else if e.target == u32::from(AtomEnum::STRING) {
                let latin: Vec<u8> = text.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect();
                bytes(e.target, &latin)
            } else {
                false
            }
        });
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: to,
            selection: e.selection,
            target: e.target,
            property: if done { property } else { x11rb::NONE },
        };
        let _ = self.conn.send_event(false, to, EventMask::NO_EVENT, answer);
    }
}

/// The scaling for a monitor `px` pixels and `mm` millimetres high, for desktops that
/// tell nothing: 1 unless its pixels are clearly small.
fn guess_scale(px: i32, mm: u32) -> f64 {
    if px < 1500 || mm < 50 {
        return 1.0; // a low resolution, or no true size
    }
    let dpi = f64::from(px) * 25.4 / f64::from(mm);
    ((dpi / 110.0 * 2.0).round() / 2.0).clamp(1.0, 3.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scaling_is_guessed_from_the_monitor() {
        assert_eq!(guess_scale(1080, 170), 1.0); // a 14" laptop in Full HD
        assert_eq!(guess_scale(1440, 335), 1.0);
        assert_eq!(guess_scale(2160, 0), 1.0); // a projector
        assert_eq!(guess_scale(2160, 340), 1.5); // 27"
        assert_eq!(guess_scale(2160, 194), 2.5); // a 15.6" laptop
    }

    #[test]
    fn colours_keep_their_bytes() {
        let full = own_layout().encode((0x1111, 0x2222, 0x3333));
        assert_eq!(full, 0x0011_2233);
    }
}
