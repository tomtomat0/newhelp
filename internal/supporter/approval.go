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
	// An approval shows at most maxApprovalScript characters of a script or
	// file, in at most maxApprovalLines lines of at most maxApprovalLineLen
	// characters: a message box does not scroll.
	maxApprovalScript  = 1500
	maxApprovalLines   = 40
	maxApprovalLineLen = 100
	// maxApprovalNote is how many characters of the agent's note are shown.
	maxApprovalNote = 200
	// pathLineLen is how many characters of a path the header shows per
	// line; a longer path goes on over more lines, always in full.
	pathLineLen = 100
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

// approvalText is what the supporter reads before approving a change: a
// header with the computer, session, action, reason, the file a write goes to
// (in full, and where it ends up once "." and ".." are resolved, if that
// differs) and the agent's note, then the body. Everything comes from the
// agent or the helper side, so anything that could make the text look
// different from what is approved (control characters, bidi and zero-width
// characters, screens of blank lines) is shown as a visible escape. A body
// that does not fit is cut, with a warning to decline unless it has been
// reviewed in full; the path never is.
func approvalText(a Approval) string {
	noun, label := "script", "Script"
	if a.Action == ActionWrite {
		noun, label = "file", "File"
	}
	shown, warning := approvalBody(a.Body, noun)
	if warning != "" {
		warning += " Decline unless you have reviewed the full " + noun + ".\n\n"
	}
	target := ""
	if a.Path != "" {
		target = "Path: " + approvalPath(a.Path) + "\n"
		if dest := cleanPath(a.Path); dest != a.Path {
			target += "Destination: " + approvalPath(dest) + "\n"
		}
		target += "\n"
	}
	note := ""
	if n := approvalNote(a.Note); n != "" {
		note = "Agent's note: " + n + "\n\n"
	}
	return fmt.Sprintf("The AI agent wants to %s on %s (session %s).\n\nReason: %s\n\n%s%s%s%s:\n%s\n\nAllow this change?",
		visible(a.Action), visible(a.Computer), a.SessionID, visible(a.Reason), target, note, warning, label, shown)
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
// characters, preferably after a backslash; each further line is indented
// by two spaces.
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
	return strings.Join(lines, "\n  ")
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

// approvalBody returns the part of body an approval shows, and what was
// left out ("" if nothing); noun names the body ("script" or "file"). The
// body is cut to maxApprovalScript characters, then to maxApprovalLines lines,
// and each line longer than maxApprovalLineLen characters is cut with a
// marker saying how much is missing.
func approvalBody(body, noun string) (shown, warning string) {
	allLines := strings.Count(visible(body), "\n") + 1
	chars := utf8.RuneCountInString(body)
	charsCut := chars > maxApprovalScript
	if charsCut {
		body = string([]rune(body)[:maxApprovalScript])
	}
	lines := strings.Split(visible(body), "\n")
	linesCut := len(lines) > maxApprovalLines
	if linesCut {
		lines = lines[:maxApprovalLines]
	}
	longCut := false
	for i, l := range lines {
		if r := []rune(l); len(r) > maxApprovalLineLen {
			lines[i] = fmt.Sprintf("%s…[+%d chars]", string(r[:maxApprovalLineLen]), len(r)-maxApprovalLineLen)
			longCut = true
		}
	}
	shown = strings.Join(lines, "\n")
	switch {
	case linesCut:
		shown += "\n… (truncated)"
	case charsCut:
		shown += "… (truncated)"
	}

	if !linesCut && !longCut {
		if charsCut {
			warning = fmt.Sprintf("Only the first %d of %d characters are shown.", maxApprovalScript, chars)
		}
		return shown, warning
	}
	var detail strings.Builder
	fmt.Fprintf(&detail, "%d of %d lines", len(lines), allLines)
	if longCut {
		detail.WriteString(", long lines cut")
	}
	if charsCut {
		fmt.Fprintf(&detail, ", the first %d of %d characters", maxApprovalScript, chars)
	}
	return shown, fmt.Sprintf("Only part of the %s is shown (%s).", noun, detail.String())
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
