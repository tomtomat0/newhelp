//! Owner-drawn buttons (BS_OWNERDRAW, painted on WM_DRAWITEM) and custom-drawn
//! check boxes (BS_AUTOCHECKBOX, painted on NM_CUSTOMDRAW). Both stay real
//! BUTTON controls, so their roles, names, Tab order, Space and the check state
//! stay native.

use super::control::{Control, Kind};
use super::draw::{buffered, draw_text, fill_round_rect, fill_solid, pt, stroke_lines, stroke_round_rect};
use super::sys::{rect, size_of, system_fn};
use super::system::{shield_icon, style_font};
use super::window::Window;
use crate::button::{button_colors, check_colors, ButtonKind, ButtonState};
use crate::theme::{Palette, TextStyle};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_END_ELLIPSIS, DT_HIDEPREFIX, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HDC,
};
use windows_sys::Win32::UI::Controls::{
    CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_DODEFAULT, CDRF_SKIPDEFAULT,
    DRAWITEMSTRUCT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW, ODS_DISABLED, ODS_FOCUS, ODS_NOACCEL, ODS_NOFOCUSRECT,
    ODS_SELECTED, ODT_BUTTON, ODT_LISTBOX, ODT_STATIC, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

type SubclassProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM, usize, usize) -> LRESULT;

system_fn! {
    set_window_subclass = "comctl32.dll", c"SetWindowSubclass", fn(HWND, SubclassProc, usize, usize) -> i32;
    remove_window_subclass = "comctl32.dll", c"RemoveWindowSubclass", fn(HWND, SubclassProc, usize) -> i32;
    def_subclass_proc = "comctl32.dll", c"DefSubclassProc", fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
}

// Layout of the drawn controls, in DIPs.
/// The shape sits this far inside the control: 2 ring + 1 gap.
const RING_INSET: i32 = 3;
pub(crate) const RING_WIDTH: i32 = 2;
const BUTTON_RADIUS: i32 = 6;
const CHOICE_RADIUS: i32 = 8;
const CHECK_SIZE: i32 = 16;
const CHECK_RADIUS: i32 = 4;
/// Between the box and the label.
const CHECK_GAP: i32 = 8;
const GLYPH_SIZE: i32 = 32;
const CHOICE_PAD: i32 = 16;
const CHOICE_GAP: i32 = 14;
const SHIELD_GAP: i32 = 6;
/// Between a button's border and its text.
const LABEL_PAD: i32 = 8;

pub(crate) const UISF_HIDEFOCUS: isize = 0x1;
const UISF_HIDEACCEL: isize = 0x2;

thread_local! {
    /// This thread's buttons, for the subclass procedure.
    static BUTTONS: RefCell<HashMap<isize, Control>> = RefCell::default();
}

/// Tracks the mouse over the button, keeps it owner-drawn and answers the dialog
/// manager's questions about it.
pub(crate) fn subclass(c: &Control) {
    if let Some(set) = set_window_subclass() {
        BUTTONS.with(|m| m.borrow_mut().insert(c.hwnd() as isize, c.clone()));
        // SAFETY: a procedure of the right signature that lives forever.
        unsafe { set(c.hwnd(), subclass_proc, 1, 0) };
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    m: u32,
    mut wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    let Some(next) = def_subclass_proc() else { return 0 }; // never: it is what installed this
    let c = BUTTONS.try_with(|b| b.borrow().get(&(hwnd as isize)).cloned()).ok().flatten();
    // SAFETY: (whole function) the messages go on as they came; valid structures.
    unsafe {
        let Some(c) = c else { return next(hwnd, m, wp, lp) };
        match m {
            WM_MOUSEMOVE if !c.0.hover.get() => {
                c.0.hover.set(true);
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>(),
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
                c.redraw();
            }
            WM_MOUSELEAVE if c.0.hover.get() => {
                c.0.hover.set(false);
                c.redraw();
            }
            WM_GETDLGCODE => {
                // Answer as a push button does in a dialog: the focused button acts
                // as the default, so Enter clicks the button showing the focus ring,
                // not the DM_GETDEFID one. With no default button at all, Enter
                // clicks nothing (consent questions have none).
                let code = next(hwnd, m, wp, lp) & !((DLGC_DEFPUSHBUTTON | DLGC_UNDEFPUSHBUTTON) as isize);
                let default = GetFocus() == hwnd && c.window().has_default();
                return code | if default { DLGC_DEFPUSHBUTTON } else { DLGC_UNDEFPUSHBUTTON } as isize;
            }
            // The dialog manager may try to make the button a (non-)default push
            // button; it must stay owner-drawn.
            BM_SETSTYLE => wp = wp & !0xF | BS_OWNERDRAW as usize,
            WM_UPDATEUISTATE => {
                let r = next(hwnd, m, wp, lp);
                c.redraw();
                return r;
            }
            WM_NCDESTROY => {
                if let Some(remove) = remove_window_subclass() {
                    remove(hwnd, subclass_proc, 1);
                }
                let removed = BUTTONS.with(|b| b.borrow_mut().remove(&(hwnd as isize)));
                drop(removed);
            }
            _ => {}
        }
        next(hwnd, m, wp, lp)
    }
}

/// `r` shrunk by `d` pixels on every side.
pub(crate) fn inset(r: &RECT, d: i32) -> RECT {
    rect(r.left + d, r.top + d, r.right - d, r.bottom - d)
}

impl Window {
    /// Answers WM_DRAWITEM for the owner-drawn controls.
    pub(crate) fn draw_item(&self, d: &DRAWITEMSTRUCT) -> bool {
        let Some(c) = self.control(d.CtlID as u16, d.hwndItem) else { return false };
        match (d.CtlType, c.0.kind) {
            (ODT_BUTTON, Kind::Button) => c.paint_button(d),
            (ODT_LISTBOX, Kind::ListBox) => c.paint_list_item(d),
            (ODT_STATIC, Kind::Pill) => c.paint_pill(d.hDC, &d.rcItem),
            (ODT_STATIC, Kind::Marker) => c.paint_marker(d.hDC, &d.rcItem),
            _ => return false,
        }
        true
    }

    /// Answers WM_NOTIFY NM_CUSTOMDRAW for a check box.
    ///
    /// # Safety
    /// `hdr` must be the message's parameter.
    pub(crate) unsafe fn custom_draw(&self, hdr: *const NMHDR) -> Option<LRESULT> {
        // SAFETY: every WM_NOTIFY has an NMHDR.
        let h = unsafe { &*hdr };
        if h.code != NM_CUSTOMDRAW {
            return None;
        }
        let c = self.control(h.idFrom as u16, h.hwndFrom).filter(|c| c.0.kind == Kind::CheckBox)?;
        // SAFETY: NM_CUSTOMDRAW of a button has an NMCUSTOMDRAW.
        let d = unsafe { &*hdr.cast::<NMCUSTOMDRAW>() };
        if d.dwDrawStage != CDDS_PREPAINT {
            return Some(CDRF_DODEFAULT as LRESULT);
        }
        c.paint_check(d);
        Some(CDRF_SKIPDEFAULT as LRESULT)
    }
}

impl Control {
    /// The colour behind a control: the colour of the card it lies in, else the
    /// window background.
    pub(crate) fn back_color(&self, p: &Palette) -> u32 {
        self.window().card_color_at(self.rect(), p).unwrap_or(p.background)
    }

    fn painted(&self, focus: bool) {
        self.0.drew_focus.set(focus);
        self.0.paints.set(self.0.paints.get() + 1);
    }

    fn paint_button(&self, d: &DRAWITEMSTRUCT) {
        let w = self.window();
        let p = w.palette();
        let on = |flag: u32| d.itemState & flag != 0;
        let st = ButtonState {
            disabled: on(ODS_DISABLED),
            pressed: on(ODS_SELECTED),
            hover: self.0.hover.get(),
            focus: on(ODS_FOCUS) && !on(ODS_NOFOCUSRECT),
        };
        self.painted(st.focus);
        let kind = self.kind();
        let colors = button_colors(&p, kind, st);
        let prefix = if on(ODS_NOACCEL) { DT_HIDEPREFIX } else { 0 };
        buffered(d.hDC, &d.rcItem, |dc, full| {
            fill_solid(dc, &full, self.back_color(&p));
            let radius = w.px(if kind == ButtonKind::Choice { CHOICE_RADIUS } else { BUTTON_RADIUS });
            let ring = w.px(RING_INSET);
            let shape = inset(&full, ring);
            fill_round_rect(dc, &shape, radius, colors.fill);
            stroke_round_rect(dc, &shape, radius, w.border(), colors.border);
            if st.focus {
                stroke_round_rect(dc, &full, radius + ring, w.px(RING_WIDTH), p.accent);
            }
            if kind == ButtonKind::Choice {
                self.paint_choice(dc, &inset(&shape, w.border()), &p, st, colors.text, prefix);
            } else {
                // Pad once from the control's edge (ring room, border and 8 DIPs of
                // space), so text_width + 24 DIPs always fits whatever the rounding.
                self.paint_label(dc, inset(&full, w.px(RING_INSET + 1 + LABEL_PAD)), colors.text, prefix);
            }
        });
    }

    /// Draws a push button's text (and shield) centred in `r`.
    fn paint_label(&self, dc: HDC, r: RECT, color: u32, prefix: DRAW_TEXT_FORMAT) {
        let w = self.window();
        let (font, text) = (self.font(), self.text());
        let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | prefix;
        if !self.has_shield() {
            draw_text(dc, &text, font, color, r, flags | DT_CENTER);
            return;
        }
        let (icon, icon_size) = shield_icon(w.0.dpi.get());
        let gap = w.px(SHIELD_GAP);
        let m = draw_text(dc, &text, font, color, r, DT_SINGLELINE | DT_CALCRECT | prefix);
        let total = (icon_size + gap + m.right - m.left).min(r.right - r.left);
        let x = r.left + (r.right - r.left - total) / 2;
        if !icon.is_null() {
            let y = r.top + (r.bottom - r.top - icon_size) / 2;
            // SAFETY: a shared icon.
            unsafe { DrawIconEx(dc, x, y, icon, icon_size, icon_size, 0, null_mut(), DI_NORMAL) };
        }
        draw_text(dc, &text, font, color, rect(x + icon_size + gap, r.top, r.right, r.bottom), flags);
    }

    /// Draws a Choice: a glyph square, then the title over the muted description,
    /// left-aligned and centred vertically as a block.
    fn paint_choice(&self, dc: HDC, r: &RECT, p: &Palette, st: ButtonState, color: u32, prefix: DRAW_TEXT_FORMAT) {
        let w = self.window();
        let (pad, gs) = (w.px(CHOICE_PAD), w.px(GLYPH_SIZE));
        let (gx, gy) = (r.left + pad, r.top + (r.bottom - r.top - gs) / 2);
        let square = rect(gx, gy, gx + gs, gy + gs);
        let (fill, mark) = if st.disabled {
            (p.background, p.disabled_text)
        } else if p.high_contrast {
            (p.surface, p.text)
        } else if st.hover || st.pressed {
            (p.background, p.accent) // the choice itself is in the accent surface now
        } else {
            (p.accent_surface, p.accent)
        };
        fill_round_rect(dc, &square, w.px(CHOICE_RADIUS), fill);
        if p.high_contrast {
            stroke_round_rect(dc, &square, w.px(CHOICE_RADIUS), w.border(), mark);
        }
        let glyph = self.0.glyph.borrow().clone();
        if glyph.is_empty() {
            // A chevron pointing right.
            let k = w.0.dpi.get() as f32 / 96.0;
            let (cx, cy) = (gx as f32 + gs as f32 / 2.0, gy as f32 + gs as f32 / 2.0);
            let points = [pt(cx - 2.5 * k, cy - 5.5 * k), pt(cx + 3.0 * k, cy), pt(cx - 2.5 * k, cy + 5.5 * k)];
            stroke_lines(dc, &points, 2.0 * k, mark);
        } else {
            draw_text(dc, &glyph, self.font(), mark, square, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }

        let text = rect(gx + gs + w.px(CHOICE_GAP), r.top, r.right - pad, r.bottom);
        let (title_font, small) = (self.font(), style_font(TextStyle::Small, w.0.dpi.get()));
        let (title, description) = (self.text(), self.0.description.borrow().clone());
        let wrap = DT_WORDBREAK | DT_EDITCONTROL;
        let height = |s: &str, font, flags| {
            let m = draw_text(dc, s, font, color, text, wrap | DT_CALCRECT | flags);
            m.bottom - m.top
        };
        let gap = w.px(2);
        let h = height(&title, title_font, prefix);
        let dh = if description.is_empty() { 0 } else { height(&description, small, DT_NOPREFIX) + gap };
        let top = (r.top + (r.bottom - r.top - h - dh) / 2).max(r.top);
        draw_text(dc, &title, title_font, color, rect(text.left, top, text.right, top + h), wrap | prefix);
        if !description.is_empty() {
            let muted = if st.disabled { p.disabled_text } else { p.muted };
            let below = rect(text.left, top + h + gap, text.right, r.bottom);
            draw_text(dc, &description, small, muted, below, wrap | DT_NOPREFIX);
        }
    }

    /// Draws a check box: a rounded box (accent with a tick when checked), the focus
    /// ring around it for keyboard focus, then the label.
    fn paint_check(&self, d: &NMCUSTOMDRAW) {
        let w = self.window();
        let p = w.palette();
        let ui = self.send(WM_QUERYUISTATE, 0, 0);
        let on = |flag: u32| d.uItemState & flag != 0;
        let st = ButtonState {
            disabled: on(CDIS_DISABLED) || !self.is_enabled(),
            pressed: on(CDIS_SELECTED),
            hover: on(CDIS_HOT),
            focus: on(CDIS_FOCUS) && ui & UISF_HIDEFOCUS == 0,
        };
        self.painted(st.focus);
        let checked = self.is_checked();
        let colors = check_colors(&p, checked, st);
        let own = self.0.colors.borrow().as_ref().map(|c| (c.bg, c.fg));
        let (back, text_color) = own.unwrap_or_else(|| (self.back_color(&p), colors.text));

        buffered(d.hdc, &d.rc, |dc, full| {
            fill_solid(dc, &full, back);
            let (size, ring) = (w.px(CHECK_SIZE), w.px(RING_INSET));
            let top = full.top + (full.bottom - full.top - size) / 2;
            let square = rect(full.left + ring, top, full.left + ring + size, top + size);
            fill_round_rect(dc, &square, w.px(CHECK_RADIUS), colors.fill);
            stroke_round_rect(dc, &square, w.px(CHECK_RADIUS), w.border(), colors.border);
            if checked {
                let k = w.0.dpi.get() as f32 / 96.0;
                let (x, y) = (square.left as f32, square.top as f32);
                let points =
                    [pt(x + 3.75 * k, y + 8.25 * k), pt(x + 6.75 * k, y + 11.25 * k), pt(x + 12.25 * k, y + 5.0 * k)];
                stroke_lines(dc, &points, 1.75 * k, colors.tick);
            }
            if st.focus {
                stroke_round_rect(dc, &inset(&square, -ring), w.px(CHECK_RADIUS) + ring, w.px(RING_WIDTH), p.accent);
            }

            let prefix = if ui & UISF_HIDEACCEL != 0 { DT_HIDEPREFIX } else { 0 };
            let flags = DT_WORDBREAK | DT_EDITCONTROL | prefix;
            let label = rect(square.right + w.px(CHECK_GAP), full.top, full.right, full.bottom);
            let (font, text) = (self.font(), self.text());
            let m = draw_text(dc, &text, font, text_color, label, flags | DT_CALCRECT);
            let h = m.bottom - m.top;
            let y = (full.top + (full.bottom - full.top - h) / 2).max(full.top);
            draw_text(dc, &text, font, text_color, rect(label.left, y, label.right, y + h), flags);
        });
    }
}
