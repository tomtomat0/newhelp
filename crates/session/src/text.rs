//! The session in plain words for the helpee: activity lines, mode names and
//! the supporter's name and notes made fit to show.

use crate::session::{ActivityKind, ServeError, Supporter};
use nh_core::{
    i18n::{t, tf},
    proto::Mode,
    textsafe,
};

/// The most characters of a note or name the helpee is shown.
pub const MAX_NOTE: usize = 80;

/// The note the supporter sent with a request, made printable, trimmed and
/// cut to [`MAX_NOTE`] characters, for the helpee's activity list; `fallback`
/// if nothing is left of it.
pub fn note_or(note: &str, fallback: &str) -> String {
    let note = textsafe::cut(note, MAX_NOTE);
    if note.is_empty() {
        fallback.into()
    } else {
        note
    }
}

/// Makes a path fit the helpee's activity list: printable, and cut to
/// [`MAX_NOTE`] characters keeping its end (the file name), marked with "…".
pub fn path_detail(p: &str) -> String {
    let p = textsafe::printable(p);
    let n = p.chars().count();
    if n <= MAX_NOTE {
        return p;
    }
    std::iter::once('…').chain(p.chars().skip(n - (MAX_NOTE - 1))).collect()
}

/// The supporter's name for the helpee's window or console: printable, trimmed
/// and cut to [`MAX_NOTE`] characters, "?" if nothing is left.
pub fn supporter_name(name: &str) -> String {
    note_or(name, "?")
}

impl Supporter {
    /// The name as shown in questions and when a session starts, at most
    /// [`MAX_NOTE`] characters. A name nobody vouches for says so; it is cut
    /// before that remark, so a long one cannot push the remark out of sight.
    pub fn label(&self, lang: &str) -> String {
        if self.verified {
            return supporter_name(&self.name);
        }
        let room = MAX_NOTE.saturating_sub(tf(lang, "via_lan", &[&""]).chars().count());
        let name = textsafe::cut(&self.name, room);
        if name.is_empty() {
            return t(lang, "someone_lan").into();
        }
        tf(lang, "via_lan", &[&name])
    }

    /// The name alone, never empty.
    pub fn name(&self, lang: &str) -> String {
        note_or(&self.name, if self.verified { "?" } else { t(lang, "someone_lan") })
    }
}

/// `mode` for the helpee, as the Allow question and the activity log say it:
/// "changes need approval" or "automatic – changes without asking".
pub fn mode_text(lang: &str, mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => t(lang, "mode_auto"),
        Mode::Supervised => t(lang, "mode_supervised"),
    }
}

/// `mode` for a connected banner, which has room for less than the Allow
/// question: "changes need approval" or "changes without asking".
pub fn banner_mode(lang: &str, mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => t(lang, "banner_auto"),
        Mode::Supervised => t(lang, "mode_supervised"),
    }
}

/// The activity line the helpee's window shows for `kind`, without the time;
/// `mode` tells whether a run was approved or automatic. `None` for
/// [`ActivityKind::Ended`], which the UI learns through [`crate::Ui::ended`].
/// Texts with a placeholder show `detail` in it; the others after ": " when
/// there is one. The detail of `PermanentOn` is the supporter's name, which
/// goes in the text, and after a "\n" the note, which goes after ": ".
pub fn activity_text(lang: &str, mode: Mode, kind: ActivityKind, detail: &str) -> Option<String> {
    use ActivityKind::*;
    // (key, whether the text has a place for the detail)
    let (key, in_text) = match kind {
        PermanentOn => {
            let (name, note) = detail.split_once('\n').unwrap_or((detail, ""));
            let line = tf(lang, "act_permanent_on", &[&supporter_name(name)]);
            let note = note_or(note, "");
            return Some(if note.is_empty() { line } else { format!("{line}: {note}") });
        }
        Connected => return Some(tf(lang, "connected", &[&supporter_name(detail)])),
        Ended => return None,
        RanReadOnly => ("act_readonly", true),
        // Nothing was classified or approved in Auto mode.
        RanChange if mode == Mode::Auto => ("act_ran", true),
        RanChange => ("act_change", true),
        ApprovalAsked => ("act_approval", true),
        ReadFile => ("act_read_file", true),
        ListDir => ("act_list_dir", true),
        WroteFile => ("act_wrote_file", true),
        Screenshot => ("act_screenshot", false),
        SystemInfo => ("act_system_info", false),
        ScreenViewAsked => ("act_screen_asked", false),
        Stopped => ("act_stopped", false),
        ModeSupervised => ("act_mode_supervised", false),
    };
    let detail = textsafe::printable(detail);
    if in_text {
        return Some(tf(lang, key, &[&detail]));
    }
    let line = t(lang, key);
    Some(match detail.trim() {
        "" => line.into(),
        d => format!("{line}: {d}"),
    })
}

/// The activity log's line for `kind` and `detail` (as [`crate::Ui::activity`]
/// gets them), without the time: the text the window shows, except that the
/// session's start and end are "Session started with … (mode)." and "Session
/// with `supporter` ended.".
pub fn activity_line(lang: &str, mode: Mode, supporter: &str, kind: ActivityKind, detail: &str) -> String {
    match kind {
        ActivityKind::Connected => tf(lang, "log_started", &[&supporter_name(detail), &mode_text(lang, mode)]),
        ActivityKind::Ended => tf(lang, "log_ended", &[&supporter_name(supporter)]),
        _ => activity_text(lang, mode, kind, detail).unwrap_or_default(),
    }
}

/// The supporter the "busy_permanent" text names for a session refused with
/// [`ServeError::PcBusy`]: the one it names, made printable and cut, or "Your
/// supporter".
pub fn busy_name(lang: &str, err: &ServeError) -> String {
    let name = match err {
        ServeError::PcBusy { supporter } => supporter,
        _ => "",
    };
    note_or(name, t(lang, "your_supporter"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ActivityKind::*;

    #[test]
    fn notes_and_paths() {
        for (note, want) in [
            ("Checking sound", "Checking sound"),
            ("", "fallback"),
            (" \x1b\u{202e}\t", "fallback"),
            ("  padded  ", "padded"),
            (&"ä".repeat(100), &"ä".repeat(80)),
        ] {
            assert_eq!(note_or(note, "fallback"), want);
        }
        assert_eq!(path_detail(r"C:\Users\oma\a.txt"), r"C:\Users\oma\a.txt");
        let got = path_detail(&format!(r"C:\{}\file.txt", "d\u{202e}".repeat(100)));
        assert_eq!(got.chars().count(), MAX_NOTE);
        assert!(got.starts_with('…') && got.ends_with(r"d\file.txt") && !got.contains('\u{202e}'), "{got}");
    }

    #[test]
    fn supporter_labels() {
        let s = |name: &str, verified| Supporter { name: name.into(), verified };
        assert_eq!(s("Tom\x1b", true).label("en"), "Tom");
        assert_eq!(s("", true).label("en"), "?");
        assert_eq!(s("Tom", false).label("en"), "Tom (same network, name not verified)");
        assert_eq!(s("Tom", false).name("en"), "Tom");
        assert_eq!(s(" \u{202e}", false).label("de"), "Jemand in Ihrem Netzwerk");
        assert_eq!(s("", false).name("de"), "Jemand in Ihrem Netzwerk");
        for lang in ["de", "en"] {
            // The remark stays, also when a window cuts the label again.
            let l = supporter_name(&s(&"x".repeat(200), false).label(lang));
            let remark = tf(lang, "via_lan", &[&""]);
            assert!(l.chars().count() == MAX_NOTE && l.ends_with(remark.trim()), "{l}");
        }
    }

    #[test]
    fn lines() {
        for (lang, mode, kind, detail, want) in [
            ("en", Mode::Auto, Connected, "Tom", "Session started with Tom (automatic – changes without asking)."),
            ("de", Mode::Supervised, Connected, "Tom", "Sitzung mit Tom begonnen (Änderungen nur mit Freigabe)."),
            ("en", Mode::Auto, Ended, "ended at the PC", "Session with Tom ended."),
            ("de", Mode::Auto, Ended, "idle", "Sitzung mit Tom beendet."),
            ("en", Mode::Auto, RanChange, "Restart-Service Spooler", "Ran: Restart-Service Spooler"),
            ("en", Mode::Supervised, RanChange, "Restart-Service Spooler", "Changed: Restart-Service Spooler"),
            ("de", Mode::Auto, Stopped, "", "Vom Helfer gestoppt"),
            ("en", Mode::Auto, Stopped, "", "Stopped by the supporter"),
            ("de", Mode::Supervised, ModeSupervised, "", "Änderungen brauchen jetzt die Freigabe des Helfers"),
            ("en", Mode::Supervised, ModeSupervised, "", "Changes now need the supporter's approval"),
            ("en", Mode::Auto, PermanentOn, "Tom", "Permanent access set up for Tom"),
            ("de", Mode::Auto, PermanentOn, "Tom\nfür Updates", "Dauerhafter Zugang für Tom eingerichtet: für Updates"),
            ("de", Mode::Auto, ReadFile, r"C:\Users\a.txt", r"Datei gelesen: C:\Users\a.txt"),
            ("de", Mode::Auto, Screenshot, "", "Bildschirmfoto aufgenommen"),
            ("de", Mode::Auto, SystemInfo, "Geräte prüfen", "Systeminformationen gelesen: Geräte prüfen"),
            ("en", Mode::Auto, ScreenViewAsked, " x\x1b ", "Asked to see your screen: x"),
        ] {
            assert_eq!(activity_line(lang, mode, "Tom", kind, detail), want);
        }
        assert_eq!(activity_text("en", Mode::Auto, Ended, "x"), None);
        assert!(activity_text("en", Mode::Auto, Connected, "Tom").unwrap().starts_with("Connected: Tom."));
    }

    #[test]
    fn busy_names() {
        assert_eq!(busy_name("en", &ServeError::PcBusy { supporter: "An\x1bna ".into() }), "Anna");
        assert_eq!(busy_name("de", &ServeError::PcBusy { supporter: String::new() }), "Ihr Helfer");
        assert_eq!(busy_name("en", &ServeError::Denied), "Your supporter");
    }
}
