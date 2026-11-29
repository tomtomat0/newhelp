package winui

import "testing"

func TestCardColors(t *testing.T) {
	p := LightPalette()
	for _, c := range []struct {
		k      CardKind
		fill   uint32
		border uint32
	}{
		{CardSurface, p.Surface, p.Border},
		{CardAccent, p.AccentSurface, p.Accent},
		{CardOutline, p.Background, p.Border},
	} {
		if f, b := cardColors(p, c.k); f != c.fill || b != c.border {
			t.Errorf("kind %d: %x %x", c.k, f, b)
		}
	}
}

func TestSplitTime(t *testing.T) {
	for _, c := range []struct {
		in, stamp, rest string
		ok              bool
	}{
		{"02:44  Geprüft: x", "02:44", "Geprüft: x", true},
		{"02:44 Geprüft", "02:44", "Geprüft", true},
		{"12:03:59  a  b", "12:03:59", "a  b", true},
		{"02:44", "", "02:44", false},
		{"2:44 x", "", "2:44 x", false},
		{"02:4x y", "", "02:4x y", false},
		{"02:44:5 y", "", "02:44:5 y", false},
		{"text", "", "text", false},
		{"", "", "", false},
	} {
		s, r, ok := splitTime(c.in)
		if s != c.stamp || r != c.rest || ok != c.ok {
			t.Errorf("%q: %q %q %v", c.in, s, r, ok)
		}
	}
}
