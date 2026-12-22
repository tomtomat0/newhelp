//! Cards, checklist states and the time in front of a list line.

use crate::theme::Palette;

/// How a card is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardKind {
    /// The surface fill with a border.
    Surface,
    /// The accent surface with an accent border (a question).
    Accent,
    /// The window background with a border.
    Outline,
}

/// The state of one row of a checklist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepState {
    #[default]
    Todo,
    Running,
    Done,
    Failed,
}

/// The fill and border of a card of kind `k`.
pub(crate) fn card_colors(p: &Palette, k: CardKind) -> (u32, u32) {
    match k {
        CardKind::Surface => (p.surface, p.border),
        CardKind::Accent => (p.accent_surface, p.accent),
        CardKind::Outline => (p.background, p.border),
    }
}

/// Splits a list line that starts with a time ("HH:MM" or "HH:MM:SS") and a
/// space into the time and the text after it (the spaces between them
/// dropped). `None` for any other line.
pub(crate) fn split_time(line: &str) -> Option<(&str, &str)> {
    let b = line.as_bytes();
    let pair = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit) && b.get(i + 1).is_some_and(u8::is_ascii_digit);
    let colon = |i: usize| b.get(i) == Some(&b':');
    if !(pair(0) && colon(2) && pair(3)) {
        return None;
    }
    let n = match colon(5) {
        true if pair(6) => 8,
        true => return None,
        false => 5,
    };
    (b.get(n) == Some(&b' ')).then(|| (&line[..n], line[n..].trim_start_matches(' ')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_times() {
        assert_eq!(split_time("02:44  Geprüft: x"), Some(("02:44", "Geprüft: x")));
        assert_eq!(split_time("02:44 Geprüft"), Some(("02:44", "Geprüft")));
        assert_eq!(split_time("12:03:59  a  b"), Some(("12:03:59", "a  b")));
        for line in ["02:44", "2:44 x", "02:4x y", "02:44:5 y", "text", "", "0ü:44 x"] {
            assert_eq!(split_time(line), None, "{line:?}");
        }
    }
}
