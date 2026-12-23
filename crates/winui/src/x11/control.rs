//! Controls: labels, buttons, check boxes, list boxes and text boxes.

use super::raster::{rect, Rect};
use super::text::{self, family_of, style_font, Family, Font, Wrap};
use super::textbox::{ListState, TextState};
use super::window::{Callback, Window};
use crate::button::ButtonKind;
use crate::surface::StepState;
use crate::theme::TextStyle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const FIRST_CONTROL: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Label,
    Button,
    CheckBox,
    ListBox,
    TextBox,
    /// A status pill.
    Pill,
    /// A step marker.
    Marker,
}

/// Which font a control has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontSpec {
    /// The window's font.
    Window,
    Style(TextStyle),
    Own {
        family: Family,
        points: i32,
        bold: bool,
    },
}

/// A child control of a [`Window`]. Cloning gives another reference to the same
/// control.
#[derive(Clone)]
pub struct Control(pub(crate) Rc<Inner>);

pub(crate) struct Inner {
    pub w: Window,
    id: u16,
    pub kind: Kind,
    /// x, y, width and height in DIPs.
    rect: Cell<(i32, i32, i32, i32)>,
    visible: Cell<bool>,
    enabled: Cell<bool>,
    /// The text of any control but a text box, which keeps its own.
    text: RefCell<String>,
    on_click: Callback<dyn Fn()>,
    on_change: Callback<dyn Fn(bool)>,
    font_spec: Cell<FontSpec>,
    pub muted: Cell<bool>,
    pub danger: Cell<bool>,
    /// Text and background colours of its own.
    pub colors: Cell<Option<(u32, u32)>>,
    /// A label keeps its text on one line.
    pub single_line: Cell<bool>,
    checked: Cell<bool>,
    /// The Space bar clicks it only when the user has stopped typing.
    pub careful: Cell<bool>,

    pub button_kind: Cell<ButtonKind>,
    /// A button shows the shield before its text.
    pub shield: Cell<bool>,
    /// A Choice button's second line.
    pub description: RefCell<String>,
    /// A Choice button's glyph text; "" draws the chevron.
    pub glyph: RefCell<String>,
    /// A button shows the program's icon before its text.
    pub app_icon: Cell<bool>,
    /// The last paint drew the keyboard focus ring (for tests).
    pub drew_focus: Cell<bool>,
    /// How often the control was painted (for tests).
    pub paints: Cell<u32>,

    pub list: ListState,
    pub edit: TextState,

    /// A step marker's state.
    pub mark: Cell<StepState>,
    /// A running step marker's spinner angle in degrees.
    pub angle: Cell<i32>,
}

/// Makers of controls. Places and sizes are in DIPs.
impl Window {
    pub(crate) fn add(&self, kind: Kind, place: (i32, i32, i32, i32), text: &str, edit: TextState) -> Control {
        let id = (FIRST_CONTROL + self.0.controls.borrow().len()) as u16;
        let c = Control(Rc::new(Inner {
            w: self.clone(),
            id,
            kind,
            rect: Cell::new(place),
            visible: Cell::new(true),
            enabled: Cell::new(true),
            text: RefCell::new(text.replace('\0', "")),
            on_click: RefCell::default(),
            on_change: RefCell::default(),
            font_spec: Cell::new(FontSpec::Window),
            muted: Cell::default(),
            danger: Cell::default(),
            colors: Cell::default(),
            single_line: Cell::default(),
            checked: Cell::default(),
            careful: Cell::default(),
            button_kind: Cell::default(),
            shield: Cell::default(),
            description: RefCell::default(),
            glyph: RefCell::default(),
            app_icon: Cell::default(),
            drew_focus: Cell::default(),
            paints: Cell::default(),
            list: ListState::default(),
            edit,
            mark: Cell::default(),
            angle: Cell::default(),
        }));
        // A destroyed window keeps nothing that refers back to it.
        if !self.is_destroyed() {
            self.0.controls.borrow_mut().push(c.clone());
        }
        c.redraw();
        c
    }

    fn add_plain(&self, kind: Kind, place: (i32, i32, i32, i32), text: &str) -> Control {
        self.add(kind, place, text, TextState::default())
    }

    /// Adds static text. It wraps at the right edge, and & is shown as it is.
    pub fn label(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        self.add_plain(Kind::Label, (x, y, cx, cy), text)
    }

    /// Adds a push button ([`Control::set_on_click`]). It is not the default button
    /// (Enter does not click it) unless [`Control::set_default`] is called. It is
    /// drawn as a Secondary button ([`Control::set_kind`]), its shape 3 DIPs inside
    /// `cx` x `cy` to leave room for the focus ring.
    pub fn button(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let c = self.add_plain(Kind::Button, (x, y, cx, cy), text);
        c.set_style(TextStyle::Button);
        c
    }

    /// Adds an unchecked check box ([`Control::set_on_change`]).
    pub fn check_box(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let c = self.add_plain(Kind::CheckBox, (x, y, cx, cy), text);
        c.set_style(TextStyle::Body);
        c
    }

    /// Adds an empty list of lines ([`Control::add_line`]) with a scroll bar when
    /// needed. Its rows are 28 DIPs high, or higher where a long line wraps, with a
    /// divider between them; a leading "HH:MM " is drawn in muted text. The window
    /// draws a rounded border just outside the control's rectangle.
    pub fn list_box(&self, x: i32, y: i32, cx: i32, cy: i32) -> Control {
        let c = self.add_plain(Kind::ListBox, (x, y, cx, cy), "");
        c.set_style(TextStyle::Body);
        c
    }

    /// Adds an empty text box. A multiline one has scroll bars and does not wrap; a
    /// read-only one can be selected and copied from but not changed.
    pub fn text_box(&self, x: i32, y: i32, cx: i32, cy: i32, multiline: bool, read_only: bool) -> Control {
        self.add(Kind::TextBox, (x, y, cx, cy), "", TextState::new(multiline, false, read_only))
    }

    /// Adds an empty multiline text box that wraps long lines at its right edge
    /// instead of scrolling sideways, so no text is out of view to the right; it has
    /// a vertical scroll bar. A read-only one can be selected and copied from but
    /// not changed.
    pub fn wrap_text_box(&self, x: i32, y: i32, cx: i32, cy: i32, read_only: bool) -> Control {
        self.add(Kind::TextBox, (x, y, cx, cy), "", TextState::new(true, true, read_only))
    }

    /// Adds a status pill: a fully rounded shape in the success colours with a dot
    /// and the text, which [`Control::set_text`] changes.
    pub fn pill(&self, x: i32, y: i32, cx: i32, cy: i32, text: &str) -> Control {
        let c = self.add_plain(Kind::Pill, (x, y, cx, cy), text);
        c.set_style(TextStyle::Pill);
        c
    }

    /// Adds a step's marker.
    pub(crate) fn add_marker(&self, place: (i32, i32, i32, i32)) -> Control {
        self.add_plain(Kind::Marker, place, "")
    }
}

impl Control {
    /// The window the control is on.
    pub fn window(&self) -> &Window {
        &self.0.w
    }

    /// Has the control drawn again, with the border a list has around it.
    pub(crate) fn redraw(&self) {
        let border = self.0.w.border();
        self.0.w.invalidate(&self.area().inset(-border));
    }

    /// Paints what waits to be repainted at once.
    pub(crate) fn update_now(&self) {
        self.0.w.paint_dirty();
        // A failure shows in the loop as a lost connection.
        let _ = x11rb::connection::Connection::flush(&self.0.w.0.display.conn);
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

    /// Calls the callback of a click. A check box has already changed state.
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
        let s = s.replace('\0', "");
        if self.0.kind == Kind::TextBox {
            return self.set_edit_text(s);
        }
        if *self.0.text.borrow() != s {
            self.0.text.replace(s);
            self.redraw();
        }
    }

    /// The control's text, with \n for line breaks.
    pub fn text(&self) -> String {
        match self.0.kind {
            Kind::TextBox => self.0.edit.text(),
            _ => self.0.text.borrow().clone(),
        }
    }

    /// A button's or check box's text as it is shown: an & marks an access key on
    /// Windows and is left out, && is one &.
    pub(crate) fn caption(&self) -> String {
        let text = self.0.text.borrow();
        let mut chars = text.chars();
        std::iter::from_fn(|| match chars.next() {
            Some('&') => chars.next(),
            c => c,
        })
        .collect()
    }

    // --- showing, enabling, focus ---

    /// Shows or hides the control. A hidden control that had the keyboard focus
    /// gives it to the window.
    pub fn show(&self, on: bool) {
        if !on {
            self.drop_input();
        }
        if self.0.visible.replace(on) != on {
            self.redraw();
        }
    }

    /// Whether the control itself is shown (whether or not its window is).
    pub fn is_visible(&self) -> bool {
        self.0.visible.get() && !self.0.w.is_destroyed()
    }

    /// Enables or disables the control. A disabled control that had the keyboard
    /// focus gives it to the window.
    pub fn enable(&self, on: bool) {
        if !on {
            self.drop_input();
        }
        if self.0.enabled.replace(on) != on {
            self.redraw();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.0.enabled.get()
    }

    /// Whether the user can move the focus to the control now.
    pub(crate) fn takes_focus(&self) -> bool {
        let stop = matches!(self.0.kind, Kind::Button | Kind::CheckBox | Kind::ListBox | Kind::TextBox);
        stop && self.is_visible() && self.is_enabled()
    }

    /// Gives the control the keyboard focus.
    pub fn focus(&self) {
        if self.takes_focus() {
            self.0.w.set_focus(Some(self));
        }
    }

    /// Whether the control has the keyboard focus.
    pub fn has_focus(&self) -> bool {
        self.0.w.focus_id() == Some(self.0.id)
    }

    /// Gives up the keyboard focus, and the click whose mouse button is still down: it
    /// was not meant for what the control stands for later.
    fn drop_input(&self) {
        self.0.w.forget_press(Some(self.id()));
        if self.has_focus() {
            self.0.w.set_focus(None);
        }
    }

    /// Has the Space bar click the button only after a moment without other keys, so
    /// that a text typed for another program doesn't.
    pub(crate) fn set_careful(&self, on: bool) {
        self.0.careful.set(on);
    }

    // --- check boxes ---

    /// Checks or unchecks a check box without calling its callback.
    pub fn set_checked(&self, on: bool) {
        self.0.checked.set(on);
        self.redraw();
    }

    pub fn is_checked(&self) -> bool {
        self.0.checked.get()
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

    /// Shows (on) or hides a shield before a button's text: it needs an
    /// administrator's rights.
    pub fn set_shield(&self, on: bool) {
        self.0.shield.set(on);
        self.redraw();
    }

    /// Whether the button shows the administrator shield.
    pub fn has_shield(&self) -> bool {
        self.0.shield.get()
    }

    /// Sets a Choice button's muted second line. The control's text stays the title.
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

    // --- fonts and colours ---

    /// Gives the control the font of `s` from the type scale.
    pub fn set_style(&self, s: TextStyle) {
        self.set_font_spec(FontSpec::Style(s));
    }

    /// Gives the control its own font: the window font's face at `points` (0 for
    /// the window's font), bold or not.
    pub fn set_font(&self, points: i32, bold: bool) {
        self.set_font_spec(match points {
            ..=0 => FontSpec::Window,
            _ => FontSpec::Own { family: Family::Sans, points, bold },
        });
    }

    /// Gives the control its own font at `points` (at least 1), bold or not. The
    /// desktop's font of the same kind stands in for `face`: a monospaced one for
    /// "Consolas", for example.
    pub fn set_font_face(&self, face: &str, points: i32, bold: bool) {
        self.set_font_spec(FontSpec::Own { family: family_of(face), points: points.max(1), bold });
    }

    fn set_font_spec(&self, spec: FontSpec) {
        self.0.font_spec.set(spec);
        self.layout_changed();
        self.redraw();
    }

    /// The control's font for the window's current DPI.
    pub(crate) fn font(&self) -> &'static Font {
        let dpi = self.0.w.0.dpi.get();
        let font = match self.0.font_spec.get() {
            FontSpec::Window => None,
            FontSpec::Style(s) => style_font(s, dpi),
            FontSpec::Own { family, points, bold } => {
                text::font(family, if bold { 700 } else { 400 }, (points * dpi as i32 + 36) / 72)
            }
        };
        font.unwrap_or_else(|| self.0.w.font())
    }

    /// Draws a label's text in the palette's muted colour. [`Control::set_colors`]
    /// takes precedence.
    pub fn set_muted(&self, on: bool) {
        self.0.muted.set(on);
        self.redraw();
    }

    /// Draws a label's text in the palette's danger colour, also if it is muted.
    /// [`Control::set_colors`] takes precedence.
    pub fn set_danger(&self, on: bool) {
        self.0.danger.set(on);
        self.redraw();
    }

    pub fn is_danger(&self) -> bool {
        self.0.danger.get()
    }

    /// Gives a label (or check box, or read-only text box) its own text and
    /// background colours, as `0x00BBGGRR`. Buttons ignore it: they are drawn in the
    /// palette.
    pub fn set_colors(&self, fg: u32, bg: u32) {
        self.0.colors.set(Some((fg, bg)));
        self.redraw();
    }

    /// Keeps a label's text on one line, centred vertically and ending in "…" if it
    /// is too long (on), or lets it wrap again (off).
    pub fn set_single_line(&self, on: bool) {
        self.0.single_line.set(on);
        self.redraw();
    }

    /// Takes the edge off a text box that sits on a card, which draws the border.
    /// `no_h_scroll` also takes off its horizontal scroll bar (for a box whose lines
    /// are wrapped to fit).
    pub fn flatten(&self, no_h_scroll: bool) {
        self.0.edit.flatten(no_h_scroll);
        self.layout_changed();
        self.redraw();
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
        if self.rect() == (x, y, cx, cy) {
            return;
        }
        self.redraw(); // where it was
        self.0.rect.set((x, y, cx, cy));
        self.layout_changed();
        self.redraw();
    }

    /// The control's place in its window's client area in pixels.
    pub(crate) fn area(&self) -> Rect {
        let ((x, y, cx, cy), w) = (self.rect(), &self.0.w);
        let (left, top) = (w.px(x), w.px(y));
        rect(left, top, left + w.px(cx), top + w.px(cy))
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
        self.font().width(s).ceil() as i32
    }

    /// The height in DIPs the control's text needs when it wraps at the control's
    /// width, as a label draws it.
    pub fn text_height(&self) -> i32 {
        let width = self.0.w.px(self.rect().2);
        self.dips_up(self.font().height(&self.text(), width, Wrap::Words))
    }
}
