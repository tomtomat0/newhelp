package helper

import (
	"strings"
	"testing"
)

func TestPrintable(t *testing.T) {
	for in, want := range map[string]string{
		"Grüße, Tom":                 "Grüße, Tom",
		"a\x1b[2Jb\r\n\tc\x7f":       "a[2Jbc",
		"x\u202ay\u202bz\u202c":      "xyz",
		"\u202d1\u202e2":             "12",
		"\u20663\u20674\u2068\u2069": "34",
		"l\u200er\u200fm":            "lrm",
		"ar\u061cab":                 "arab",               // Arabic letter mark
		"\u200b\u2065\u2070":         "\u200b\u2065\u2070", // not bidi controls: kept
	} {
		if got := printable(in); got != want {
			t.Errorf("printable(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestNoteOr(t *testing.T) {
	for _, tc := range []struct{ note, want string }{
		{"Checking sound", "Checking sound"},
		{"", "fallback"},
		{" \x1b\u202e\t", "fallback"},
		{"  padded  ", "padded"},
		{strings.Repeat("ä", 100), strings.Repeat("ä", 80)},
	} {
		if got := noteOr(tc.note, "fallback"); got != tc.want {
			t.Errorf("noteOr(%q) = %q, want %q", tc.note, got, tc.want)
		}
	}
}

func TestPathDetail(t *testing.T) {
	if got := pathDetail(`C:\Users\oma\a.txt`); got != `C:\Users\oma\a.txt` {
		t.Errorf("pathDetail = %q", got)
	}
	long := `C:\` + strings.Repeat("d\u202e", 100) + `\file.txt`
	got := pathDetail(long)
	if n := len([]rune(got)); n != maxNote || !strings.HasPrefix(got, "…") || !strings.HasSuffix(got, `d\file.txt`) || strings.ContainsRune(got, '\u202e') {
		t.Errorf("pathDetail(long) = %q (%d characters)", got, n)
	}
}
