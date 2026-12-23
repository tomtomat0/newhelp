//! What scrolls: list boxes and text boxes.

use super::control::{Control, Kind};
use super::keyboard::{Code, Key};
use super::paint::{between, draw_thumb};
use super::raster::{rect, size, Canvas, Rect};
use super::text::{Font, Line, Wrap};
use crate::metrics::{CARD_RADIUS, LIST_PAD_X, LIST_SCROLL, MAX_LINES, RING_WIDTH, ROW_HEIGHT, TIME_GAP};
use crate::surface::split_time;
use crate::theme::Palette;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

/// A scroll bar's thumb in DIPs: its width and its least length.
const THUMB: i32 = 7;
const MIN_THUMB: i32 = 24;
/// What a turn of the mouse wheel scrolls in DIPs: three lines of text.
const WHEEL: i32 = 57;
/// The edge of a text box in pixels, and the space before its text in DIPs.
const EDGE: i32 = 2;
const PAD_X: i32 = 3;
const PAD_Y: i32 = 1;
/// Two clicks within this many milliseconds are a double click.
const DOUBLE_CLICK: u32 = 400;

/// How far something is scrolled, in pixels.
#[derive(Default)]
pub(crate) struct Scroll {
    x: Cell<i32>,
    y: Cell<i32>,
    /// The thumb the mouse holds: whether the vertical one, and where on it.
    grab: Cell<Option<(bool, i32)>>,
}

struct Row {
    text: String,
    height: i32,
}

/// The lines of a list box.
#[derive(Default)]
pub(crate) struct ListState {
    rows: RefCell<Vec<Row>>,
    selected: Cell<Option<usize>>,
    /// The width and font the rows' heights are for.
    measured: Cell<(i32, usize)>,
    scroll: Scroll,
}

/// A text box's text and what is selected of it.
#[derive(Default)]
pub(crate) struct TextState {
    multiline: bool,
    wrap: bool,
    read_only: bool,
    flat: Cell<bool>,
    no_h_scroll: Cell<bool>,
    text: RefCell<String>,
    laid: RefCell<Laid>,
    /// The selection lies between these bytes; the caret moves.
    anchor: Cell<usize>,
    caret: Cell<usize>,
    scroll: Scroll,
    /// When and where the mouse went down last.
    clicked: Cell<(u32, usize)>,
}

/// A text box's text in lines.
#[derive(Default)]
struct Laid {
    /// The width and font the lines are for.
    key: (i32, usize),
    /// The lines from this byte on are out of date.
    stale_from: usize,
    lines: Vec<Line>,
    widest: i32,
}

impl TextState {
    pub fn new(multiline: bool, wrap: bool, read_only: bool) -> TextState {
        TextState { multiline, wrap, read_only, ..TextState::default() }
    }

    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }

    pub fn flatten(&self, no_h_scroll: bool) {
        self.flat.set(true);
        self.no_h_scroll.set(self.no_h_scroll.get() || no_h_scroll);
    }

    /// Changes the text. The lines before the first change stay laid out, so a log that
    /// only grows is not laid out again as a whole.
    fn replace(&self, new: String) {
        let old = self.text.replace(new);
        let new = self.text.borrow();
        let same = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
        let from = old.as_bytes()[..same].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let mut laid = self.laid.borrow_mut();
        laid.stale_from = laid.stale_from.min(from);
    }

    fn selection(&self) -> Range<usize> {
        let (a, b) = (self.anchor.get(), self.caret.get());
        a.min(b)..a.max(b)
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

/// The thumb of a scroll bar in `track` for `content` pixels, of which `view` show from
/// `pos` on; `None` if all show.
fn thumb(track: &Rect, vertical: bool, content: i32, view: i32, pos: i32, least: i32) -> Option<Rect> {
    let (w, h) = size(track);
    let length = if vertical { h } else { w };
    if content <= view || view <= 0 || length <= 0 {
        return None;
    }
    let part = |n: i32, of: i32, by: i32| (i64::from(n) * i64::from(by) / i64::from(of.max(1))) as i32;
    let long = part(view, content, length).max(least).min(length);
    let at = part(pos, content - view, length - long);
    Some(match vertical {
        true => rect(track.left, track.top + at, track.right, track.top + at + long),
        false => rect(track.left + at, track.top, track.left + at + long, track.bottom),
    })
}

/// The parts of a control that scrolls, in pixels on its window.
struct Parts {
    /// Where the content shows.
    view: Rect,
    /// The tracks of the scroll bars.
    v_track: Option<Rect>,
    h_track: Option<Rect>,
    /// The size of the content.
    content: (i32, i32),
}

impl Control {
    fn scroll(&self) -> &Scroll {
        if self.0.kind == Kind::ListBox {
            &self.0.list.scroll
        } else {
            &self.0.edit.scroll
        }
    }

    fn parts(&self) -> Option<Parts> {
        let (w, r) = (self.window(), self.area());
        let bar = w.px(LIST_SCROLL);
        // A narrow track within the space a scroll bar has on Windows.
        let inside = |r: Rect, vertical: bool| {
            let off = (bar - w.px(THUMB)) / 2;
            let gap = w.px(3);
            match vertical {
                true => rect(r.left + off, r.top + gap, r.left + off + w.px(THUMB), r.bottom - gap),
                false => rect(r.left + gap, r.top + off, r.right - gap, r.top + off + w.px(THUMB)),
            }
        };
        match self.0.kind {
            Kind::ListBox => {
                self.measure();
                let height = self.0.list.rows.borrow().iter().map(|r| r.height).sum();
                let v_track = inside(rect(r.right - bar, r.top, r.right, r.bottom), true);
                Some(Parts { view: r, v_track: Some(v_track), h_track: None, content: (0, height) })
            }
            Kind::TextBox => {
                let e = &self.0.edit;
                let mut inner = r.inset(if e.flat.get() { 0 } else { EDGE });
                let mut v_track = None;
                if e.multiline {
                    v_track = Some(rect(inner.right - bar, inner.top, inner.right, inner.bottom));
                    inner.right -= bar;
                }
                let (px, py) = (w.px(PAD_X), w.px(PAD_Y));
                let mut view = rect(inner.left + px, inner.top + py, inner.right - px, inner.bottom - py);
                self.lay_out((view.right - view.left).max(1));
                let laid = e.laid.borrow();
                let content = (laid.widest, laid.lines.len() as i32 * self.font().line);
                let mut h_track = None;
                if e.multiline && !e.wrap && !e.no_h_scroll.get() && content.0 > view.right - view.left {
                    h_track = Some(inside(rect(inner.left, inner.bottom - bar, inner.right, inner.bottom), false));
                    view.bottom -= bar;
                    v_track = v_track.map(|t| rect(t.left, t.top, t.right, t.bottom - bar));
                }
                Some(Parts { view, v_track: v_track.map(|t| inside(t, true)), h_track, content })
            }
            _ => None,
        }
    }

    /// The control's place, size, font or scaling changed.
    pub(crate) fn layout_changed(&self) {
        if matches!(self.0.kind, Kind::ListBox | Kind::TextBox) {
            self.scroll_by(0, 0);
        }
    }

    /// Scrolls to `x`, `y`, as far as there is something to show.
    fn scroll_to(&self, x: i32, y: i32) {
        let Some(p) = self.parts() else { return };
        let ((vw, vh), s) = (size(&p.view), self.scroll());
        let x = x.min(p.content.0 - vw).max(0);
        let y = y.min(p.content.1 - vh).max(0);
        if (s.x.replace(x), s.y.replace(y)) != (x, y) {
            self.redraw();
        }
    }

    fn scroll_by(&self, dx: i32, dy: i32) {
        let s = self.scroll();
        self.scroll_to(s.x.get().saturating_add(dx), s.y.get().saturating_add(dy));
    }

    /// The mouse wheel turned over the control.
    pub(crate) fn wheel(&self, dx: i32, dy: i32) {
        let step = self.window().px(WHEEL);
        self.scroll_by(dx * step, dy * step);
    }

    // --- the mouse ---

    /// The mouse button went down at a point of the window.
    pub(crate) fn pressed_at(&self, x: i32, y: i32, extend: bool, time: u32) {
        let Some(p) = self.parts() else { return self.redraw() };
        let (s, least, (vw, vh)) = (self.scroll(), self.window().px(MIN_THUMB), size(&p.view));
        // The bar reacts to a click anywhere in its space, not only on the thin track.
        let slack = self.window().px((LIST_SCROLL - THUMB) / 2);
        for (track, vertical) in [(p.v_track, true), (p.h_track, false)] {
            let Some(track) = track.filter(|t| t.inset(-slack).contains(x, y)) else { continue };
            let (content, view, pos) =
                if vertical { (p.content.1, vh, s.y.get()) } else { (p.content.0, vw, s.x.get()) };
            let Some(t) = thumb(&track, vertical, content, view, pos, least) else { continue };
            let (at, from, to) = if vertical { (y, t.top, t.bottom) } else { (x, t.left, t.right) };
            if at >= from && at < to {
                s.grab.set(Some((vertical, at - from)));
                self.redraw();
            } else {
                let page = if at < from { -view } else { view };
                self.scroll_by(if vertical { 0 } else { page }, if vertical { page } else { 0 });
            }
            return;
        }
        match self.0.kind {
            Kind::ListBox => {
                if let Some(row) = self.row_at(y) {
                    self.select(Some(row));
                    self.show_row(row);
                }
            }
            _ => {
                let e = &self.0.edit;
                let at = self.byte_at(x, y);
                let (last, place) = e.clicked.replace((time, at));
                if place == at && time.wrapping_sub(last) < DOUBLE_CLICK && last != 0 {
                    let word = word_around(&e.text.borrow(), at);
                    return self.set_selection(word.start, word.end);
                }
                self.set_selection(if extend { e.anchor.get() } else { at }, at);
            }
        }
    }

    /// The mouse moved with its button down since [`Control::pressed_at`].
    pub(crate) fn dragged_to(&self, x: i32, y: i32) {
        let Some(p) = self.parts() else { return };
        let s = self.scroll();
        if let Some((vertical, offset)) = s.grab.get() {
            let Some(track) = (if vertical { p.v_track } else { p.h_track }) else { return };
            let (vw, vh) = size(&p.view);
            let (content, view) = if vertical { (p.content.1, vh) } else { (p.content.0, vw) };
            let least = self.window().px(MIN_THUMB);
            let Some(t) = thumb(&track, vertical, content, view, 0, least) else { return };
            let (length, long, at) = match vertical {
                true => (size(&track).1, size(&t).1, y - offset - track.top),
                false => (size(&track).0, size(&t).0, x - offset - track.left),
            };
            let to = i64::from(at.clamp(0, length)) * i64::from(content - view) / i64::from((length - long).max(1));
            let to = to as i32;
            return if vertical { self.scroll_to(s.x.get(), to) } else { self.scroll_to(to, s.y.get()) };
        }
        match self.0.kind {
            Kind::ListBox => {
                if let Some(row) = self.row_at(y) {
                    self.select(Some(row));
                    self.show_row(row);
                }
            }
            _ => {
                self.set_selection(self.0.edit.anchor.get(), self.byte_at(x, y));
                self.show_caret();
            }
        }
    }

    /// The mouse button went up.
    pub(crate) fn released(&self) {
        self.scroll().grab.set(None);
        if self.0.kind == Kind::TextBox {
            // As X programs do: what is selected can be pasted with the middle button.
            self.copy_selection(AtomEnum::PRIMARY.into());
        }
    }

    /// Whether the point is over text the mouse can select.
    pub(crate) fn on_text(&self, x: i32, y: i32) -> bool {
        self.0.kind == Kind::TextBox && self.parts().is_some_and(|p| p.view.contains(x, y))
    }

    // --- the keyboard ---

    /// Whether Enter is input for the control.
    pub(crate) fn wants_enter(&self) -> bool {
        self.0.kind == Kind::TextBox && self.0.edit.multiline && !self.0.edit.read_only
    }

    /// The focus came with the Tab key.
    pub(crate) fn focused_by_tab(&self) {
        let e = &self.0.edit;
        if self.0.kind == Kind::TextBox && !e.multiline {
            self.set_selection(0, e.text.borrow().len());
        }
    }

    pub(crate) fn key(&self, k: Key) {
        match self.0.kind {
            Kind::ListBox => self.list_key(k),
            Kind::TextBox => self.edit_key(k),
            _ => {}
        }
    }

    // --- list boxes ---

    /// Appends `line` to a list box, drops the oldest lines beyond 500 and scrolls to
    /// the end.
    pub fn add_line(&self, line: &str) {
        if self.0.kind != Kind::ListBox {
            return;
        }
        self.measure();
        let l = &self.0.list;
        let row = Row { height: self.row_height_px(line), text: line.replace('\0', "") };
        {
            let mut rows = l.rows.borrow_mut();
            rows.push(row);
            let old = rows.len().saturating_sub(MAX_LINES);
            rows.drain(..old);
            l.selected.set(l.selected.get().and_then(|i| i.checked_sub(old)));
        }
        self.redraw();
        // The end, but a last line higher than the box from its start.
        let rows = l.rows.borrow();
        let last = rows.iter().rev().skip(1).map(|r| r.height).sum::<i32>();
        let end = last + rows.last().map_or(0, |r| r.height) - size(&self.area()).1;
        drop(rows);
        self.scroll().y.set(last.min(end).max(0));
    }

    pub(crate) fn line_count(&self) -> usize {
        self.0.list.rows.borrow().len()
    }

    /// A list box's lines.
    pub fn lines(&self) -> Vec<String> {
        self.0.list.rows.borrow().iter().map(|r| r.text.clone()).collect()
    }

    /// The index of a list box's selected line.
    pub fn selected(&self) -> Option<usize> {
        self.0.list.selected.get()
    }

    /// Selects a line of a list box, or none.
    pub fn select(&self, line: Option<usize>) {
        let line = line.filter(|&i| i < self.line_count());
        if self.0.list.selected.replace(line) != line {
            self.redraw();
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
        (self.font().height(l.rest, l.width, Wrap::Words) + w.px(8) + w.border()).max(w.px(ROW_HEIGHT))
    }

    /// Sets every row's height for the list box's current width and font, if they
    /// changed since the last time.
    fn measure(&self) {
        let l = &self.0.list;
        let key = (self.window().px(self.rect().2), font_key(self.font()));
        if l.measured.replace(key) != key {
            for row in l.rows.borrow_mut().iter_mut() {
                row.height = self.row_height_px(&row.text);
            }
            self.redraw();
        }
    }

    /// The row at `y` pixels of the window.
    fn row_at(&self, y: i32) -> Option<usize> {
        self.measure();
        let mut bottom = self.area().top - self.scroll().y.get();
        self.0.list.rows.borrow().iter().position(|r| {
            bottom += r.height;
            y < bottom
        })
    }

    /// Scrolls so that row `i` shows.
    fn show_row(&self, i: usize) {
        self.measure();
        let (top, height) = {
            let rows = self.0.list.rows.borrow();
            let Some(row) = rows.get(i) else { return };
            (rows[..i].iter().map(|r| r.height).sum::<i32>(), row.height)
        };
        let (s, view) = (self.scroll(), size(&self.area()).1);
        let y = s.y.get();
        self.scroll_to(0, if height > view || top < y { top } else { y.max(top + height - view) });
    }

    fn list_key(&self, k: Key) {
        let n = self.line_count();
        if n == 0 {
            return;
        }
        let at = self.selected();
        let page = |down: bool| {
            // As many rows as show at once.
            let rows = self.0.list.rows.borrow();
            let (mut i, mut left) = (at.unwrap_or(0), size(&self.area()).1);
            loop {
                left -= rows[i].height;
                if left <= 0 || (down && i + 1 >= n) || (!down && i == 0) {
                    return i;
                }
                i = if down { i + 1 } else { i - 1 };
            }
        };
        let to = match k.code {
            Code::Down | Code::Right => at.map_or(0, |i| (i + 1).min(n - 1)),
            Code::Up | Code::Left => at.unwrap_or(0).saturating_sub(1),
            Code::Home => 0,
            Code::End => n - 1,
            Code::PageDown => page(true).max(at.map_or(0, |i| (i + 1).min(n - 1))),
            Code::PageUp => page(false).min(at.unwrap_or(0).saturating_sub(1)),
            _ => return,
        };
        self.select(Some(to));
        self.show_row(to);
    }

    /// Draws the rows that show: the row colour (accent surface when selected), a time
    /// in muted text, the text, the divider under the row and, for keyboard focus, the
    /// accent ring; then the scroll bar and the rounded border around the box.
    pub(crate) fn draw_list(&self, canvas: &mut Canvas, r: &Rect, clip: &Rect) {
        let w = self.window();
        let (p, font, bw) = (w.palette(), self.font(), w.border());
        let Some(parts) = self.parts() else { return };
        let (own, back) = self.text_colors(&p);
        canvas.fill(r, back);
        let focus = self.has_focus() && w.focus_shown() && self.is_enabled();
        self.0.drew_focus.set(focus);
        let (list, y) = (&self.0.list, self.scroll().y.get());
        let rows = list.rows.borrow();
        let inner = r.intersect(clip);
        let mut top = r.top - y;
        for (i, row) in rows.iter().enumerate() {
            let full = rect(r.left, top, r.right, top + row.height);
            top += row.height;
            if full.intersect(&inner).is_empty() {
                continue;
            }
            canvas.set_clip(&full.intersect(&inner));
            let selected = list.selected.get() == Some(i);
            let (fill, text, muted) = match (selected, p.high_contrast) {
                (true, true) => (p.accent, p.on_accent, p.on_accent),
                (true, false) => (p.accent_surface, p.text, p.muted),
                (false, _) => (back, own, p.muted),
            };
            canvas.fill(&full, fill);
            if i + 1 < rows.len() {
                canvas.fill(&rect(full.left, full.bottom - bw, full.right, full.bottom), p.divider);
            }
            let l = self.row_layout(&row.text);
            // The text wraps; it and the time start at the same height, centred in the
            // row.
            let lines = font.layout(l.rest, l.width, Wrap::Words);
            let h = lines.len() as i32 * font.line;
            let (x, y) = (full.left + w.px(LIST_PAD_X), full.top + (row.height - bw - h) / 2);
            if !l.stamp.is_empty() {
                font.draw(canvas, &font.single_line(l.stamp, l.stamp_width), x, y, muted);
            }
            for (n, line) in lines.iter().enumerate() {
                font.draw(canvas, line, x + l.stamp_width, y + n as i32 * font.line, text);
            }
            if focus && (selected || list.selected.get().is_none() && i == 0) {
                canvas.stroke_round_rect(&full, 0, w.px(RING_WIDTH), p.accent);
            }
        }
        canvas.set_clip(&inner);
        self.draw_bars(canvas, &parts, &p);
        // The corners, then the border just outside.
        let radius = w.px(CARD_RADIUS);
        canvas.fill_corners(r, radius - bw, self.back_color(&p));
        canvas.set_clip(clip);
        let line = if focus && rows.is_empty() { p.accent } else { p.border };
        canvas.stroke_round_rect(&r.inset(-bw), radius, bw, line);
    }

    fn draw_bars(&self, canvas: &mut Canvas, parts: &Parts, p: &Palette) {
        let (s, least, (vw, vh)) = (self.scroll(), self.window().px(MIN_THUMB), size(&parts.view));
        let color = |held: bool| match (p.high_contrast, held) {
            (true, _) => p.text,
            (_, true) => p.muted,
            _ => between(p.border, p.muted, 90),
        };
        let held = |vertical| s.grab.get().is_some_and(|g| g.0 == vertical);
        if let Some(t) = parts.v_track.and_then(|t| thumb(&t, true, parts.content.1, vh, s.y.get(), least)) {
            draw_thumb(canvas, &t, color(held(true)));
        }
        if let Some(t) = parts.h_track.and_then(|t| thumb(&t, false, parts.content.0, vw, s.x.get(), least)) {
            draw_thumb(canvas, &t, color(held(false)));
        }
    }

    // --- text boxes ---

    pub(crate) fn set_edit_text(&self, s: String) {
        let e = &self.0.edit;
        let s = match e.multiline {
            true => s.replace("\r\n", "\n"),
            false => s.replace(['\r', '\n'], " "),
        };
        if *e.text.borrow() == s {
            return;
        }
        e.replace(s);
        // A place in the text that is still there keeps its selection.
        let text = e.text.borrow();
        for at in [&e.anchor, &e.caret] {
            let mut i = at.get().min(text.len());
            while !text.is_char_boundary(i) {
                i -= 1;
            }
            at.set(i);
        }
        drop(text);
        self.scroll_by(0, 0);
        self.redraw();
    }

    /// Breaks the text into lines for a box `width` pixels wide, where it changed.
    fn lay_out(&self, width: i32) {
        let (e, font) = (&self.0.edit, self.font());
        let mut laid = e.laid.borrow_mut();
        let key = (if e.wrap { width } else { 0 }, font_key(font));
        if laid.key != key {
            (laid.key, laid.stale_from) = (key, 0);
        }
        let from = laid.stale_from;
        if from == usize::MAX {
            return;
        }
        laid.stale_from = usize::MAX;
        laid.lines.retain(|l| l.text.start < from);
        let text = e.text.borrow();
        let wrap = if e.wrap { Wrap::Words } else { Wrap::Off };
        let mut start = from;
        for part in text[from..].split('\n') {
            font.layout_paragraph(part, start, width as f32, wrap, &mut laid.lines);
            start += part.len() + 1;
        }
        // Room for the caret after the last character.
        laid.widest = laid.lines.iter().map(|l| l.full_width().ceil() as i32 + 2).max().unwrap_or(0);
    }

    /// The byte of the text at a point of the window.
    fn byte_at(&self, x: i32, y: i32) -> usize {
        let Some(p) = self.parts() else { return 0 };
        let (s, laid) = (self.scroll(), self.0.edit.laid.borrow());
        let row = (y - self.text_top(&p) + s.y.get()).div_euclid(self.font().line);
        let row = (row.max(0) as usize).min(laid.lines.len() - 1);
        laid.lines[row].byte_at((x - p.view.left + s.x.get()) as f32)
    }

    /// Where the first line is drawn, not scrolled: a single line in the middle.
    fn text_top(&self, p: &Parts) -> i32 {
        match self.0.edit.multiline {
            true => p.view.top,
            false => p.view.top + (size(&p.view).1 - self.font().line) / 2,
        }
    }

    fn set_selection(&self, anchor: usize, caret: usize) {
        let e = &self.0.edit;
        if (e.anchor.replace(anchor), e.caret.replace(caret)) != (anchor, caret) {
            self.redraw();
        }
    }

    /// The line the caret is on, and its x in pixels.
    fn caret_place(&self) -> (usize, i32) {
        let (laid, at) = (self.0.edit.laid.borrow(), self.0.edit.caret.get());
        let row = laid.lines.partition_point(|l| l.text.start <= at).saturating_sub(1);
        (row, laid.lines.get(row).map_or(0, |l| l.x_of(at).round() as i32))
    }

    /// Scrolls so that the caret shows.
    fn show_caret(&self) {
        let Some(p) = self.parts() else { return };
        let ((row, x), (vw, vh), line, s) = (self.caret_place(), size(&p.view), self.font().line, self.scroll());
        let y = row as i32 * line;
        let sy = s.y.get().min(y).max(y + line - vh);
        let sx = s.x.get().min(x).max(x + 2 - vw);
        self.scroll_to(sx, sy);
    }

    fn copy_selection(&self, to: u32) {
        let e = &self.0.edit;
        let text = e.text.borrow()[e.selection()].to_string();
        if !text.is_empty() {
            self.window().0.display.copy(self.window().xid(), to, &text);
        }
    }

    /// Asks for what is copied elsewhere; it comes to [`Control::insert`].
    fn paste(&self, from: u32) {
        let (d, w) = (&self.window().0.display, self.window());
        if !self.0.edit.read_only {
            let (a, time) = (&d.atoms, d.time.get());
            let _ = d.conn.convert_selection(w.xid(), from, a.UTF8_STRING, a.NEWHELP_PASTE, time);
        }
    }

    /// The middle mouse button was clicked: it pastes what is selected.
    pub(crate) fn paste_selection(&self, x: i32, y: i32) {
        if self.on_text(x, y) && !self.0.edit.read_only {
            self.focus();
            let at = self.byte_at(x, y);
            self.set_selection(at, at);
            self.paste(AtomEnum::PRIMARY.into());
        }
    }

    /// Puts `s` in place of what is selected, as the user's input.
    pub(crate) fn insert(&self, s: &str) {
        let e = &self.0.edit;
        if self.0.kind != Kind::TextBox || e.read_only {
            return;
        }
        let s: String = match e.multiline {
            true => s.replace("\r\n", "\n"),
            false => s.replace(['\r', '\n'], " "),
        };
        let s: String = s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        let (at, mut text) = (e.selection(), e.text());
        text.replace_range(at.clone(), &s);
        e.replace(text);
        let caret = at.start + s.len();
        e.anchor.set(caret);
        e.caret.set(caret);
        self.redraw();
        self.show_caret();
    }

    fn edit_key(&self, k: Key) {
        let e = &self.0.edit;
        let clipboard = self.window().0.display.atoms.CLIPBOARD;
        let len = e.text.borrow().len();
        if let Code::Char(c) = k.code {
            match c.to_ascii_lowercase() {
                'c' if k.ctrl => self.copy_selection(clipboard),
                'x' if k.ctrl => {
                    self.copy_selection(clipboard);
                    if !e.selection().is_empty() {
                        self.insert("");
                    }
                }
                'v' if k.ctrl => self.paste(clipboard),
                'a' if k.ctrl => self.set_selection(0, len),
                _ if k.ctrl => {}
                _ => self.insert(c.encode_utf8(&mut [0; 4])),
            }
            return;
        }
        if k.code == Code::Enter && self.wants_enter() {
            return self.insert("\n");
        }
        let Some(p) = self.parts() else { return };
        let (vw, vh, line) = (size(&p.view).0, size(&p.view).1, self.font().line);
        if e.read_only && !k.shift {
            // Nobody sees a caret here: the keys scroll.
            match k.code {
                Code::Up => self.scroll_by(0, -line),
                Code::Down => self.scroll_by(0, line),
                Code::PageUp => self.scroll_by(0, line - vh),
                Code::PageDown => self.scroll_by(0, vh - line),
                Code::Left => self.scroll_by(-vw / 8, 0),
                Code::Right => self.scroll_by(vw / 8, 0),
                Code::Home => self.scroll_to(0, 0),
                Code::End => self.scroll_to(0, i32::MAX),
                _ => {}
            }
            return;
        }
        let (at, selection) = (e.caret.get(), e.selection());
        let before = |at: usize| e.text.borrow()[..at].char_indices().next_back().map_or(0, |c| c.0);
        let after = |at: usize| e.text.borrow()[at..].chars().next().map_or(at, |c| at + c.len_utf8());
        let by_lines = |n: i32| {
            let (row, x) = self.caret_place();
            let laid = e.laid.borrow();
            let to = (row as i32 + n).clamp(0, laid.lines.len() as i32 - 1);
            laid.lines[to as usize].byte_at(x as f32)
        };
        let of_line = |end: bool| {
            let row = self.caret_place().0;
            let l = e.laid.borrow().lines[row].text.clone();
            if end {
                l.end
            } else {
                l.start
            }
        };
        let to = match k.code {
            Code::Backspace | Code::Delete => {
                if e.read_only {
                    return;
                }
                if selection.is_empty() {
                    let other = if k.code == Code::Delete { after(at) } else { before(at) };
                    e.anchor.set(other);
                    e.caret.set(at);
                }
                if !e.selection().is_empty() {
                    self.insert("");
                }
                return;
            }
            Code::Left if !k.shift && !selection.is_empty() => selection.start,
            Code::Right if !k.shift && !selection.is_empty() => selection.end,
            Code::Left => before(at),
            Code::Right => after(at),
            Code::Up => by_lines(-1),
            Code::Down => by_lines(1),
            Code::PageUp => by_lines(1 - vh / line),
            Code::PageDown => by_lines(vh / line - 1),
            Code::Home if k.ctrl => 0,
            Code::End if k.ctrl => len,
            Code::Home => of_line(false),
            Code::End => of_line(true),
            _ => return,
        };
        self.set_selection(if k.shift { e.anchor.get() } else { to }, to);
        self.show_caret();
    }

    pub(crate) fn draw_edit(&self, canvas: &mut Canvas, r: &Rect, clip: &Rect) {
        let w = self.window();
        let (p, font, e) = (w.palette(), self.font(), &self.0.edit);
        let Some(parts) = self.parts() else { return };
        let (fg, bg) = self.text_colors(&p);
        canvas.fill(r, bg);
        let focus = self.has_focus() && w.focus_shown() && self.is_enabled();
        self.0.drew_focus.set(focus);
        if focus {
            canvas.stroke_round_rect(r, 0, w.border(), p.accent);
        } else if !e.flat.get() {
            canvas.stroke_round_rect(r, 0, w.border(), p.border);
        }
        self.draw_bars(canvas, &parts, &p);

        let view = parts.view.intersect(clip);
        canvas.set_clip(&view);
        let (s, laid, selected) = (self.scroll(), e.laid.borrow(), e.selection());
        let (left, top) = (parts.view.left - s.x.get(), self.text_top(&parts) - s.y.get());
        let first = ((view.top - top).max(0) / font.line) as usize;
        let last = ((view.bottom - top).max(0) / font.line) as usize + 1;
        for (i, line) in laid.lines.iter().enumerate().take(last).skip(first) {
            let y = top + i as i32 * font.line;
            font.draw(canvas, line, left, y, fg);
            let (from, to) = (selected.start.max(line.text.start), selected.end.min(line.text.end));
            // A selected line end shows as a little space.
            let more = if selected.end > line.text.end && selected.start <= line.text.end { font.line / 4 } else { 0 };
            if from < to || more > 0 {
                let x = |at: usize| left + line.x_of(at.min(line.text.end)).round() as i32;
                let mark = rect(x(from), y, x(to.max(from)) + more, y + font.line);
                canvas.set_clip(&mark.intersect(&view));
                canvas.fill(&mark, p.accent);
                font.draw(canvas, line, left, y, p.on_accent);
                canvas.set_clip(&view);
            }
        }
        drop(laid);
        if self.has_focus() && !e.read_only && self.is_enabled() {
            let (row, x) = self.caret_place();
            let y = top + row as i32 * font.line;
            canvas.fill(&rect(left + x, y, left + x + w.border(), y + font.line), fg);
        }
    }

    /// Row heights and how far the list is scrolled, for tests.
    #[cfg(test)]
    pub(crate) fn list_view(&self) -> (Vec<i32>, i32) {
        self.measure();
        (self.0.list.rows.borrow().iter().map(|r| r.height).collect(), self.scroll().y.get())
    }

    /// The number of lines, how far they are scrolled and what is selected, for tests.
    #[cfg(test)]
    pub(crate) fn edit_view(&self) -> (usize, (i32, i32), Range<usize>) {
        self.parts();
        let (s, e) = (self.scroll(), &self.0.edit);
        let lines = e.laid.borrow().lines.len();
        (lines, (s.x.get(), s.y.get()), e.selection())
    }
}

/// Tells fonts apart; they live forever.
fn font_key(f: &'static Font) -> usize {
    std::ptr::from_ref(f) as usize
}

/// The word (or run of other characters) at byte `at`.
fn word_around(s: &str, at: usize) -> Range<usize> {
    let kind = |c: char| {
        if c == '\n' {
            0
        } else if c.is_whitespace() {
            1
        } else if c.is_alphanumeric() || c == '_' {
            2
        } else {
            3
        }
    };
    let Some(here) = s[at..].chars().next().map(kind).filter(|&k| k != 0).or(s[..at].chars().next_back().map(kind))
    else {
        return at..at;
    };
    if here == 0 {
        return at..at;
    }
    let before = s[..at].chars().rev().take_while(|&c| kind(c) == here).map(char::len_utf8).sum::<usize>();
    let after = s[at..].chars().take_while(|&c| kind(c) == here).map(char::len_utf8).sum::<usize>();
    at - before..at + after
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbs_show_where_the_view_is() {
        let track = rect(0, 10, 7, 110);
        assert_eq!(thumb(&track, true, 90, 100, 0, 24), None);
        assert_eq!(thumb(&track, true, 200, 100, 0, 24), Some(rect(0, 10, 7, 60)));
        assert_eq!(thumb(&track, true, 200, 100, 100, 24), Some(rect(0, 60, 7, 110)));
        assert_eq!(thumb(&track, true, 1_000_000, 100, 999_900, 24), Some(rect(0, 86, 7, 110)));
        assert_eq!(thumb(&rect(0, 0, 10, 10), false, 200, 100, 0, 24), Some(rect(0, 0, 10, 10)));
    }

    #[test]
    fn double_clicks_select_words() {
        let s = "größe  a_b(x)\nend";
        assert_eq!(&s[word_around(s, 4)], "größe");
        assert_eq!(&s[word_around(s, 8)], "  ");
        assert_eq!(&s[word_around(s, 10)], "a_b");
        assert_eq!(&s[word_around(s, s.len())], "end");
        assert_eq!(word_around("", 0), 0..0);
        assert_eq!(word_around("a\n\nb", 2), 2..2);
    }
}
