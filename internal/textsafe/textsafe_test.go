package textsafe

import (
	"strings"
	"testing"
)

func TestPrintable(t *testing.T) {
	for in, want := range map[string]string{
		"Grüße, Tom":           "Grüße, Tom",
		"a\x1b[2Jb\r\n\tc\x7f": "a[2Jbc",
		"x‪y‫z‬":               "xyz",
		"‭1‮2":                 "12",
		"⁦3⁧4⁨⁩":               "34",
		"l‎r‏m":                "lrm",
		"ar؜ab":                "arab", // Arabic letter mark
		"​⁥⁰":                  "​⁥⁰",  // not bidi controls: kept
	} {
		if got := Printable(in); got != want {
			t.Errorf("Printable(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestCut(t *testing.T) {
	for _, tc := range []struct {
		in   string
		max  int
		want string
	}{
		{"Müller office", 40, "Müller office"},
		{"  padded \x1b ", 40, "padded"},
		{" \x1b‮\t", 40, ""},
		{strings.Repeat("ä", 100), 80, strings.Repeat("ä", 80)},
		{strings.Repeat("ä", 39) + " x", 40, strings.Repeat("ä", 39)}, // trimmed after the cut
		{"⁦PC\x07 " + strings.Repeat("ä", 50), 40, "PC " + strings.Repeat("ä", 37)},
	} {
		if got := Cut(tc.in, tc.max); got != tc.want {
			t.Errorf("Cut(%q, %d) = %q, want %q", tc.in, tc.max, got, tc.want)
		}
	}
}
