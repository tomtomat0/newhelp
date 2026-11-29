package winui

// RGB returns the COLORREF (0x00BBGGRR) for r, g, b.
func RGB(r, g, b uint8) uint32 {
	return uint32(r) | uint32(g)<<8 | uint32(b)<<16
}

// Palette is the set of colours a window is drawn in. Colours are COLORREFs
// (0x00BBGGRR).
type Palette struct {
	Background, Surface, AccentSurface, Border, Divider uint32
	Text, Muted, Accent, OnAccent                       uint32
	Success, SuccessBG, SuccessText, Danger             uint32
	DisabledText, DisabledBorder                        uint32

	Dark         bool
	HighContrast bool
}

// LightPalette is the palette for Windows apps set to light.
func LightPalette() Palette {
	return Palette{
		Background:     RGB(0xFF, 0xFF, 0xFF),
		Surface:        RGB(0xF6, 0xF8, 0xFA),
		AccentSurface:  RGB(0xF3, 0xF8, 0xFE),
		Border:         RGB(0xD0, 0xD7, 0xDE),
		Divider:        RGB(0xEA, 0xEE, 0xF2),
		Text:           RGB(0x1F, 0x23, 0x28),
		Muted:          RGB(0x57, 0x60, 0x6A),
		Accent:         RGB(0x1A, 0x73, 0xE8),
		OnAccent:       RGB(0xFF, 0xFF, 0xFF),
		Success:        RGB(0x1A, 0x7F, 0x37),
		SuccessBG:      RGB(0xDA, 0xFB, 0xE1),
		SuccessText:    RGB(0x11, 0x63, 0x29),
		Danger:         RGB(0xCF, 0x22, 0x2E),
		DisabledText:   RGB(0x8C, 0x95, 0x9F),
		DisabledBorder: RGB(0xE1, 0xE4, 0xE8),
	}
}

// DarkPalette is the palette for Windows apps set to dark.
func DarkPalette() Palette {
	return Palette{
		Background:     RGB(0x1F, 0x1F, 0x1F),
		Surface:        RGB(0x2A, 0x2A, 0x2A),
		AccentSurface:  RGB(0x1C, 0x2B, 0x3F),
		Border:         RGB(0x3D, 0x3D, 0x3D),
		Divider:        RGB(0x33, 0x33, 0x33),
		Text:           RGB(0xF0, 0xF0, 0xF0),
		Muted:          RGB(0xA8, 0xA8, 0xA8),
		Accent:         RGB(0x4C, 0x8D, 0xF6),
		OnAccent:       RGB(0xFF, 0xFF, 0xFF),
		Success:        RGB(0x3F, 0xB9, 0x50),
		SuccessBG:      RGB(0x12, 0x36, 0x1F),
		SuccessText:    RGB(0x7E, 0xE2, 0xA8),
		Danger:         RGB(0xF8, 0x51, 0x49),
		DisabledText:   RGB(0x6E, 0x6E, 0x6E),
		DisabledBorder: RGB(0x33, 0x33, 0x33),
		Dark:           true,
	}
}

// System colour indexes (GetSysColor) used by the high-contrast palette.
const (
	sysColorWindow        = 5
	sysColorWindowText    = 8
	sysColorGrayText      = 17
	sysColorHighlight     = 13
	sysColorHighlightText = 14
	sysColorBtnFace       = 15
)

// HighContrastPalette maps every token to a system colour; sys returns the
// colour for a GetSysColor index.
func HighContrastPalette(sys func(index int) uint32) Palette {
	win, text := sys(sysColorWindow), sys(sysColorWindowText)
	face, gray := sys(sysColorBtnFace), sys(sysColorGrayText)
	return Palette{
		Background:     win,
		Surface:        face,
		AccentSurface:  face,
		Border:         text,
		Divider:        text,
		Text:           text,
		Muted:          text,
		Accent:         sys(sysColorHighlight),
		OnAccent:       sys(sysColorHighlightText),
		Success:        text,
		SuccessBG:      win,
		SuccessText:    text,
		Danger:         text,
		DisabledText:   gray,
		DisabledBorder: gray,
		HighContrast:   true,
	}
}

// choosePalette picks the palette for the system's state.
func choosePalette(highContrast, appsLight bool, sys func(int) uint32) Palette {
	switch {
	case highContrast:
		return HighContrastPalette(sys)
	case appsLight:
		return LightPalette()
	}
	return DarkPalette()
}

// TextStyle is an entry of the type scale.
type TextStyle int

const (
	StyleBody    TextStyle = iota // 14 DIPs
	StyleSmall                    // 12 DIPs
	StyleHeading                  // 16 DIPs semibold
	StyleTitle                    // 22 DIPs semibold, display face
	StyleCode                     // 40 DIPs semibold, display face
	StyleMono                     // Consolas 13 DIPs

	// styleButton is button text and choice titles: 14 DIPs semibold.
	styleButton

	// stylePill is the status pill's text: 12 DIPs semibold.
	stylePill
)

// styleSpec describes a TextStyle: size in DIPs, weight, whether it uses the
// display face, and a fixed face (empty for the system's choice).
type styleSpec struct {
	dips, weight int
	display      bool
	face         string
}

func specOf(s TextStyle) styleSpec {
	switch s {
	case StyleSmall:
		return styleSpec{dips: 12, weight: 400}
	case StyleHeading:
		return styleSpec{dips: 16, weight: 600}
	case StyleTitle:
		return styleSpec{dips: 22, weight: 600, display: true}
	case StyleCode:
		return styleSpec{dips: 40, weight: 600, display: true}
	case StyleMono:
		return styleSpec{dips: 13, weight: 400, face: "Consolas"}
	case styleButton:
		return styleSpec{dips: 14, weight: 600}
	case stylePill:
		return styleSpec{dips: 12, weight: 600}
	}
	return styleSpec{dips: 14, weight: 400}
}

const (
	faceDisplay  = "Segoe UI Variable Display"
	faceText     = "Segoe UI Variable Text"
	faceFallback = "Segoe UI"
	// faceSemibold is Segoe UI's semibold face on Windows 10, used instead
	// of a synthesised weight 600 when Segoe UI Variable is missing.
	faceSemibold = "Segoe UI Semibold"
)

// chooseFace returns the face for display (titles, code) or text use: the
// Segoe UI Variable one if has reports it installed, else Segoe UI.
func chooseFace(display bool, has func(face string) bool) string {
	f := faceText
	if display {
		f = faceDisplay
	}
	if has(f) {
		return f
	}
	return faceFallback
}

// chooseFont returns the face and weight for spec: its fixed face, else the
// Segoe UI Variable face, else Segoe UI. Without Segoe UI Variable, semibold
// (600) styles use the "Segoe UI Semibold" face at normal weight, so GDI
// does not synthesise the weight from Segoe UI.
func chooseFont(spec styleSpec, has func(face string) bool) (string, int) {
	if spec.face != "" {
		return spec.face, spec.weight
	}
	f := chooseFace(spec.display, has)
	if f == faceFallback && spec.weight == 600 && has(faceSemibold) {
		return faceSemibold, 400
	}
	return f, spec.weight
}

// DWM window attributes applyFrame sets.
const (
	dwmaUseImmersiveDarkMode   = 20
	dwmaWindowCornerPreference = 33
	dwmaCaptionColor           = 35
	dwmwcpRound                = 2
	dwmColorDefault            = 0xFFFFFFFF // DWMWA_COLOR_DEFAULT
)

// frameAttr is one DWM window attribute and its value.
type frameAttr struct{ attr, val uint32 }

// frameAttrs returns the frame attributes for p: dark caption in dark
// mode, rounded corners, and a caption in the background colour, or the
// system's caption colour in high contrast (so switching high contrast on
// while a window is open resets it).
func frameAttrs(p Palette) []frameAttr {
	var dark uint32
	if p.Dark {
		dark = 1
	}
	caption := p.Background
	if p.HighContrast {
		caption = dwmColorDefault
	}
	return []frameAttr{
		{dwmaUseImmersiveDarkMode, dark},
		{dwmaWindowCornerPreference, dwmwcpRound},
		{dwmaCaptionColor, caption},
	}
}
