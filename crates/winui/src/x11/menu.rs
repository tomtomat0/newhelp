//! The tray menu as a window of our own, for a tray that only passes clicks on and for
//! the button that stands in for the tray.

use super::display::Display;
use super::keyboard::{Code, Key};
use super::raster::{pt, rect, size, Canvas, Rect};
use super::text::{style_font, Font};
use super::window::Window;
use crate::menu::MenuItem;
use crate::theme::TextStyle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

/// The height of an item, the space left (for its tick) and right of its text, and the
/// space above the first and below the last, in DIPs.
const ITEM: i32 = 30;
const LEFT: i32 = 32;
const RIGHT: i32 = 20;
const AROUND: i32 = 5;
/// The menu closes when the pointer has been away from it for so long: on a Wayland
/// desktop it does not learn of a click on another program.
const AWAY: Duration = Duration::from_secs(6);

/// An open menu. It is the only one of its thread and has the mouse and keyboard.
pub(crate) struct PopupMenu {
    pub xid: u32,
    owner: Window,
    display: Rc<Display>,
    items: Vec<MenuItem>,
    /// Its place on the screen.
    area: Rect,
    font: &'static Font,
    chosen: Cell<Option<usize>>,
    canvas: RefCell<Canvas>,
    timer: usize,
    last_inside: Cell<Instant>,
}

impl PopupMenu {
    /// Opens `items` for `owner` near `near` (pixels on the screen): below or above it,
    /// where there is room.
    pub fn open(owner: &Window, items: Vec<MenuItem>, near: Rect) {
        let d = owner.0.display.clone();
        close(&d);
        let Some(font) = style_font(TextStyle::Body, owner.0.dpi.get()).filter(|_| !items.is_empty()) else { return };
        let widest = items.iter().map(|i| font.width(&i.text).ceil() as i32).max().unwrap_or(0);
        let work = d.monitor_of(&near).work;
        let (ww, wh) = size(&work);
        let cx = (widest + owner.px(LEFT + RIGHT)).min(ww);
        let cy = (items.len() as i32 * owner.px(ITEM) + 2 * owner.px(AROUND)).min(wh);
        let x = near.left.min(work.right - cx).max(work.left);
        let y = if near.bottom + cy <= work.bottom { near.bottom } else { near.top - cy };
        let y = y.min(work.bottom - cy).max(work.top);

        let Ok(xid) = d.conn.generate_id() else { return };
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .save_under(1)
            .background_pixel(d.pixel(owner.palette().surface))
            .cursor(d.arrow_cursor.get())
            .event_mask(EventMask::EXPOSURE);
        let (w, h, class) = (cx as u16, cy as u16, WindowClass::INPUT_OUTPUT);
        let made = d.conn.create_window(d.depth, xid, d.root, x as i16, y as i16, w, h, 0, class, d.visual, &aux);
        if made.is_err() {
            return;
        }
        let kind = [d.atoms._NET_WM_WINDOW_TYPE_POPUP_MENU];
        let name = d.atoms._NET_WM_WINDOW_TYPE;
        let _ = d.conn.change_property32(PropMode::REPLACE, xid, name, AtomEnum::ATOM, &kind);
        let _ = d.conn.map_window(xid);

        let menu = Rc::new(PopupMenu {
            xid,
            owner: owner.clone(),
            display: d.clone(),
            items,
            area: rect(x, y, x + cx, y + cy),
            font,
            chosen: Cell::new(None),
            canvas: RefCell::new(Canvas::new(cx, cy)),
            timer: owner.new_timer_id(),
            last_inside: Cell::new(Instant::now()),
        });
        d.menu.replace(Some(menu.clone()));
        menu.draw();
        menu.grab();
        let m = Rc::downgrade(&menu);
        owner.set_timer(menu.timer, Duration::from_millis(500), move || {
            if let Some(m) = m.upgrade().filter(|m| m.last_inside.get().elapsed() > AWAY) {
                m.close();
            }
        });
    }

    /// Takes the mouse and the keyboard, so a click anywhere else closes the menu. The
    /// tray that was clicked may still have them for a moment.
    fn grab(&self) {
        let c = &self.display.conn;
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        let (mode, time) = (GrabMode::ASYNC, x11rb::CURRENT_TIME);
        for _ in 0..10 {
            let mouse = c.grab_pointer(false, self.xid, mask, mode, mode, x11rb::NONE, x11rb::NONE, time);
            let mouse = mouse.ok().and_then(|g| g.reply().ok());
            if mouse.is_none_or(|g| g.status == GrabStatus::SUCCESS) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(g) = c.grab_keyboard(false, self.xid, time, mode, mode) {
            let _ = g.reply();
        }
    }

    pub fn belongs_to(&self, w: &Window) -> bool {
        Rc::ptr_eq(&self.owner.0, &w.0)
    }

    pub fn close(&self) {
        let c = &self.display.conn;
        let _ = c.ungrab_pointer(x11rb::CURRENT_TIME);
        let _ = c.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = c.destroy_window(self.xid);
        let _ = c.flush();
        self.owner.kill_timer(self.timer);
        let old = self.display.menu.take();
        drop(old); // not while borrowed
    }

    fn choose(&self, i: usize) {
        let item = self.items[i].clone();
        if !item.disabled {
            self.close();
            item.click();
        }
    }

    fn item_at(&self, x: i32, y: i32) -> Option<usize> {
        let from = y - self.area.top - self.owner.px(AROUND);
        let i = usize::try_from(from.div_euclid(self.owner.px(ITEM))).ok()?;
        (self.area.contains(x, y) && i < self.items.len()).then_some(i)
    }

    fn mark(&self, i: Option<usize>) {
        if self.chosen.replace(i) != i {
            self.draw();
        }
    }

    // Places are pixels on the screen.
    pub fn motion(&self, x: i32, y: i32) {
        if self.area.contains(x, y) {
            self.last_inside.set(Instant::now());
        }
        self.mark(self.item_at(x, y));
    }

    pub fn press(&self, _button: u8, x: i32, y: i32) {
        if !self.area.contains(x, y) {
            self.close();
        }
    }

    pub fn release(&self, button: u8, x: i32, y: i32) {
        if let Some(i) = self.item_at(x, y).filter(|_| button <= 3) {
            self.choose(i);
        }
    }

    pub fn key(&self, k: Key) {
        self.last_inside.set(Instant::now());
        let n = self.items.len();
        let usable = |i: &usize| !self.items[*i].disabled;
        let next = |from: usize| (0..n).map(|i| (from + i) % n).find(usable);
        let back = |from: usize| (0..n).map(|i| (from + n - i) % n).find(usable);
        match (k.code, self.chosen.get()) {
            (Code::Escape, _) => self.close(),
            (Code::Down | Code::Tab, at) => self.mark(next(at.map_or(0, |i| i + 1))),
            (Code::Up, at) => self.mark(back(at.map_or(n - 1, |i| i + n - 1))),
            (Code::Home, _) => self.mark(next(0)),
            (Code::End, _) => self.mark(back(n - 1)),
            (Code::Enter | Code::Char(' '), Some(i)) if !k.held => self.choose(i),
            _ => {}
        }
    }

    pub fn expose(&self, r: &Rect) {
        self.display.put(self.xid, &self.canvas.borrow(), r);
        let _ = self.display.conn.flush();
    }

    fn draw(&self) {
        let (w, p, font) = (&self.owner, self.owner.palette(), self.font);
        let mut c = self.canvas.borrow_mut();
        let all = rect(0, 0, c.width, c.height);
        c.fill(&all, p.surface);
        let (h, k) = (w.px(ITEM), w.0.dpi.get() as f32 / 96.0);
        for (i, item) in self.items.iter().enumerate() {
            let top = w.px(AROUND) + i as i32 * h;
            let chosen = self.chosen.get() == Some(i) && !item.disabled;
            if chosen {
                let bar = rect(w.px(AROUND), top, all.right - w.px(AROUND), top + h);
                c.fill_round_rect(&bar, w.px(4), p.accent);
            }
            let color = match (item.disabled, chosen) {
                (true, _) => p.disabled_text,
                (_, true) => p.on_accent,
                _ => p.text,
            };
            if item.checked {
                let (x, y) = (w.px(LEFT) as f32 / 2.0 + 1.0, top as f32 + h as f32 / 2.0);
                let points = [pt(x - 4.0 * k, y + 0.5 * k), pt(x - 1.0 * k, y + 3.5 * k), pt(x + 4.5 * k, y - 3.0 * k)];
                c.stroke_lines(&points, 1.75 * k, color);
            }
            let line = font.single_line(&item.text, all.right - w.px(LEFT + AROUND));
            font.draw(&mut c, &line, w.px(LEFT), top + (h - font.line) / 2, color);
        }
        c.stroke_round_rect(&all, 0, w.border(), p.border);
        self.display.put(self.xid, &c, &all);
        let _ = self.display.conn.flush();
    }

    /// The menu's place on the screen and the middle of item `i`, for tests.
    #[cfg(test)]
    pub fn middle_of(&self, i: usize) -> (i32, i32) {
        let h = self.owner.px(ITEM);
        ((self.area.left + self.area.right) / 2, self.area.top + self.owner.px(AROUND) + i as i32 * h + h / 2)
    }
}

/// Closes the open menu, if any.
pub(crate) fn close(d: &Display) {
    let menu = d.menu.borrow().clone();
    if let Some(m) = menu {
        m.close();
    }
}
