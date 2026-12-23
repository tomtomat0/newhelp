//! The sizes of what is drawn, in DIPs, and the check of a window's layout.

use crate::{Control, Window};

// Buttons and check boxes.
/// The shape sits this far inside the control: 2 ring + 1 gap.
pub(crate) const RING_INSET: i32 = 3;
pub(crate) const RING_WIDTH: i32 = 2;
pub(crate) const BUTTON_RADIUS: i32 = 6;
pub(crate) const CHOICE_RADIUS: i32 = 8;
pub(crate) const CHECK_SIZE: i32 = 16;
pub(crate) const CHECK_RADIUS: i32 = 4;
/// Between the box and the label.
pub(crate) const CHECK_GAP: i32 = 8;
pub(crate) const GLYPH_SIZE: i32 = 32;
pub(crate) const CHOICE_PAD: i32 = 16;
pub(crate) const CHOICE_GAP: i32 = 14;
pub(crate) const SHIELD_GAP: i32 = 6;
/// Between a button's border and its text.
pub(crate) const LABEL_PAD: i32 = 8;

// Cards, the pill and lists.
pub(crate) const CARD_RADIUS: i32 = 8;
pub(crate) const PILL_DOT: i32 = 6;
pub(crate) const PILL_PAD: i32 = 10;
pub(crate) const PILL_GAP: i32 = 6;
/// A list row.
pub(crate) const ROW_HEIGHT: i32 = 28;
/// Space before a list row's text.
pub(crate) const LIST_PAD_X: i32 = 12;
/// Between a row's time and its text.
pub(crate) const TIME_GAP: i32 = 10;
/// What a row keeps free for the vertical scroll bar, whether it is shown or not
/// (so a row never wraps differently when the bar comes).
pub(crate) const LIST_SCROLL: i32 = 17;
/// How many lines a list box keeps.
pub(crate) const MAX_LINES: usize = 500;

/// `v` DIPs in pixels at `dpi`, rounded like MulDiv.
pub(crate) fn scale(v: i32, dpi: u32) -> i32 {
    let n = v * dpi as i32;
    (if n >= 0 { n + 48 } else { n - 48 }) / 96
}

/// The visible controls' layout problems: for each pair whose rectangles intersect,
/// `A|B` with their texts, and for each that is not entirely inside the client area,
/// `A|window`. Cards are not controls and never count.
pub fn overlaps(w: &Window) -> Vec<String> {
    let (cw, ch) = w.client_size();
    let visible: Vec<_> = w.controls().into_iter().filter(Control::is_visible).collect();
    let mut out = Vec::new();
    for (i, a) in visible.iter().enumerate() {
        let (ax, ay, acx, acy) = a.rect();
        if ax < 0 || ay < 0 || ax + acx > cw || ay + acy > ch {
            out.push(format!("{}|window", a.text()));
        }
        for b in &visible[i + 1..] {
            let (bx, by, bcx, bcy) = b.rect();
            if ax < bx + bcx && bx < ax + acx && ay < by + bcy && by < ay + acy {
                out.push(format!("{}|{}", a.text(), b.text()));
            }
        }
    }
    out
}
