package supporter

import (
	"encoding/hex"
	"fmt"
	"path"
	"sort"
	"strings"
	"unicode"
	"unicode/utf16"
	"unicode/utf8"
)

// Actions an Approval asks about.
const (
	ActionRun   = "run a PowerShell script"
	ActionWrite = "write a file"
)

const (
	// maxApprovalBody is how many bytes of a script or file an approval
	// shows; the rest is cut, with a warning.
	maxApprovalBody = 256 << 10
	// maxApprovalNote is how many characters of the agent's note are shown.
	maxApprovalNote = 200
	// pathLineLen is how many characters a line of a path has at most in
	// the terminal's header (label included); a longer path goes on over
	// more lines, always in full.
	pathLineLen = 100
	// headerMore starts each further line of a wrapped header field. No
	// value can start a line of its own (its line breaks are escaped), so a
	// path cannot pass for a Destination line or any other field.
	headerMore = "  ↳ "

	// A run of at least minBlankRun spaces and tabs inside a line of a body,
	// or indentation wider than maxIndent columns (a tab counts as 8), is
	// shown as a marker like "[3000 spaces]", so it cannot push the rest of
	// the line out of view.
	minBlankRun = 8
	maxIndent   = 32
)

// Approval is a change the human supporter is asked to approve.
type Approval struct {
	SessionID, Computer string
	// Action is ActionRun or ActionWrite.
	Action string
	// Path is the file a write goes to, exactly as the agent gave it; ""
	// for a run.
	Path string
	// Body is the script, or for a write the size and content (see
	// writeApprovalBody).
	Body string
	// Reason is why the helper asks; Note is the agent's note for the helpee.
	Reason, Note string
}

// maxApprovalHex is how many bytes of a file that is not text a write
// approval shows, as hex.
const maxApprovalHex = 256

// writeApprovalBody is the Body of a write approval: the size, then the
// content: UTF-8 text as it is, UTF-16 text with a byte order mark decoded
// (the size line says so), and anything else as a hex dump of its first
// maxApprovalHex bytes. The path is in the header. Only what is shown
// changes: the approval is bound to the bytes as sent.
func writeApprovalBody(data []byte) string {
	if utf8.Valid(data) {
		return fmt.Sprintf("Size: %d bytes\n\n", len(data)) + string(data)
	}
	if text, order, ok := decodeUTF16(data); ok {
		return fmt.Sprintf("Size: %d bytes, UTF-16 %s text (shown decoded)\n\n", len(data), order) + text
	}
	n := min(len(data), maxApprovalHex)
	what := fmt.Sprintf("all %d bytes", n)
	if n < len(data) {
		what = fmt.Sprintf("the first %d of %d bytes", n, len(data))
	}
	body := fmt.Sprintf("Size: %d bytes\n\nNot UTF-8 text; %s as hex:\n", len(data), what) +
		strings.TrimSuffix(hex.Dump(data[:n]), "\n")
	if n < len(data) {
		body += fmt.Sprintf("\n… (%d more bytes not shown)", len(data)-n)
	}
	return body
}

// decodeUTF16 decodes data that starts with a UTF-16 byte order mark and
// has an even length, without the mark; order is "LE" or "BE". ok is false
// for anything else. Unpaired surrogates become U+FFFD.
func decodeUTF16(data []byte) (text, order string, ok bool) {
	if len(data) < 2 || len(data)%2 != 0 {
		return "", "", false
	}
	var get func(b []byte) uint16
	switch {
	case data[0] == 0xff && data[1] == 0xfe:
		order, get = "LE", func(b []byte) uint16 { return uint16(b[0]) | uint16(b[1])<<8 }
	case data[0] == 0xfe && data[1] == 0xff:
		order, get = "BE", func(b []byte) uint16 { return uint16(b[0])<<8 | uint16(b[1]) }
	default:
		return "", "", false
	}
	units := make([]uint16, 0, len(data)/2-1)
	for i := 2; i < len(data); i += 2 {
		units = append(units, get(data[i:]))
	}
	return string(utf16.Decode(units)), order, true
}

// approvalText is what the supporter reads before approving a change (on
// the terminal; the Windows dialog shows the same parts in its own fields):
// the header (see approvalHeader), then the body under its title (see
// approvalTitle), which is shown whole up to maxApprovalBody bytes and
// otherwise cut with a warning to decline unless it has been reviewed in
// full.
func approvalText(a Approval) string {
	noun, _ := approvalNoun(a)
	shown, warning := approvalBody(a.Body, noun)
	if warning != "" {
		warning += "\n\n"
	}
	return fmt.Sprintf("%s\n\n%s%s\n%s\n\nAllow this change?", approvalHeader(a), warning, approvalTitle(a), shown)
}

// approvalNoun names an approval's body: "script" or "file", and the same
// capitalised as its label.
func approvalNoun(a Approval) (noun, label string) {
	if a.Action == ActionWrite {
		return "file", "File"
	}
	return "script", "Script"
}

// approvalTitle is the line above the body: its label with how many lines
// and bytes the whole body has, as "Script (72 lines, 6.3 KB):".
func approvalTitle(a Approval) string {
	_, label := approvalNoun(a)
	lines := strings.Count(a.Body, "\n") + 1
	unit := "lines"
	if lines == 1 {
		unit = "line"
	}
	return fmt.Sprintf("%s (%d %s, %s):", label, lines, unit, formatSize(len(a.Body)))
}

// formatSize is n bytes for people: "512 bytes", "6.3 KB", "1.5 MB"
// (1 KB = 1024 bytes).
func formatSize(n int) string {
	switch {
	case n < 1<<10:
		return fmt.Sprintf("%d bytes", n)
	case n < 1<<20:
		return fmt.Sprintf("%.1f KB", float64(n)/(1<<10))
	}
	return fmt.Sprintf("%.1f MB", float64(n)/(1<<20))
}

// headerField is one labelled line of an approval's header, before it is
// wrapped. path marks a path, which the terminal header wraps; other fields
// stay on one line there.
type headerField struct {
	label, value string
	path         bool
}

// approvalFields are the parts of a's header, in groups: who asks for what,
// the reason, the file a write goes to and the agent's note. A write whose
// path ends up elsewhere once "." and ".." are resolved shows first that
// Destination and then the path as the agent sent it; otherwise just the
// Path. Everything comes from the agent or the helper side, so anything that
// could make the text look different from what is approved (control
// characters, bidi and zero-width characters) is a visible escape, and no
// value can start a line of its own: line breaks are escaped (the note's
// are removed).
func approvalFields(a Approval) [][]headerField {
	groups := [][]headerField{
		{{value: fmt.Sprintf("The AI agent wants to %s on %s (session %s).",
			oneLine(a.Action), oneLine(a.Computer), oneLine(a.SessionID))}},
		{{label: "Reason: ", value: oneLine(a.Reason)}},
	}
	if a.Path != "" {
		if dest := cleanPath(a.Path); dest != a.Path {
			groups = append(groups, []headerField{
				{label: "Destination: ", value: pathText(dest), path: true},
				{label: "As sent: ", value: pathText(a.Path), path: true},
			})
		} else {
			groups = append(groups, []headerField{{label: "Path: ", value: pathText(a.Path), path: true}})
		}
	}
	if n := approvalNote(a.Note); n != "" {
		groups = append(groups, []headerField{{label: "Agent's note: ", value: n}})
	}
	return groups
}

// approvalHeader is the header as the terminal shows it: the groups of
// approvalFields with a blank line between them, and paths wrapped into
// lines of at most pathLineLen characters (see wrapField).
func approvalHeader(a Approval) string {
	fits := func(s string) bool { return utf8.RuneCountInString(s) <= pathLineLen }
	var groups []string
	for _, g := range approvalFields(a) {
		var lines []string
		for _, f := range g {
			if f.path {
				lines = append(lines, wrapField(f, fits)...)
			} else {
				lines = append(lines, f.label+f.value)
			}
		}
		groups = append(groups, strings.Join(lines, "\n"))
	}
	return strings.Join(groups, "\n\n")
}

// wrapField breaks the field's label and value into lines for which fits is
// true, never cutting anything off: a line is broken preferably after a
// backslash or a space in its second half, and each further line starts
// with headerMore. A line holds at least one character even if it does not
// fit. fits must be true for every prefix of a string it is true for.
func wrapField(f headerField, fits func(string) bool) []string {
	var lines []string
	prefix := f.label
	r := []rune(f.value)
	for len(r) > 0 && !fits(prefix+string(r)) {
		// n is how many characters fit after prefix (r as a whole does not).
		n := max(sort.Search(len(r), func(i int) bool { return !fits(prefix + string(r[:i+1])) }), 1)
		cut := n
		for i := n; i > n/2; i-- {
			if r[i-1] == '\\' || r[i-1] == ' ' {
				cut = i
				break
			}
		}
		lines = append(lines, prefix+string(r[:cut]))
		r = r[cut:]
		prefix = headerMore
	}
	if len(r) > 0 || len(lines) == 0 {
		lines = append(lines, prefix+string(r))
	}
	return lines
}

// oneLine is s escaped like visible, with line breaks and tabs escaped too.
func oneLine(s string) string {
	return visible(strings.NewReplacer("\r\n", `\x0d\x0a`, "\n", `\x0a`, "\t", `\x09`).Replace(s))
}

// cleanPath is where the helper writes p: a full local path is cleaned as
// the helper's checkPath cleans it (slashes become backslashes, "." and ".."
// parts are resolved, ".." at the root stays there); anything else is
// returned as it is, since the helper refuses it.
func cleanPath(p string) string {
	s := strings.ReplaceAll(p, `\`, "/")
	if len(s) < 3 || !('a' <= s[0] && s[0] <= 'z' || 'A' <= s[0] && s[0] <= 'Z') || s[1] != ':' || s[2] != '/' {
		return p
	}
	return s[:2] + strings.ReplaceAll(path.Clean(s[2:]), "/", `\`)
}

// pathText is p in full, never cut, escaped (line breaks and tabs too, so it
// stays one path).
func pathText(p string) string {
	return visible(strings.NewReplacer("\r", `\x0d`, "\n", `\x0a`, "\t", `\x09`).Replace(p))
}

// approvalNote is the agent's note on one line, escaped and cut to
// maxApprovalNote characters.
func approvalNote(note string) string {
	n := strings.Join(strings.Fields(visible(note)), " ")
	if r := []rune(n); len(r) > maxApprovalNote {
		n = string(r[:maxApprovalNote]) + "…"
	}
	return n
}

// approvalBody returns body as an approval shows it, escaped (see visible)
// with long runs of spaces and tabs collapsed (see collapseBlanks), and a
// warning ("" if none); noun names the body ("script" or "file"). A body of
// up to maxApprovalBody bytes is shown whole, however many and however long
// its lines; a longer one is cut there (at a character boundary), marked,
// and the warning says how much is shown and to decline unless the
// supporter has reviewed it in full.
func approvalBody(body, noun string) (shown, warning string) {
	if len(body) <= maxApprovalBody {
		return collapseBlanks(visible(body)), ""
	}
	n := maxApprovalBody
	for n > 0 && !utf8.RuneStart(body[n]) {
		n--
	}
	if n > 0 && body[n-1] == '\r' { // don't show half of a CRLF as \r
		n--
	}
	return collapseBlanks(visible(body[:n])) + "\n… (truncated)",
		fmt.Sprintf("Only the first %d KiB (%d of %d bytes) of the %s are shown. Decline unless you have reviewed the full %s.",
			maxApprovalBody>>10, n, len(body), noun, noun)
}

// collapseBlanks replaces each run of at least minBlankRun spaces and tabs
// within a line of s, and indentation wider than maxIndent columns, with a
// marker saying what it was ("[3000 spaces]", "[12 tabs]", "[9 spaces and
// tabs]"), so text after it cannot be pushed out of view. Shorter runs and
// indentation stay as they are.
func collapseBlanks(s string) string {
	if !strings.Contains(s, "        ") && !strings.Contains(s, "\t") {
		return s // the common case: nothing to collapse
	}
	var b strings.Builder
	b.Grow(len(s))
	lineStart := true
	for i := 0; i < len(s); {
		c := s[i]
		if c != ' ' && c != '\t' {
			b.WriteByte(c)
			lineStart = c == '\n'
			i++
			continue
		}
		j, spaces, tabs := i, 0, 0
		for ; j < len(s) && (s[j] == ' ' || s[j] == '\t'); j++ {
			if s[j] == ' ' {
				spaces++
			} else {
				tabs++
			}
		}
		keep := spaces+tabs < minBlankRun
		if lineStart {
			keep = spaces+8*tabs <= maxIndent
		}
		if keep {
			b.WriteString(s[i:j])
		} else {
			b.WriteString(blankMarker(spaces, tabs))
		}
		lineStart = false
		i = j
	}
	return b.String()
}

func blankMarker(spaces, tabs int) string {
	switch {
	case tabs == 0:
		return fmt.Sprintf("[%d spaces]", spaces)
	case spaces == 0:
		return fmt.Sprintf("[%d tabs]", tabs)
	}
	return fmt.Sprintf("[%d spaces and tabs]", spaces+tabs)
}

// visible escapes control and format characters (except newline and tab) and
// collapses runs of more than two blank lines into "[N blank lines]". CRLF
// counts as a newline.
func visible(s string) string {
	s = strings.ReplaceAll(s, "\r\n", "\n")
	var b strings.Builder
	for _, r := range s {
		switch {
		case r == '\n' || r == '\t':
			b.WriteRune(r)
		case r == '\r':
			b.WriteString(`\r`)
		case r < 0x20 || r == 0x7f:
			fmt.Fprintf(&b, `\x%02x`, r)
		case unicode.IsControl(r) || unicode.In(r, unicode.Cf, unicode.Zl, unicode.Zp):
			fmt.Fprintf(&b, `\u%04x`, r)
		default:
			b.WriteRune(r)
		}
	}

	lines := strings.Split(b.String(), "\n")
	out := make([]string, 0, len(lines))
	blank := 0
	flush := func() {
		if blank > 2 {
			out = append(out, fmt.Sprintf("[%d blank lines]", blank))
		} else {
			for range blank {
				out = append(out, "")
			}
		}
		blank = 0
	}
	for _, l := range lines {
		if strings.TrimSpace(l) == "" {
			blank++
			continue
		}
		flush()
		out = append(out, l)
	}
	flush()
	return strings.Join(out, "\n")
}

// permanentText is what the human supporter confirms before the helpee is
// asked to set up permanent access (r's fields come from the agent and the
// helper, so they are escaped, on one line each).
func permanentText(r PermanentRequest) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Set up permanent access to %s (session %s) as \"%s\"?",
		oneLine(r.Computer), oneLine(r.SessionID), oneLine(r.PCName))
	if r.Replaces != "" {
		fmt.Fprintf(&b, "\n\nThis replaces the PC paired as \"%s\".", oneLine(r.Replaces))
	}
	if n := approvalNote(r.Note); n != "" {
		b.WriteString("\n\nAgent's note: " + n)
	}
	b.WriteString("\n\nThe helpee will be asked too.\nYes = set up, No = cancel")
	return b.String()
}
