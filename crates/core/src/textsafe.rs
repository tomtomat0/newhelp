//! Makes text from the supporter or the agent fit to show the helpee: no
//! control or bidirectional characters, cut to a length.

/// Drops control characters (escape sequences, carriage returns) and
/// bidirectional controls (embeddings, overrides, isolates and the
/// left-to-right, right-to-left and Arabic letter marks) from text the
/// supporter controls, so it can't rewrite the console or make text read
/// differently than it is.
pub fn printable(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !(c.is_control()
                || ('\u{202A}'..='\u{202E}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
                || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}'))
        })
        .collect()
}

/// `s` made [`printable`], trimmed and cut to at most `max` characters,
/// trimmed again.
pub fn cut(s: &str, max: usize) -> String {
    let s = printable(s);
    s.trim().chars().take(max).collect::<String>().trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_and_cuts() {
        assert_eq!(printable("a\x1b[2J\r\nb\u{202E}c\u{200F}"), "a[2Jbc");
        assert_eq!(cut("  Müller  office ", 7), "Müller");
        assert_eq!(cut("\u{202E} \t", 5), "");
    }
}
