package helper

import (
	"strings"
	"unicode"
	"unicode/utf8"
)

// maxNote is the most characters of a note the helpee is shown.
const maxNote = 80

// printable drops control characters (escape sequences, carriage returns)
// and bidirectional controls (embeddings, overrides, isolates and the
// left-to-right, right-to-left and Arabic letter marks) from text the
// supporter controls, so it can't rewrite the console or make text read
// differently than it is.
func printable(s string) string {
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

// noteOr returns the note the supporter sent with a request, made printable,
// trimmed and cut to maxNote characters, for the helpee's activity list; if
// nothing is left of it, it returns fallback.
func noteOr(note, fallback string) string {
	note = strings.TrimSpace(printable(note))
	if r := []rune(note); len(r) > maxNote {
		note = strings.TrimSpace(string(r[:maxNote]))
	}
	if note == "" {
		return fallback
	}
	return note
}

// pathDetail makes a path fit the helpee's activity list: printable, and
// cut to maxNote characters keeping its end (the file name), marked with "…".
func pathDetail(p string) string {
	p = printable(p)
	if utf8.RuneCountInString(p) <= maxNote {
		return p
	}
	r := []rune(p)
	return "…" + string(r[len(r)-(maxNote-1):])
}
