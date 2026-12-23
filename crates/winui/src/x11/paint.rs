//! How the controls look. Everything here draws as `src/win` does.

use super::control::{Control, Kind};
use super::icon::{app_icon, AppIcon};
use super::raster::{pt, rect, size, swap, Canvas, Rect};
use super::text::{style_font, Font, Wrap};
use crate::button::{button_colors, check_colors, ButtonKind, ButtonState};
use crate::metrics::{
    BUTTON_RADIUS, CHECK_GAP, CHECK_RADIUS, CHECK_SIZE, CHOICE_GAP, CHOICE_PAD, CHOICE_RADIUS, GLYPH_SIZE, LABEL_PAD,
    PILL_DOT, PILL_GAP, PILL_PAD, RING_INSET, RING_WIDTH, SHIELD_GAP,
};
use crate::surface::StepState;
use crate::theme::{Palette, TextStyle};

/// The edge of a small icon in DIPs.
const SMALL_ICON: i32 = 16;

/// Where a text goes in its rectangle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Centre,
}

impl Control {
    /// Draws the control if it lies in `clip`.
    pub(crate) fn draw(&self, canvas: &mut Canvas, clip: &Rect) {
        let r = self.area();
        // A list's border lies just outside.
        let around = r.inset(-self.window().border());
        if around.intersect(clip).is_empty() {
            return;
        }
        self.0.paints.set(self.0.paints.get() + 1);
        canvas.set_clip(&r.intersect(clip));
        match self.0.kind {
            Kind::Label => self.draw_label(canvas, &r),
            Kind::Button => self.draw_button(canvas, &r),
            Kind::CheckBox => self.draw_check(canvas, &r),
            Kind::ListBox => self.draw_list(canvas, &r, clip),
            Kind::TextBox => self.draw_edit(canvas, &r, clip),
            Kind::Pill => self.draw_pill(canvas, &r),
            Kind::Marker => self.draw_marker(canvas, &r),
        }
    }

    /// The colour behind a control: the colour of the card it lies in, else the
    /// window background.
    pub(crate) fn back_color(&self, p: &Palette) -> u32 {
        self.window().card_color_at(self.rect(), p).unwrap_or(p.background)
    }

    /// Text and background colours: its own, else the palette's text (or muted or
    /// danger text) on what is behind the control.
    pub(crate) fn text_colors(&self, p: &Palette) -> (u32, u32) {
        if let Some(own) = self.0.colors.get() {
            return own;
        }
        let fg = if self.0.danger.get() {
            p.danger
        } else if !self.is_enabled() {
            p.disabled_text
        } else if self.0.muted.get() {
            p.muted
        } else {
            p.text
        };
        (fg, self.back_color(p))
    }

    fn draw_label(&self, canvas: &mut Canvas, r: &Rect) {
        let (fg, bg) = self.text_colors(&self.window().palette());
        canvas.fill(r, bg);
        let (font, text) = (self.font(), self.text());
        if self.0.single_line.get() {
            draw_line(canvas, font, &text, r, Align::Left, fg);
        } else {
            draw_lines(canvas, font, &text, r, fg);
        }
    }

    fn state(&self) -> ButtonState {
        let (w, id) = (self.window(), self.id());
        let disabled = !self.is_enabled();
        let focus = self.has_focus() && w.focus_shown() && !disabled;
        self.0.drew_focus.set(focus);
        ButtonState { disabled, hover: w.is_hovered(id), pressed: w.is_pressed(id), focus }
    }

    fn draw_button(&self, canvas: &mut Canvas, full: &Rect) {
        let w = self.window();
        let (p, st, kind) = (w.palette(), self.state(), self.kind());
        let colors = button_colors(&p, kind, st);
        canvas.fill(full, self.back_color(&p));
        let radius = w.px(if kind == ButtonKind::Choice { CHOICE_RADIUS } else { BUTTON_RADIUS });
        let ring = w.px(RING_INSET);
        let shape = full.inset(ring);
        canvas.fill_round_rect(&shape, radius, colors.fill);
        canvas.stroke_round_rect(&shape, radius, w.border(), colors.border);
        if st.focus {
            canvas.stroke_round_rect(full, radius + ring, w.px(RING_WIDTH), p.accent);
        }
        if kind == ButtonKind::Choice {
            self.draw_choice(canvas, &shape.inset(w.border()), &p, st, colors.text);
        } else {
            // Pad once from the control's edge (ring room, border and 8 DIPs of
            // space), so text_width + 24 DIPs always fits whatever the rounding.
            let pad = w.px(RING_INSET + 1 + LABEL_PAD);
            self.draw_caption(canvas, rect(full.left + pad, full.top, full.right - pad, full.bottom), colors.text);
        }
    }

    /// Draws a push button's text (and shield or icon) centred in `r`.
    fn draw_caption(&self, canvas: &mut Canvas, r: Rect, color: u32) {
        let w = self.window();
        let (font, text) = (self.font(), self.caption());
        let (shield, icon) = (self.has_shield(), self.0.app_icon.get());
        if !shield && !icon {
            return draw_line(canvas, font, &text, &r, Align::Centre, color);
        }
        let (edge, gap) = (w.px(SMALL_ICON), w.px(SHIELD_GAP));
        let total = (edge + gap + font.width(&text).ceil() as i32).min(r.right - r.left);
        let x = r.left + (r.right - r.left - total) / 2;
        let y = r.top + (r.bottom - r.top - edge) / 2;
        if shield {
            draw_shield(canvas, x, y, edge, color);
        } else {
            let icon = app_icon(w.tray_app_icon());
            let picture = AppIcon::at_size(icon, edge);
            let off = (edge - picture.size) / 2;
            canvas.draw_icon(&picture.rgba, picture.size, x + off, y + off);
        }
        draw_line(canvas, font, &text, &rect(x + edge + gap, r.top, r.right, r.bottom), Align::Left, color);
    }

    /// Draws a Choice: a glyph square, then the title over the muted description,
    /// left-aligned and centred vertically as a block.
    fn draw_choice(&self, canvas: &mut Canvas, r: &Rect, p: &Palette, st: ButtonState, color: u32) {
        let w = self.window();
        let (pad, gs) = (w.px(CHOICE_PAD), w.px(GLYPH_SIZE));
        let (gx, gy) = (r.left + pad, r.top + (r.bottom - r.top - gs) / 2);
        let square = rect(gx, gy, gx + gs, gy + gs);
        let (fill, mark) = if st.disabled {
            (p.background, p.disabled_text)
        } else if p.high_contrast {
            (p.surface, p.text)
        } else if st.hover || st.pressed {
            (p.background, p.accent) // the choice itself is in the accent surface now
        } else {
            (p.accent_surface, p.accent)
        };
        canvas.fill_round_rect(&square, w.px(CHOICE_RADIUS), fill);
        if p.high_contrast {
            canvas.stroke_round_rect(&square, w.px(CHOICE_RADIUS), w.border(), mark);
        }
        let glyph = self.0.glyph.borrow().clone();
        if glyph.is_empty() {
            // A chevron pointing right.
            let k = w.0.dpi.get() as f32 / 96.0;
            let (cx, cy) = (gx as f32 + gs as f32 / 2.0, gy as f32 + gs as f32 / 2.0);
            let points = [pt(cx - 2.5 * k, cy - 5.5 * k), pt(cx + 3.0 * k, cy), pt(cx - 2.5 * k, cy + 5.5 * k)];
            canvas.stroke_lines(&points, 2.0 * k, mark);
        } else {
            draw_line(canvas, self.font(), &glyph, &square, Align::Centre, mark);
        }

        let title_font = self.font();
        let small = style_font(TextStyle::Small, w.0.dpi.get()).unwrap_or(title_font);
        let (title, description) = (self.caption(), self.0.description.borrow().clone());
        let (left, right) = (gx + gs + w.px(CHOICE_GAP), r.right - pad);
        let gap = w.px(2);
        let h = title_font.height(&title, right - left, Wrap::Words);
        let dh = match description.is_empty() {
            true => 0,
            false => small.height(&description, right - left, Wrap::Words) + gap,
        };
        let top = (r.top + (r.bottom - r.top - h - dh) / 2).max(r.top);
        draw_lines(canvas, title_font, &title, &rect(left, top, right, top + h), color);
        if !description.is_empty() {
            let muted = if st.disabled { p.disabled_text } else { p.muted };
            draw_lines(canvas, small, &description, &rect(left, top + h + gap, right, r.bottom), muted);
        }
    }

    /// Draws a check box: a rounded box (accent with a tick when checked), the focus
    /// ring around it for keyboard focus, then the label.
    fn draw_check(&self, canvas: &mut Canvas, full: &Rect) {
        let w = self.window();
        let (p, st, checked) = (w.palette(), self.state(), self.is_checked());
        let colors = check_colors(&p, checked, st);
        let (text_color, back) = self.0.colors.get().unwrap_or((colors.text, self.back_color(&p)));
        canvas.fill(full, back);
        let (edge, ring) = (w.px(CHECK_SIZE), w.px(RING_INSET));
        let top = full.top + (full.bottom - full.top - edge) / 2;
        let square = rect(full.left + ring, top, full.left + ring + edge, top + edge);
        canvas.fill_round_rect(&square, w.px(CHECK_RADIUS), colors.fill);
        canvas.stroke_round_rect(&square, w.px(CHECK_RADIUS), w.border(), colors.border);
        if checked {
            let k = w.0.dpi.get() as f32 / 96.0;
            let (x, y) = (square.left as f32, square.top as f32);
            let points =
                [pt(x + 3.75 * k, y + 8.25 * k), pt(x + 6.75 * k, y + 11.25 * k), pt(x + 12.25 * k, y + 5.0 * k)];
            canvas.stroke_lines(&points, 1.75 * k, colors.tick);
        }
        if st.focus {
            canvas.stroke_round_rect(&square.inset(-ring), w.px(CHECK_RADIUS) + ring, w.px(RING_WIDTH), p.accent);
        }

        let (left, font, text) = (square.right + w.px(CHECK_GAP), self.font(), self.caption());
        let h = font.height(&text, full.right - left, Wrap::Words);
        let y = (full.top + (full.bottom - full.top - h) / 2).max(full.top);
        draw_lines(canvas, font, &text, &rect(left, y, full.right, y + h), text_color);
    }

    fn draw_pill(&self, canvas: &mut Canvas, full: &Rect) {
        let w = self.window();
        let p = w.palette();
        canvas.fill(full, self.back_color(&p));
        let (width, height) = size(full);
        canvas.fill_round_rect(full, height / 2, p.success_bg);
        if p.high_contrast {
            canvas.stroke_round_rect(full, height / 2, w.border(), p.success_text);
        }
        let (font, text, color) = (self.font(), self.text(), p.success_text);
        let (dot, gap) = (w.px(PILL_DOT), w.px(PILL_GAP));
        let tw = (font.width(&text).ceil() as i32).min(width - 2 * w.px(PILL_PAD) - dot - gap);
        let x = full.left + (width - (dot + gap + tw)) / 2;
        let y = full.top + height / 2 - dot / 2;
        canvas.fill_circle(&rect(x, y, x + dot, y + dot), color);
        let place = rect(x + dot + gap, full.top, x + dot + gap + tw + 2, full.bottom);
        draw_line(canvas, font, &text, &place, Align::Left, color);
    }

    /// Draws a step's marker.
    fn draw_marker(&self, canvas: &mut Canvas, full: &Rect) {
        let w = self.window();
        let p = w.palette();
        canvas.fill(full, self.back_color(&p));
        let k = w.0.dpi.get() as f32 / 96.0;
        let (cx, cy) = ((full.left + full.right) as f32 / 2.0, (full.top + full.bottom) as f32 / 2.0);
        let at = |x: f32, y: f32| pt(cx + x * k, cy + y * k);
        // The mark's colour on the success and danger discs.
        let mark = if p.high_contrast { p.background } else { p.on_accent };
        let (ring, width) = (full.inset(w.px(2)), w.px(2));
        match self.0.mark.get() {
            StepState::Done => {
                canvas.fill_circle(full, p.success);
                canvas.stroke_lines(&[at(-4.25, 0.25), at(-1.25, 3.25), at(4.25, -3.0)], 1.75 * k, mark);
            }
            StepState::Failed => {
                canvas.fill_circle(full, p.danger);
                canvas.stroke_lines(&[at(-3.5, -3.5), at(3.5, 3.5)], 1.75 * k, mark);
                canvas.stroke_lines(&[at(3.5, -3.5), at(-3.5, 3.5)], 1.75 * k, mark);
            }
            StepState::Running => canvas.stroke_arc(&ring, self.0.angle.get() as f32, 270.0, width, p.accent),
            StepState::Todo => canvas.stroke_arc(&ring, 0.0, 360.0, width, p.border),
        }
    }
}

/// Draws `text` on one line, centred vertically in `r` and cut with "…" if needed.
fn draw_line(canvas: &mut Canvas, font: &Font, text: &str, r: &Rect, align: Align, color: u32) {
    let (w, h) = size(r);
    let line = font.single_line(text, w);
    let off = if align == Align::Centre { ((w as f32 - line.width) / 2.0).round() as i32 } else { 0 };
    font.draw(canvas, &line, r.left + off.max(0), r.top + (h - font.line) / 2, color);
}

/// Draws `text` wrapped at the width of `r`, from its top.
fn draw_lines(canvas: &mut Canvas, font: &Font, text: &str, r: &Rect, color: u32) {
    for (i, line) in font.layout(text, r.right - r.left, Wrap::Words).iter().enumerate() {
        font.draw(canvas, line, r.left, r.top + i as i32 * font.line, color);
    }
}

/// Draws a shield `edge` pixels high in `color`, its right half lighter.
fn draw_shield(canvas: &mut Canvas, x: i32, y: i32, edge: i32, color: u32) {
    let k = edge as f32 / 16.0;
    let at = |px: f32, py: f32| pt(x as f32 + px * k, y as f32 + py * k);
    // The left half from the top down; the right one mirrors it.
    let half = [(8.0, 0.8), (5.6, 2.3), (2.0, 3.0), (2.0, 7.6), (2.5, 9.9), (3.8, 12.0), (5.7, 13.9), (8.0, 15.3)];
    let left: Vec<_> = half.iter().map(|&(px, py)| at(px, py)).collect();
    let right: Vec<_> = half.iter().map(|&(px, py)| at(16.0 - px, py)).collect();
    canvas.fill_polygon(&left, color);
    canvas.stroke_lines(&right, 1.3 * k, color);
}

/// Draws the scroll bar's thumb, a rounded bar in the middle of its track.
pub(crate) fn draw_thumb(canvas: &mut Canvas, thumb: &Rect, color: u32) {
    let (w, h) = size(thumb);
    canvas.fill_round_rect(thumb, w.min(h) / 2, color);
}

/// A colour between two, `part` of 256 of the second.
pub(crate) fn between(a: u32, b: u32, part: u32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (a >> shift & 0xFF, b >> shift & 0xFF);
        ((a * (256 - part) + b * part) >> 8) << shift
    };
    channel(0) | channel(8) | channel(16)
}

/// The pixel of a COLORREF in a [`Canvas`], as an RGB triple.
pub(crate) fn rgb_bytes(px: u32) -> [u8; 3] {
    let c = swap(px);
    [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}
