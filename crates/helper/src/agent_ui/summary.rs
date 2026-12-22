//! The summary of a session the client missed.

use super::{button_width, client_height, cut_line, options, Shared, BELOW, MARGIN, MIN_LIST, TOP};
use crate::ui::{fit, BUTTON_H, MIN_BUTTON, RING};
use chrono::{DateTime, Local, Utc};
use nh_core::link::Summary;
use nh_winui::{ButtonKind, Control, Options, TextStyle, Ui, Window};
use std::{cell::Cell, io, rc::Rc, sync::Arc};
use tokio::sync::oneshot;

// The layout, in DIPs.
const WIDTH: i32 = 460;
const HEIGHT: i32 = 400;

pub(super) struct SummaryWindow {
    pub w: Window,
    title: Control,
    /// Who was connected, and when.
    pub head: Control,
    pub lines: Control,
    pub turn_off: Control,
    pub ok: Control,
    /// Takes the answer: whether to turn permanent access off.
    answer: Cell<Option<oneshot::Sender<bool>>>,
    /// The turn-off question is open.
    asking: Cell<bool>,
    /// `layout` is running (it can resize the window, which calls it again).
    laying: Cell<bool>,
}

/// An open summary. Dropping it closes the window.
struct Open {
    s: Arc<Shared>,
    id: u64,
    ui: Ui<SummaryWindow>,
    answer: oneshot::Receiver<bool>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.s.state().summaries.remove(&self.id);
        self.ui.destroy();
    }
}

/// Shows `summary` until the client clicks OK (false) or Turn off permanent
/// access and confirms it (true). Dropping the future closes the window. If the
/// window can't be made, it never returns, so the summary is not taken as read.
pub(super) async fn show(s: &Arc<Shared>, summary: &Summary) -> bool {
    if s.state().off {
        return false;
    }
    let (s, summary) = (s.clone(), summary.clone());
    // If this future is dropped meanwhile, the window goes with the task's result.
    match tokio::task::spawn_blocking(move || open(&s, &summary)).await {
        Ok(Ok(mut window)) => (&mut window.answer).await.unwrap_or(false),
        _ => std::future::pending().await,
    }
}

fn open(s: &Arc<Shared>, summary: &Summary) -> io::Result<Open> {
    let name = s.name(&summary.supporter);
    let head = s.tf(
        "summary_head",
        &[&name, &when(&s.lang, summary.start, None), &when(&s.lang, summary.end, Some(summary.start))],
    );
    let lines: Vec<String> = summary.lines.iter().map(|l| cut_line(l)).collect();
    let (tx, answer) = oneshot::channel();
    let options = Options { hidden: s.hidden, esc_closes: true, ..options(WIDTH, HEIGHT) };
    let shared = s.clone();
    let (ui, _thread) = Window::start(options, move |w| SummaryWindow::new(w, shared, name, &head, &lines, tx))?;
    let (id, off) = {
        let mut st = s.state();
        st.last_id += 1;
        let id = st.last_id;
        if !st.off {
            st.summaries.insert(id, ui.clone());
        }
        (id, st.off)
    };
    if off {
        ui.destroy();
    }
    Ok(Open { s: s.clone(), id, ui, answer })
}

/// A time for the summary: the date and time, or the time alone if it is on
/// the day of `from`.
pub(super) fn when(lang: &str, time: DateTime<Utc>, from: Option<DateTime<Utc>>) -> String {
    let time = time.with_timezone(&Local);
    let format = match lang {
        _ if from.is_some_and(|f| f.with_timezone(&Local).date_naive() == time.date_naive()) => "%H:%M",
        "de" => "%d.%m.%Y, %H:%M",
        _ => "%-d %b %Y, %H:%M",
    };
    time.format(format).to_string()
}

impl SummaryWindow {
    fn new(
        w: &Window,
        s: Arc<Shared>,
        name: String,
        head: &str,
        lines: &[String],
        answer: oneshot::Sender<bool>,
    ) -> Rc<SummaryWindow> {
        let inner = WIDTH - 2 * MARGIN;
        let sw = Rc::new(SummaryWindow {
            w: w.clone(),
            title: w.label(MARGIN, TOP, inner, 24, s.t("summary_title")),
            head: w.label(MARGIN, TOP + 28, inner, 40, head),
            lines: w.list_box(MARGIN, 0, inner, 100),
            turn_off: w.button(MARGIN, 0, MIN_BUTTON, BUTTON_H, s.t("menu_turn_off")),
            ok: w.button(0, 0, MIN_BUTTON, BUTTON_H, s.t("btn_ok")),
            answer: Cell::new(Some(answer)),
            asking: Cell::new(false),
            laying: Cell::new(false),
        });
        sw.title.set_style(TextStyle::Heading);
        sw.head.set_style(TextStyle::Body);
        sw.head.set_muted(true);
        lines.iter().for_each(|l| sw.lines.add_line(l));
        sw.turn_off.set_on_click({
            let sw = sw.clone();
            move || {
                if sw.asking.replace(true) {
                    return;
                }
                let yes = s.confirm_turn_off(Some(sw.w.handle()), &name);
                sw.asking.set(false);
                if yes {
                    sw.finish(true);
                }
            }
        });
        sw.ok.set_kind(ButtonKind::Primary);
        sw.ok.set_default();
        sw.ok.set_on_click({
            let sw = sw.clone();
            move || sw.finish(false)
        });
        w.set_on_close({
            let sw = sw.clone();
            move || sw.finish(false)
        });
        w.set_on_resize({
            let sw = sw.clone();
            move |_, _| sw.layout()
        });
        sw.layout();
        w.move_centre();
        sw.ok.focus();
        sw
    }

    /// Answers (unless already answered) and closes the window.
    fn finish(&self, turn_off: bool) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(turn_off);
            self.w.destroy();
        }
    }

    /// Places the heading, who and when, the list and the buttons; the window
    /// grows if they need more room than it has.
    pub fn layout(&self) {
        if self.laying.replace(true) {
            return;
        }
        let (cx, _) = self.w.client_size();
        let inner = cx - 2 * MARGIN;
        let mut y = TOP;
        y += fit(&self.title, MARGIN, y, inner) + 4;
        y += fit(&self.head, MARGIN, y, inner) + 12;
        // The buttons' shapes are RING inside their controls.
        let need = y + MIN_LIST + 12 - RING + BUTTON_H + BELOW;
        if need > client_height(&self.w) {
            self.w.set_client_size(cx, need);
        }
        let button_y = client_height(&self.w) - BELOW - BUTTON_H;
        self.lines.move_to(MARGIN, y, inner, (button_y + RING - 12 - y).max(MIN_LIST));
        self.turn_off.move_to(MARGIN - RING, button_y, button_width(&self.turn_off), BUTTON_H);
        let ok_w = button_width(&self.ok);
        self.ok.move_to(cx - MARGIN + RING - ok_w, button_y, ok_w, BUTTON_H);
        self.laying.set(false);
    }
}
