//! Modal dialogs and message boxes in the program's look.

use crate::button::ButtonKind;
use crate::handle::lock;
use crate::imp::{message_box, primary_work_area, size, EMPTY};
use crate::theme::{rgb, Palette, TextStyle};
use crate::{Control, Options, Ui, Window, WindowHandle};
use nh_core::{i18n, CancellationToken};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

// What the buttons of a message or question return (the IDs of the Windows
// message box).
pub(crate) const IDOK: i32 = 1;
pub(crate) const IDYES: i32 = 6;
pub(crate) const IDNO: i32 = 7;

/// The coloured bar a dialog shows left of its heading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogIcon {
    #[default]
    None,
    Info,
    Warning,
    Error,
    Question,
}

/// One button of a dialog: its text, how it is drawn, and what [`dialog`] returns
/// when it is clicked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogButton {
    pub text: String,
    pub kind: ButtonKind,
    pub result: i32,
}

impl DialogButton {
    pub fn new(text: impl Into<String>, kind: ButtonKind, result: i32) -> DialogButton {
        DialogButton { text: text.into(), kind, result }
    }
}

/// Describes a dialog. The buttons are right-aligned in the order given; none is the
/// default button, so Enter does nothing. Esc and the close box return
/// `cancel_result`.
#[derive(Clone, Debug, Default)]
pub struct DialogSpec {
    pub title: String,
    pub heading: String,
    pub text: String,
    pub icon: DialogIcon,
    pub buttons: Vec<DialogButton>,
    pub cancel_result: i32,
    pub top_most: bool,
    /// The dialog opens by itself, while the user may be typing or clicking in another
    /// program. On Linux it is then an [`Options::quiet`] window, the button of
    /// `cancel_result` has the focus, and the others stay disabled for two seconds. It
    /// changes nothing on Windows.
    pub quiet: bool,
    /// Closes the dialog with `cancel_result` when it is cancelled (what the dialog asks
    /// about is gone).
    pub close: Option<CancellationToken>,
}

// Layout of a dialog, in DIPs.
pub(crate) const DIALOG_WIDTH: i32 = 400;
/// Left, right and top margin.
const PAD: i32 = 24;
/// The icon bar's width.
const BAR: i32 = 4;
const BAR_GAP: i32 = 12;
/// Between heading and text.
const GAP: i32 = 8;
/// Between the text and the buttons.
const ABOVE: i32 = 24;
/// A button's height; RING of it on each side is room for the focus ring.
const BUTTON_H: i32 = 40;
const BUTTON_GAP: i32 = 8;
const RING: i32 = 3;
const BELOW: i32 = PAD - RING;
const MIN_BUTTON: i32 = 100;
/// The least height of a scrolling text box.
const MIN_BOX: i32 = 60;

/// How long a quiet dialog keeps the buttons disabled that do more than closing it.
#[cfg(not(windows))]
pub(crate) const QUIET_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

const WARNING_COLOR: u32 = rgb(0x9A, 0x67, 0x00);

static LANGUAGE: Mutex<Option<String>> = Mutex::new(None);

/// Sets the language ("de" or "en") of the OK, Yes and No buttons of [`message`] and
/// [`ask_yes_no`]; without it, or with "", it is the desktop's language.
pub fn set_language(lang: &str) {
    *lock(&LANGUAGE) = (!lang.is_empty()).then(|| lang.to_string());
}

fn button_text(key: &'static str) -> &'static str {
    match &*lock(&LANGUAGE) {
        Some(lang) => i18n::t(lang, key),
        None => i18n::t(i18n::detect(), key),
    }
}

/// Closes an open dialog with a result, from any thread. For tests.
#[derive(Clone)]
pub struct PressDialog(Ui<DialogWindow>);

impl PressDialog {
    pub fn press(&self, result: i32) {
        self.0.post(move |d| d.finish(result));
    }
}

type TestHook = Arc<dyn Fn(DialogSpec, PressDialog) + Send + Sync>;
type ShotHook = Arc<dyn Fn(WindowHandle, PressDialog) + Send + Sync>;
static TEST_HOOK: Mutex<Option<TestHook>> = Mutex::new(None);
static SHOT_HOOK: Mutex<Option<ShotHook>> = Mutex::new(None);

/// Makes every dialog that opens stay hidden and call `h`, on a new thread, with its
/// spec and what closes it. `None` clears it.
pub fn set_dialog_test_hook(h: Option<TestHook>) {
    *lock(&TEST_HOOK) = h;
}

/// Makes every dialog that opens call `h`, on a new thread, with its window (to capture
/// it once it is shown) and what closes it. `None` clears it.
pub fn set_dialog_shot_hook(h: Option<ShotHook>) {
    *lock(&SHOT_HOOK) = h;
}

/// An open dialog, on its thread.
pub(crate) struct DialogWindow {
    pub w: Window,
    owner: Option<WindowHandle>,
    pub spec: DialogSpec,
    result: Cell<Option<i32>>,
    /// The owner is disabled by this dialog.
    disabled_owner: Cell<bool>,
    pub buttons: RefCell<Vec<Control>>,
    /// The text: a label, or a scrolling text box if it is too long for one.
    pub text: RefCell<Option<Control>>,
    pub scrolls: Cell<bool>,
}

/// Shows a modal dialog and returns the result of the button clicked, or
/// `cancel_result` for Esc or the close box. It may be called on any thread that has no
/// async tasks to run meanwhile: it runs its own window and message loop there. With an
/// owner, the owner is disabled while the dialog is open and the dialog is centred on
/// it; without, it is centred on the screen.
pub fn dialog(owner: Option<&WindowHandle>, spec: DialogSpec) -> i32 {
    let cancel = spec.cancel_result;
    try_dialog(owner, spec).unwrap_or(cancel)
}

/// [`dialog`]; `None` if no window could be made.
fn try_dialog(owner: Option<&WindowHandle>, spec: DialogSpec) -> Option<i32> {
    let owner = owner.filter(|o| !o.is_destroyed()).cloned();
    let (test_hook, shot_hook) = (lock(&TEST_HOOK).clone(), lock(&SHOT_HOOK).clone());
    let hidden = test_hook.is_some(); // no window flashes up
    #[cfg(test)]
    let hidden = hidden || lock(&crate::imp::tests::DIALOG_OPENED).is_some();
    let w = Window::new(Options {
        title: spec.title.clone(),
        width: DIALOG_WIDTH,
        height: 200,
        top_most: spec.top_most,
        esc_closes: true,
        no_minimize: true,
        hidden,
        popup: false,
        quiet: spec.quiet,
    })
    .ok()?;
    let d = Rc::new(DialogWindow {
        w: w.clone(),
        owner,
        spec,
        result: Cell::new(None),
        disabled_owner: Cell::new(false),
        buttons: RefCell::default(),
        text: RefCell::default(),
        scrolls: Cell::new(false),
    });
    let press = PressDialog(w.bind(d.clone()));
    w.set_on_close({
        let d = d.clone();
        move || d.finish(d.spec.cancel_result)
    });
    if let Some(o) = &d.owner {
        w.set_owner(o);
    }
    d.build();
    #[cfg(not(windows))]
    d.guard();
    d.centre();
    if let Some(o) = &d.owner {
        o.enable(false, w.handle());
        d.disabled_owner.set(true);
    }
    #[cfg(test)]
    {
        let opened = lock(&crate::imp::tests::DIALOG_OPENED).clone();
        if let Some(f) = opened {
            f(&d, press.clone());
        }
    }
    if let Some(close) = &d.spec.close {
        let d = d.clone();
        w.on_cancelled(close, move || d.finish(d.spec.cancel_result));
    }
    if let Some(h) = test_hook {
        let (spec, press) = (d.spec.clone(), press.clone());
        std::thread::spawn(move || h(spec, press));
    }
    if let Some(h) = shot_hook {
        let handle = w.handle().clone();
        std::thread::spawn(move || h(handle, press));
    }
    w.run();
    d.release_owner();
    // A dialog opened from a window's own callback runs nested on that window's thread. If
    // the window was destroyed meanwhile, the WM_QUIT that posted ended this loop instead of
    // the window's. Post it again, so the window's loop returns too: closing the dialog, if
    // it is still open, does; if it went with its owner, nothing else will. (Not for an owner
    // on another thread: the quit flag would outlive the dialog on a pooled thread.)
    if !w.is_destroyed() {
        w.destroy();
    } else if d.owner.as_ref().is_some_and(|o| o.is_destroyed() && o.on_window_thread()) {
        w.quit_outer_loop();
    }
    Some(d.result.get().unwrap_or(d.spec.cancel_result))
}

/// The icon bar's colour in palette `p`.
fn bar_color(icon: DialogIcon, p: &Palette) -> u32 {
    match icon {
        DialogIcon::Warning if !p.high_contrast => WARNING_COLOR,
        DialogIcon::Error => p.danger,
        _ => p.accent,
    }
}

impl DialogWindow {
    /// Closes the dialog with `result`.
    fn finish(&self, result: i32) {
        if self.result.get().is_none() {
            self.result.set(Some(result));
            self.release_owner();
            self.w.destroy();
        }
    }

    /// Enables the owner again, before the dialog goes so the owner gets the
    /// activation.
    fn release_owner(&self) {
        if let (true, Some(o)) = (self.disabled_owner.replace(false), &self.owner) {
            o.enable(true, self.w.handle());
        }
    }

    /// The most height in DIPs the client area may have: the window, frame included,
    /// stays within 70 % of the work area.
    fn max_client(&self) -> i32 {
        let Some(work) = self.w.handle().place().1 else { return 560 };
        let frame = self.w.window_size_px().1 - self.w.client_size_px().1;
        ((work.bottom - work.top) * 70 / 100 - frame) * 96 / self.w.0.dpi.get() as i32
    }

    /// Adds the controls and sizes the window to fit them.
    fn build(self: &Rc<Self>) {
        let (w, s) = (&self.w, &self.spec);
        // The buttons first, to know how wide the dialog must be: it grows past
        // DIALOG_WIDTH (as far as the screen allows) rather than let them leave it.
        let mut widths = Vec::new();
        let mut need = 2 * PAD - 2 * RING - BUTTON_GAP;
        for b in &s.buttons {
            let c = w.button(0, 0, MIN_BUTTON, BUTTON_H, &b.text);
            c.set_on_click({
                let (d, result) = (self.clone(), b.result);
                move || d.finish(result)
            });
            c.set_kind(b.kind);
            let width = (c.text_width(&b.text) + 2 * 20 + 2 * RING).max(MIN_BUTTON);
            need += width + BUTTON_GAP;
            widths.push(width);
            self.buttons.borrow_mut().push(c);
        }
        let mut width = need.max(DIALOG_WIDTH);
        if let Some(work) = w.handle().place().1 {
            let room = (work.right - work.left - 40) * 96 / w.0.dpi.get() as i32;
            width = width.min(room).max(DIALOG_WIDTH);
        }

        let x = if s.icon == DialogIcon::None { PAD } else { PAD + BAR + BAR_GAP };
        let cw = width - PAD - x;
        let mut y = PAD;
        let mut bar_h = 0;
        if !s.heading.is_empty() {
            let c = w.label(x, y, cw, 22, &s.heading);
            c.set_style(TextStyle::Heading);
            bar_h = c.text_height();
            c.move_to(x, y, cw, bar_h);
            y += bar_h;
            if !s.text.is_empty() {
                y += GAP;
            }
        }
        if !s.text.is_empty() {
            let label = w.label(x, y, cw, 20, &s.text);
            label.set_style(TextStyle::Body);
            let mut h = label.text_height();
            let room = self.max_client() - y - ABOVE - BUTTON_H - BELOW;
            if h > room {
                // Too much text: a read-only box that scrolls instead.
                h = room.max(MIN_BOX);
                label.show(false);
                let text_box = w.wrap_text_box(x, y, cw, h, true);
                text_box.set_style(TextStyle::Body);
                text_box.set_text(&s.text);
                self.text.replace(Some(text_box));
                self.scrolls.set(true);
            } else {
                label.move_to(x, y, cw, h);
                self.text.replace(Some(label));
            }
            y += h;
            if bar_h == 0 {
                bar_h = h;
            }
        }
        if s.icon != DialogIcon::None {
            let bar = w.label(PAD, PAD, BAR, bar_h.max(22), "");
            bar.set_colors(0, bar_color(s.icon, &w.palette()));
        }

        y += ABOVE;
        let mut right = width - PAD + RING;
        for (c, width) in self.buttons.borrow().iter().zip(widths).rev() {
            right -= width;
            c.move_to(right, y, width, BUTTON_H);
            right -= BUTTON_GAP;
        }
        w.set_client_size(width, y + BUTTON_H + BELOW);
    }

    /// Keeps what the user types or clicks for another program from answering a quiet
    /// dialog.
    #[cfg(not(windows))]
    fn guard(&self) {
        if !self.spec.quiet {
            return;
        }
        for (b, spec) in self.buttons.borrow().iter().zip(&self.spec.buttons) {
            if spec.result == self.spec.cancel_result {
                b.focus();
            } else {
                b.enable(false);
                let b = b.clone();
                self.w.after(QUIET_DELAY, move || b.enable(true));
            }
        }
    }

    /// Moves the dialog to the centre of its owner, or of the screen's work area, and
    /// inside the work area.
    fn centre(&self) {
        let (cx, cy) = self.w.window_size_px();
        let (reference, area) = match self.owner.as_ref().filter(|o| !o.is_minimized()) {
            Some(o) => o.place(),
            None => {
                let area = primary_work_area();
                (area.unwrap_or(EMPTY), area)
            }
        };
        let (rw, rh) = size(&reference);
        if area.is_none() && (rw, rh) == (0, 0) {
            return;
        }
        let (mut x, mut y) = (reference.left + (rw - cx) / 2, reference.top + (rh - cy) / 2);
        if let Some(a) = area {
            x = x.min(a.right - cx).max(a.left);
            y = y.min(a.bottom - cy).max(a.top);
        }
        self.w.move_to(x, y);
    }
}

/// Shows a modal message with an OK button. As [`dialog`], it may be called on any
/// thread.
pub fn message(owner: Option<&WindowHandle>, title: &str, text: &str, icon: DialogIcon, top_most: bool) {
    let spec = DialogSpec {
        title: title.into(),
        text: text.into(),
        icon,
        buttons: vec![DialogButton::new(button_text("ok"), ButtonKind::Primary, IDOK)],
        cancel_result: IDOK,
        top_most,
        ..DialogSpec::default()
    };
    if try_dialog(owner, spec).is_none() {
        message_box(owner, title, text, icon, top_most, false);
    }
}

/// Asks a modal question with Yes and No buttons and returns whether the answer is Yes.
/// Neither is the default button, so Enter answers nothing; Esc and the close box mean
/// No. As [`dialog`], it may be called on any thread.
pub fn ask_yes_no(owner: Option<&WindowHandle>, title: &str, text: &str, icon: DialogIcon, top_most: bool) -> bool {
    let spec = DialogSpec {
        title: title.into(),
        text: text.into(),
        icon,
        buttons: vec![
            DialogButton::new(button_text("no"), ButtonKind::Secondary, IDNO),
            DialogButton::new(button_text("yes"), ButtonKind::Primary, IDYES),
        ],
        cancel_result: IDNO,
        top_most,
        ..DialogSpec::default()
    };
    let answer = try_dialog(owner, spec).unwrap_or_else(|| message_box(owner, title, text, icon, top_most, true));
    answer == IDYES
}
