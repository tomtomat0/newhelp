//! What the human supporter is asked, and how it is shown so that nothing in
//! it can look different from what is approved: everything in a question comes
//! from the AI agent or the helper's side.

use nh_core::proto::{Mode, Shell};
use std::fmt::Write;
use unicode_properties::{GeneralCategory as Gc, UnicodeGeneralCategory};

/// Puts decisions to the human supporter. The mode is asked after the
/// handshake and before the session is requested; a change when the helper
/// says it needs approval; permanent access before the helpee is asked. An
/// error counts as the safe answer: Supervised, declined, not set up; one that
/// is a [`CannotAsk`] is passed on, since the supporter can do something about
/// it. Dropping the future closes the question.
#[async_trait::async_trait]
pub trait Approver: Send + Sync {
    async fn choose_mode(&self) -> anyhow::Result<Mode>;
    async fn approve(&self, a: &Approval) -> anyhow::Result<bool>;
    async fn confirm_permanent(&self, r: &PermanentRequest) -> anyhow::Result<bool>;
}

/// Nothing can be asked at all, such as without a screen. The text says why and
/// what to do.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CannotAsk(pub String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Run,
    Write,
}

impl Action {
    /// What the body is.
    pub fn noun(self) -> &'static str {
        match self {
            Action::Run => "script",
            Action::Write => "file",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Action::Run => "Script",
            Action::Write => "File",
        }
    }
}

/// A change the human supporter is asked to approve.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approval {
    pub session_id: String,
    pub computer: String,
    /// The language of the PC's scripts, which also says what its paths look
    /// like.
    pub shell: Shell,
    pub action: Action,
    /// The file a write goes to, exactly as the agent gave it; "" for a run.
    pub path: String,
    /// The script, or for a write the size and content (see [`write_body`]).
    pub body: String,
    /// Why the helper asks.
    pub reason: String,
    /// The agent's note for the helpee.
    pub note: String,
}

impl Approval {
    /// As in "The AI agent wants to …".
    pub fn text(&self) -> String {
        match self.action {
            Action::Run => format!("run a {} script", self.shell.name()),
            Action::Write => "write a file".into(),
        }
    }
}

/// What the human supporter confirms before the helpee is asked to set up
/// permanent access.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermanentRequest {
    pub session_id: String,
    pub computer: String,
    pub pc_name: String,
    /// The agent's note.
    pub note: String,
    /// The paired PC this one replaces in the device list, "" for none: the
    /// name is taken.
    pub replaces: String,
}

/// How many bytes of a script or file an approval shows; the rest is cut,
/// with a warning.
const MAX_BODY: usize = 256 << 10;
/// How many characters of the agent's note are shown.
const MAX_NOTE: usize = 200;
/// Starts each further line of a wrapped header field. No value can start a
/// line of its own (its line breaks are escaped), so a path cannot pass for a
/// Destination line or any other field.
const MORE: &str = "  ↳ ";
/// Start each line of a body on the terminal, and each further line of one that
/// is too long: whatever a script says, it cannot pass for the question.
const BODY: &str = "| ";
const BODY_MORE: &str = "|↳ ";
/// The least width a text is wrapped to.
const MIN_WIDTH: usize = 20;
/// How many characters of a script's first line the question repeats.
const MAX_FIRST_LINE: usize = 60;
/// A run of at least this many spaces and tabs inside a line of a body, or
/// indentation wider than [`MAX_INDENT`] columns (a tab counts as 8), is shown
/// as a marker like "[3000 spaces]", so it cannot push the rest of the line
/// out of view.
const MIN_BLANK_RUN: usize = 8;
const MAX_INDENT: usize = 32;
/// How many bytes of a file that is not text a write approval shows, as hex.
const MAX_HEX: usize = 256;

/// The body of a write approval: the size, then the content: UTF-8 text as it
/// is, UTF-16 text with a byte order mark decoded (the size line says so), and
/// anything else as a hex dump of its first bytes. Only what is shown changes:
/// the approval is bound to the bytes as sent.
pub fn write_body(data: &[u8]) -> String {
    let len = data.len();
    if let Ok(text) = std::str::from_utf8(data) {
        return format!("Size: {len} bytes\n\n{text}");
    }
    if let Some((text, order)) = decode_utf16(data) {
        return format!("Size: {len} bytes, UTF-16 {order} text (shown decoded)\n\n{text}");
    }
    let n = len.min(MAX_HEX);
    let what = if n < len { format!("the first {n} of {len} bytes") } else { format!("all {n} bytes") };
    let mut body = format!("Size: {len} bytes\n\nNot UTF-8 text; {what} as hex:\n{}", hex_dump(&data[..n]));
    if n < len {
        let _ = write!(body, "\n… ({} more bytes not shown)", len - n);
    }
    body
}

/// Decodes `data` that starts with a UTF-16 byte order mark and has an even
/// length, without the mark. Unpaired surrogates become U+FFFD.
fn decode_utf16(data: &[u8]) -> Option<(String, &'static str)> {
    let (order, get): (_, fn([u8; 2]) -> u16) = match data {
        [0xff, 0xfe, ..] => ("LE", u16::from_le_bytes),
        [0xfe, 0xff, ..] => ("BE", u16::from_be_bytes),
        _ => return None,
    };
    if !data.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = data[2..].chunks_exact(2).map(|c| get([c[0], c[1]])).collect();
    Some((String::from_utf16_lossy(&units), order))
}

/// 16 bytes a line: offset, hex in two groups of 8, and the printable characters.
fn hex_dump(data: &[u8]) -> String {
    let lines: Vec<String> = data
        .chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let mut hex = String::new();
            for j in 0..16 {
                let _ = match c.get(j) {
                    Some(b) => write!(hex, " {b:02x}"),
                    None => write!(hex, "   "),
                };
                if j == 7 {
                    hex.push(' ');
                }
            }
            let text: String = c.iter().map(|b| if (0x20..0x7f).contains(b) { *b as char } else { '.' }).collect();
            format!("{:08x} {hex}  |{text}|", i * 16)
        })
        .collect();
    lines.join("\n")
}

/// What the supporter reads before approving a change on a terminal `width`
/// columns wide (a window shows the same parts in its own fields): the header,
/// then the body under its title, then the question. The body may be long, and
/// the end of it is all that is still in view, so it is marked as the body on
/// every line of the screen, and the question says again what is asked. No line
/// is left for the terminal to wrap: what it wrapped would start without a mark.
pub fn approval_text(a: &Approval, width: usize) -> String {
    let (shown, warning) = approval_body(a);
    let warning = if warning.is_empty() { warning } else { wrap_text(&warning, width) + "\n\n" };
    let body: Vec<String> = shown.split('\n').flat_map(|l| wrap_body(l, width)).collect();
    let question = HeaderField { label: "Allow this change? ", value: approval_facts(a) + " [y/N]" };
    format!(
        "{}\n\n{warning}{}\n{}\n\n{}",
        approval_header(a, width),
        approval_title(a),
        body.join("\n"),
        wrap_field(&question, |s| columns(s) <= width.max(MIN_WIDTH)).join("\n")
    )
}

/// What is asked, in short: "run a bash script on oma, 68 lines, 1.9 KB,
/// starting with: systemctl restart cups …", or where a file goes.
fn approval_facts(a: &Approval) -> String {
    let (lines, size) = body_size(a);
    let facts = format!("{} on {}, {lines}, {size}", a.text(), one_line(&a.computer));
    if !a.path.is_empty() {
        return format!("{facts}, to: {}", path_text(&clean_path(a.shell, &a.path)));
    }
    let script = a.body.trim();
    let first = collapse_blanks(&one_line(script.lines().next().unwrap_or_default().trim_end()));
    let cut = first.char_indices().nth(MAX_FIRST_LINE).map_or(first.len(), |(i, _)| i);
    let more = if cut < first.len() || script.contains('\n') { " …" } else { "" };
    format!("{facts}, starting with: {}{more}", &first[..cut])
}

/// How many columns `s` takes on a terminal at most: beyond the scripts that
/// are always narrow a character may take two, and a tab goes on to the next
/// eighth column.
fn columns(s: &str) -> usize {
    s.chars().map(columns_of).sum()
}

fn columns_of(c: char) -> usize {
    match c {
        '\t' => 8,
        '\0'..'\u{1100}' => 1,
        _ => 2,
    }
}

/// Breaks a line of a body into lines of at most `width` columns, each with its
/// mark, without cutting anything off.
fn wrap_body(line: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut now = String::from(BODY);
    let (mut used, mut empty) = (columns(BODY), true);
    for c in line.chars() {
        let w = columns_of(c);
        if used + w > width.max(MIN_WIDTH) && !empty {
            lines.push(std::mem::replace(&mut now, BODY_MORE.into()));
            used = columns(BODY_MORE);
        }
        now.push(c);
        (used, empty) = (used + w, false);
    }
    lines.push(now);
    lines
}

/// `text` for a terminal `width` columns wide. What goes on on a further line
/// starts with an arrow there, so a name or a note in it cannot make a line that
/// looks like another part of the text.
pub fn wrap_text(text: &str, width: usize) -> String {
    let wrap = |l: &str| {
        wrap_field(&HeaderField { label: "", value: l.into() }, |s| columns(s) <= width.max(MIN_WIDTH))
    };
    text.split('\n').flat_map(wrap).collect::<Vec<_>>().join("\n")
}

/// The line above the body: its label with how many lines and bytes the whole
/// body has, as "Script (72 lines, 6.3 KB):".
pub fn approval_title(a: &Approval) -> String {
    let (lines, size) = body_size(a);
    format!("{} ({lines}, {size}):", a.action.label())
}

/// How many lines and bytes the whole body has, as "72 lines" and "6.3 KB".
fn body_size(a: &Approval) -> (String, String) {
    let lines = a.body.matches('\n').count() + 1;
    let unit = if lines == 1 { "line" } else { "lines" };
    (format!("{lines} {unit}"), format_size(a.body.len()))
}

/// `n` bytes for people: "512 bytes", "6.3 KB", "1.5 MB" (1 KB = 1024 bytes).
fn format_size(n: usize) -> String {
    match n {
        0..=1023 => format!("{n} bytes"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// One labelled line of an approval's header, before it is wrapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderField {
    pub label: &'static str,
    pub value: String,
}

/// The parts of the header, in groups: who asks for what, the reason, the file
/// a write goes to and the agent's note. A write whose path ends up elsewhere
/// once "." and ".." are resolved shows first that Destination and then the
/// path as the agent sent it; otherwise just the Path. Anything that could
/// make the text look different from what is approved (control characters, bidi
/// and zero-width characters) is a visible escape, and no value can start a
/// line of its own: line breaks are escaped (the note's are removed).
pub fn approval_fields(a: &Approval) -> Vec<Vec<HeaderField>> {
    let field = |label, value| HeaderField { label, value };
    let path = |label, p: &str| field(label, path_text(p));
    let mut groups = vec![
        vec![field(
            "",
            format!(
                "The AI agent wants to {} on {} (session {}).",
                a.text(),
                one_line(&a.computer),
                one_line(&a.session_id)
            ),
        )],
        vec![field("Reason: ", one_line(&a.reason))],
    ];
    if !a.path.is_empty() {
        let dest = clean_path(a.shell, &a.path);
        groups.push(if dest == a.path {
            vec![path("Path: ", &a.path)]
        } else {
            vec![path("Destination: ", &dest), path("As sent: ", &a.path)]
        });
    }
    let note = approval_note(&a.note);
    if !note.is_empty() {
        groups.push(vec![field("Agent's note: ", note)]);
    }
    groups
}

/// The header as a terminal `width` columns wide shows it: the groups of
/// [`approval_fields`] with a blank line between them, and long fields wrapped.
fn approval_header(a: &Approval, width: usize) -> String {
    let group = |g: &Vec<HeaderField>| {
        let lines = g.iter().flat_map(|f| wrap_field(f, |s| columns(s) <= width.max(MIN_WIDTH)));
        lines.collect::<Vec<_>>().join("\n")
    };
    approval_fields(a).iter().map(group).collect::<Vec<_>>().join("\n\n")
}

/// Breaks the field's label and value into lines for which `fits` is true,
/// never cutting anything off: a line is broken preferably after a slash, a
/// backslash or a space in its second half, and each further line starts with an arrow.
/// A line holds at least one character even if it does not fit. `fits` must be
/// true for every prefix of a string it is true for.
pub fn wrap_field(f: &HeaderField, fits: impl Fn(&str) -> bool) -> Vec<String> {
    let mut lines = vec![];
    let mut prefix = f.label;
    let all: Vec<char> = f.value.chars().collect();
    let mut rest = &all[..];
    let line = |prefix: &str, r: &[char]| prefix.chars().chain(r.iter().copied()).collect::<String>();
    while !rest.is_empty() && !fits(&line(prefix, rest)) {
        // How many characters fit after the prefix: the rest as a whole does not.
        let (mut lo, mut hi) = (0, rest.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if fits(&line(prefix, &rest[..mid + 1])) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let n = lo.max(1);
        let cut = (n / 2 + 1..=n).rev().find(|i| matches!(rest[i - 1], '\\' | '/' | ' ')).unwrap_or(n);
        lines.push(line(prefix, &rest[..cut]));
        rest = &rest[cut..];
        prefix = MORE;
    }
    if !rest.is_empty() || lines.is_empty() {
        lines.push(line(prefix, rest));
    }
    lines
}

/// `s` escaped like [`visible`], with line breaks and tabs escaped too.
pub fn one_line(s: &str) -> String {
    visible(&s.replace("\r\n", r"\x0d\x0a").replace('\n', r"\x0a").replace('\t', r"\x09"))
}

/// Where the helper of a PC with these scripts writes `p`: a full local path is
/// cleaned as the helper cleans it ("." and ".." parts are resolved, ".." at the
/// root stays there; on Windows slashes become backslashes, while on Linux a
/// backslash is a character like any other); anything else is returned as it
/// is, since the helper refuses it.
pub fn clean_path(shell: Shell, p: &str) -> String {
    match shell {
        Shell::PowerShell => clean_windows_path(p),
        Shell::Bash if p.starts_with('/') => format!("/{}", clean_parts(p).join("/")),
        Shell::Bash | Shell::Unknown => p.into(),
    }
}

fn clean_windows_path(p: &str) -> String {
    let s = p.replace('\\', "/");
    let b = s.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'/' {
        return p.into();
    }
    format!("{}\\{}", &s[..2], clean_parts(&s[3..]).join("\\"))
}

/// The parts between the slashes, with "." and ".." resolved.
fn clean_parts(p: &str) -> Vec<&str> {
    let mut parts = vec![];
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts
}

/// `p` in full, never cut, escaped (line breaks and tabs too, so it stays one
/// path).
fn path_text(p: &str) -> String {
    visible(&p.replace('\r', r"\x0d").replace('\n', r"\x0a").replace('\t', r"\x09"))
}

/// The agent's note on one line, escaped and cut.
pub fn approval_note(note: &str) -> String {
    let n = visible(note).split_whitespace().collect::<Vec<_>>().join(" ");
    match n.char_indices().nth(MAX_NOTE) {
        Some((i, _)) => format!("{}…", &n[..i]),
        None => n,
    }
}

/// The body as an approval shows it, escaped (see [`visible`]) with long runs
/// of spaces and tabs collapsed (and, for a Linux PC, the \r of a CRLF shown:
/// there it is part of the command or the text), and a warning ("" if none). A body of up to
/// 256 KiB is shown whole, however many and however long its lines; a longer
/// one is cut there (at a character boundary), marked, and the warning says
/// how much is shown and to decline unless the supporter has reviewed it in
/// full.
pub fn approval_body(a: &Approval) -> (String, String) {
    let body = &a.body;
    let show = |s: &str| {
        collapse_blanks(&match a.shell {
            Shell::PowerShell => visible(s),
            _ => visible(&s.replace("\r\n", "\\r\n")),
        })
    };
    if body.len() <= MAX_BODY {
        return (show(body), String::new());
    }
    let mut n = MAX_BODY;
    while !body.is_char_boundary(n) {
        n -= 1;
    }
    if body[..n].ends_with('\r') {
        n -= 1; // half of a CRLF would show as \r
    }
    let noun = a.action.noun();
    (
        show(&body[..n]) + "\n… (truncated)",
        format!(
            "Only the first {} KiB ({n} of {} bytes) of the {noun} are shown. Decline unless you have reviewed the full {noun}.",
            MAX_BODY >> 10,
            body.len()
        ),
    )
}

/// Replaces each run of at least [`MIN_BLANK_RUN`] spaces and tabs within a
/// line, and indentation wider than [`MAX_INDENT`] columns, with a marker
/// saying what it was ("[3000 spaces]", "[12 tabs]", "[9 spaces and tabs]").
/// Shorter runs and indentation stay as they are.
fn collapse_blanks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut line_start = true;
    while let Some(c) = rest.chars().next() {
        let run = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if run == 0 {
            // Up to the next blank or line.
            let n = rest.find([' ', '\t', '\n']).unwrap_or(rest.len()).max(c.len_utf8());
            out.push_str(&rest[..n]);
            line_start = c == '\n';
            rest = &rest[n..];
            continue;
        }
        let tabs = rest[..run].matches('\t').count();
        let spaces = run - tabs;
        let keep = if line_start { spaces + 8 * tabs <= MAX_INDENT } else { run < MIN_BLANK_RUN };
        let _ = match (keep, spaces, tabs) {
            (true, ..) => write!(out, "{}", &rest[..run]),
            (_, n, 0) => write!(out, "[{n} spaces]"),
            (_, 0, n) => write!(out, "[{n} tabs]"),
            _ => write!(out, "[{run} spaces and tabs]"),
        };
        line_start = false;
        rest = &rest[run..];
    }
    out
}

/// Escapes control and format characters (except newline and tab) and
/// collapses runs of more than two blank lines into "[N blank lines]". CRLF
/// counts as a newline.
pub fn visible(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let mut b = String::with_capacity(s.len());
    for c in s.chars() {
        let _ = match c {
            '\n' | '\t' | ' '..='~' => {
                b.push(c);
                Ok(())
            }
            '\r' => write!(b, r"\r"),
            '\0'..='\x7f' => write!(b, r"\x{:02x}", c as u32),
            _ if matches!(
                c.general_category(),
                Gc::Control | Gc::Format | Gc::LineSeparator | Gc::ParagraphSeparator
            ) =>
            {
                write!(b, r"\u{:04x}", c as u32)
            }
            _ => {
                b.push(c);
                Ok(())
            }
        };
    }
    let mut out: Vec<String> = vec![];
    let mut blank = 0;
    for l in b.split('\n').map(Some).chain([None]) {
        if l.is_some_and(|l| l.trim().is_empty()) {
            blank += 1;
            continue;
        }
        if blank > 2 {
            out.push(format!("[{blank} blank lines]"));
        } else {
            out.extend(std::iter::repeat_n(String::new(), blank));
        }
        blank = 0;
        out.extend(l.map(String::from));
    }
    out.join("\n")
}

/// What the human supporter confirms before the helpee is asked to set up
/// permanent access.
pub fn permanent_text(r: &PermanentRequest) -> String {
    let mut b = format!(
        "Set up permanent access to {} (session {}) as \"{}\"?",
        one_line(&r.computer),
        one_line(&r.session_id),
        one_line(&r.pc_name)
    );
    if !r.replaces.is_empty() {
        let _ = write!(b, "\n\nThis replaces the PC paired as \"{}\".", one_line(&r.replaces));
    }
    let note = approval_note(&r.note);
    if !note.is_empty() {
        let _ = write!(b, "\n\nAgent's note: {note}");
    }
    b + "\n\nThe helpee will be asked too.\nYes = set up, No = cancel"
}

#[cfg(test)]
#[path = "tests/approval.rs"]
mod tests;
