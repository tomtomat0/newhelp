//! Cards: panels behind the controls. A control whose rectangle lies inside a
//! visible card is drawn on the card's colour.

use super::raster::{rect, Canvas};
use super::window::Window;
use crate::metrics::CARD_RADIUS;
use crate::surface::{card_colors, CardKind};
use crate::theme::Palette;
use std::cell::Cell;
use std::rc::Rc;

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
        if !self.is_destroyed() {
            self.0.cards.borrow_mut().push(c.clone());
        }
        self.repaint_all();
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

    pub(crate) fn draw_cards(&self, canvas: &mut Canvas) {
        let p = self.palette();
        let (radius, bw) = (self.px(CARD_RADIUS), self.border());
        for c in self.0.cards.borrow().iter().filter(|c| c.is_visible()) {
            let (fill, border) = card_colors(&p, c.0.kind);
            let (x, y, cx, cy) = c.0.rect.get();
            let r = rect(self.px(x), self.px(y), self.px(x + cx), self.px(y + cy));
            canvas.fill_round_rect(&r, radius, fill);
            canvas.stroke_round_rect(&r, radius, bw, border);
        }
    }
}
