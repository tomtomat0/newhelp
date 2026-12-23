//! Child controls: labels, buttons, check boxes, list boxes and text boxes.

use super::buttons;
use super::sys::{copy_wide, from_wide, rect, size, system_fn, wide, Gdi, Selected, WindowDc};
use super::system::{message_font, style_font};
use super::window::{window_rect, Callback, Window};
use crate::button::ButtonKind;
use crate::metrics::MAX_LINES;
use crate::surface::StepState;
use crate::theme::TextStyle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DrawTextW, GetTextExtentPoint32W, InvalidateRect, MapWindowPoints, UpdateWindow, DRAW_TEXT_FORMAT, DT_CALCRECT,
    DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, HFONT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::EM_LIMITTEXT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// Static control styles (SystemServices in windows-sys).
const SS_LEFT: u32 = 0x0000;
const SS_NOPREFIX: u32 = 0x0080;
const SS_CENTERIMAGE: u32 = 0x0200;
const SS_EDITCONTROL: u32 = 0x2000;
const SS_ENDELLIPSIS: u32 = 0x4000;
pub(crate) const SS_OWNERDRAW: u32 = 0x000D;

const FIRST_CONTROL: usize = 100;

system_fn! {
    set_window_theme = "uxtheme.dll", c"SetWindowTheme", fn(HWND, *const u16, *const u16) -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Label,
    Button,
    CheckBox,
    ListBox,
    TextBox,
    /// An owner-drawn status pill.
    Pill,
    /// An owner-drawn step marker.
    Marker,
}

/// Which font a control has.
enum FontSpec {
    /// The window's message font.
    Window,
    Style(TextStyle),
    /// `face` ("" for the message font's) at `points`.
    Own {
        face: String,
        points: i32,
        bold: bool,
    },
}

/// A font as made for the current DPI.
enum Font {
    Window,
    /// It belongs to the style cache.
    Shared(HFONT),
    Own(Gdi),
}

/// Text and background colours of a control's own.
pub(crate) struct Colors {
    pub fg: u32,
    pub bg: u32,
    pub brush: Gdi,
}

/// A child control of a [`Window`]. Cloning gives another reference to the same
/// control.
#[derive(Clone)]
pub struct Control(pub(crate) Rc<Inner>);

pub(crate) struct Inner {
    pub w: Window,
    hwnd: HWND,
    id: u16,
    pub kind: Kind,
    multiline: bool,
    /// x, y, width and height in DIPs.
    rect: Cell<(i32, i32, i32, i32)>,
    on_click: Callback<dyn Fn()>,
    on_change: Callback<dyn Fn(bool)>,
    font_spec: RefCell<FontSpec>,
    font: RefCell<Font>,
    pub muted: Cell<bool>,
    pub danger: Cell<bool>,
    pub colors: RefCell<Option<Colors>>,
    /// The pixel width a list box's row heights were measured for.
    pub measured_width: Cell<i32>,

    pub button_kind: Cell<ButtonKind>,
    /// A button shows the shield before its text.
    pub shield: Cell<bool>,
    /// A Choice button's second line.
    pub description: RefCell<String>,
    /// A Choice button's glyph text; "" draws the chevron.
    pub glyph: RefCell<String>,
    /// The mouse is over the button.
    pub hover: Cell<bool>,
    /// The last paint drew the keyboard focus ring (for tests).
    pub drew_focus: Cell<bool>,
    /// How often the control was painted (for tests).
    pub paints: Cell<u32>,

    /// A step marker's state.
    pub mark: Cell<StepState>,
    /// A running step marker's spinner angle in degrees.
    pub angle: Cell<i32>,
}

/// Makers of controls. Places and sizes are in DIPs.
impl Window {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add(
        &self,
        kind: Kind,
        class: &str,
        style: u32,
        ex_style: u32,
        (x, y, cx, cy): (i32, i32, i32, i32),
        text: &str,
        multiline: bool,
    ) -> Control {
        let id = (FIRST_CONTROL + self.0.controls.borrow().len()) as u16;
        // SAFETY: NUL-terminated strings; the ID goes in place of a menu.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | style,
                self.px(x),
                self.px(y),
                self.px(cx),
                self.px(cy),
                self.hwnd(),
                id as usize as HMENU,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        let c = Control(Rc::new(Inner {
            w: self.clone(),
            hwnd,
            id,
            kind,
            multiline,
            rect: Cell::new((x, y, cx, cy)),
            on_click: RefCell::default(),
            on_change: RefCell::default(),
            font_spec: RefCell::new(FontSpec::Window),
            font: RefCell::new(Font::Window),
            muted: Cell::default(),
            danger: Cell::default(),
            colors: RefCell::default(),
            measured_width: Cell::default(),
            button_kind: Cell::default(),
            shield: Cell::default(),
            description: RefCell::default(),
            glyph: RefCell::default(),
            hover: Cell::default(),
            drew_focus: Cell::default(),
            paints: Cell::default(),
            mark: Cell::default(),
            angle: Cell::default(),
        }));
        c.send(WM_SETFONT, self.font() as WPARAM, 0);
        self.0.controls.borrow_mut().push(c.clone());
        c
    }

    /// Adds static text. It wraps at the right edge, and & is shown as it is.
    pub fn label(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let style = SS_LEFT | SS_NOPREFIX | SS_EDITCONTROL;
        self.add(Kind::Label, "STATIC", style, 0, (x, y, cx, cy), text, false)
    }

    /// Adds a push button ([`Control::set_on_click`]). It is not the default button
    /// (Enter does not click it) unless [`Control::set_default`] is called. It is
    /// drawn as a Secondary button ([`Control::set_kind`]), its shape 3 DIPs inside
    /// `cx` x `cy` to leave room for the focus ring.
    pub fn button(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let style = BS_OWNERDRAW as u32 | WS_TABSTOP;
        let c = self.add(Kind::Button, "BUTTON", style, 0, (x, y, cx, cy), text, false);
        c.set_style(TextStyle::Button);
        buttons::subclass(&c);
        c
    }

    /// Adds an unchecked check box ([`Control::set_on_change`]).
    pub fn check_box(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let style = BS_AUTOCHECKBOX as u32 | WS_TABSTOP;
        let c = self.add(Kind::CheckBox, "BUTTON", style, 0, (x, y, cx, cy), text, false);
        c.set_style(TextStyle::Body);
        c
    }

    /// Adds an empty list of lines ([`Control::add_line`]) with a scroll bar when
    /// needed. Its rows are 28 DIPs high, or higher where a long line wraps, with a
    /// divider between them; a leading "HH:MM " is drawn in muted text. The window
    /// draws a rounded border just outside the control's rectangle.
    pub fn list_box(&self, x: i32, y: i32, cx: i32, cy: i32) -> Control {
        let style = (LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWVARIABLE | LBS_HASSTRINGS) as u32 | WS_VSCROLL | WS_TABSTOP;
        let c = self.add(Kind::ListBox, "LISTBOX", style, 0, (x, y, cx, cy), "", false);
        c.set_style(TextStyle::Body);
        c.apply_region();
        c.apply_list_theme();
        c
    }

    /// Adds an empty text box. A multiline one has scroll bars and does not wrap; a
    /// read-only one can be selected and copied from but not changed.
    pub fn text_box(&self, x: i32, y: i32, cx: i32, cy: i32, multiline: bool, read_only: bool) -> Control {
        let mut style = ES_AUTOHSCROLL as u32;
        if multiline {
            style |= WS_HSCROLL;
        }
        self.add_edit((x, y, cx, cy), style, multiline, read_only)
    }

    /// Adds an empty multiline text box that wraps long lines at its right edge
    /// instead of scrolling sideways, so no text is out of view to the right; it has
    /// a vertical scroll bar. A read-only one can be selected and copied from but
    /// not changed.
    pub fn wrap_text_box(&self, x: i32, y: i32, cx: i32, cy: i32, read_only: bool) -> Control {
        self.add_edit((x, y, cx, cy), 0, true, read_only)
    }

    /// Adds a step's marker.
    pub(crate) fn add_marker(&self, place: (i32, i32, i32, i32)) -> Control {
        self.add(Kind::Marker, "STATIC", SS_OWNERDRAW, 0, place, "", false)
    }

    fn add_edit(&self, place: (i32, i32, i32, i32), mut style: u32, multiline: bool, read_only: bool) -> Control {
        style |= WS_TABSTOP;
        if multiline {
            style |= (ES_MULTILINE | ES_AUTOVSCROLL) as u32 | WS_VSCROLL;
        }
        if read_only {
            style |= ES_READONLY as u32;
        } else if multiline {
            style |= ES_WANTRETURN as u32;
        }
        let c = self.add(Kind::TextBox, "EDIT", style, WS_EX_CLIENTEDGE, place, "", multiline);
        c.send(EM_LIMITTEXT, 0, 0); // no 32K limit
        c
    }
}

impl Control {
    pub(crate) fn hwnd(&self) -> HWND {
        self.0.hwnd
    }

    /// The window the control is on.
    pub fn window(&self) -> &Window {
        &self.0.w
    }

    pub(crate) fn send(&self, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: callers pass what the message takes; pointers outlive the call.
        unsafe { SendMessageW(self.hwnd(), m, wp, lp) }
    }

    pub(crate) fn style(&self) -> u32 {
        // SAFETY: no pointers.
        unsafe { GetWindowLongPtrW(self.hwnd(), GWL_STYLE) as u32 }
    }

    fn change_long(&self, index: WINDOW_LONG_PTR_INDEX, change: impl FnOnce(u32) -> u32) {
        // SAFETY: the styles are no pointers.
        unsafe {
            let v = GetWindowLongPtrW(self.hwnd(), index) as u32;
            SetWindowLongPtrW(self.hwnd(), index, change(v) as isize);
        }
    }

    /// Repaints the control without erasing it first (it paints all of itself).
    pub(crate) fn redraw(&self) {
        // SAFETY: null for the whole control.
        unsafe { InvalidateRect(self.hwnd(), std::ptr::null(), 0) };
    }

    /// Paints what waits to be repainted at once.
    pub(crate) fn update_now(&self) {
        // SAFETY: no pointers.
        unsafe { UpdateWindow(self.hwnd()) };
    }

    /// Repaints the control, its background too.
    pub(crate) fn invalidate(&self) {
        // SAFETY: as above.
        unsafe { InvalidateRect(self.hwnd(), std::ptr::null(), 1) };
    }

    /// Repaints the window behind the control: it draws a list's border.
    fn invalidate_window(&self) {
        // SAFETY: as above.
        unsafe { InvalidateRect(self.0.w.hwnd(), std::ptr::null(), 1) };
    }

    // --- callbacks ---

    /// Sets what a click on a button does.
    pub fn set_on_click(&self, f: impl Fn() + 'static) {
        let old = self.0.on_click.replace(Some(Rc::new(f)));
        drop(old); // not while borrowed
    }

    /// Sets what is called with a check box's new state when the user clicks it.
    /// [`Control::set_checked`] does not call it.
    pub fn set_on_change(&self, f: impl Fn(bool) + 'static) {
        let old = self.0.on_change.replace(Some(Rc::new(f)));
        drop(old);
    }

    /// Drops the callbacks; the window is gone.
    pub(crate) fn release(&self) {
        let old = (self.0.on_click.take(), self.0.on_change.take());
        drop(old);
    }

    /// Acts as if the user clicked the control: a button calls its callback, a check
    /// box changes state and calls its. A hidden or disabled control ignores it, as
    /// it would a real click.
    pub fn click(&self) {
        if !self.is_visible() || !self.is_enabled() {
            return;
        }
        if self.0.kind == Kind::CheckBox {
            self.set_checked(!self.is_checked());
        }
        self.clicked();
    }

    /// Handles BN_CLICKED: the user clicked the control, or pressed Enter with it as
    /// the default button. A check box has already changed state.
    pub(crate) fn clicked(&self) {
        if !self.is_visible() || !self.is_enabled() {
            return;
        }
        match self.0.kind {
            Kind::Button => {
                let f = self.0.on_click.borrow().clone();
                if let Some(f) = f {
                    f();
                }
            }
            Kind::CheckBox => {
                let f = self.0.on_change.borrow().clone();
                if let Some(f) = f {
                    f(self.is_checked());
                }
            }
            _ => {}
        }
    }

    // --- text ---

    /// Sets the control's text. In a multiline text box, \n starts a new line.
    pub fn set_text(&self, s: &str) {
        let text = if self.0.multiline { wide(&s.replace("\r\n", "\n").replace('\n', "\r\n")) } else { wide(s) };
        // SAFETY: a NUL-terminated string.
        unsafe { SetWindowTextW(self.hwnd(), text.as_ptr()) };
        if matches!(self.0.kind, Kind::Button | Kind::CheckBox | Kind::Pill) {
            self.redraw();
        }
    }

    /// The control's text, with \n for line breaks.
    pub fn text(&self) -> String {
        // SAFETY: a buffer with its length.
        let text = unsafe {
            let n = GetWindowTextLengthW(self.hwnd());
            let mut buf = vec![0u16; n.max(0) as usize + 1];
            GetWindowTextW(self.hwnd(), buf.as_mut_ptr(), buf.len() as i32);
            from_wide(&buf)
        };
        if self.0.multiline {
            text.replace("\r\n", "\n")
        } else {
            text
        }
    }

    // --- showing, enabling, focus ---

    /// Shows or hides the control. A hidden control that had the keyboard focus
    /// gives it to the window.
    pub fn show(&self, on: bool) {
        if !on {
            self.drop_focus();
        }
        // SAFETY: no pointers.
        unsafe { ShowWindow(self.hwnd(), if on { SW_SHOW } else { SW_HIDE }) };
        if self.0.kind == Kind::ListBox {
            self.invalidate_window();
        }
    }

    /// Whether the control itself is shown (whether or not its window is).
    pub fn is_visible(&self) -> bool {
        self.style() & WS_VISIBLE != 0
    }

    /// Enables or disables the control. A disabled control that had the keyboard
    /// focus gives it to the window.
    pub fn enable(&self, on: bool) {
        if !on {
            self.drop_focus();
        }
        // SAFETY: no pointers.
        unsafe { EnableWindow(self.hwnd(), on.into()) };
    }

    pub fn is_enabled(&self) -> bool {
        // SAFETY: no pointers.
        unsafe { IsWindowEnabled(self.hwnd()) != 0 }
    }

    /// Gives the control the keyboard focus.
    pub fn focus(&self) {
        // SAFETY: no pointers.
        unsafe { SetFocus(self.hwnd()) };
    }

    /// Whether the control has the keyboard focus.
    pub fn has_focus(&self) -> bool {
        // SAFETY: always succeeds.
        unsafe { GetFocus() == self.hwnd() }
    }

    fn drop_focus(&self) {
        if self.has_focus() {
            // SAFETY: no pointers.
            unsafe { SetFocus(self.0.w.hwnd()) };
        }
    }

    // --- check boxes ---

    /// Checks or unchecks a check box without calling its callback.
    pub fn set_checked(&self, on: bool) {
        self.send(BM_SETCHECK, on.into(), 0);
        self.redraw();
    }

    pub fn is_checked(&self) -> bool {
        self.send(BM_GETCHECK, 0, 0) == 1
    }

    // --- buttons ---

    /// Makes a button the default button: Enter clicks it. Any earlier default
    /// button stops being the default. Its look does not change.
    pub fn set_default(&self) {
        self.0.w.0.default_id.set(self.id());
    }

    /// Whether the button is the default button.
    pub fn is_default(&self) -> bool {
        self.0.w.0.default_id.get() == self.id()
    }

    /// Sets how a button is drawn (Secondary by default). It does nothing for other
    /// controls.
    pub fn set_kind(&self, k: ButtonKind) {
        if self.0.kind == Kind::Button {
            self.0.button_kind.set(k);
            self.redraw();
        }
    }

    /// How a button is drawn.
    pub fn kind(&self) -> ButtonKind {
        self.0.button_kind.get()
    }

    /// Shows (on) or hides the system's administrator shield before a button's text.
    pub fn set_shield(&self, on: bool) {
        self.0.shield.set(on);
        self.redraw();
    }

    /// Whether the button shows the administrator shield.
    pub fn has_shield(&self) -> bool {
        self.0.shield.get()
    }

    /// Sets a Choice button's muted second line. The control's text (and so the name
    /// screen readers announce) stays the title.
    pub fn set_description(&self, s: &str) {
        self.0.description.replace(s.into());
        self.redraw();
    }

    /// Sets the text a Choice button draws, centred in its glyph square, in place of
    /// the default chevron ("" brings the chevron back). It does nothing for other
    /// controls.
    pub fn set_glyph(&self, text: &str) {
        if self.0.kind == Kind::Button {
            self.0.glyph.replace(text.into());
            self.redraw();
        }
    }

    /// The text set with [`Control::set_glyph`].
    pub fn glyph(&self) -> String {
        self.0.glyph.borrow().clone()
    }

    // --- list boxes ---

    /// Appends `line` to a list box, drops the oldest lines beyond 500 and scrolls to
    /// the end.
    pub fn add_line(&self, line: &str) {
        self.send(LB_ADDSTRING, 0, wide(line).as_ptr() as LPARAM);
        let mut n = self.line_count();
        while n > MAX_LINES {
            self.send(LB_DELETESTRING, 0, 0);
            n -= 1;
        }
        let last = n.saturating_sub(1);
        self.send(LB_SETITEMHEIGHT, last, self.row_height_px(line) as LPARAM);
        self.send(LB_SETTOPINDEX, last, 0);
    }

    pub(crate) fn line_count(&self) -> usize {
        self.send(LB_GETCOUNT, 0, 0).max(0) as usize
    }

    /// A list box's lines.
    pub fn lines(&self) -> Vec<String> {
        (0..self.line_count()).map(|i| self.line(i)).collect()
    }

    /// Line `i` of a list box, "" if there is none.
    pub(crate) fn line(&self, i: usize) -> String {
        let Ok(n) = usize::try_from(self.send(LB_GETTEXTLEN, i, 0)) else { return String::new() };
        let mut buf = vec![0u16; n + 1];
        self.send(LB_GETTEXT, i, buf.as_mut_ptr() as LPARAM);
        from_wide(&buf)
    }

    /// The index of a list box's selected line.
    pub fn selected(&self) -> Option<usize> {
        usize::try_from(self.send(LB_GETCURSEL, 0, 0) as i32).ok() // LB_ERR (-1) for none
    }

    /// Selects a line of a list box, or none.
    pub fn select(&self, line: Option<usize>) {
        self.send(LB_SETCURSEL, line.unwrap_or(usize::MAX), 0);
    }

    // --- fonts and colours ---

    /// Gives the control the font of `s` from the type scale.
    pub fn set_style(&self, s: TextStyle) {
        self.set_font_spec(FontSpec::Style(s));
    }

    /// Gives the control its own font: the message font's face at `points` (0 for
    /// the window's font), bold or not.
    pub fn set_font(&self, points: i32, bold: bool) {
        self.set_font_spec(match points {
            ..=0 => FontSpec::Window,
            _ => FontSpec::Own { face: String::new(), points, bold },
        });
    }

    /// Gives the control its own font: `face` (for example "Consolas") at `points`
    /// (at least 1), bold or not. If Windows has no such face, it picks a similar
    /// one.
    pub fn set_font_face(&self, face: &str, points: i32, bold: bool) {
        self.set_font_spec(FontSpec::Own { face: face.into(), points: points.max(1), bold });
    }

    fn set_font_spec(&self, spec: FontSpec) {
        self.0.font_spec.replace(spec);
        self.apply_font();
    }

    pub(crate) fn font(&self) -> HFONT {
        match &*self.0.font.borrow() {
            Font::Window => self.0.w.font(),
            Font::Shared(f) => *f,
            Font::Own(f) => f.0,
        }
    }

    /// Sets the control's font for the window's current DPI.
    fn apply_font(&self) {
        let dpi = self.0.w.0.dpi.get();
        let font = match &*self.0.font_spec.borrow() {
            FontSpec::Window => Font::Window,
            FontSpec::Style(s) => Font::Shared(style_font(*s, dpi)),
            FontSpec::Own { face, points, bold } => {
                let mut lf = message_font(dpi);
                lf.lfHeight = -((points * dpi as i32 + 36) / 72);
                lf.lfWeight = if *bold { 700 } else { 400 };
                if !face.is_empty() {
                    copy_wide(&mut lf.lfFaceName, face);
                    lf.lfPitchAndFamily = 0; // let the face decide
                }
                Font::Own(Gdi::font(&lf))
            }
        };
        let old = self.0.font.replace(font);
        self.send(WM_SETFONT, self.font() as WPARAM, 1);
        drop(old); // the control does not use it any more
        if self.0.kind == Kind::ListBox {
            self.remeasure();
        }
    }

    /// Draws a label's text in the palette's muted colour. [`Control::set_colors`]
    /// takes precedence.
    pub fn set_muted(&self, on: bool) {
        self.0.muted.set(on);
        self.invalidate();
    }

    /// Draws a label's text in the palette's danger colour, also if it is muted.
    /// [`Control::set_colors`] takes precedence.
    pub fn set_danger(&self, on: bool) {
        self.0.danger.set(on);
        self.invalidate();
    }

    pub fn is_danger(&self) -> bool {
        self.0.danger.get()
    }

    /// Gives a label (or check box, or read-only text box) its own text and
    /// background colours, as `0x00BBGGRR`. Buttons ignore it: they are drawn in the
    /// palette.
    pub fn set_colors(&self, fg: u32, bg: u32) {
        self.0.colors.replace(Some(Colors { fg, bg, brush: Gdi::brush(bg) }));
        self.invalidate();
    }

    /// Keeps a label's text on one line, centred vertically and ending in "…" if it
    /// is too long (on), or lets it wrap again (off).
    pub fn set_single_line(&self, on: bool) {
        self.change_long(GWL_STYLE, |s| {
            let s = s & !(SS_EDITCONTROL | SS_CENTERIMAGE | SS_ENDELLIPSIS);
            s | if on { SS_CENTERIMAGE | SS_ENDELLIPSIS } else { SS_EDITCONTROL }
        });
        self.invalidate();
    }

    /// Takes the sunken 3-D edge off a text box that sits on a card, which draws the
    /// border, and gives its scroll bars the dark look in a dark palette (as at the
    /// time of the call). `no_h_scroll` also takes off its horizontal scroll bar (for
    /// a box whose lines are wrapped to fit).
    pub fn flatten(&self, no_h_scroll: bool) {
        self.change_long(GWL_EXSTYLE, |s| s & !WS_EX_CLIENTEDGE);
        if no_h_scroll {
            self.change_long(GWL_STYLE, |s| s & !WS_HSCROLL);
        }
        let flags = SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: no pointers.
        unsafe { SetWindowPos(self.hwnd(), std::ptr::null_mut(), 0, 0, 0, 0, flags) };
        self.apply_scroll_bar_theme();
    }

    /// Gives a list box's scroll bars the dark look in a dark palette (a failure
    /// leaves the standard ones).
    pub(crate) fn apply_list_theme(&self) {
        if self.0.kind == Kind::ListBox {
            self.apply_scroll_bar_theme();
        }
    }

    fn apply_scroll_bar_theme(&self) {
        if let Some(set) = set_window_theme() {
            let name = if self.0.w.palette().dark { "DarkMode_Explorer" } else { "Explorer" };
            // SAFETY: a NUL-terminated name.
            unsafe { set(self.hwnd(), wide(name).as_ptr(), std::ptr::null()) };
        }
    }

    // --- size and place ---

    /// The control's place and size in DIPs: x, y, width, height.
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        self.0.rect.get()
    }

    /// The control's ID. Controls get rising IDs in the order they are made, which is
    /// also their Tab order.
    pub fn id(&self) -> u16 {
        self.0.id
    }

    /// Moves the control to `x`, `y` and resizes it to `cx` x `cy` (DIPs).
    pub fn move_to(&self, x: i32, y: i32, cx: i32, cy: i32) {
        self.0.rect.set((x, y, cx, cy));
        self.place();
        if self.0.kind == Kind::ListBox {
            self.apply_region();
            self.remeasure();
            self.invalidate_window();
        }
    }

    fn place(&self) {
        let ((x, y, cx, cy), w) = (self.rect(), &self.0.w);
        // SAFETY: no pointers.
        unsafe { MoveWindow(self.hwnd(), w.px(x), w.px(y), w.px(cx), w.px(cy), 1) };
    }

    /// Moves and sizes the control for the window's current DPI and gives it a font
    /// for it.
    pub(crate) fn layout(&self) {
        self.place();
        if self.0.kind == Kind::ListBox {
            self.apply_region();
            self.0.measured_width.set(0);
        }
        self.apply_font();
    }

    /// The control's place in its window's client area and its size, in pixels.
    pub(crate) fn rect_px(&self) -> (i32, i32, i32, i32) {
        let mut r = window_rect(self.hwnd());
        // SAFETY: a RECT is two points.
        unsafe { MapWindowPoints(std::ptr::null_mut(), self.0.w.hwnd(), (&raw mut r).cast(), 2) };
        let (cx, cy) = size(&r);
        (r.left, r.top, cx, cy)
    }

    /// Pixels in DIPs, rounded up.
    fn dips_up(&self, px: i32) -> i32 {
        let dpi = self.0.w.0.dpi.get() as i32;
        (px * 96 + dpi - 1) / dpi
    }

    /// The width in DIPs of `s` on one line in the control's font, rounded up.
    pub fn text_width(&self, s: &str) -> i32 {
        self.dips_up(self.text_width_px(s))
    }

    pub(crate) fn text_width_px(&self, s: &str) -> i32 {
        let Some(dc) = WindowDc::get(self.hwnd()) else { return 0 };
        let _font = Selected::new(dc.dc, self.font());
        let text = wide(s);
        let mut size = SIZE { cx: 0, cy: 0 };
        // SAFETY: a string with its length (without the NUL).
        unsafe { GetTextExtentPoint32W(dc.dc, text.as_ptr(), text.len() as i32 - 1, &mut size) };
        size.cx
    }

    /// The height in DIPs the control's text needs when it wraps at the control's
    /// width, as a label draws it.
    pub fn text_height(&self) -> i32 {
        let width = self.0.w.px(self.rect().2);
        self.dips_up(self.text_height_px(&self.text(), width, DT_EDITCONTROL))
    }

    /// The height in pixels of `s` (at least one line) wrapped at `width` pixels in
    /// the control's font.
    pub(crate) fn text_height_px(&self, s: &str, width: i32, flags: DRAW_TEXT_FORMAT) -> i32 {
        let Some(dc) = WindowDc::get(self.hwnd()) else { return 0 };
        let _font = Selected::new(dc.dc, self.font());
        let mut r = rect(0, 0, width, 0);
        let text = wide(if s.is_empty() { " " } else { s });
        // SAFETY: a NUL-terminated string and a valid rectangle.
        unsafe { DrawTextW(dc.dc, text.as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | flags) };
        r.bottom - r.top
    }
}
