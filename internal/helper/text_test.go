package helper

import (
	"strings"
	"testing"
)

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
