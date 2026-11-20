package i18n

import "testing"

func TestLangFromID(t *testing.T) {
	tests := []struct {
		id   uint16
		want string
	}{
		{0x0407, "de"}, // de-DE
		{0x0807, "de"}, // de-CH
		{0x0c07, "de"}, // de-AT
		{0x0409, "en"}, // en-US
		{0x040c, "en"}, // fr-FR falls back to English
		{0, "en"},
	}
	for _, tt := range tests {
		if got := langFromID(tt.id); got != tt.want {
			t.Errorf("langFromID(%#04x) = %q, want %q", tt.id, got, tt.want)
		}
	}
}

func TestDetect(t *testing.T) {
	if got := Detect(); got != "de" && got != "en" {
		t.Fatalf("Detect() = %q", got)
	}
}
