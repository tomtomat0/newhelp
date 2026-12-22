//! Cards, the status pill, owner-drawn list rows and the colours of the other
//! controls. A card is not a child window: the window keeps a list of them and
//! paints them when it erases its background, so they sit behind the child
//! controls (the window clips its children). A control whose rectangle lies
//! inside a visible card is drawn on the card's colour.

use super::buttons::{inset, RING_WIDTH, UISF_HIDEFOCUS};
use super::control::{Control, Kind, SS_OWNERDRAW};
use super::draw::{buffered, draw_text, fill_ellipse, fill_round_rect, fill_solid, stroke_round_rect};
use super::sys::{rect, size, Gdi};
use super::window::Window;
use crate::surface::{card_colors, split_time, CardKind};
use crate::theme::{Palette, TextStyle};
use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, SetBkColor, SetTextColor, SetWindowRgn, DT_CALCRECT, DT_END_ELLIPSIS, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HDC,
};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_LISTBOX,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{LB_SETITEMHEIGHT, WM_QUERYUISTATE};

// In DIPs.
const CARD_RADIUS: i32 = 8;
const PILL_DOT: i32 = 6;
const PILL_PAD: i32 = 10;
const PILL_GAP: i32 = 6;
/// A list row.
const ROW_HEIGHT: i32 = 28;
/// Space before a list row's text.
const LIST_PAD_X: i32 = 12;
/// Between a row's time and its text.
const TIME_GAP: i32 = 10;
/// What a row keeps free for the vertical scroll bar, whether it is shown or not
/// (so a row never wraps differently when the bar comes).
const LIST_SCROLL: i32 = 17;

/// A filled, bordered, rounded panel behind other controls. Cloning gives another
/// reference to the same card.
#[derive(Clone)]
pub struct Card(Rc<Inner>);

struct Inner {
    w: Window,
    /// x, y, width and height in DIPs.
    rect: Cell<(i32, i32, i32, i32)>,
    kind: CardKind,
    hidden: Cell<bool>,
}

impl Card {
    /// Moves and resizes the card (DIPs).
    pub fn move_to(&self, x: i32, y: i32, cx: i32, cy: i32) {
        self.0.rect.set((x, y, cx, cy));
        self.0.w.repaint_all();
    }

    /// Shows or hides the card (not the controls on it).
    pub fn show(&self, on: bool) {
        self.0.hidden.set(!on);
        self.0.w.repaint_all();
    }

    pub fn is_visible(&self) -> bool {
        !self.0.hidden.get()
    }
}

impl Window {
    /// Adds a card (place and size in DIPs). Controls whose rectangle lies inside it
    /// are drawn on its colour.
    pub fn card(&self, x: i32, y: i32, cx: i32, cy: i32, kind: CardKind) -> Card {
        let rect = Cell::new((x, y, cx, cy));
        let c = Card(Rc::new(Inner { w: self.clone(), rect, kind, hidden: Cell::new(false) }));
        self.0.cards.borrow_mut().push(c.clone());
        self.repaint_all();
        c
    }

    /// Adds a status pill: a fully rounded shape in the success colours with a dot
    /// and the text, which [`Control::set_text`] changes.
    pub fn pill(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let c = self.add(Kind::Pill, "STATIC", SS_OWNERDRAW, 0, (x, y, cx, cy), text, false);
        c.set_style(TextStyle::Pill);
        c
    }

    /// The fill of the topmost visible card that contains the rectangle (DIPs).
    pub(crate) fn card_color_at(&self, (x, y, cx, cy): (i32, i32, i32, i32), p: &Palette) -> Option<u32> {
        let cards = self.0.cards.borrow();
        let card = cards.iter().rev().filter(|c| c.is_visible()).find(|c| {
            let (l, t, w, h) = c.0.rect.get();
            x >= l && y >= t && x + cx <= l + w && y + cy <= t + h
        })?;
        Some(card_colors(p, card.0.kind).0)
    }

    /// Answers WM_CTLCOLORSTATIC, ...EDIT and ...LISTBOX with a brush: labels, check
    /// boxes and text boxes get their own colours if they have them, else the
    /// palette's text (or muted or danger text) on its background (the colour of the
    /// card they lie in, if any), so they don't show grey boxes on the window.
    pub(crate) fn control_color(&self, hdc: HDC, child: HWND) -> *mut c_void {
        let p = self.palette();
        let c = self.0.controls.borrow().iter().find(|c| c.hwnd() == child).cloned();
        let (mut fg, mut bg, mut brush) = (p.text, p.background, self.background());
        if let Some(c) = c {
            if let Some(own) = &*c.0.colors.borrow() {
                (fg, bg, brush) = (own.fg, own.bg, own.brush.0);
            } else {
                if c.0.danger.get() {
                    fg = p.danger;
                } else if c.0.muted.get() {
                    fg = p.muted;
                }
                if let Some(fill) = self.card_color_at(c.rect(), &p) {
                    bg = fill;
                    brush = self.0.card_brushes.borrow_mut().entry(fill).or_insert_with(|| Gdi::brush(fill)).0;
                }
            }
        }
        // SAFETY: the message's device context.
        unsafe {
            SetTextColor(hdc, fg);
            SetBkColor(hdc, bg);
        }
        brush
    }

    /// Draws the cards and the outlines of list boxes into `hdc` (the window's client
    /// area), on top of the erased background.
    pub(crate) fn paint_surfaces(&self, hdc: HDC) {
        let p = self.palette();
        let (radius, bw) = (self.px(CARD_RADIUS), self.border());
        let cards = self.0.cards.borrow().clone();
        for c in cards.iter().filter(|c| c.is_visible()) {
            let (fill, border) = card_colors(&p, c.0.kind);
            let (x, y, cx, cy) = c.0.rect.get();
            let r = rect(self.px(x), self.px(y), self.px(x + cx), self.px(y + cy));
            fill_round_rect(hdc, &r, radius, fill);
            stroke_round_rect(hdc, &r, radius, bw, border);
        }
        for c in self.controls().iter().filter(|c| c.0.kind == Kind::ListBox && c.is_visible()) {
            let (x, y, cx, cy) = c.rect_px();
            stroke_round_rect(hdc, &inset(&rect(x, y, x + cx, y + cy), -bw), radius, bw, p.border);
        }
    }

    /// Answers WM_MEASUREITEM for an owner-drawn list box.
    pub(crate) fn measure_item(&self, m: &mut MEASUREITEMSTRUCT) -> bool {
        if m.CtlType != ODT_LISTBOX {
            return false;
        }
        m.itemHeight = self.px(ROW_HEIGHT) as u32;
        true
    }
}

/// How a list row's text is laid out, in pixels.
pub(crate) struct RowLayout<'a> {
    /// The time, or "".
    pub stamp: &'a str,
    pub rest: &'a str,
    pub stamp_width: i32,
    /// The width the rest wraps in.
    pub width: i32,
}

impl Control {
    pub(crate) fn paint_pill(&self, hdc: HDC, r: &RECT) {
        let w = self.window();
        let p = w.palette();
        buffered(hdc, r, |dc, full| {
            fill_solid(dc, &full, self.back_color(&p));
            let (width, height) = size(&full);
            fill_round_rect(dc, &full, height / 2, p.success_bg);
            if p.high_contrast {
                stroke_round_rect(dc, &full, height / 2, w.border(), p.success_text);
            }
            let (font, text, color) = (self.font(), self.text(), p.success_text);
            let (dot, gap) = (w.px(PILL_DOT), w.px(PILL_GAP));
            let flags = DT_SINGLELINE | DT_NOPREFIX;
            let m = draw_text(dc, &text, font, color, rect(0, 0, width, height), flags | DT_CALCRECT);
            let tw = (m.right - m.left).min(width - 2 * w.px(PILL_PAD) - dot - gap);
            let x = full.left + (width - (dot + gap + tw)) / 2;
            let y = full.top + height / 2 - dot / 2;
            fill_ellipse(dc, &rect(x, y, x + dot, y + dot), color);
            let place = rect(x + dot + gap, full.top, x + dot + gap + tw + 2, full.bottom);
            draw_text(dc, &text, font, color, place, flags | DT_VCENTER | DT_END_ELLIPSIS);
        });
    }

    /// Rounds the corners of a list box; its window draws the border just outside.
    pub(crate) fn apply_region(&self) {
        let (_, _, cx, cy) = self.rect_px();
        let w = self.window();
        let d = 2 * (w.px(CARD_RADIUS) - w.border());
        // SAFETY: no pointers; the window owns the region from then on.
        unsafe {
            let region = CreateRoundRectRgn(0, 0, cx + 1, cy + 1, d, d);
            if !region.is_null() {
                SetWindowRgn(self.hwnd(), region, 1);
            }
        }
    }

    pub(crate) fn row_layout<'a>(&self, line: &'a str) -> RowLayout<'a> {
        let w = self.window();
        let (stamp, rest) = split_time(line).unwrap_or(("", line));
        let mut stamp_width = 0;
        if !stamp.is_empty() {
            // A reference stamp, not only the row's own: the font is proportional,
            // and every row's text must start at the same x.
            let reference = if stamp.len() == 8 { "00:00:00" } else { "00:00" };
            stamp_width = self.text_width_px(reference).max(self.text_width_px(stamp)) + w.px(TIME_GAP);
        }
        let width = w.px(self.rect().2) - w.px(LIST_SCROLL) - w.px(2 * LIST_PAD_X) - stamp_width;
        RowLayout { stamp, rest, stamp_width, width: width.max(w.px(40)) }
    }

    /// The height in pixels of a row showing `line`: one row, or as many lines as its
    /// text wraps to.
    pub(crate) fn row_height_px(&self, line: &str) -> i32 {
        let (l, w) = (self.row_layout(line), self.window());
        (self.text_height_px(l.rest, l.width, 0) + w.px(8) + w.border()).max(w.px(ROW_HEIGHT))
    }

    /// Sets every row's height for the list box's current width and font, if the width
    /// changed since the last time.
    pub(crate) fn remeasure(&self) {
        let width = self.window().px(self.rect().2);
        if self.0.measured_width.replace(width) == width {
            return;
        }
        for (i, line) in self.lines().iter().enumerate() {
            self.send(LB_SETITEMHEIGHT, i, self.row_height_px(line) as LPARAM);
        }
        self.redraw();
    }

    /// Draws one row of a list box: the row colour (accent surface when selected), a
    /// time in muted text, the text, the divider under the row and, for keyboard
    /// focus, the accent ring.
    pub(crate) fn paint_list_item(&self, d: &DRAWITEMSTRUCT) {
        let w = self.window();
        let p = w.palette();
        if d.itemID == u32::MAX {
            // An empty list with the focus.
            return fill_solid(d.hDC, &d.rcItem, self.back_color(&p));
        }
        let on = |flag: u32| d.itemState & flag != 0;
        let ui = self.send(WM_QUERYUISTATE, 0, 0);
        let focus = on(ODS_FOCUS) && !on(ODS_NOFOCUSRECT) && ui & UISF_HIDEFOCUS == 0;
        let row = d.itemID as usize;
        let line = self.line(row);
        let last = row + 1 == self.line_count();

        buffered(d.hDC, &d.rcItem, |dc, full| {
            let (back, text, muted) = match (on(ODS_SELECTED), p.high_contrast) {
                (true, true) => (p.accent, p.on_accent, p.on_accent),
                (true, false) => (p.accent_surface, p.text, p.muted),
                (false, _) => (self.back_color(&p), p.text, p.muted),
            };
            fill_solid(dc, &full, back);
            let bw = w.border();
            if !last {
                fill_solid(dc, &rect(full.left, full.bottom - bw, full.right, full.bottom), p.divider);
            }
            let font = self.font();
            let l = self.row_layout(&line);
            // The text wraps; it and the time start at the same height, centred in the
            // row.
            let h = self.text_height_px(l.rest, l.width, 0);
            let (x, y) = (full.left + w.px(LIST_PAD_X), full.top + (full.bottom - full.top - bw - h) / 2);
            if !l.stamp.is_empty() {
                let place = rect(x, y, x + l.stamp_width, y + h);
                draw_text(dc, l.stamp, font, muted, place, DT_NOPREFIX | DT_SINGLELINE);
            }
            let x = x + l.stamp_width;
            draw_text(dc, l.rest, font, text, rect(x, y, x + l.width, y + h + 2), DT_NOPREFIX | DT_WORDBREAK);
            if focus {
                stroke_round_rect(dc, &full, 0, w.px(RING_WIDTH), p.accent);
            }
        });
    }
}
