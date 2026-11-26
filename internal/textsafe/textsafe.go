// Package textsafe makes text from the supporter or the agent fit to show
// the helpee: no control or bidirectional characters, cut to a length.
// The helper's window, console and activity log and the permanent-access
// setup (internal/install) all use it.
package textsafe

import (
	"strings"
	"unicode"
)

// Printable drops control characters (escape sequences, carriage returns)
// and bidirectional controls (embeddings, overrides, isolates and the
// left-to-right, right-to-left and Arabic letter marks) from text the
// supporter controls, so it can't rewrite the console or make text read
// differently than it is.
func Printable(s string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case unicode.IsControl(r),
			r >= 0x202A && r <= 0x202E,
			r >= 0x2066 && r <= 0x2069,
			r == 0x200E, r == 0x200F, r == 0x061C:
			return -1
		}
		return r
	}, s)
}

// Cut returns s made Printable, trimmed and cut to at most max characters
// (runes), trimmed again.
func Cut(s string, max int) string {
	s = strings.TrimSpace(Printable(s))
	if r := []rune(s); len(r) > max {
		s = strings.TrimSpace(string(r[:max]))
	}
	return s
}
