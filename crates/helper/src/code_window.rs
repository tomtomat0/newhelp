//! The helpee's window of the one-time helper: a pill saying who is connected,
//! the code to read out, the Allow/Deny questions, the screen view check box,
//! the activity list and the End session button, in German or English, plus a
//! tray icon while connected.

use crate::{
    args::At,
    console::{code_hint, CodeTitle},
    ui::{fit, BUTTON_GAP, BUTTON_H, MARGIN, MIN_BUTTON, RING},
};
use async_trait::async_trait;
use chrono::Local;
use nh_core::{
    i18n::{t, tf},
    proto::Mode,
    textsafe, CancellationToken,
};
use nh_platform::install::{Answer, Question as Pairing};
use nh_session::{
    activity_text, banner_mode, busy_name, mode_text,
    text::{note_or, supporter_name},
    ActivityKind, ClientError, Reach, ServeError, Supporter, Ui as SessionUi,
};
use nh_winui::{
    Asker, AskerHandle, AskerHooks, ButtonKind, Card, CardKind, Control, Options, TextStyle, Ui, Window, ALLOW_DELAY,
};
use std::{
    cell::{Cell, RefCell},
    fmt::Display,
    io,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

// The layout, in DIPs.
const WIDTH: i32 = 440;
const HEIGHT: i32 = 600;
const INNER: i32 = WIDTH - 2 * MARGIN;
/// Under the bottom row of buttons.
const BELOW: i32 = 24 - RING;
const PILL_H: i32 = 26;
const CHECK_H: i32 = 24;

/// The air between the parts and the least sizes, which a small screen cuts.
struct Spacing {
    /// Between a card's border and its content.
    pad: i32,
    /// Between the parts of a card.
    gap: i32,
    /// Between the sections of the window.
    section: i32,
    top: i32,
    /// The least height the activity list gets; the window grows when the
    /// rest needs more room (as far as the screen allows).
    list: i32,
    /// A question's buttons: least width, and the space beside the text.
    button: (i32, i32),
}

const NORMAL: Spacing = Spacing { pad: 16, gap: 8, section: 14, top: 24, list: 56, button: (MIN_BUTTON, 20) };
/// Three buttons share the row.
const TIGHT: Spacing = Spacing { pad: 12, gap: 4, section: 8, top: 12, list: 28, button: (80, 12) };

/// The most characters the status line shows.
const MAX_STATUS: usize = 300;

/// How long Allow stays disabled once the permanent access question opens: it
/// gives more away than a session, so the helpee gets longer to read it.
pub const PERMANENT_ALLOW_DELAY: Duration = Duration::from_secs(2);

/// The window, from any thread. The questions wait for the helpee's answer;
/// dropping one closes it.
#[derive(Clone)]
pub struct CodeWindow {
    lang: String,
    ui: Ui<View>,
    asker: AskerHandle<Question>,
    allow_delay: Duration,
    permanent_delay: Duration,
    screen_on: Arc<AtomicBool>,
    done: CancellationToken,
    /// The number of the next wait for New code.
    next_retry: Arc<AtomicU64>,
}

/// An open Allow/Deny question.
enum Question {
    /// Whether the supporter may connect in this mode.
    Allow {
        text: String,
        supporter: String,
        mode: Mode,
    },
    ScreenView {
        text: String,
    },
    Permanent(Permanent),
}

/// The permanent access question's texts; "" for those that are not there.
struct Permanent {
    question: String,
    note: String,
    body: String,
    honest: String,
    replaces: String,
    /// Whether an answer Allow came with the screen view box ticked.
    screen_away: Arc<AtomicBool>,
}

/// The window's parts, on its thread.
struct View {
    lang: String,
    w: Window,
    screen_on: Arc<AtomicBool>,
    done: CancellationToken,

    /// While connected: "Connected: Tom", and the mode, muted.
    pill: Control,
    mode_text: Control,
    code_card: Card,
    question_card: Card,
    code_title: Control,
    hint: Control,
    code: Control,
    new_code: Control,
    prompt: Control,
    // The permanent access question, in place of the prompt, with a box to
    // also allow screen view when the helpee is away.
    perm_question: Control,
    perm_note: Control,
    perm_body: Control,
    perm_honest: Control,
    perm_replaces: Control,
    perm_screen: Control,
    allow: Control,
    deny: Control,
    status: Control,
    list_title: Control,
    list: Control,
    screen: Control,
    end: Control,
    asker: Asker<Question>,

    title: RefCell<CodeTitle>,
    /// The client height the last layout wanted.
    need: Cell<i32>,
    /// Someone is connected (the pill may still be hidden).
    connected: Cell<bool>,
    /// `layout` is running (it can resize the window, which calls it again).
    laying: Cell<bool>,
    /// Someone has connected: the activity parts are shown.
    active: Cell<bool>,
    mode: Cell<Mode>,
    supporter: RefCell<String>,
    /// Waiting for New code.
    retry: RefCell<Option<(u64, oneshot::Sender<()>)>>,
    ended: Cell<bool>,
    finished: Cell<bool>,
}

impl CodeWindow {
    /// Makes the window, its top-left corner at `at` if given, in `lang` ("de"
    /// or "en"); `no_admin` says in the title that it runs without
    /// administrator rights. The caller then runs the window on this thread.
    pub fn open(lang: &str, no_admin: bool, at: Option<At>) -> io::Result<(CodeWindow, Window)> {
        CodeWindow::open_with(lang, no_admin, at, false, ALLOW_DELAY, PERMANENT_ALLOW_DELAY)
    }

    fn open_with(
        lang: &str,
        no_admin: bool,
        at: Option<At>,
        hidden: bool,
        allow_delay: Duration,
        permanent_delay: Duration,
    ) -> io::Result<(CodeWindow, Window)> {
        let title = if no_admin { t(lang, "title_no_admin") } else { "NewHelp" };
        let w = Window::new(Options { hidden, ..Options::new(title, WIDTH, HEIGHT) })?;
        let view = View::new(&w, lang);
        if let Some(at) = at {
            w.move_to(at.x, at.y);
        }
        let window = CodeWindow {
            lang: lang.into(),
            asker: view.asker.handle().clone(),
            allow_delay,
            permanent_delay,
            screen_on: view.screen_on.clone(),
            done: view.done.clone(),
            next_retry: Arc::default(),
            ui: w.bind(view),
        };
        Ok((window, w))
    }

    /// Closes the window for good.
    pub fn destroy(&self) {
        self.ui.destroy();
    }

    /// Cancelled when the helpee presses End session (or Close) or closes the
    /// window: the session must end, and then the window be destroyed.
    pub fn done(&self) -> &CancellationToken {
        &self.done
    }

    fn tf(&self, key: &str, args: &[&dyn Display]) -> String {
        tf(&self.lang, key, args)
    }

    /// Runs `f` on the window's thread, then lays the window out again.
    fn post(&self, f: impl FnOnce(&View) + Send + 'static) {
        self.ui.post(|v| {
            f(v);
            v.layout();
        });
    }

    /// Shows the code to read out and where it works.
    pub fn show_code(&self, code: &str, reach: Reach) {
        let code = code.to_string();
        self.post(move |v| {
            let title = v.title.borrow_mut().next(&code, reach);
            v.code_title.set_text(v.t(title));
            v.code.set_text(&display_code(&code));
            v.hint.set_text(v.t(code_hint(reach)));
            v.show_code_panel(true);
            v.set_status("");
        });
    }

    /// Shows the text for `key` in the status line.
    pub fn status(&self, key: &'static str) {
        self.post(move |v| v.set_status(v.t(key)));
    }

    /// The permanent access question: it says what letting the supporter
    /// connect later means, with their note and whose access it replaces if
    /// there are any, and a box, unticked, to also allow screen view when the
    /// helpee is away. Neither button answers Enter.
    pub async fn ask_permanent(&self, q: Pairing) -> Answer {
        // In the question itself the name says if nobody vouches for it.
        let supporter =
            Supporter { name: if q.supporter == "?" { String::new() } else { q.supporter }, verified: q.verified };
        let name = supporter.name(&self.lang);
        let line = |text: &str, line: &dyn Fn(&str) -> String| match note_or(text, "") {
            text if text.is_empty() => text,
            text => line(&text),
        };
        let screen_away = Arc::new(AtomicBool::new(false));
        let question = Question::Permanent(Permanent {
            question: self.tf("perm_q", &[&supporter.label(&self.lang)]),
            note: line(&q.note, &|note| self.tf("perm_note", &[&name, &note])),
            body: self.tf("perm_body", &[&name]),
            honest: self.tf("perm_honest", &[&name]),
            replaces: line(&q.replaces, &|old| self.tf("perm_replaces", &[&old])),
            screen_away: screen_away.clone(),
        });
        match self.asker.ask(question, self.permanent_delay).await {
            true => Answer { allow: true, screen_away: screen_away.load(SeqCst) },
            false => Answer::default(),
        }
    }

    /// [`nh_session::Deps::wait_retry`]: says that several attempts failed and
    /// waits until the helpee clicks New code; an error when the window is gone.
    pub async fn wait_retry(&self) -> anyhow::Result<()> {
        struct Waiting<'a>(&'a CodeWindow, u64);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                let id = self.1;
                self.0.post(move |v| {
                    if v.retry.borrow().as_ref().is_some_and(|(open, _)| *open == id) {
                        v.retry.take();
                        v.new_code.show(false);
                    }
                });
            }
        }
        let closed = || anyhow::anyhow!("the window was closed");
        // Before the window hears of it: this can be dropped at any await.
        let waiting = Waiting(self, self.next_retry.fetch_add(1, SeqCst));
        let id = waiting.1;
        let opened = self.ui.call_async(move |v| {
            let (tx, rx) = oneshot::channel();
            v.retry.replace(Some((id, tx)));
            v.code_title.show(false);
            v.code.show(false);
            v.hint.set_text(v.t("retry_click"));
            v.hint.show(true);
            v.new_code.show(true);
            v.layout();
            v.w.flash();
            rx
        });
        let clicked = opened.await.ok_or_else(closed)?;
        tokio::select! {
            r = clicked => r.map_err(|_| closed()),
            _ = self.ui.destroyed().cancelled() => Err(closed()),
        }
    }

    /// Shows in plain words how the run ended and turns End session into
    /// Close; the window stays until the helpee closes it.
    pub fn finished(&self, result: Result<(), ClientError>) {
        // Only these two say more than that the session has ended.
        let mut always = false;
        let text = match &result {
            Err(ClientError::Serve(ServeError::Denied)) => {
                always = true;
                self.tf("denied", &[])
            }
            Err(ClientError::Serve(e @ ServeError::PcBusy { .. })) => {
                always = true;
                self.tf("busy_permanent", &[&busy_name(&self.lang, e)])
            }
            Ok(()) => self.tf("ended", &[]),
            Err(ClientError::RelayUnreachable(_)) => self.tf("relay_unreachable", &[]),
            Err(ClientError::Lan(_) | ClientError::NoConnection) => self.tf("lan_failed", &[]),
            // The technical error means nothing to the helpee.
            Err(_) => self.tf("error_generic", &[]),
        };
        self.post(move |v| {
            v.finished.set(true);
            v.disconnected();
            v.retry.take();
            v.show_code_panel(false);
            v.set_status(if v.ended.get() && !always { v.t("ended") } else { &text });
            v.end.set_text(v.t("btn_close"));
            v.end.enable(true);
        });
    }
}

#[async_trait]
impl SessionUi for CodeWindow {
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool {
        let supporter = supporter_name(supporter);
        let text = self.tf("allow_prompt", &[&supporter, &mode_text(&self.lang, mode)]);
        self.asker.ask(Question::Allow { text, supporter, mode }, self.allow_delay).await
    }

    /// Adds a line to the activity list; `Connected` also shows the pill,
    /// enables the screen view box and adds the tray icon.
    fn activity(&self, kind: ActivityKind, detail: &str) {
        let (stamp, detail) = (Local::now().format("%H:%M"), detail.to_string());
        self.post(move |v| {
            if kind == ActivityKind::Connected {
                v.supporter.replace(supporter_name(&detail));
                v.connected();
            }
            let line = match kind {
                ActivityKind::Ended => Some(v.t("ended").into()),
                _ => activity_text(&v.lang, v.mode.get(), kind, &detail),
            };
            if let Some(line) = line {
                v.list.add_line(&format!("{stamp}  {line}"));
            }
        });
    }

    fn ended(&self, _reason: &str) {
        self.post(|v| {
            v.ended.set(true);
            v.disconnected();
            v.set_status(v.t("ended"));
        });
    }

    fn screen_view_on(&self) -> bool {
        self.screen_on.load(SeqCst)
    }

    /// Allow, or ticking the box meanwhile, switches screen view on.
    async fn ask_screen_view(&self, supporter: &str, note: &str) -> bool {
        let (name, note) = (supporter_name(supporter), note_or(note, ""));
        let text = match note.is_empty() {
            true => self.tf("screen_prompt", &[&name]),
            false => self.tf("screen_prompt_note", &[&name, &note]),
        };
        self.asker.ask(Question::ScreenView { text }, self.allow_delay).await
    }

    fn mode_changed(&self, mode: Mode) {
        self.post(move |v| {
            v.mode.set(mode);
            if !v.ended.get() && !v.finished.get() {
                v.set_banner(true);
            }
        });
    }
}

impl View {
    fn new(w: &Window, lang: &str) -> Rc<View> {
        let t = |key| t(lang, key);
        let label = |style, text: &str| {
            let c = w.label(MARGIN, 0, INNER, 20, text);
            c.set_style(style);
            c
        };
        let muted = |style, text: &str| {
            let c = label(style, text);
            c.set_muted(true);
            c
        };
        let button = |key| w.button(MARGIN, 0, MIN_BUTTON, BUTTON_H, t(key));

        let pill = w.pill(MARGIN, NORMAL.top, INNER, PILL_H, "");
        let mode_text = muted(TextStyle::Small, "");
        // The cards are behind the controls on them.
        let code_card = w.card(MARGIN, 0, INNER, 100, CardKind::Surface);
        let question_card = w.card(MARGIN, 0, INNER, 100, CardKind::Accent);
        code_card.show(false);
        question_card.show(false);

        // The code, or the question in its place.
        let code_title = label(TextStyle::Title, t("code_title"));
        let hint = muted(TextStyle::Body, t("code_hint"));
        let code = label(TextStyle::Code, "");
        let new_code = button("btn_new_code");
        new_code.set_kind(ButtonKind::Primary);
        let prompt = label(TextStyle::Heading, "");
        let perm_question = label(TextStyle::Heading, "");
        let perm_note = muted(TextStyle::Small, "");
        let perm_body = label(TextStyle::Small, "");
        let perm_honest = label(TextStyle::Small, "");
        let perm_replaces = muted(TextStyle::Small, "");
        // It only says what to set up; it answers nothing.
        let perm_screen = w.check_box(MARGIN, 0, INNER, CHECK_H, t("perm_screen"));
        // Both are secondary and neither is the default: Enter answers
        // nothing. The box comes first in the Tab order, then Allow.
        let allow = button("btn_allow");
        let deny = button("btn_deny");
        let status = muted(TextStyle::Small, "");
        let list_title = w.label(MARGIN, 0, INNER, 20, t("activity"));
        list_title.set_font(10, true);
        let list = w.list_box(MARGIN, 0, INNER, 100);
        let screen = w.check_box(MARGIN, 0, INNER, CHECK_H, t("screen_toggle"));
        screen.enable(false);
        let end = button("btn_end");
        // The list gets the focus: a key pressed meanwhile can't answer.
        let asker = Asker::new(w, &allow, &deny, Some(&list));

        let v = Rc::new(View {
            lang: lang.into(),
            w: w.clone(),
            screen_on: Arc::default(),
            done: CancellationToken::new(),
            pill,
            mode_text,
            code_card,
            question_card,
            code_title,
            hint,
            code,
            new_code,
            prompt,
            perm_question,
            perm_note,
            perm_body,
            perm_honest,
            perm_replaces,
            perm_screen,
            allow,
            deny,
            status,
            list_title,
            list,
            screen,
            end,
            asker,
            title: RefCell::default(),
            need: Cell::new(0),
            connected: Cell::new(false),
            laying: Cell::new(false),
            active: Cell::new(false),
            mode: Cell::new(Mode::Supervised),
            supporter: RefCell::default(),
            retry: RefCell::default(),
            ended: Cell::new(false),
            finished: Cell::new(false),
        });
        for c in [
            &v.pill,
            &v.mode_text,
            &v.code_title,
            &v.hint,
            &v.code,
            &v.new_code,
            &v.status,
            &v.list_title,
            &v.list,
            &v.screen,
        ] {
            c.show(false);
        }
        v.hide_question();

        // The window drops the callbacks, and with them these references, when
        // it is destroyed.
        let on = |f: fn(&View)| {
            let v = v.clone();
            move || f(&v)
        };
        w.set_on_close(on(View::close));
        v.end.set_on_click(on(View::close));
        v.new_code.set_on_click(on(View::new_code_clicked));
        // After a DPI change the client area may have a new height.
        let layout = on(View::layout);
        w.set_on_resize(move |_, _| layout());
        let toggled = v.clone();
        v.screen.set_on_change(move |on| toggled.screen_toggled(on));
        let (show, hide, answered) = (v.clone(), v.clone(), v.clone());
        v.asker.set_hooks(AskerHooks {
            show: Box::new(move |q| show.show_question(q)),
            hide: Box::new(move |_| hide.hide_question()),
            on_answer: Box::new(move |q, allow| answered.answered(q, allow)),
            changed: Box::new(on(View::layout)),
        });
        v.layout();
        v
    }

    fn t(&self, key: &'static str) -> &'static str {
        t(&self.lang, key)
    }

    fn permanent_parts(&self) -> [&Control; 5] {
        [&self.perm_question, &self.perm_note, &self.perm_body, &self.perm_honest, &self.perm_replaces]
    }

    /// Stacks the shown parts of the window: the pill, the code (or New code)
    /// or the question card, the status line, and the activity parts: the list
    /// takes the room left above the check box and End session. The permanent
    /// access question needs that room too, so while it is open the status
    /// line and the activity parts are hidden (nothing runs meanwhile: the
    /// session serves one request at a time). The window grows when the parts
    /// need more than its usual height, as far as the screen allows.
    fn layout(&self) {
        if self.laying.replace(true) {
            return;
        }
        if !self.place(false) {
            // Too little room (a small screen at 200 %): the tight form. It
            // drops the status line (the activity list says the same), shrinks
            // the list and the air, and the permanent access question, the
            // tallest part, also gives up the pill and shares its button row
            // with End session.
            self.place(true);
        }
        self.laying.set(false);
    }

    /// Places the parts and returns whether the window got the height it
    /// wanted.
    fn place(&self, tight: bool) -> bool {
        let s = if tight { TIGHT } else { NORMAL };
        let question = self.asker.current();
        let permanent = question.as_ref().is_some_and(|q| matches!(**q, Question::Permanent(_)));
        let pill = self.connected.get() && !(tight && permanent);
        self.pill.show(pill);
        self.mode_text.show(pill);
        let list = self.active.get() && !permanent;
        self.status.show(!permanent && !self.status.text().is_empty() && !(tight && list));
        for c in [&self.screen, &self.list_title, &self.list] {
            c.show(list);
        }

        let mut y = s.top;
        if pill {
            let width = (self.pill.text_width(&self.pill.text()) + 60).min(INNER);
            self.pill.move_to(MARGIN, y, width, PILL_H);
            let mode_width = self.mode_text.text_width(&self.mode_text.text()) + 4;
            if width + BUTTON_GAP + mode_width <= INNER {
                self.mode_text.move_to(MARGIN + width + BUTTON_GAP, y + (PILL_H - 16) / 2, mode_width, 16);
                y += PILL_H;
            } else {
                y += PILL_H + 4;
                y += fit(&self.mode_text, MARGIN, y, INNER);
            }
            y += s.section + 2;
        }
        if self.code_title.is_visible() {
            y += fit(&self.code_title, MARGIN, y, INNER) + 6;
        }
        if self.hint.is_visible() {
            y += fit(&self.hint, MARGIN, y, INNER) + s.section;
        }
        if self.new_code.is_visible() {
            self.new_code.move_to(MARGIN - RING, y, button_width(&self.new_code, NORMAL.button), BUTTON_H);
            y += BUTTON_H + s.section;
        }
        self.code_card.show(self.code.is_visible());
        if self.code.is_visible() {
            let width = (self.code.text_width(&self.code.text()) + 16).min(INNER - 2 * s.pad);
            let (x, top) = (MARGIN + (INNER - width) / 2, y + s.pad + 2);
            self.code.move_to(x, top, width, 54);
            let height = self.code.text_height().max(40);
            self.code.move_to(x, top, width, height);
            let card = height + 2 * s.pad + 4;
            self.code_card.move_to(MARGIN, y, INNER, card);
            y += card + s.section;
        }

        self.question_card.show(question.is_some());
        if question.is_some() {
            let (x, width) = (MARGIN + s.pad, INNER - 2 * s.pad);
            let mut cy = y + s.pad;
            if permanent {
                for c in self.permanent_parts() {
                    if c.is_visible() {
                        cy += fit(c, x, cy, width) + s.gap;
                    }
                }
                cy += fit_check(&self.perm_screen, x, cy, width) + s.gap;
            } else {
                cy += fit(&self.prompt, x, cy, width) + s.gap + 4;
            }
            let allow = button_width(&self.allow, s.button);
            self.allow.move_to(x - RING, cy - RING, allow, BUTTON_H);
            self.deny.move_to(x - RING + allow + BUTTON_GAP, cy - RING, button_width(&self.deny, s.button), BUTTON_H);
            if tight && permanent {
                let end = button_width(&self.end, s.button);
                self.end.move_to(MARGIN + INNER - s.pad + RING - end, cy - RING, end, BUTTON_H);
            }
            cy += BUTTON_H - 2 * RING + s.pad;
            self.question_card.move_to(MARGIN, y, INNER, cy - y);
            y = cy + s.section;
        }
        if self.status.is_visible() {
            y += fit(&self.status, MARGIN, y, INNER) + 10;
        }
        if list {
            self.list_title.move_to(MARGIN, y, INNER, 20);
            y += 24;
        }

        // The window is as high as the parts above and the bottom row need,
        // but never less than its usual height.
        let screen_height = if list { fit_check(&self.screen, MARGIN, y, INNER) } else { 0 };
        let need = match (list, tight && permanent) {
            (true, _) => y + s.list + 10 + screen_height + 12 + BUTTON_H + BELOW,
            (_, true) => y + 12,
            _ => y + 12 + BUTTON_H + BELOW,
        };
        self.need.set(need);
        let want = if tight && permanent { need } else { need.max(HEIGHT) };
        if self.w.client_size().1 != want {
            self.w.set_client_size(WIDTH, want);
        }
        let height = self.w.client_size().1;

        let end_y = height - BELOW - BUTTON_H;
        if !(tight && permanent) {
            let width = button_width(&self.end, NORMAL.button);
            self.end.move_to(WIDTH - MARGIN + RING - width, end_y, width, BUTTON_H);
        }
        if list {
            let screen_y = end_y - 10 - screen_height;
            self.screen.move_to(MARGIN, screen_y, INNER, screen_height);
            self.list.move_to(MARGIN, y, INNER, (screen_y - 10 - y).max(s.list));
        }
        height >= need
    }

    /// End session, Close and the close box.
    fn close(&self) {
        self.end.enable(false);
        if !self.finished.get() {
            // Ending can take a few seconds: say so.
            self.set_status(self.t("ending"));
            self.layout();
        }
        self.done.cancel();
    }

    /// Shows whether someone is connected: the pill with who, the muted mode
    /// next to it and End session as a Danger button; else none of it.
    fn set_banner(&self, connected: bool) {
        self.connected.set(connected);
        let (mut who, mut mode) = (String::new(), "");
        if connected {
            mode = banner_mode(&self.lang, self.mode.get());
            // The text says "Connected: Tom – <mode>"; the pill gets the first
            // part and the mode goes beside it.
            who = tf(&self.lang, "banner_connected", &[&*self.supporter.borrow(), &mode]);
            who.truncate(who.strip_suffix(&format!(" – {mode}")).map_or(who.len(), str::len));
        }
        self.pill.set_text(&who);
        self.mode_text.set_text(mode);
        self.end.set_kind(if connected { ButtonKind::Danger } else { ButtonKind::Secondary });
    }

    /// Shows `text`, made printable and cut, in the status line.
    fn set_status(&self, text: &str) {
        let mut text = textsafe::printable(text);
        if let Some((i, _)) = text.char_indices().nth(MAX_STATUS) {
            text.truncate(i);
            text.push('…');
        }
        self.status.set_text(&text);
        self.status.show(!text.is_empty());
    }

    fn show_code_panel(&self, on: bool) {
        for c in [&self.code_title, &self.code, &self.hint] {
            c.show(on);
        }
        if !on {
            self.new_code.show(false);
        }
    }

    /// Shows a question in the code's place.
    fn show_question(&self, q: &Question) {
        self.show_code_panel(false);
        match q {
            Question::Allow { text, supporter, mode } => {
                self.mode.set(*mode);
                self.supporter.replace(supporter.clone());
                self.show_text(&self.prompt, text);
            }
            Question::ScreenView { text } => self.show_text(&self.prompt, text),
            Question::Permanent(p) => {
                for (c, text) in
                    self.permanent_parts().into_iter().zip([&p.question, &p.note, &p.body, &p.honest, &p.replaces])
                {
                    self.show_text(c, text);
                }
                self.perm_screen.set_checked(false);
                self.perm_screen.show(true);
            }
        }
    }

    fn show_text(&self, c: &Control, text: &str) {
        c.set_text(text);
        c.show(!text.is_empty());
    }

    /// Hides the texts of every kind of question; the asker hides Allow and
    /// Deny.
    fn hide_question(&self) {
        for c in self.permanent_parts().into_iter().chain([&self.prompt, &self.perm_screen]) {
            c.show(false);
        }
    }

    /// The helpee answers `q`, which is still shown.
    fn answered(&self, q: &Question, allow: bool) {
        match q {
            Question::Permanent(p) => p.screen_away.store(allow && self.perm_screen.is_checked(), SeqCst),
            Question::ScreenView { .. } if allow => self.set_screen(true),
            _ => {}
        }
    }

    /// Switches screen view on or off and shows it.
    fn set_screen(&self, on: bool) {
        self.screen_on.store(on, SeqCst);
        self.screen.set_checked(on);
    }

    /// The helpee clicked the box: unticking switches screen view off at once;
    /// ticking it while the supporter asks answers the question.
    fn screen_toggled(&self, on: bool) {
        self.screen_on.store(on, SeqCst);
        if on && self.asker.current().is_some_and(|q| matches!(*q, Question::ScreenView { .. })) {
            self.asker.answer(true);
        }
    }

    fn connected(&self) {
        self.active.set(true);
        self.set_banner(true);
        self.screen.enable(true);
        let supporter = self.supporter.borrow().clone();
        self.set_status(&tf(&self.lang, "connected", &[&supporter]));
        // If this fails, the window still shows it.
        let _ = self.w.add_tray(&tf(&self.lang, "tray_tip", &[&supporter]));
    }

    /// Nobody is connected any more: the pill, screen view and the tray icon
    /// go.
    fn disconnected(&self) {
        self.asker.cancel();
        self.set_screen(false);
        self.screen.enable(false);
        self.set_banner(false);
        self.w.remove_tray();
    }

    fn new_code_clicked(&self) {
        let Some((_, clicked)) = self.retry.take() else { return };
        self.new_code.show(false);
        self.hint.set_text(self.t("connecting"));
        self.layout();
        let _ = clicked.send(());
    }
}

/// `code` as the window shows it: eight digits as "1234 5678", anything else
/// as it is.
fn display_code(code: &str) -> String {
    match code.len() == 8 && code.bytes().all(|b| b.is_ascii_digit()) {
        true => format!("{} {}", &code[..4], &code[4..]),
        false => code.into(),
    }
}

/// The width a button's control needs for its text, given the least one and
/// the space beside the text.
fn button_width(c: &Control, (least, pad): (i32, i32)) -> i32 {
    (c.text_width(&c.text()) + 2 * pad + 2 * RING).max(least)
}

/// Gives a check box the height its wrapped label needs at `x`, `y` with width
/// `cx` and returns it.
fn fit_check(c: &Control, x: i32, y: i32, cx: i32) -> i32 {
    c.move_to(x, y, cx - 26, CHECK_H); // the label starts 26 DIPs from the left
    let h = (c.text_height() + 6).max(CHECK_H);
    c.move_to(x, y, cx, h);
    h
}

#[cfg(test)]
impl CodeWindow {
    /// A shown window whose questions keep Allow disabled for `delay`.
    pub fn open_for_shots(lang: &str, delay: Duration) -> io::Result<(CodeWindow, Window)> {
        CodeWindow::open_with(lang, false, None, false, delay, delay)
    }

    pub fn handle(&self) -> &nh_winui::WindowHandle {
        &self.ui
    }

    pub fn is_asking(&self) -> bool {
        self.ui.call(|v| v.asker.current().is_some()).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests;
