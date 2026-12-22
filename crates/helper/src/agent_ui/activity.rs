//! The activity window: what the supporter does, with an open question above.

use super::{button_width, client_height, options, Shared, MARGIN, MIN_LIST, TOP};
use crate::ui::{fit, BUTTON_GAP, BUTTON_H, MIN_BUTTON, RING};
use nh_winui::{Asker, AskerHooks, Card, CardKind, Control, Options, TextStyle, Ui, Window};
use std::{cell::Cell, io, rc::Rc, sync::Arc};

// The layout, in DIPs.
const WIDTH: i32 = 460;
const HEIGHT: i32 = 420;
/// Between a card's border and its content.
const PAD: i32 = 16;

/// An Allow/Deny question.
pub(super) struct Question {
    pub text: String,
    /// Whether the supporter may see the screen.
    pub screen: bool,
}

pub(super) struct Activity {
    s: Arc<Shared>,
    pub w: Window,
    /// Behind an open question.
    card: Card,
    pub prompt: Control,
    pub allow: Control,
    pub deny: Control,
    title: Control,
    pub list: Control,
    pub asker: Asker<Question>,
    pub shown: Cell<bool>,
    placed: Cell<bool>,
    /// `layout` is running (it can resize the window, which calls it again).
    laying: Cell<bool>,
}

impl Activity {
    pub fn start(s: &Arc<Shared>) -> io::Result<Ui<Activity>> {
        let s = s.clone();
        let options = Options { esc_closes: true, ..options(WIDTH, HEIGHT) };
        let (ui, _thread) = Window::start(options, move |w| Activity::new(w, s))?;
        Ok(ui)
    }

    fn new(w: &Window, s: Arc<Shared>) -> Rc<Activity> {
        let inner = WIDTH - 2 * MARGIN;
        let card = w.card(MARGIN, TOP, inner, 100, CardKind::Accent);
        card.show(false);
        let prompt = w.label(MARGIN + PAD, TOP + PAD, inner - 2 * PAD, 22, "");
        prompt.set_style(TextStyle::Heading);
        prompt.show(false);
        // Both are secondary and neither is the default; Allow comes first in
        // the Tab order, as in the other question windows.
        let allow = w.button(MARGIN, 0, MIN_BUTTON, BUTTON_H, s.t("btn_allow"));
        let deny = w.button(MARGIN, 0, MIN_BUTTON, BUTTON_H, s.t("btn_deny"));
        let title = w.label(MARGIN, 0, inner, 20, s.t("activity"));
        title.set_font(10, true);
        let list = w.list_box(MARGIN, 0, inner, 100);
        // The list gets the focus: a key pressed meanwhile can't answer.
        let asker = Asker::new(w, &allow, &deny, Some(&list));
        let a = Rc::new(Activity {
            s,
            w: w.clone(),
            card,
            prompt,
            allow,
            deny,
            title,
            list,
            asker,
            shown: Cell::new(false),
            placed: Cell::new(false),
            laying: Cell::new(false),
        });
        let (show, hide, changed) = (a.clone(), a.clone(), a.clone());
        a.asker.set_hooks(AskerHooks {
            show: Box::new(move |q: &Question| {
                show.prompt.set_text(&q.text);
                show.prompt.show(true);
                show.card.show(true);
                show.show();
            }),
            hide: Box::new(move |_| {
                hide.prompt.show(false);
                hide.card.show(false);
            }),
            changed: Box::new(move || changed.layout()),
            ..AskerHooks::default()
        });
        // Closing hides the window and answers an open question Deny.
        w.set_on_close({
            let a = a.clone();
            move || {
                a.asker.answer(false);
                a.shown.set(false);
                a.w.hide();
            }
        });
        w.set_on_resize({
            let a = a.clone();
            move |_, _| a.layout()
        });
        a.layout();
        a
    }

    /// Stacks the open question (if any, on its card) above the list; the
    /// window grows if they need more room than it has.
    fn layout(&self) {
        if self.laying.replace(true) {
            return;
        }
        let inner = WIDTH - 2 * MARGIN;
        let mut y = TOP;
        if self.prompt.is_visible() {
            let x = MARGIN + PAD;
            let mut at = y + PAD;
            at += fit(&self.prompt, x, at, inner - 2 * PAD) + 12;
            let allow_w = button_width(&self.allow);
            self.allow.move_to(x - RING, at - RING, allow_w, BUTTON_H);
            self.deny.move_to(x - RING + allow_w + BUTTON_GAP, at - RING, button_width(&self.deny), BUTTON_H);
            at += BUTTON_H - 2 * RING + PAD;
            self.card.move_to(MARGIN, y, inner, at - y);
            y = at + 14;
        }
        self.title.move_to(MARGIN, y, inner, 20);
        y += 24;
        let need = y + MIN_LIST + TOP;
        if need > client_height(&self.w) {
            self.w.set_client_size(WIDTH, need);
        }
        self.list.move_to(MARGIN, y, inner, (client_height(&self.w) - TOP - y).max(MIN_LIST));
        self.laying.set(false);
    }

    /// Opens the window, centred the first time.
    pub fn show(&self) {
        self.shown.set(true);
        if self.s.hidden {
            return;
        }
        if !self.placed.replace(true) {
            self.w.move_centre();
        }
        self.w.show();
    }

    /// Closes an open screen view question with Deny: the session has ended.
    pub fn close_screen_question(&self) {
        if self.asker.current().is_some_and(|q| q.screen) {
            self.asker.cancel();
        }
    }
}
