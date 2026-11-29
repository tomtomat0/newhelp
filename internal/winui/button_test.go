package winui

import "testing"

func testPalettes() map[string]Palette {
	return map[string]Palette{
		"light": LightPalette(),
		"dark":  DarkPalette(),
		"hc":    HighContrastPalette(func(i int) uint32 { return uint32(0x101010 * (i + 1)) }),
	}
}

var allKinds = []ButtonKind{Secondary, Primary, Danger, Choice}

func TestButtonColorsDisabledDiffer(t *testing.T) {
	for name, p := range testPalettes() {
		for _, k := range allKinds {
			ef, _, et := buttonColors(p, k, buttonState{})
			df, _, dt := buttonColors(p, k, buttonState{Disabled: true})
			if ef == df && et == dt {
				t.Errorf("%s kind %d: disabled (fill %#x, text %#x) looks like enabled", name, k, df, dt)
			}
			if dt != p.DisabledText {
				t.Errorf("%s kind %d: disabled text %#x, want DisabledText %#x", name, k, dt, p.DisabledText)
			}
			// Hover or press on a disabled button changes nothing.
			hf, _, ht := buttonColors(p, k, buttonState{Disabled: true, Hover: true, Pressed: true})
			if hf != df || ht != dt {
				t.Errorf("%s kind %d: disabled hover/pressed differs", name, k)
			}
		}
	}
}

func TestButtonColorsKinds(t *testing.T) {
	for name, p := range testPalettes() {
		if f, _, tx := buttonColors(p, Primary, buttonState{}); f != p.Accent || tx != p.OnAccent {
			t.Errorf("%s primary: fill %#x text %#x", name, f, tx)
		}
		if f, b, _ := buttonColors(p, Secondary, buttonState{}); f != p.Surface || b != p.Border {
			t.Errorf("%s secondary: fill %#x border %#x", name, f, b)
		}
		if _, b, tx := buttonColors(p, Danger, buttonState{}); b != p.Danger || tx != p.Danger {
			t.Errorf("%s danger: border %#x text %#x", name, b, tx)
		}
		if f, _, _ := buttonColors(p, Danger, buttonState{}); f != p.Background {
			t.Errorf("%s danger fill %#x, want background", name, f)
		}
		for _, k := range allKinds {
			rest, _, _ := buttonColors(p, k, buttonState{})
			hover, hb, _ := buttonColors(p, k, buttonState{Hover: true})
			pressed, _, _ := buttonColors(p, k, buttonState{Hover: true, Pressed: true})
			if p.HighContrast {
				if hb != p.Accent {
					t.Errorf("%s kind %d: hover border %#x, want Accent", name, k, hb)
				}
				continue
			}
			if hover == rest || pressed == rest || pressed == hover {
				t.Errorf("%s kind %d: rest %#x hover %#x pressed %#x not all different", name, k, rest, hover, pressed)
			}
		}
	}
}

// TestHighContrastSystemColoursOnly: in high contrast every colour a
// button uses is one of the palette's (system) tokens.
func TestHighContrastSystemColoursOnly(t *testing.T) {
	p := testPalettes()["hc"]
	ok := map[uint32]bool{p.Background: true, p.Surface: true, p.Text: true, p.Accent: true,
		p.OnAccent: true, p.DisabledText: true, p.DisabledBorder: true}
	for _, k := range allKinds {
		for _, s := range []buttonState{{}, {Hover: true}, {Pressed: true}, {Disabled: true}, {Focus: true}} {
			f, b, tx := buttonColors(p, k, s)
			for _, c := range []uint32{f, b, tx} {
				if !ok[c] {
					t.Errorf("kind %d state %+v: colour %#x is not a system colour", k, s, c)
				}
			}
			// A highlight fill stands out from the window on its own.
			if b == f && f != p.Accent {
				t.Errorf("kind %d state %+v: border same as fill (no visible border)", k, s)
			}
		}
	}
}

func TestShade(t *testing.T) {
	if got := shade(RGB(200, 100, 50), 0.5, false); got != RGB(100, 50, 25) {
		t.Errorf("darken: %#x", got)
	}
	if got := shade(RGB(0, 100, 200), 0.5, true); got != RGB(128, 178, 228) {
		t.Errorf("lighten: %#x", got)
	}
}

// TestCheckColors: the unchecked box border is DisabledText (the mockup's
// #8C959F in light), the window-text border in high contrast; disabled
// boxes keep the disabled border; checked is an accent box.
func TestCheckColors(t *testing.T) {
	for name, p := range testPalettes() {
		_, border, _, text := checkColors(p, false, buttonState{})
		want := p.DisabledText
		if p.HighContrast {
			want = p.Border
		}
		if border != want || text != p.Text {
			t.Errorf("%s unchecked: border %#x text %#x, want %#x / %#x", name, border, text, want, p.Text)
		}
		if _, b, _, tx := checkColors(p, false, buttonState{Disabled: true}); b != p.DisabledBorder || tx != p.DisabledText {
			t.Errorf("%s disabled: border %#x text %#x", name, b, tx)
		}
		if _, b, _, _ := checkColors(p, false, buttonState{Hover: true}); b != p.Accent {
			t.Errorf("%s hover border %#x, want Accent", name, b)
		}
		if f, b, tick, _ := checkColors(p, true, buttonState{}); f != p.Accent || b != p.Accent || tick != p.OnAccent {
			t.Errorf("%s checked: fill %#x border %#x tick %#x", name, f, b, tick)
		}
	}
	if _, b, _, _ := checkColors(LightPalette(), false, buttonState{}); b != RGB(0x8C, 0x95, 0x9F) {
		t.Errorf("light unchecked border %#x, want #8C959F", b)
	}
}
