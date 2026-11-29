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

// TestChooseFontSemiboldFallback: without Segoe UI Variable, weight-600
// styles use the "Segoe UI Semibold" face at normal weight instead of a
// synthesised bold of Segoe UI.
func TestChooseFontSemiboldFallback(t *testing.T) {
	win10 := func(f string) bool { return f == "Segoe UI" || f == "Segoe UI Semibold" }
	for _, s := range []TextStyle{StyleTitle, StyleHeading, StyleCode, styleButton} {
		face, weight := chooseFont(specOf(s), win10)
		if face != "Segoe UI Semibold" || weight != 400 {
			t.Errorf("style %d on Windows 10: %q %d, want Segoe UI Semibold 400", s, face, weight)
		}
	}
	for _, s := range []TextStyle{StyleBody, StyleSmall} {
		face, weight := chooseFont(specOf(s), win10)
		if face != "Segoe UI" || weight != 400 {
			t.Errorf("style %d on Windows 10: %q %d", s, face, weight)
		}
	}
	if face, weight := chooseFont(specOf(StyleMono), win10); face != "Consolas" || weight != 400 {
		t.Errorf("mono: %q %d", face, weight)
	}
	win11 := func(f string) bool { return true }
	if face, weight := chooseFont(specOf(StyleTitle), win11); face != "Segoe UI Variable Display" || weight != 600 {
		t.Errorf("title on Windows 11: %q %d", face, weight)
	}
	if face, weight := chooseFont(specOf(styleButton), win11); face != "Segoe UI Variable Text" || weight != 600 {
		t.Errorf("button on Windows 11: %q %d", face, weight)
	}
	// No Semibold face either: Segoe UI at 600 (synthesised).
	bare := func(f string) bool { return f == "Segoe UI" }
	if face, weight := chooseFont(specOf(StyleHeading), bare); face != "Segoe UI" || weight != 600 {
		t.Errorf("heading without Semibold face: %q %d", face, weight)
	}
	if sp := specOf(styleButton); sp.dips != 14 || sp.weight != 600 {
		t.Errorf("button style %+v, want 14 DIPs semibold", sp)
	}
}

// TestFrameAttrs: high contrast resets the caption colour to the default
// instead of leaving the last palette's colour.
func TestFrameAttrs(t *testing.T) {
	find := func(attrs []frameAttr, a uint32) (uint32, bool) {
		for _, x := range attrs {
			if x.attr == a {
				return x.val, true
			}
		}
		return 0, false
	}
	l := LightPalette()
	if v, ok := find(frameAttrs(l), 35); !ok || v != l.Background {
		t.Errorf("light caption colour %#x %v", v, ok)
	}
	if v, ok := find(frameAttrs(DarkPalette()), 20); !ok || v != 1 {
		t.Errorf("dark mode attribute %#x %v", v, ok)
	}
	hc := HighContrastPalette(func(i int) uint32 { return uint32(i) })
	if v, ok := find(frameAttrs(hc), 35); !ok || v != 0xFFFFFFFF {
		t.Errorf("high contrast caption colour %#x %v, want DWMWA_COLOR_DEFAULT", v, ok)
	}
	if v, ok := find(frameAttrs(hc), 33); !ok || v != 2 {
		t.Errorf("corner preference %#x %v", v, ok)
	}
}
