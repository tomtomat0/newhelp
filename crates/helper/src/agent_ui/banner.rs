//! The banner at the top of the screen while someone is connected: who, in
//! which mode, whether they may see the screen, and End session.

use super::{button_width, options, Shared};
use crate::ui::{BUTTON_GAP, BUTTON_H, MIN_BUTTON, RING};
use nh_core::link::Status;
use nh_core::proto::Mode;
use nh_session::text::banner_mode;
use nh_winui::{ButtonKind, Control, Options, TextStyle, Ui, Window};
use std::{cell::Cell, io, rc::Rc, sync::Arc};

// The layout, in DIPs.
pub(super) const WIDTH: i32 = 600;
/// The widest the banner grows for a long text.
const MAX_WIDTH: i32 = 900;
const HEIGHT: i32 = 44;
/// Left of the first control.
const PAD: i32 = 16;
const PILL_H: i32 = 26;
const CHECK_H: i32 = 24;
/// The mode is left out when it gets less room than this.
const MIN_MODE: i32 = 48;

pub(super) struct Banner {
    s: Arc<Shared>,
    pub w: Window,
    /// "Tom is connected".
    pub pill: Control,
    /// The session's mode.
    pub mode: Control,
    pub screen: Control,
    pub end: Control,
    pub shown: Cell<bool>,
    /// The client width set last, in DIPs.
    width: Cell<i32>,
}

impl Banner {
    pub fn start(s: &Arc<Shared>) -> io::Result<Ui<Banner>> {
        let s = s.clone();
        let options = Options { top_most: true, popup: true, ..options(WIDTH, HEIGHT) };
        let (ui, _thread) = Window::start(options, move |w| {
            let mode = w.label(0, 0, 100, HEIGHT, "");
            mode.set_style(TextStyle::Body);
            mode.set_muted(true);
            mode.set_single_line(true);
            let b = Rc::new(Banner {
                w: w.clone(),
                pill: w.pill(PAD, (HEIGHT - PILL_H) / 2, 200, PILL_H, ""),
                mode,
                screen: w.check_box(0, (HEIGHT - CHECK_H) / 2, 160, CHECK_H, s.t("screen_toggle")),
                end: w.button(0, (HEIGHT - BUTTON_H) / 2, MIN_BUTTON, BUTTON_H, s.t("btn_end")),
                shown: Cell::new(false),
                width: Cell::new(WIDTH),
                s,
            });
            b.end.set_kind(ButtonKind::Danger);
            b.end.set_on_click({
                let s = b.s.clone();
                move || s.open_end()
            });
            b.screen.set_on_change({
                let s = b.s.clone();
                move |on| s.screen_clicked(on)
            });
            w.set_on_close(|| {}); // Alt+F4 does not hide it: End session does
            w.set_on_resize({
                let b = b.clone();
                move |_, _| b.layout()
            });
            b.layout();
            b
        })?;
        Ok(ui)
    }

    /// Places End session at the right, the screen view box beside it, and the
    /// pill and the mode in the rest.
    pub fn layout(&self) {
        let end_w = button_width(&self.end);
        let box_w = self.screen.text_width(&self.screen.text()) + 28;
        let pill_w = self.pill.text_width(&self.pill.text()) + 60;
        let mode_w = self.mode.text_width(&self.mode.text()) + 4;
        let need = PAD + pill_w + BUTTON_GAP + mode_w + 16 + box_w + 12 + end_w - 2 * RING + 8;
        let want = need.clamp(WIDTH, MAX_WIDTH);
        if self.width.replace(want) != want {
            self.w.set_client_size(want, HEIGHT);
        }
        let (cx, _) = self.w.client_size();
        let end_x = cx - 8 + RING - end_w; // the shape ends 8 DIPs from the edge
        self.end.move_to(end_x, (HEIGHT - BUTTON_H) / 2, end_w, BUTTON_H);
        let box_x = end_x + RING - 12 - box_w;
        self.screen.move_to(box_x, (HEIGHT - CHECK_H) / 2, box_w, CHECK_H);
        let room = box_x - 16 - PAD;
        let pill_w = pill_w.min(room.max(40));
        self.pill.move_to(PAD, (HEIGHT - PILL_H) / 2, pill_w, PILL_H);
        let mode_w = mode_w.min(room - pill_w - BUTTON_GAP);
        self.mode.show(mode_w >= MIN_MODE);
        if mode_w >= MIN_MODE {
            self.mode.move_to(PAD + pill_w + BUTTON_GAP, 0, mode_w, HEIGHT);
        }
        if self.shown.get() && !self.s.hidden {
            self.w.move_top_centre();
        }
    }

    /// Shows the banner with `st` while connected, else hides it.
    pub fn update(&self, st: &Status) {
        if !st.connected {
            if self.shown.replace(false) {
                self.w.hide();
            }
            return;
        }
        let mode = banner_mode(&self.s.lang, st.mode.unwrap_or(Mode::Supervised));
        // The pill draws the dot itself, and the mode is beside it.
        let text = self.s.tf("banner_permanent", &[&self.s.name(&st.supporter), &mode]);
        let text = text.strip_prefix("● ").unwrap_or(&text);
        self.pill.set_text(text.strip_suffix(&format!(" – {mode}")).unwrap_or(text));
        self.mode.set_text(mode);
        self.screen.set_checked(st.screen_on);
        self.layout(); // for the new text
        if !self.shown.replace(true) && !self.s.hidden {
            self.w.move_top_centre();
            self.w.show();
        }
    }
}
