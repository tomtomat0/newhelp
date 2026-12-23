//! Colours, the type scale and the window frame's attributes.

/// The COLORREF (`0x00BBGGRR`) for `r`, `g`, `b`.
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// The set of colours a window is drawn in. Colours are COLORREFs
/// (`0x00BBGGRR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: u32,
    pub surface: u32,
    pub accent_surface: u32,
    pub border: u32,
    pub divider: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub success: u32,
    pub success_bg: u32,
    pub success_text: u32,
    pub danger: u32,
    pub disabled_text: u32,
    pub disabled_border: u32,
    pub dark: bool,
    pub high_contrast: bool,
}

// System colour indexes (GetSysColor) used by the high-contrast palette.
const SYS_WINDOW: i32 = 5;
const SYS_WINDOW_TEXT: i32 = 8;
const SYS_HIGHLIGHT: i32 = 13;
const SYS_HIGHLIGHT_TEXT: i32 = 14;
const SYS_BTN_FACE: i32 = 15;
const SYS_GRAY_TEXT: i32 = 17;

impl Palette {
    /// The palette for Windows apps set to light.
    pub const fn light() -> Palette {
        Palette {
            background: rgb(0xFF, 0xFF, 0xFF),
            surface: rgb(0xF6, 0xF8, 0xFA),
            accent_surface: rgb(0xF3, 0xF8, 0xFE),
            border: rgb(0xD0, 0xD7, 0xDE),
            divider: rgb(0xEA, 0xEE, 0xF2),
            text: rgb(0x1F, 0x23, 0x28),
            muted: rgb(0x57, 0x60, 0x6A),
            accent: rgb(0x1A, 0x73, 0xE8),
            on_accent: rgb(0xFF, 0xFF, 0xFF),
            success: rgb(0x1A, 0x7F, 0x37),
            success_bg: rgb(0xDA, 0xFB, 0xE1),
            success_text: rgb(0x11, 0x63, 0x29),
            danger: rgb(0xCF, 0x22, 0x2E),
            disabled_text: rgb(0x8C, 0x95, 0x9F),
            disabled_border: rgb(0xE1, 0xE4, 0xE8),
            dark: false,
            high_contrast: false,
        }
    }

    /// The palette for Windows apps set to dark.
    pub const fn dark() -> Palette {
        Palette {
            background: rgb(0x1F, 0x1F, 0x1F),
            surface: rgb(0x2A, 0x2A, 0x2A),
            accent_surface: rgb(0x1C, 0x2B, 0x3F),
            border: rgb(0x3D, 0x3D, 0x3D),
            divider: rgb(0x33, 0x33, 0x33),
            text: rgb(0xF0, 0xF0, 0xF0),
            muted: rgb(0xA8, 0xA8, 0xA8),
            accent: rgb(0x4C, 0x8D, 0xF6),
            on_accent: rgb(0xFF, 0xFF, 0xFF),
            success: rgb(0x3F, 0xB9, 0x50),
            success_bg: rgb(0x12, 0x36, 0x1F),
            success_text: rgb(0x7E, 0xE2, 0xA8),
            danger: rgb(0xF8, 0x51, 0x49),
            disabled_text: rgb(0x6E, 0x6E, 0x6E),
            disabled_border: rgb(0x33, 0x33, 0x33),
            dark: true,
            high_contrast: false,
        }
    }

    /// Maps every token to a system colour; `sys` returns the colour for a
    /// `GetSysColor` index.
    pub fn high_contrast(sys: impl Fn(i32) -> u32) -> Palette {
        let (window, text) = (sys(SYS_WINDOW), sys(SYS_WINDOW_TEXT));
        let (face, gray) = (sys(SYS_BTN_FACE), sys(SYS_GRAY_TEXT));
        Palette {
            background: window,
            surface: face,
            accent_surface: face,
            border: text,
            divider: text,
            text,
            muted: text,
            accent: sys(SYS_HIGHLIGHT),
            on_accent: sys(SYS_HIGHLIGHT_TEXT),
            success: text,
            success_bg: window,
            success_text: text,
            danger: text,
            disabled_text: gray,
            disabled_border: gray,
            dark: false,
            high_contrast: true,
        }
    }

    /// The palette for the system's state.
    #[cfg(any(windows, test))]
    pub(crate) fn choose(high_contrast: bool, apps_light: bool, sys: impl Fn(i32) -> u32) -> Palette {
        if high_contrast {
            Palette::high_contrast(sys)
        } else if apps_light {
            Palette::light()
        } else {
            Palette::dark()
        }
    }
}

/// An entry of the type scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextStyle {
    /// 14 DIPs.
    #[default]
    Body,
    /// 12 DIPs.
    Small,
    /// 16 DIPs semibold.
    Heading,
    /// 22 DIPs semibold, display face.
    Title,
    /// 40 DIPs semibold, display face.
    Code,
    /// Consolas 13 DIPs.
    Mono,
    /// Button text and choice titles (set by itself): 14 DIPs semibold.
    Button,
    /// The status pill's text (set by itself): 12 DIPs semibold.
    Pill,
}

/// Size in DIPs, weight, whether it uses the display face, and a fixed face
/// (none for the system's choice).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StyleSpec {
    pub dips: i32,
    pub weight: i32,
    pub display: bool,
    pub face: Option<&'static str>,
}

impl TextStyle {
    pub(crate) fn spec(self) -> StyleSpec {
        let (dips, weight, display, face) = match self {
            TextStyle::Body => (14, 400, false, None),
            TextStyle::Small => (12, 400, false, None),
            TextStyle::Heading => (16, 600, false, None),
            TextStyle::Title => (22, 600, true, None),
            TextStyle::Code => (40, 600, true, None),
            TextStyle::Mono => (13, 400, false, Some("Consolas")),
            TextStyle::Button => (14, 600, false, None),
            TextStyle::Pill => (12, 600, false, None),
        };
        StyleSpec { dips, weight, display, face }
    }
}

#[cfg(any(windows, test))]
const FACE_DISPLAY: &str = "Segoe UI Variable Display";
#[cfg(any(windows, test))]
const FACE_TEXT: &str = "Segoe UI Variable Text";
#[cfg(any(windows, test))]
pub(crate) const FACE_FALLBACK: &str = "Segoe UI";
/// Segoe UI's semibold face on Windows 10, used instead of a synthesised
/// weight 600 when Segoe UI Variable is missing.
#[cfg(any(windows, test))]
const FACE_SEMIBOLD: &str = "Segoe UI Semibold";

/// The face and weight for `spec`: its fixed face, else the Segoe UI Variable
/// face, else Segoe UI. Without Segoe UI Variable, semibold (600) styles use
/// the "Segoe UI Semibold" face at normal weight, so GDI does not synthesise
/// the weight from Segoe UI. `has` reports whether a face is installed.
#[cfg(any(windows, test))]
pub(crate) fn choose_font(spec: &StyleSpec, mut has: impl FnMut(&str) -> bool) -> (&'static str, i32) {
    if let Some(face) = spec.face {
        return (face, spec.weight);
    }
    let variable = if spec.display { FACE_DISPLAY } else { FACE_TEXT };
    if has(variable) {
        (variable, spec.weight)
    } else if spec.weight == 600 && has(FACE_SEMIBOLD) {
        (FACE_SEMIBOLD, 400)
    } else {
        (FACE_FALLBACK, spec.weight)
    }
}

// DWM window attributes.
#[cfg(any(windows, test))]
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
#[cfg(any(windows, test))]
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
#[cfg(any(windows, test))]
const DWMWA_CAPTION_COLOR: u32 = 35;
#[cfg(any(windows, test))]
const DWMWCP_ROUND: u32 = 2;
#[cfg(any(windows, test))]
const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

/// The frame's DWM attributes and their values for `p`: dark caption in dark
/// mode, rounded corners, and a caption in the background colour, or the
/// system's caption colour in high contrast (so switching high contrast on
/// while a window is open resets it).
#[cfg(any(windows, test))]
pub(crate) fn frame_attrs(p: &Palette) -> [(u32, u32); 3] {
    [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, p.dark.into()),
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND),
        (DWMWA_CAPTION_COLOR, if p.high_contrast { DWMWA_COLOR_DEFAULT } else { p.background }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_colorrefs() {
        assert_eq!(rgb(0x11, 0x22, 0x33), 0x0033_2211);
    }

    #[test]
    fn palette_follows_the_system() {
        let sys = |i: i32| 0x100 + i as u32;
        assert_eq!(Palette::choose(false, true, sys), Palette::light());
        assert_eq!(Palette::choose(false, false, sys), Palette::dark());
        for light in [true, false] {
            let p = Palette::choose(true, light, sys);
            assert!(p.high_contrast && !p.dark);
            assert_eq!(
                [p.background, p.text, p.accent, p.on_accent, p.disabled_text, p.surface],
                [5, 8, 13, 14, 17, 15].map(sys)
            );
        }
    }

    #[test]
    fn fonts() {
        let font = |s: TextStyle, installed: &[&str]| choose_font(&s.spec(), |f| installed.contains(&f));
        // Windows 11.
        let win11 = [FACE_DISPLAY, FACE_TEXT, FACE_FALLBACK, FACE_SEMIBOLD];
        assert_eq!(font(TextStyle::Title, &win11), (FACE_DISPLAY, 600));
        assert_eq!(font(TextStyle::Button, &win11), (FACE_TEXT, 600));
        assert_eq!(font(TextStyle::Body, &win11), (FACE_TEXT, 400));
        // Windows 10: no synthesised semibold.
        let win10 = [FACE_FALLBACK, FACE_SEMIBOLD];
        for s in [TextStyle::Title, TextStyle::Heading, TextStyle::Code, TextStyle::Button, TextStyle::Pill] {
            assert_eq!(font(s, &win10), (FACE_SEMIBOLD, 400));
        }
        for s in [TextStyle::Body, TextStyle::Small] {
            assert_eq!(font(s, &win10), (FACE_FALLBACK, 400));
        }
        assert_eq!(font(TextStyle::Mono, &win10), ("Consolas", 400));
        assert_eq!(font(TextStyle::Heading, &[FACE_FALLBACK]), (FACE_FALLBACK, 600));
        // The display face is not replaced by the text face.
        assert_eq!(font(TextStyle::Title, &[FACE_TEXT]), (FACE_FALLBACK, 600));
    }

    #[test]
    fn high_contrast_resets_the_caption() {
        assert_eq!(frame_attrs(&Palette::light()), [(20, 0), (33, 2), (35, rgb(255, 255, 255))]);
        assert_eq!(frame_attrs(&Palette::dark()), [(20, 1), (33, 2), (35, rgb(0x1F, 0x1F, 0x1F))]);
        assert_eq!(frame_attrs(&Palette::high_contrast(|i| i as u32))[2], (35, 0xFFFF_FFFF));
    }
}
