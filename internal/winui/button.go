package winui

// ButtonKind is how a button is drawn.
type ButtonKind int

const (
	// Secondary is the default: surface fill with a border.
	Secondary ButtonKind = iota
	// Primary is accent fill with white text.
	Primary
	// Danger is background fill with danger text and border.
	Danger
	// Choice is a large card-like button: a glyph square, a title and a
	// muted description (SetDescription), left-aligned.
	Choice
)

// buttonState is what a button's look depends on besides its kind.
type buttonState struct{ Disabled, Hover, Pressed, Focus bool }

// Hover and pressed shift the fill by about 6 % and 12 %.
const (
	hoverShade   = 0.06
	pressedShade = 0.12
)

// shade moves c by amount (0..1) towards black, or towards white if
// lighten (dark palettes, where darkening an already dark fill would not
// show).
func shade(c uint32, amount float64, lighten bool) uint32 {
	ch := func(v uint32) uint32 {
		f := float64(v)
		if lighten {
			f += (255 - f) * amount
		} else {
			f -= f * amount
		}
		return uint32(f + 0.5)
	}
	r, g, b := c&0xFF, c>>8&0xFF, c>>16&0xFF
	return ch(r) | ch(g)<<8 | ch(b)<<16
}

// buttonColors returns the fill, border and text colour of a button of kind
// k in state s. Disabled is the same for every kind: disabled text and
// border on the surface colour. High contrast uses system colours only:
// hover shows an accent (highlight) border and pressed a highlight fill.
func buttonColors(p Palette, k ButtonKind, s buttonState) (fill, border, text uint32) {
	if s.Disabled {
		return p.Surface, p.DisabledBorder, p.DisabledText
	}
	switch k {
	case Primary:
		fill, border, text = p.Accent, p.Accent, p.OnAccent
	case Danger:
		fill, border, text = p.Background, p.Danger, p.Danger
	case Choice:
		fill, border, text = p.Background, p.Border, p.Text
	default:
		fill, border, text = p.Surface, p.Border, p.Text
	}
	if p.HighContrast {
		if k == Primary {
			border = p.Text
		}
		switch {
		case s.Pressed:
			fill, border, text = p.Accent, p.Text, p.OnAccent
		case s.Hover:
			border = p.Accent
		}
		return fill, border, text
	}
	if k == Choice {
		// A choice lights up in the accent surface, like the question card.
		switch {
		case s.Pressed:
			fill, border = shade(p.AccentSurface, hoverShade, p.Dark), p.Accent
		case s.Hover:
			fill, border = p.AccentSurface, p.Accent
		}
		return fill, border, text
	}
	switch {
	case s.Pressed:
		fill = shade(fill, pressedShade, p.Dark)
	case s.Hover:
		fill = shade(fill, hoverShade, p.Dark)
	}
	if k == Primary {
		border = fill
	}
	return fill, border, text
}

// checkColors returns the box fill, box border, tick and label colour of a
// check box.
func checkColors(p Palette, checked bool, s buttonState) (fill, border, tick, text uint32) {
	if s.Disabled {
		if checked {
			return p.DisabledText, p.DisabledText, p.Background, p.DisabledText
		}
		return p.Background, p.DisabledBorder, p.Background, p.DisabledText
	}
	if checked {
		fill, border, tick = p.Accent, p.Accent, p.OnAccent
		if s.Pressed && !p.HighContrast {
			fill = shade(fill, pressedShade, p.Dark)
			border = fill
		}
		return fill, border, tick, p.Text
	}
	// The mockup's box border (#8C959F in light): p.Border would be too
	// faint on white. High contrast keeps the window-text border.
	fill, border = p.Background, p.DisabledText
	if p.HighContrast {
		border = p.Border
	}
	if s.Hover || s.Pressed {
		border = p.Accent
	}
	if s.Pressed && !p.HighContrast {
		fill = shade(fill, hoverShade, p.Dark)
	}
	return fill, border, p.Background, p.Text
}
