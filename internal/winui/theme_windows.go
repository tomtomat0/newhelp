package winui

import (
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

var (
	dwmapi = windows.NewLazySystemDLL("dwmapi.dll")

	procDwmSetWindowAttribute = dwmapi.NewProc("DwmSetWindowAttribute")
	procEnumFontFamiliesExW   = gdi32.NewProc("EnumFontFamiliesExW")
	procFillRect              = user32.NewProc("FillRect")
)

const (
	wmEraseBkgnd    = 0x0014
	wmSysColorChg   = 0x0015
	wmSettingChange = 0x001A
	wmThemeChanged  = 0x031A

	spiGetHighContrast = 0x0042
	spiSetHighContrast = 0x0043
	hcfHighContrastOn  = 0x00000001

	dwmaUseImmersiveDarkMode   = 20
	dwmaWindowCornerPreference = 33
	dwmaCaptionColor           = 35
	dwmwcpRound                = 2

	defaultCharset = 1
)

// testPalette, if set, replaces what CurrentPalette reads from Windows.
var (
	testPaletteMu sync.Mutex
	testPalette   *Palette
)

// CurrentPalette returns the palette for the system's state: system colours
// when high contrast is on, else light or dark following the Windows app
// theme (AppsUseLightTheme; a missing value means light).
func CurrentPalette() Palette {
	testPaletteMu.Lock()
	tp := testPalette
	testPaletteMu.Unlock()
	if tp != nil {
		return *tp
	}
	return choosePalette(highContrastOn(), appsUseLightTheme(), sysColor)
}

// SetPaletteForTest makes CurrentPalette return *p (nil goes back to the
// system's) and repaints every window in it.
func SetPaletteForTest(p *Palette) {
	testPaletteMu.Lock()
	if p == nil {
		testPalette = nil
	} else {
		cp := *p
		testPalette = &cp
	}
	testPaletteMu.Unlock()
	windowsMu.Lock()
	hwnds := make([]uintptr, 0, len(windowsByHwnd))
	for h := range windowsByHwnd {
		hwnds = append(hwnds, h)
	}
	windowsMu.Unlock()
	for _, h := range hwnds {
		procSendMessageW.Call(h, wmSysColorChg, 0, 0)
	}
}

func sysColor(index int) uint32 {
	c, _, _ := procGetSysColor.Call(uintptr(index))
	return uint32(c)
}

// highContrast is HIGHCONTRASTW.
type highContrast struct {
	Size          uint32
	Flags         uint32
	DefaultScheme *uint16
}

func highContrastOn() bool {
	var hc highContrast
	hc.Size = uint32(unsafe.Sizeof(hc))
	if r, _, _ := procSystemParametersInfoW.Call(spiGetHighContrast, uintptr(hc.Size), uintptr(unsafe.Pointer(&hc)), 0); r == 0 {
		return false
	}
	return hc.Flags&hcfHighContrastOn != 0
}

func appsUseLightTheme() bool {
	k, err := registry.OpenKey(registry.CURRENT_USER, `Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`, registry.QUERY_VALUE)
	if err != nil {
		return true
	}
	defer k.Close()
	v, _, err := k.GetIntegerValue("AppsUseLightTheme")
	if err != nil {
		return true
	}
	return v != 0
}

// Palette returns the palette the window is drawn in. It is read again when
// Windows reports a theme change.
func (w *Window) Palette() Palette {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.pal
}

// loadTheme reads the current palette, makes the background brush for it and
// applies the frame. Call on the UI thread.
func (w *Window) loadTheme() {
	p := CurrentPalette()
	brush, _, _ := procCreateSolidBrush.Call(uintptr(p.Background))
	w.mu.Lock()
	w.pal = p
	old := w.bgBrush
	w.bgBrush = brush
	w.mu.Unlock()
	if old != 0 {
		procDeleteObject.Call(old)
	}
	w.applyFrame(p)
}

// applyFrame sets the Windows 11 frame attributes: dark caption in dark
// mode, rounded corners and a caption in the background colour. Windows 10
// (or any failure) just keeps the standard frame.
func (w *Window) applyFrame(p Palette) {
	if procDwmSetWindowAttribute.Find() != nil {
		return
	}
	set := func(attr uintptr, v uint32) {
		procDwmSetWindowAttribute.Call(w.hwnd, attr, uintptr(unsafe.Pointer(&v)), 4)
	}
	var dark uint32
	if p.Dark {
		dark = 1
	}
	set(dwmaUseImmersiveDarkMode, dark)
	set(dwmaWindowCornerPreference, dwmwcpRound)
	if !p.HighContrast {
		set(dwmaCaptionColor, p.Background)
	}
}

// themeChanged reloads the palette and repaints the window and its controls.
func (w *Window) themeChanged() {
	w.loadTheme()
	procInvalidateRect.Call(w.hwnd, 0, 1)
	for _, c := range w.controls {
		procInvalidateRect.Call(c.hwnd, 0, 1)
	}
}

// settingChange handles WM_SETTINGCHANGE: lp is the name of the changed
// setting (a wide string) or 0.
func (w *Window) settingChange(wp, lp uintptr) {
	if wp == spiSetHighContrast {
		w.themeChanged()
		return
	}
	if lp == 0 {
		return
	}
	p := *(**uint16)(unsafe.Pointer(&lp))
	if windows.UTF16PtrToString(p) == "ImmersiveColorSet" {
		w.themeChanged()
	}
}

// eraseBackground fills the client area with the palette's background.
func (w *Window) eraseBackground(hdc uintptr) {
	var r rect
	procGetClientRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	w.mu.Lock()
	b := w.bgBrush
	w.mu.Unlock()
	procFillRect.Call(hdc, uintptr(unsafe.Pointer(&r)), b)
}

// Fonts: one HFONT per (style, dpi), kept for the life of the process.

type fontKey struct {
	style TextStyle
	dpi   uint32
}

var (
	fontMu    sync.Mutex
	fontCache = map[fontKey]uintptr{}
	faceCache = map[string]bool{}
)

// styleFont returns the shared font for s at dpi.
func styleFont(s TextStyle, dpi uint32) uintptr {
	k := fontKey{s, dpi}
	fontMu.Lock()
	defer fontMu.Unlock()
	if f, ok := fontCache[k]; ok {
		return f
	}
	spec := specOf(s)
	face := spec.face
	if face == "" {
		face = chooseFace(spec.display, faceInstalledLocked)
	}
	lf := logFont{
		Height:  -int32(scale(spec.dips, dpi)),
		Weight:  int32(spec.weight),
		CharSet: defaultCharset,
		Quality: 5, // CLEARTYPE_QUALITY
	}
	copy(lf.FaceName[:31], windows.StringToUTF16(face))
	f := createFont(lf)
	fontCache[k] = f
	return f
}

var (
	enumFound    bool
	enumCallback = windows.NewCallback(func(lf, tm uintptr, fontType uint32, lparam uintptr) uintptr {
		enumFound = true
		return 0 // stop
	})
)

// faceInstalledLocked reports whether Windows has a font family called face.
// The caller holds fontMu.
func faceInstalledLocked(face string) bool {
	if v, ok := faceCache[face]; ok {
		return v
	}
	ok := false
	if procEnumFontFamiliesExW.Find() == nil {
		hdc, _, _ := procGetDC.Call(0)
		if hdc != 0 {
			var lf logFont
			lf.CharSet = defaultCharset
			copy(lf.FaceName[:31], windows.StringToUTF16(face))
			enumFound = false
			procEnumFontFamiliesExW.Call(hdc, uintptr(unsafe.Pointer(&lf)), enumCallback, 0, 0)
			ok = enumFound
			procReleaseDC.Call(0, hdc)
		}
	}
	faceCache[face] = ok
	return ok
}
