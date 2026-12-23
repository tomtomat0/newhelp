//! The window that asks the supporter to approve a change: the header (who
//! asks for what, why, and where a file goes) in a small read-only text box,
//! the body (script or file) in a large one, both scrollable on cards, and
//! Decline and Approve, neither the default.
//!
//! The header box does not wrap lines itself: a line it wrapped would start
//! without a marker, and a path could then make a line that reads like a
//! Destination line. Instead [`Dialog::layout`] wraps each field to the box's
//! measured width with [`wrap_field`], so every further line of a field starts
//! with a marker and nothing is out of view to the right.

use super::RING;
use crate::approval::{approval_body, approval_fields, approval_title, wrap_field, Approval, HeaderField};
use anyhow::Context;
use nh_winui::{Card, CardKind, Control, Options, TextStyle, Ui, Window};
use std::{cell::Cell, io, rc::Rc, time::Duration};
use tokio::sync::oneshot;

/// How long Approve stays disabled once the dialog is up, so a click or key
/// press meant for another window cannot approve a change the supporter has
/// not read. The window is an [`Options::quiet`] one for the same reason.
const APPROVE_DELAY: Duration = Duration::from_secs(2);

// The layout, in DIPs.
const WIDTH: i32 = 640;
const HEIGHT: i32 = 560;
const MARGIN: i32 = 20;
const BUTTON_W: i32 = 110;
const BUTTON_H: i32 = 36;
/// The height of a line of text in the header box.
const LINE_H: i32 = 20;
/// Room for the header box's edges.
const EDGES_H: i32 = 8;
/// The room between a card's edge and the text box in it.
const CARD_PAD: i32 = 8;
/// How much narrower than the header box its lines are wrapped: the vertical
/// scroll bar, the edges and the margins, and some room to spare.
const HEADER_PAD: i32 = 40;
/// The least height the body gets.
const MIN_BODY: i32 = 120;
const TITLE_H: i32 = 26;

/// The dialog, on its window's thread.
pub(super) struct Dialog {
    pub w: Window,
    /// The header's fields, not wrapped.
    fields: Vec<HeaderField>,
    header_card: Card,
    body_card: Card,
    pub header: Control,
    pub title: Control,
    pub warning: Control,
    pub body: Control,
    question: Control,
    pub decline: Control,
    pub approve: Control,
    /// Takes the first answer.
    answer: Cell<Option<oneshot::Sender<bool>>>,
}

/// A dialog that is up. Dropping it closes the window.
pub(super) struct Open {
    pub ui: Ui<Dialog>,
    answer: oneshot::Receiver<bool>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.ui.destroy();
    }
}

impl Open {
    /// Waits for the answer: true for Approve, false for Decline, Esc and the
    /// close box.
    pub async fn wait(mut self) -> anyhow::Result<bool> {
        (&mut self.answer).await.context("the approval dialog was closed")
    }
}

/// Shows a change and asks whether to allow it; closing the window declines.
/// Dropping the future closes the window.
pub async fn approve(a: &Approval) -> anyhow::Result<bool> {
    let a = a.clone();
    // If the future is dropped meanwhile, the open dialog is dropped with the
    // task's result.
    let dialog = tokio::task::spawn_blocking(move || open(a, APPROVE_DELAY, false)).await??;
    dialog.wait().await
}

/// Opens the dialog with Approve disabled for `delay`; `hidden` keeps the
/// window hidden, for tests.
pub(super) fn open(a: Approval, delay: Duration, hidden: bool) -> io::Result<Open> {
    let (tx, answer) = oneshot::channel();
    let options = Options {
        top_most: true,
        esc_closes: true,
        hidden,
        quiet: true,
        ..Options::new("NewHelp – approve change?", WIDTH, HEIGHT)
    };
    let (ui, _thread) = Window::start(options, move |w| Dialog::new(w, &a, delay, tx))?;
    Ok(Open { ui, answer })
}

impl Dialog {
    fn new(w: &Window, a: &Approval, delay: Duration, answer: oneshot::Sender<bool>) -> Rc<Dialog> {
        let (shown, warning) = approval_body(a);
        let header_card = w.card(0, 0, 0, 0, CardKind::Surface);
        let body_card = w.card(0, 0, 0, 0, CardKind::Surface);
        let line = |text: &str| {
            let c = w.label(0, 0, 0, 0, text);
            c.set_style(TextStyle::Heading);
            c.set_single_line(true);
            c
        };
        // Tab moves through the controls in the order they are made: Decline
        // before Approve.
        let header = w.text_box(0, 0, 0, 0, true, true);
        header.set_style(TextStyle::Body);
        header.flatten(true);
        let title = line(&approval_title(a));
        let warning_label = w.label(0, 0, 0, 0, &warning);
        warning_label.set_style(TextStyle::Body);
        warning_label.set_danger(true);
        warning_label.show(!warning.is_empty());
        // The body box wraps long lines, so nothing is out of view to the
        // right; long runs of blanks are already collapsed (approval_body).
        let body = w.wrap_text_box(0, 0, 0, 0, true);
        body.set_style(TextStyle::Mono);
        body.flatten(false);
        body.set_text(&shown);
        let question = line("Allow this change?");
        // Neither button is the default: Enter does nothing, Esc declines.
        let decline = w.button(0, 0, 0, 0, "Decline");
        let approve = w.button(0, 0, 0, 0, "Approve");
        approve.enable(delay.is_zero());
        let d = Rc::new(Dialog {
            w: w.clone(),
            fields: approval_fields(a).into_iter().flatten().collect(),
            header_card,
            body_card,
            header,
            title,
            warning: warning_label,
            body,
            question,
            decline,
            approve,
            answer: Cell::new(Some(answer)),
        });
        let finish = |yes| {
            let d = d.clone();
            move || d.finish(yes)
        };
        d.decline.set_on_click(finish(false));
        d.approve.set_on_click(finish(true));
        w.set_on_close(finish(false));
        w.set_on_resize({
            let d = d.clone();
            move |_, _| d.layout()
        });
        d.layout();
        if !delay.is_zero() {
            let approve = d.approve.clone();
            w.after(delay, move || approve.enable(true));
        }
        // Runs once the window is shown.
        let decline = d.decline.clone();
        w.after(Duration::ZERO, move || {
            decline.focus();
            decline.window().flash();
        });
        d
    }

    /// The header's fields in lines of at most `width` DIPs in the header box's
    /// font, without blank lines between them: each field has its label, and
    /// the box has little room.
    fn header_lines(&self, width: i32) -> Vec<String> {
        self.fields.iter().flat_map(|f| wrap_field(f, |s| self.header.text_width(s) <= width)).collect()
    }

    /// Places the controls: the header as high as its lines need (at most two
    /// fifths of the window; it scrolls), the body below it taking the rest,
    /// the question and the buttons at the bottom.
    fn layout(&self) {
        let (cx, cy) = self.w.client_size();
        let inner = cx - 2 * MARGIN;
        let buttons_y = cy - MARGIN - BUTTON_H;

        let box_w = inner - 2 * CARD_PAD;
        let lines = self.header_lines(box_w - HEADER_PAD);
        let text = lines.join("\n");
        if text != self.header.text() {
            self.header.set_text(&text);
        }
        let mut y = MARGIN;
        let most = (cy * 2 / 5).max(3 * LINE_H + EDGES_H);
        let header_h =
            i32::try_from(lines.len()).unwrap_or(i32::MAX).saturating_mul(LINE_H).saturating_add(EDGES_H).min(most);
        self.header_card.move_to(MARGIN, y, inner, header_h + 2 * CARD_PAD);
        self.header.move_to(MARGIN + CARD_PAD, y + CARD_PAD, box_w, header_h);
        y += header_h + 2 * CARD_PAD + 14;
        self.title.move_to(MARGIN, y, inner, TITLE_H);
        y += TITLE_H + 4;
        if self.warning.is_visible() {
            // The first move sets the width the text wraps at, the second the
            // height it needs then.
            self.warning.move_to(MARGIN, y, inner, 20);
            let h = self.warning.text_height().max(20);
            self.warning.move_to(MARGIN, y, inner, h);
            y += h + 6;
        }
        let body_h = (buttons_y - 16 - y - 2 * CARD_PAD).max(MIN_BODY);
        self.body_card.move_to(MARGIN, y, inner, body_h + 2 * CARD_PAD);
        self.body.move_to(MARGIN + CARD_PAD, y + CARD_PAD, box_w, body_h);

        self.question.move_to(MARGIN, buttons_y, inner - 2 * BUTTON_W - 24, BUTTON_H);
        let button = |c: &Control, x| c.move_to(x - RING, buttons_y - RING, BUTTON_W + 2 * RING, BUTTON_H + 2 * RING);
        button(&self.approve, cx - MARGIN - 2 * BUTTON_W - 8);
        button(&self.decline, cx - MARGIN - BUTTON_W);
    }

    /// Answers (unless already answered) and closes the window.
    fn finish(&self, yes: bool) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(yes);
        }
        self.w.destroy();
    }
}
