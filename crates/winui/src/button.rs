//! The colours of buttons and check boxes.

use crate::theme::Palette;

/// How a button is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    /// Surface fill with a border.
    #[default]
    Secondary,
    /// Accent fill with white text.
    Primary,
    /// Background fill with danger text and border.
    Danger,
    /// A large card-like button: a glyph square, a title and a muted
    /// description, left-aligned.
    Choice,
}

/// What a button's look depends on besides its kind.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ButtonState {
    pub disabled: bool,
    pub hover: bool,
    pub pressed: bool,
    pub focus: bool,
}

// Hover and pressed shift the fill by about 6 % and 12 %.
const HOVER_SHADE: f64 = 0.06;
const PRESSED_SHADE: f64 = 0.12;

/// Moves `c` by `amount` (0..1) towards black, or towards white if `lighten`
/// (dark palettes, where darkening an already dark fill would not show).
fn shade(c: u32, amount: f64, lighten: bool) -> u32 {
    let channel = |shift: u32| {
        let v = f64::from(c >> shift & 0xFF);
        let v = if lighten { v + (255.0 - v) * amount } else { v - v * amount };
        ((v + 0.5) as u32) << shift
    };
    channel(0) | channel(8) | channel(16)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ButtonColors {
    pub fill: u32,
    pub border: u32,
    pub text: u32,
}

/// The colours of a button of kind `k` in state `s`. Disabled is the same for
/// every kind: disabled text and border on the surface colour. High contrast
/// uses system colours only: hover shows an accent (highlight) border and
/// pressed a highlight fill.
pub(crate) fn button_colors(p: &Palette, k: ButtonKind, s: ButtonState) -> ButtonColors {
    if s.disabled {
        return ButtonColors { fill: p.surface, border: p.disabled_border, text: p.disabled_text };
    }
    let (mut fill, mut border, mut text) = match k {
        ButtonKind::Primary => (p.accent, p.accent, p.on_accent),
        ButtonKind::Danger => (p.background, p.danger, p.danger),
        ButtonKind::Choice => (p.background, p.border, p.text),
        ButtonKind::Secondary => (p.surface, p.border, p.text),
    };
    if p.high_contrast {
        if k == ButtonKind::Primary {
            border = p.text;
        }
        if s.pressed {
            (fill, border, text) = (p.accent, p.text, p.on_accent);
        } else if s.hover {
            border = p.accent;
        }
    } else if k == ButtonKind::Choice {
        // A choice lights up in the accent surface, like the question card.
        if s.pressed {
            (fill, border) = (shade(p.accent_surface, HOVER_SHADE, p.dark), p.accent);
        } else if s.hover {
            (fill, border) = (p.accent_surface, p.accent);
        }
    } else {
        if s.pressed {
            fill = shade(fill, PRESSED_SHADE, p.dark);
        } else if s.hover {
            fill = shade(fill, HOVER_SHADE, p.dark);
        }
        if k == ButtonKind::Primary {
            border = fill;
        }
    }
    ButtonColors { fill, border, text }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CheckColors {
    pub fill: u32,
    pub border: u32,
    pub tick: u32,
    pub text: u32,
}

/// The colours of a check box: the box's fill and border, the tick and the
/// label.
pub(crate) fn check_colors(p: &Palette, checked: bool, s: ButtonState) -> CheckColors {
    if s.disabled {
        let (fill, border) =
            if checked { (p.disabled_text, p.disabled_text) } else { (p.background, p.disabled_border) };
        return CheckColors { fill, border, tick: p.background, text: p.disabled_text };
    }
    if checked {
        let mut fill = p.accent;
        if s.pressed && !p.high_contrast {
            fill = shade(fill, PRESSED_SHADE, p.dark);
        }
        return CheckColors { fill, border: fill, tick: p.on_accent, text: p.text };
    }
    // `border` would be too faint on white for the box. High contrast keeps
    // the window-text border.
    let mut c = CheckColors {
        fill: p.background,
        border: if p.high_contrast { p.border } else { p.disabled_text },
        tick: p.background,
        text: p.text,
    };
    if s.hover || s.pressed {
        c.border = p.accent;
    }
    if s.pressed && !p.high_contrast {
        c.fill = shade(c.fill, HOVER_SHADE, p.dark);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::rgb;

    const KINDS: [ButtonKind; 4] = [ButtonKind::Secondary, ButtonKind::Primary, ButtonKind::Danger, ButtonKind::Choice];
    const REST: ButtonState = ButtonState { disabled: false, hover: false, pressed: false, focus: false };
    const DISABLED: ButtonState = ButtonState { disabled: true, ..REST };
    const HOVER: ButtonState = ButtonState { hover: true, ..REST };
    const PRESSED: ButtonState = ButtonState { pressed: true, ..REST };

    fn palettes() -> [Palette; 3] {
        [Palette::light(), Palette::dark(), Palette::high_contrast(|i| 0x101010 * (i as u32 + 1))]
    }

    #[test]
    fn disabled_looks_disabled() {
        for p in palettes() {
            for k in KINDS {
                let (on, off) = (button_colors(&p, k, REST), button_colors(&p, k, DISABLED));
                assert!(on.fill != off.fill || on.text != off.text, "{k:?}");
                assert_eq!(off.text, p.disabled_text);
                // Hover or press on a disabled button changes nothing.
                assert_eq!(button_colors(&p, k, ButtonState { hover: true, pressed: true, ..DISABLED }), off);
            }
        }
    }

    #[test]
    fn kinds() {
        for p in palettes() {
            let c = button_colors(&p, ButtonKind::Primary, REST);
            assert_eq!((c.fill, c.text), (p.accent, p.on_accent));
            let c = button_colors(&p, ButtonKind::Secondary, REST);
            assert_eq!((c.fill, c.border), (p.surface, p.border));
            let c = button_colors(&p, ButtonKind::Danger, REST);
            assert_eq!(c, ButtonColors { fill: p.background, border: p.danger, text: p.danger });
            for k in KINDS {
                let (rest, hover, pressed) =
                    (button_colors(&p, k, REST), button_colors(&p, k, HOVER), button_colors(&p, k, PRESSED));
                if p.high_contrast {
                    assert_eq!(hover.border, p.accent);
                } else {
                    assert!(
                        hover.fill != rest.fill && pressed.fill != rest.fill && pressed.fill != hover.fill,
                        "{k:?}"
                    );
                }
            }
        }
    }

    /// In high contrast every colour a button uses is one of the palette's
    /// (system) tokens, and its border shows.
    #[test]
    fn high_contrast_uses_system_colours() {
        let p = palettes()[2];
        let ok = [p.background, p.surface, p.text, p.accent, p.on_accent, p.disabled_text, p.disabled_border];
        for k in KINDS {
            for s in [REST, HOVER, PRESSED, DISABLED, ButtonState { focus: true, ..REST }] {
                let c = button_colors(&p, k, s);
                assert!([c.fill, c.border, c.text].iter().all(|c| ok.contains(c)), "{k:?} {s:?}");
                assert!(c.border != c.fill || c.fill == p.accent, "{k:?} {s:?}: no visible border");
            }
        }
    }

    #[test]
    fn shades() {
        assert_eq!(shade(rgb(200, 100, 50), 0.5, false), rgb(100, 50, 25));
        assert_eq!(shade(rgb(0, 100, 200), 0.5, true), rgb(128, 178, 228));
    }

    #[test]
    fn check_boxes() {
        for p in palettes() {
            let c = check_colors(&p, false, REST);
            assert_eq!(c.border, if p.high_contrast { p.border } else { p.disabled_text });
            assert_eq!(c.text, p.text);
            let c = check_colors(&p, false, DISABLED);
            assert_eq!((c.border, c.text), (p.disabled_border, p.disabled_text));
            assert_eq!(check_colors(&p, false, HOVER).border, p.accent);
            let c = check_colors(&p, true, REST);
            assert_eq!((c.fill, c.border, c.tick), (p.accent, p.accent, p.on_accent));
        }
        assert_eq!(check_colors(&Palette::light(), false, REST).border, rgb(0x8C, 0x95, 0x9F));
    }
}
