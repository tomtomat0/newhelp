package supporter

import (
	"fmt"
	"path"
	"strings"
	"unicode"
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
	// pathLineLen is how many characters of a path the header shows per
	// line; a longer path goes on over more lines, always in full.
	pathLineLen = 100
	// pathMore starts each further line of a path in the header. Nothing
	// else in the header starts a line with it, and a path cannot start a
	// line of its own (its line breaks are escaped), so a path cannot pass
	// for a Destination line.
	pathMore = "  ↳ "
)

// Approval is a change the human supporter is asked to approve.
type Approval struct {
	SessionID, Computer string
	// Action is ActionRun or ActionWrite.
	Action string
	// Path is the file a write goes to, exactly as the agent gave it; ""
	// for a run.
	Path string
	// Body is the script, or for a write the path, size and content (see
	// writeApprovalBody).
	Body string
	// Reason is why the helper asks; Note is the agent's note for the helpee.
	Reason, Note string
}

// writeApprovalBody is the Body of a write approval: the path and size, then
// the content if it is UTF-8 text.
func writeApprovalBody(p string, data []byte) string {
	body := fmt.Sprintf("Path: %s\nSize: %d bytes\n\n", p, len(data))
	if !utf8.Valid(data) {
		return body + "(binary data, not shown)"
	}
	return body + string(data)
}

// approvalText is what the supporter reads before approving a change (on
// the terminal; the Windows dialog shows the same parts in its own fields):
// the header (see approvalHeader), then the body, which is shown whole up to
// maxApprovalBody bytes and otherwise cut with a warning to decline unless it
// has been reviewed in full.
func approvalText(a Approval) string {
	noun, label := approvalNoun(a)
	shown, warning := approvalBody(a.Body, noun)
	if warning != "" {
		warning += "\n\n"
	}
	return fmt.Sprintf("%s\n\n%s%s:\n%s\n\nAllow this change?", approvalHeader(a), warning, label, shown)
}

// approvalNoun names an approval's body: "script" or "file", and the same
// capitalised as its label.
func approvalNoun(a Approval) (noun, label string) {
	if a.Action == ActionWrite {
		return "file", "File"
	}
	return "script", "Script"
}

// approvalHeader says who asks for what: the computer, session, action,
// reason, the file a write goes to (in full, and where it ends up once "."
// and ".." are resolved, if that differs) and the agent's note. Everything
// comes from the agent or the helper side, so anything that could make the
// text look different from what is approved (control characters, bidi and
// zero-width characters) is shown as a visible escape, and only the header
// itself starts lines: line breaks in the computer, reason, path and note
// are escaped or removed, and each further line of a long path starts with
// pathMore.
func approvalHeader(a Approval) string {
	var b strings.Builder
	fmt.Fprintf(&b, "The AI agent wants to %s on %s (session %s).\n\nReason: %s",
		oneLine(a.Action), oneLine(a.Computer), oneLine(a.SessionID), oneLine(a.Reason))
	if a.Path != "" {
		b.WriteString("\n\nPath: " + approvalPath(a.Path))
		if dest := cleanPath(a.Path); dest != a.Path {
			b.WriteString("\nDestination: " + approvalPath(dest))
		}
	}
	if n := approvalNote(a.Note); n != "" {
		b.WriteString("\n\nAgent's note: " + n)
	}
	return b.String()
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

// approvalPath shows p in full, never cut: escaped (line breaks and tabs
// too, so it stays one path) and broken into lines of at most pathLineLen
// characters, preferably after a backslash; each further line starts with
// pathMore.
func approvalPath(p string) string {
	p = strings.NewReplacer("\r", `\x0d`, "\n", `\x0a`, "\t", `\x09`).Replace(p)
	r := []rune(visible(p))
	var lines []string
	for len(r) > pathLineLen {
		cut := pathLineLen
		for i := pathLineLen; i > pathLineLen/2; i-- {
			if r[i-1] == '\\' {
				cut = i
				break
			}
		}
		lines = append(lines, string(r[:cut]))
		r = r[cut:]
	}
	lines = append(lines, string(r))
	return strings.Join(lines, "\n"+pathMore)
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

// approvalBody returns body as an approval shows it, escaped (see visible),
// and a warning ("" if none); noun names the body ("script" or "file"). A
// body of up to maxApprovalBody bytes is shown whole, however many and
// however long its lines; a longer one is cut there (at a character
// boundary), marked, and the warning says how much is shown and to decline
// unless the supporter has reviewed it in full.
func approvalBody(body, noun string) (shown, warning string) {
	if len(body) <= maxApprovalBody {
		return visible(body), ""
	}
	n := maxApprovalBody
	for n > 0 && !utf8.RuneStart(body[n]) {
		n--
	}
	if body[n-1] == '\r' { // don't show half of a CRLF as \r
		n--
	}
	return visible(body[:n]) + "\n… (truncated)",
		fmt.Sprintf("Only the first %d KiB (%d of %d bytes) of the %s are shown. Decline unless you have reviewed the full %s.",
			maxApprovalBody>>10, n, len(body), noun, noun)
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
