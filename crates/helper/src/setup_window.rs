//! NewHelp's start screen and its install and uninstall wizard: one small
//! window whose page is replaced as things go on.

use crate::{
    args::At,
    ui::{BUTTON_GAP, BUTTON_H, MARGIN, MIN_BUTTON, RING, TITLE},
};
use nh_core::i18n::{t, tf};
use nh_winui::{ButtonKind, Control, Options, StepState, Steps, TextStyle, Ui, Window, WindowHandle};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
    sync::Arc,
};

// The layout, in DIPs.
const WIDTH: i32 = 440;
/// The least height; a long text makes the window taller.
const HEIGHT: i32 = 380;
const INNER: i32 = WIDTH - 2 * MARGIN;
const TOP: i32 = 28;
/// Between the heading and the text under it.
const GAP: i32 = 8;
/// A choice button, `RING` of it on each side.
const CHOICE_H: i32 = 76;
/// From one choice's top to the next.
const CHOICE_STEP: i32 = 80;
/// Between the content and the buttons.
const ABOVE: i32 = 20;
/// Under the buttons.
const BELOW: i32 = 24 - RING;
/// The shield and its gap in a button.
const SHIELD: i32 = 24;
const FOOTER_GAP: i32 = 16;
const BOTTOM: i32 = 24;

/// What a button or the close box does, on the window's thread. It must not
/// wait for the window.
pub type Act = Arc<dyn Fn() + Send + Sync>;

/// A page of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    None,
    Start,
    InstallConfirm,
    UninstallConfirm,
    Progress,
    Done,
    Failed,
}

struct PageButton {
    text: String,
    kind: ButtonKind,
    shield: bool,
    act: Act,
}

/// What has the keyboard focus when a page is shown.
#[derive(Clone, Copy, Default)]
enum Focus {
    #[default]
    Nothing,
    Choice,
    /// The page's button of this number.
    Button(usize),
}

/// Everything a page shows.
#[derive(Default)]
struct Spec {
    page: Page,
    heading: String,
    /// The heading is red.
    danger: bool,
    body: String,
    location: String,
    choices: Vec<Act>,
    /// The version.
    footer: bool,
    steps: Vec<String>,
    /// At most two, the main one last.
    buttons: Vec<PageButton>,
    focus: Focus,
    /// Enter clicks the last button.
    enter: bool,
    /// What the close box and Esc do; `None`: nothing.
    close: Option<Act>,
}

/// The window, from any thread. Each page stays until the next is shown.
#[derive(Clone)]
pub struct SetupWindow {
    lang: String,
    ui: Ui<View>,
}

/// The window's parts, on its thread.
struct View {
    version: String,
    w: Window,
    title: Control,
    text: Control,
    location: Control,
    choices: [Control; 2],
    /// Right-aligned: a page's only button is the second.
    buttons: [Control; 2],
    notice: Control,
    footer: Control,
    steps: RefCell<Option<Steps>>,
    spec: RefCell<Rc<Spec>>,
    notice_text: RefCell<String>,
    /// `layout` is running.
    laying: Cell<bool>,
}

impl SetupWindow {
    /// Makes the window, its top-left corner at `at` (else centred), with
    /// `caption` in its title bar until a page changes it. The caller shows a
    /// page and runs the window on this thread.
    pub fn open(lang: &str, version: &str, at: Option<At>, caption: &str) -> io::Result<(SetupWindow, Window)> {
        SetupWindow::open_with(lang, version, at, caption, false)
    }

    pub(crate) fn open_with(
        lang: &str,
        version: &str,
        at: Option<At>,
        caption: &str,
        hidden: bool,
    ) -> io::Result<(SetupWindow, Window)> {
        let w = Window::new(Options { esc_closes: true, hidden, ..Options::new(caption, WIDTH, HEIGHT) })?;
        match at {
            Some(at) => w.move_to(at.x, at.y),
            None => w.move_centre(),
        }
        let version = tf(lang, "version", &[&version]);
        Ok((SetupWindow { lang: lang.into(), ui: w.bind(View::new(&w, version)) }, w))
    }

    /// The window's handle, to close it or wait for it.
    pub fn handle(&self) -> &WindowHandle {
        &self.ui
    }

    /// Closes the window for good.
    pub fn destroy(&self) {
        self.ui.destroy();
    }

    /// The window's top-left corner.
    pub fn position(&self) -> At {
        let (x, y) = self.ui.position();
        At { x, y }
    }

    fn t(&self, key: &'static str) -> String {
        t(&self.lang, key).into()
    }

    /// Shows a page, with a new title bar text if there is one.
    fn show(&self, caption: Option<String>, spec: Spec) {
        self.ui.post(move |v| {
            if let Some(caption) = caption {
                v.w.set_title(&caption);
            }
            v.show(spec);
        });
    }

    fn closer(&self) -> Act {
        let w = self.handle().clone();
        Arc::new(move || w.destroy())
    }

    /// The start screen: "Get help now" and, if there is `on_install`,
    /// "Install on this PC". Closing the window ends it.
    pub fn show_start(&self, on_help: Act, on_install: Option<Act>) {
        let spec = Spec {
            page: Page::Start,
            heading: TITLE.into(),
            body: self.t("start_sub"),
            choices: std::iter::once(on_help).chain(on_install).collect(),
            footer: true,
            focus: Focus::Choice,
            close: Some(self.closer()),
            ..Spec::default()
        };
        let choices = [["start_help", "start_help_desc"], ["start_install", "start_install_desc"]]
            .map(|c| c.map(|key| self.t(key)));
        self.ui.post(move |v| {
            for (c, [text, description]) in v.choices.iter().zip(&choices) {
                c.set_text(text);
                c.set_description(description);
            }
        });
        self.show(Some(TITLE.into()), spec);
    }

    /// Says what installing does and where (`dir`). Install asks for
    /// administrator rights (the shield); Esc and the close box do what Cancel
    /// does.
    pub fn show_install_confirm(&self, dir: &str, on_install: Act, on_cancel: Act) {
        let title = self.t("inst_title");
        let spec = Spec {
            page: Page::InstallConfirm,
            heading: title.clone(),
            body: self.t("inst_text"),
            location: tf(&self.lang, "inst_location", &[&dir]),
            buttons: vec![
                PageButton {
                    text: self.t("cancel"),
                    kind: ButtonKind::Secondary,
                    shield: false,
                    act: on_cancel.clone(),
                },
                PageButton { text: self.t("inst_button"), kind: ButtonKind::Primary, shield: true, act: on_install },
            ],
            focus: Focus::Button(1),
            close: Some(on_cancel),
            ..Spec::default()
        };
        self.show(Some(title), spec);
    }

    /// Says what removing does. Remove asks for administrator rights (the
    /// shield); Esc and the close box do what Cancel does.
    pub fn show_uninstall_confirm(&self, on_remove: Act, on_cancel: Act) {
        let title = self.t("uninst_title");
        let spec = Spec {
            page: Page::UninstallConfirm,
            heading: title.clone(),
            body: self.t("uninst_text"),
            buttons: vec![
                PageButton {
                    text: self.t("cancel"),
                    kind: ButtonKind::Secondary,
                    shield: false,
                    act: on_cancel.clone(),
                },
                PageButton { text: self.t("uninst_button"), kind: ButtonKind::Danger, shield: true, act: on_remove },
            ],
            focus: Focus::Button(0),
            close: Some(on_cancel),
            ..Spec::default()
        };
        self.show(Some(title), spec);
    }

    /// Shows `title` over a checklist of steps, all still to do. The window
    /// can't be closed until another page is shown.
    pub fn show_progress(&self, title: &str, steps: &[String]) {
        self.show(None, Spec { page: Page::Progress, heading: title.into(), steps: steps.to_vec(), ..Spec::default() });
    }

    /// Sets the state of step `i` of the progress page; nothing on other pages
    /// or for a step that is not there.
    pub fn set_step(&self, i: usize, state: StepState) {
        self.ui.post(move |v| {
            let steps = v.steps.borrow().clone();
            if let Some(steps) = steps {
                steps.set(i, state);
            }
        });
    }

    /// Says that it is done, with Close and, if there is `primary`, a button
    /// with that text for it.
    pub fn show_done(&self, title: &str, text: &str, primary: Option<(String, Act)>) {
        let close = self.closer();
        let button = |kind| PageButton { text: self.t("close"), kind, shield: false, act: close.clone() };
        let buttons = match primary {
            None => vec![button(ButtonKind::Primary)],
            Some((text, act)) => {
                vec![button(ButtonKind::Secondary), PageButton { text, kind: ButtonKind::Primary, shield: false, act }]
            }
        };
        self.show(
            None,
            Spec {
                page: Page::Done,
                heading: title.into(),
                body: text.into(),
                focus: Focus::Button(buttons.len() - 1),
                buttons,
                enter: true,
                close: Some(close),
                ..Spec::default()
            },
        );
    }

    /// Says that it failed: the title in red, the text, Close and Try again.
    pub fn show_failed(&self, title: &str, text: &str, on_retry: Act) {
        let close = self.closer();
        let spec = Spec {
            page: Page::Failed,
            heading: title.into(),
            danger: true,
            body: text.into(),
            buttons: vec![
                PageButton { text: self.t("close"), kind: ButtonKind::Secondary, shield: false, act: close.clone() },
                PageButton { text: self.t("try_again"), kind: ButtonKind::Primary, shield: false, act: on_retry },
            ],
            focus: Focus::Button(1),
            enter: true,
            close: Some(close),
            ..Spec::default()
        };
        self.show(None, spec);
    }

    /// Shows a warning above the buttons of the current page (for example that
    /// the administrator prompt was cancelled), until the next page.
    pub fn show_notice(&self, text: impl Into<String>) {
        let text = text.into();
        self.ui.post(move |v| {
            v.notice_text.replace(text);
            v.layout();
        });
    }
}

impl View {
    /// `version` is the start page's last line.
    fn new(w: &Window, version: String) -> Rc<View> {
        let label = |style, muted| {
            let c = w.label(MARGIN, TOP, INNER, 20, "");
            c.set_style(style);
            c.set_muted(muted);
            c
        };
        let title = label(TextStyle::Title, false);
        let text = label(TextStyle::Body, true);
        let location = label(TextStyle::Small, true);
        let choices = ["?", "↓"].map(|glyph| {
            let c = w.button(MARGIN - RING, 0, INNER + 2 * RING, CHOICE_H, "");
            c.set_kind(ButtonKind::Choice);
            c.set_glyph(glyph);
            c
        });
        let buttons = [(); 2].map(|()| w.button(0, 0, MIN_BUTTON, BUTTON_H, ""));
        let notice = label(TextStyle::Body, false);
        notice.set_danger(true);
        let footer = label(TextStyle::Small, true);
        for c in [&text, &location, &notice, &footer].into_iter().chain(&choices).chain(&buttons) {
            c.show(false);
        }
        let v = Rc::new(View {
            version,
            w: w.clone(),
            title,
            text,
            location,
            choices,
            buttons,
            notice,
            footer,
            steps: RefCell::default(),
            spec: RefCell::default(),
            notice_text: RefCell::default(),
            laying: Cell::new(false),
        });
        // The window drops these references when it is destroyed.
        let closed = v.clone();
        w.set_on_close(move || {
            if let Some(close) = &closed.spec().close {
                close();
            }
        });
        for i in 0..2 {
            let clicked = v.clone();
            v.choices[i].set_on_click(move || {
                if let Some(act) = clicked.spec().choices.get(i) {
                    act();
                }
            });
            let clicked = v.clone();
            v.buttons[i].set_on_click(move || {
                let spec = clicked.spec();
                if let Some(b) = (i + spec.buttons.len()).checked_sub(2).and_then(|i| spec.buttons.get(i)) {
                    (b.act)();
                }
            });
        }
        let resized = v.clone();
        w.set_on_resize(move |_, _| {
            resized.layout();
        });
        v
    }

    /// The current page.
    fn spec(&self) -> Rc<Spec> {
        self.spec.borrow().clone()
    }

    /// The control of the page's button `i`.
    fn button(&self, i: usize) -> Option<&Control> {
        self.buttons.get(i + 2 - self.spec().buttons.len())
    }

    /// Makes `spec` the current page.
    fn show(&self, spec: Spec) {
        if let Some(steps) = self.steps.take() {
            // Stop any spinner and hide the old checklist.
            for i in 0..steps.len() {
                if steps.state(i) == StepState::Running {
                    steps.set(i, StepState::Todo);
                }
            }
            steps.show(false);
        }
        let old = self.spec.replace(Rc::new(spec));
        drop(old); // not while borrowed
        self.notice_text.take();
        let end = self.layout();
        let spec = self.spec();
        if spec.enter {
            self.buttons[1].set_default();
        } else {
            self.w.clear_default();
        }
        if !spec.steps.is_empty() {
            self.steps.replace(Some(self.w.steps(MARGIN, end + FOOTER_GAP, INNER, &spec.steps)));
        }
        match spec.focus {
            Focus::Nothing => {}
            Focus::Choice => self.choices[0].focus(),
            Focus::Button(i) => {
                if let Some(b) = self.button(i) {
                    b.focus();
                }
            }
        }
    }

    /// Places the controls of the current page, sizes the window and returns
    /// the y under the content.
    fn layout(&self) -> i32 {
        let spec = self.spec();
        if spec.page == Page::None || self.laying.replace(true) {
            return TOP;
        }
        /// Shows `text` in a label at `y`, as high as it needs when it wraps,
        /// and returns the y under it.
        fn place(c: &Control, text: &str, y: i32) -> i32 {
            c.set_text(text);
            c.move_to(MARGIN, y, INNER, 20);
            let h = c.text_height();
            c.move_to(MARGIN, y, INNER, h);
            y + h
        }
        self.title.set_danger(spec.danger);
        let mut y = place(&self.title, &spec.heading, TOP);
        for (c, text) in [(&self.text, &spec.body), (&self.location, &spec.location)] {
            c.show(!text.is_empty());
            if !text.is_empty() {
                y = place(c, text, y + GAP);
            }
        }
        if !spec.choices.is_empty() {
            y += 18;
        }
        for (i, c) in self.choices.iter().enumerate() {
            c.show(i < spec.choices.len());
            if i < spec.choices.len() {
                c.move_to(MARGIN - RING, y, INNER + 2 * RING, CHOICE_H);
                y += CHOICE_STEP;
            }
        }
        if !spec.choices.is_empty() {
            y += CHOICE_H - CHOICE_STEP;
        }
        let end = y;

        // The window is as high as the content and the bottom row need.
        let mut need = end;
        let notice = self.notice_text.borrow().clone();
        let mut notice_h = 0;
        self.notice.set_text(&notice);
        if !notice.is_empty() {
            self.notice.move_to(MARGIN, 0, INNER, 20);
            notice_h = self.notice.text_height();
            need += GAP + notice_h;
        }
        let footer_h = if spec.footer { 16 } else { 0 };
        if spec.footer {
            need += FOOTER_GAP + footer_h + BOTTOM;
        }
        if !spec.buttons.is_empty() {
            need += ABOVE + BUTTON_H + BELOW;
        } else if !spec.footer {
            need += BOTTOM;
        }
        let height = need.max(HEIGHT);
        self.w.set_client_size(WIDTH, height);

        let button_y = height - BELOW - BUTTON_H;
        if !notice.is_empty() {
            let y = match (spec.buttons.is_empty(), spec.footer) {
                (false, _) => button_y - ABOVE / 2,
                (true, true) => height - BOTTOM - footer_h - FOOTER_GAP,
                (true, false) => height - BOTTOM,
            };
            self.notice.move_to(MARGIN, y - notice_h, INNER, notice_h);
        }
        self.notice.show(!notice.is_empty());
        self.footer.show(spec.footer);
        if spec.footer {
            self.footer.set_text(&self.version);
            self.footer.move_to(MARGIN, height - BOTTOM - footer_h, INNER, footer_h);
        }
        let mut right = WIDTH - MARGIN + RING;
        let mut buttons = spec.buttons.iter().rev();
        for c in self.buttons.iter().rev() {
            let Some(b) = buttons.next() else {
                c.show(false);
                continue;
            };
            c.set_text(&b.text);
            c.set_kind(b.kind);
            c.set_shield(b.shield);
            let shield = if b.shield { SHIELD } else { 0 };
            let width = (c.text_width(&b.text) + 2 * 20 + 2 * RING).max(MIN_BUTTON) + shield;
            right -= width;
            c.move_to(right, button_y, width, BUTTON_H);
            c.show(true);
            right -= BUTTON_GAP;
        }
        self.laying.set(false);
        end
    }
}

#[cfg(test)]
impl SetupWindow {
    pub(crate) fn page(&self) -> Page {
        self.ui.call(|v| v.spec().page).unwrap_or_default()
    }

    /// Clicks choice `i` of the current page, as the user would.
    pub(crate) fn press_choice(&self, i: usize) {
        self.ui.post(move |v| v.choices[i].click());
    }

    /// Clicks button `i` of the current page, counted from the left.
    pub(crate) fn press_button(&self, i: usize) {
        self.ui.post(move |v| v.button(i).expect("no such button").click());
    }

    pub(crate) fn notice(&self) -> String {
        self.ui.call(|v| v.notice_text.borrow().clone()).unwrap_or_default()
    }

    pub(crate) fn choices(&self) -> usize {
        self.ui.call(|v| v.choices.iter().filter(|c| c.is_visible()).count()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests;
