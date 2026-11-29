package winui

import "testing"

func TestPaletteTokens(t *testing.T) {
	type tok struct {
		name      string
		got, want uint32
	}
	l, d := LightPalette(), DarkPalette()
	for _, c := range []tok{
		{"L background", l.Background, RGB(0xFF, 0xFF, 0xFF)},
		{"L surface", l.Surface, RGB(0xF6, 0xF8, 0xFA)},
		{"L accentSurface", l.AccentSurface, RGB(0xF3, 0xF8, 0xFE)},
		{"L border", l.Border, RGB(0xD0, 0xD7, 0xDE)},
		{"L divider", l.Divider, RGB(0xEA, 0xEE, 0xF2)},
		{"L text", l.Text, RGB(0x1F, 0x23, 0x28)},
		{"L muted", l.Muted, RGB(0x57, 0x60, 0x6A)},
		{"L accent", l.Accent, RGB(0x1A, 0x73, 0xE8)},
		{"L onAccent", l.OnAccent, RGB(0xFF, 0xFF, 0xFF)},
		{"L success", l.Success, RGB(0x1A, 0x7F, 0x37)},
		{"L successBG", l.SuccessBG, RGB(0xDA, 0xFB, 0xE1)},
		{"L successText", l.SuccessText, RGB(0x11, 0x63, 0x29)},
		{"L danger", l.Danger, RGB(0xCF, 0x22, 0x2E)},
		{"L disabledText", l.DisabledText, RGB(0x8C, 0x95, 0x9F)},
		{"L disabledBorder", l.DisabledBorder, RGB(0xE1, 0xE4, 0xE8)},
		{"D background", d.Background, RGB(0x1F, 0x1F, 0x1F)},
		{"D surface", d.Surface, RGB(0x2A, 0x2A, 0x2A)},
		{"D accentSurface", d.AccentSurface, RGB(0x1C, 0x2B, 0x3F)},
		{"D border", d.Border, RGB(0x3D, 0x3D, 0x3D)},
		{"D divider", d.Divider, RGB(0x33, 0x33, 0x33)},
		{"D text", d.Text, RGB(0xF0, 0xF0, 0xF0)},
		{"D muted", d.Muted, RGB(0xA8, 0xA8, 0xA8)},
		{"D accent", d.Accent, RGB(0x4C, 0x8D, 0xF6)},
		{"D onAccent", d.OnAccent, RGB(0xFF, 0xFF, 0xFF)},
		{"D success", d.Success, RGB(0x3F, 0xB9, 0x50)},
		{"D successBG", d.SuccessBG, RGB(0x12, 0x36, 0x1F)},
		{"D successText", d.SuccessText, RGB(0x7E, 0xE2, 0xA8)},
		{"D danger", d.Danger, RGB(0xF8, 0x51, 0x49)},
		{"D disabledText", d.DisabledText, RGB(0x6E, 0x6E, 0x6E)},
		{"D disabledBorder", d.DisabledBorder, RGB(0x33, 0x33, 0x33)},
	} {
		if c.got != c.want {
			t.Errorf("%s = %#08x, want %#08x", c.name, c.got, c.want)
		}
	}
	if l.Dark || l.HighContrast || !d.Dark || d.HighContrast {
		t.Errorf("flags: light %+v dark %+v", l, d)
	}
	if RGB(0x11, 0x22, 0x33) != 0x00332211 {
		t.Errorf("RGB is not 0x00BBGGRR")
	}
}

func TestChoosePalette(t *testing.T) {
	sys := func(i int) uint32 { return uint32(0x100 + i) }
	if p := choosePalette(false, true, sys); p != LightPalette() {
		t.Errorf("light: got %+v", p)
	}
	if p := choosePalette(false, false, sys); p != DarkPalette() {
		t.Errorf("dark: got %+v", p)
	}
	for _, light := range []bool{true, false} {
		p := choosePalette(true, light, sys)
		if !p.HighContrast {
			t.Fatalf("not high contrast: %+v", p)
		}
		for _, c := range []struct {
			name      string
			got, want uint32
		}{
			{"background", p.Background, sys(sysColorWindow)},
			{"text", p.Text, sys(sysColorWindowText)},
			{"accent", p.Accent, sys(sysColorHighlight)},
			{"onAccent", p.OnAccent, sys(sysColorHighlightText)},
			{"disabledText", p.DisabledText, sys(sysColorGrayText)},
			{"surface", p.Surface, sys(sysColorBtnFace)},
		} {
			if c.got != c.want {
				t.Errorf("%s = %#x, want %#x", c.name, c.got, c.want)
			}
		}
	}
}

func TestChooseFaceFallback(t *testing.T) {
	none := func(string) bool { return false }
	for _, display := range []bool{true, false} {
		if got := chooseFace(display, none); got != "Segoe UI" {
			t.Errorf("display=%v none installed: %q", display, got)
		}
	}
	has := func(f string) bool { return f == "Segoe UI Variable Display" || f == "Segoe UI Variable Text" }
	if got := chooseFace(true, has); got != "Segoe UI Variable Display" {
		t.Errorf("display: %q", got)
	}
	if got := chooseFace(false, has); got != "Segoe UI Variable Text" {
		t.Errorf("text: %q", got)
	}
	onlyText := func(f string) bool { return f == "Segoe UI Variable Text" }
	if got := chooseFace(true, onlyText); got != "Segoe UI" {
		t.Errorf("display without display face: %q", got)
	}
}
