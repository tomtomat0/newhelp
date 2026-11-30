package winui

import (
	"strings"
	"unsafe"

	"golang.org/x/sys/windows"
)

const (
	bsAutoCheckBox = 0x0003
	bmGetCheck     = 0x00F0
	bmSetCheck     = 0x00F1
	bmSetStyle     = 0x00F4
	bnClicked      = 0
	bstChecked     = 1

	ssLeft        = 0x0000
	ssNoPrefix    = 0x0080
	ssCenterImage = 0x0200
	ssEditControl = 0x2000
	ssEndEllipsis = 0x4000

	esMultiline   = 0x0004
	esAutoVScroll = 0x0040
	esAutoHScroll = 0x0080
	esReadOnly    = 0x0800
	esWantReturn  = 0x1000
	emSetLimit    = 0x00C5

	lbsNoIntegralHeight = 0x0100
	lbsOwnerDrawFixed   = 0x0010
	lbsHasStrings       = 0x0040
	lbSetItemHeight     = 0x01A0
	lbGetItemHeight     = 0x01A1
	lbAddString         = 0x0180
	lbDeleteString      = 0x0182
	lbGetText           = 0x0189
	lbGetTextLen        = 0x018A
	lbGetCount          = 0x018B
	lbSetCurSel         = 0x0186
	lbGetCurSel         = 0x0188
	lbGetTopIndex       = 0x018E
	lbSetHorizExtent    = 0x0194
	lbSetTopIndex       = 0x0197

	dtWordBreak   = 0x0010
	dtCalcRect    = 0x0400
	dtNoPrefix    = 0x0800
	dtEditControl = 0x2000

	// maxLines is how many lines a list box keeps.
	maxLines = 500
)

type controlKind int

const (
	kindLabel controlKind = iota
	kindButton
	kindCheckBox
	kindListBox
	kindTextBox
	kindPill   // an owner-drawn status pill
	kindMarker // an owner-drawn step marker
)

// Control is a child control of a Window. Its methods must be called on
// the window's UI thread.
type Control struct {
	w    *Window
	hwnd uintptr
	id   uint16
	kind controlKind

	x, y, cx, cy int // position and size in DIPs

	onClick  func()
	onChange func(bool)

	multiline bool

	face   string  // own font's face; "" for the message font's
	points int     // own font size in points; 0 uses the window's font
	bold   bool    // own font is bold
	font   uintptr // own font, or 0
	shared bool    // font belongs to the style cache; never deleted
	style  TextStyle
	styled bool // the font comes from SetStyle
	muted  bool // text is drawn in the palette's muted colour
	danger bool // text is drawn in the palette's danger colour

	fg, bg uint32  // own colours, if brush != 0
	brush  uintptr // background brush for own colours

	extent int // a list box's horizontal extent in pixels

	bkind     ButtonKind // how a button is drawn
	shield    bool       // a button shows the shield before its text
	desc      string     // a Choice button's second line
	glyph     string     // a Choice button's glyph text; "" draws the chevron
	hover     bool       // the mouse is over the button
	drawFocus bool       // the last paint drew the keyboard focus ring
	paints    int        // how often the control was painted (for tests)

	mark  StepState // a step marker's state
	angle int       // a running step marker's spinner angle in degrees
}

// add creates a child control of class with style (WS_CHILD and WS_VISIBLE
// are added) at x, y, cx, cy DIPs.
func (w *Window) add(kind controlKind, class string, style, exStyle uintptr, x, y, cx, cy int, text string) *Control {
	c := &Control{w: w, id: w.nextID, kind: kind, x: x, y: y, cx: cx, cy: cy}
	w.nextID++
	inst, _, _ := procGetModuleHandleW.Call(0)
	c.hwnd, _, _ = procCreateWindowExW.Call(exStyle,
		uintptr(unsafe.Pointer(utf16Ptr(class))),
		uintptr(unsafe.Pointer(utf16Ptr(text))),
		wsChild|wsVisible|wsClipSiblings|style,
		uintptr(w.px(x)), uintptr(w.px(y)), uintptr(w.px(cx)), uintptr(w.px(cy)),
		w.hwnd, uintptr(c.id), inst, 0)
	c.send(wmSetFont, w.font, 0)
	w.controls = append(w.controls, c)
	w.byID[c.id] = c
	return c
}

// Label adds static text at x, y with size cx x cy (DIPs). The text wraps
// at the right edge, and & is shown as it is.
func (w *Window) Label(x, y, cx, cy int, text string) *Control {
	return w.add(kindLabel, "STATIC", ssLeft|ssNoPrefix|ssEditControl, 0, x, y, cx, cy, text)
}

// Button adds a push button that calls onClick (if not nil) when clicked.
// It is not the default button (Enter does not click it) unless SetDefault
// is called. It is drawn as a Secondary button (see SetKind) in semibold
// body text, its shape 3 DIPs inside cx x cy to leave room for the focus
// ring.
func (w *Window) Button(x, y, cx, cy int, text string, onClick func()) *Control {
	c := w.add(kindButton, "BUTTON", bsOwnerDraw|wsTabStop, 0, x, y, cx, cy, text)
	c.onClick = onClick
	c.SetStyle(styleButton)
	c.subclass()
	return c
}

// CheckBox adds an unchecked check box that calls onChange (if not nil)
// with its new state when the user clicks it. SetChecked does not call it.
func (w *Window) CheckBox(x, y, cx, cy int, text string, onChange func(bool)) *Control {
	c := w.add(kindCheckBox, "BUTTON", bsAutoCheckBox|wsTabStop, 0, x, y, cx, cy, text)
	c.onChange = onChange
	c.SetStyle(StyleBody)
	return c
}

// ListBox adds an empty list of lines (see AddLine), with scroll bars when
// needed. It is owner-drawn: rows 28 DIPs high with a divider between them,
// a leading "HH:MM " in muted text, and a rounded border that the window
// draws just outside the control's rectangle.
func (w *Window) ListBox(x, y, cx, cy int) *Control {
	c := w.add(kindListBox, "LISTBOX", lbsNoIntegralHeight|lbsOwnerDrawFixed|lbsHasStrings|wsVScroll|wsHScroll|wsTabStop, 0, x, y, cx, cy, "")
	c.send(lbSetItemHeight, 0, uintptr(w.px(rowHeight)))
	c.SetStyle(StyleBody)
	c.applyRegion()
	c.applyListTheme()
	return c
}

// TextBox adds an empty text box. A multiline one has scroll bars and does
// not wrap; a read-only one can be selected and copied from but not changed.
func (w *Window) TextBox(x, y, cx, cy int, multiline, readOnly bool) *Control {
	style := uintptr(wsTabStop | esAutoHScroll)
	if multiline {
		style |= esMultiline | esAutoVScroll | wsVScroll | wsHScroll
		if !readOnly {
			style |= esWantReturn
		}
	}
	if readOnly {
		style |= esReadOnly
	}
	c := w.add(kindTextBox, "EDIT", style, wsExClientEdge, x, y, cx, cy, "")
	c.multiline = multiline
	c.send(emSetLimit, 0, 0) // no 32K limit
	return c
}

// WrapTextBox adds an empty multiline text box that wraps long lines at
// its right edge instead of scrolling sideways, so no text is out of view
// to the right; it has a vertical scroll bar. A read-only one can be
// selected and copied from but not changed.
func (w *Window) WrapTextBox(x, y, cx, cy int, readOnly bool) *Control {
	style := uintptr(wsTabStop | esMultiline | esAutoVScroll | wsVScroll)
	if readOnly {
		style |= esReadOnly
	} else {
		style |= esWantReturn
	}
	c := w.add(kindTextBox, "EDIT", style, wsExClientEdge, x, y, cx, cy, "")
	c.multiline = true
	c.send(emSetLimit, 0, 0) // no 32K limit
	return c
}

func (c *Control) send(m uint32, wp, lp uintptr) uintptr {
	r, _, _ := procSendMessageW.Call(c.hwnd, uintptr(m), wp, lp)
	return r
}

// SetText sets the control's text. In a multiline text box, \n starts a
// new line.
func (c *Control) SetText(s string) {
	if c.multiline {
		s = strings.ReplaceAll(strings.ReplaceAll(s, "\r\n", "\n"), "\n", "\r\n")
	}
	procSetWindowTextW.Call(c.hwnd, uintptr(unsafe.Pointer(utf16Ptr(s))))
	if c.kind == kindButton || c.kind == kindCheckBox || c.kind == kindPill {
		c.redraw()
	}
}

// Text returns the control's text, with \n for line breaks.
func (c *Control) Text() string {
	n, _, _ := procGetWindowTextLengthW.Call(c.hwnd)
	buf := make([]uint16, n+1)
	procGetWindowTextW.Call(c.hwnd, uintptr(unsafe.Pointer(&buf[0])), uintptr(len(buf)))
	s := windows.UTF16ToString(buf)
	if c.multiline {
		s = strings.ReplaceAll(s, "\r\n", "\n")
	}
	return s
}

// Show shows or hides the control. A hidden control that had the keyboard
// focus gives it to the window.
func (c *Control) Show(on bool) {
	if on {
		procShowWindow.Call(c.hwnd, swShow)
	} else {
		c.dropFocus()
		procShowWindow.Call(c.hwnd, swHide)
	}
	if c.kind == kindListBox {
		// The window draws the list's border: redraw it.
		procInvalidateRect.Call(c.w.hwnd, 0, 1)
	}
}

// Visible reports whether the control itself is shown (whether or not its
// window is).
func (c *Control) Visible() bool {
	s, _, _ := procGetWindowLongPtrW.Call(c.hwnd, gwlStyle)
	return s&wsVisible != 0
}

// Enable enables or disables the control. A disabled control that had the
// keyboard focus gives it to the window.
func (c *Control) Enable(on bool) {
	if !on {
		c.dropFocus()
	}
	var b uintptr
	if on {
		b = 1
	}
	procEnableWindow.Call(c.hwnd, b)
}

// Enabled reports whether the control is enabled.
func (c *Control) Enabled() bool {
	r, _, _ := procIsWindowEnabled.Call(c.hwnd)
	return r != 0
}

// Focus gives the control the keyboard focus.
func (c *Control) Focus() {
	procSetFocus.Call(c.hwnd)
}

func (c *Control) dropFocus() {
	if f, _, _ := procGetFocus.Call(); f == c.hwnd {
		procSetFocus.Call(c.w.hwnd)
	}
}

// SetChecked checks or unchecks a check box without calling its onChange.
func (c *Control) SetChecked(on bool) {
	var v uintptr
	if on {
		v = bstChecked
	}
	c.send(bmSetCheck, v, 0)
	c.redraw()
}

// Checked reports whether a check box is checked.
func (c *Control) Checked() bool {
	return c.send(bmGetCheck, 0, 0) == bstChecked
}

// Click acts as if the user clicked the control: a button calls its
// onClick, a check box changes state and calls its onChange. A hidden or
// disabled control ignores it, as it would a real click.
func (c *Control) Click() {
	if !c.Visible() || !c.Enabled() {
		return
	}
	if c.kind == kindCheckBox {
		c.SetChecked(!c.Checked())
	}
	c.clicked()
}

// clicked handles BN_CLICKED: the user clicked the control, or pressed Enter
// with it as the default button. A check box has already changed state.
func (c *Control) clicked() {
	if !c.Visible() || !c.Enabled() {
		return
	}
	switch c.kind {
	case kindButton:
		if c.onClick != nil {
			c.onClick()
		}
	case kindCheckBox:
		if c.onChange != nil {
			c.onChange(c.Checked())
		}
	}
}

// SetDefault makes a button the default button: Enter clicks it (the window
// answers DM_GETDEFID with it). Any earlier default button stops being the
// default. The button stays owner-drawn, so its look does not change.
func (c *Control) SetDefault() {
	c.w.defID = c.id
}

// IsDefault reports whether the button is the default button (SetDefault).
func (c *Control) IsDefault() bool { return c.w.defID == c.id }

// AddLine appends s to a list box, drops the oldest lines beyond 500 and
// scrolls to the end.
func (c *Control) AddLine(s string) {
	c.send(lbAddString, 0, uintptr(unsafe.Pointer(utf16Ptr(s))))
	n := int(c.send(lbGetCount, 0, 0))
	for ; n > maxLines; n-- {
		c.send(lbDeleteString, 0, 0)
	}
	c.widen(s)
	c.send(lbSetTopIndex, uintptr(max(n-1, 0)), 0)
}

// Lines returns a list box's lines.
func (c *Control) Lines() []string {
	n := int(c.send(lbGetCount, 0, 0))
	lines := make([]string, 0, n)
	for i := range n {
		l := int(c.send(lbGetTextLen, uintptr(i), 0))
		if l < 0 {
			continue
		}
		buf := make([]uint16, l+1)
		c.send(lbGetText, uintptr(i), uintptr(unsafe.Pointer(&buf[0])))
		lines = append(lines, windows.UTF16ToString(buf))
	}
	return lines
}

// Selected returns the index of a list box's selected line, or -1 if none
// is selected.
func (c *Control) Selected() int {
	return int(int32(c.send(lbGetCurSel, 0, 0))) // LB_ERR (-1) for none
}

// Select selects line i of a list box; -1 selects none.
func (c *Control) Select(i int) {
	c.send(lbSetCurSel, uintptr(i), 0)
}

// widen makes a list box scroll sideways far enough for line s.
func (c *Control) widen(s string) {
	if w := c.textWidth(s) + c.w.px(2*listPadX+timeGap); w > c.extent {
		c.extent = w
		c.send(lbSetHorizExtent, uintptr(w), 0)
	}
}

// TextWidth returns the width in DIPs of s on one line in the control's
// font, rounded up.
func (c *Control) TextWidth(s string) int {
	return (c.textWidth(s)*96 + int(c.w.dpi) - 1) / int(c.w.dpi)
}

// textWidth measures s in pixels in the control's font.
func (c *Control) textWidth(s string) int {
	hdc, _, _ := procGetDC.Call(c.hwnd)
	if hdc == 0 {
		return 0
	}
	defer procReleaseDC.Call(c.hwnd, hdc)
	old, _, _ := procSelectObject.Call(hdc, c.currentFont())
	defer procSelectObject.Call(hdc, old)
	u := windows.StringToUTF16(strings.ReplaceAll(s, "\x00", ""))
	var size struct{ CX, CY int32 }
	if len(u) <= 1 {
		return 0
	}
	procGetTextExtentPoint32W.Call(hdc, uintptr(unsafe.Pointer(&u[0])), uintptr(len(u)-1), uintptr(unsafe.Pointer(&size)))
	return int(size.CX)
}

// SetFont gives the control its own font: the message font's face at
// points, bold or not.
func (c *Control) SetFont(points int, bold bool) {
	c.face, c.points, c.bold, c.styled = "", points, bold, false
	c.applyFont()
}

// SetFontFace gives the control its own font: face (for example
// "Consolas") at points (more than 0), bold or not. If Windows has no such
// face, it picks a similar one.
func (c *Control) SetFontFace(face string, points int, bold bool) {
	c.face, c.points, c.bold, c.styled = face, max(points, 1), bold, false
	c.applyFont()
}

func (c *Control) currentFont() uintptr {
	if c.font != 0 {
		return c.font
	}
	return c.w.font
}

// applyFont sets the control's font for the window's current DPI.
func (c *Control) applyFont() {
	old := c.font
	if c.shared {
		old = 0
	}
	c.font, c.shared = 0, false
	if c.styled {
		c.font, c.shared = styleFont(c.style, c.w.dpi), true
	} else if c.points > 0 {
		lf := messageFont(c.w.dpi)
		lf.Height = -int32((c.points*int(c.w.dpi) + 36) / 72)
		lf.Weight = 400
		if c.bold {
			lf.Weight = 700
		}
		if c.face != "" {
			lf.FaceName = [32]uint16{}
			copy(lf.FaceName[:31], windows.StringToUTF16(c.face))
			lf.PitchAndFamily = 0 // let the face decide
		}
		c.font = createFont(lf)
	}
	c.send(wmSetFont, c.currentFont(), 1)
	if old != 0 {
		procDeleteObject.Call(old)
	}
	if c.kind == kindListBox {
		c.extent = 0
		c.send(lbSetHorizExtent, 0, 0)
		for _, l := range c.Lines() {
			c.widen(l)
		}
	}
}

// SetStyle gives the control the font of s from the type scale, at the
// window's DPI.
func (c *Control) SetStyle(s TextStyle) {
	c.style, c.styled = s, true
	c.applyFont()
}

// SetMuted draws a label's text in the palette's muted colour (on) or the
// normal text colour (off). SetColors takes precedence.
func (c *Control) SetMuted(on bool) {
	c.muted = on
	procInvalidateRect.Call(c.hwnd, 0, 1)
}

// SetDanger draws a label's text in the palette's danger colour (on) or the
// normal text colour (off). SetColors takes precedence; SetMuted is overridden.
func (c *Control) SetDanger(on bool) {
	c.danger = on
	procInvalidateRect.Call(c.hwnd, 0, 1)
}

// Danger reports whether SetDanger is on.
func (c *Control) Danger() bool { return c.danger }

// SetColors gives a label (or check box, or read-only text box) its own
// text and background colours, as 0x00BBGGRR. Buttons ignore it: they are
// drawn in the palette.
func (c *Control) SetColors(fg, bg uint32) {
	old := c.brush
	c.fg, c.bg = fg, bg
	c.brush, _, _ = procCreateSolidBrush.Call(uintptr(bg))
	if old != 0 {
		procDeleteObject.Call(old)
	}
	procInvalidateRect.Call(c.hwnd, 0, 1)
}

// SetSingleLine keeps a label's text on one line, centred vertically and
// ending in "…" if it is too long (on), or lets it wrap again (off).
func (c *Control) SetSingleLine(on bool) {
	s, _, _ := procGetWindowLongPtrW.Call(c.hwnd, gwlStyle)
	s &^= ssEditControl | ssCenterImage | ssEndEllipsis
	if on {
		s |= ssCenterImage | ssEndEllipsis
	} else {
		s |= ssEditControl
	}
	procSetWindowLongPtrW.Call(c.hwnd, gwlStyle, s)
	procInvalidateRect.Call(c.hwnd, 0, 1)
}

// Rect returns the control's position and size in DIPs.
func (c *Control) Rect() (x, y, cx, cy int) { return c.x, c.y, c.cx, c.cy }

// ID returns the control's ID. Controls get rising IDs in the order they
// are made, which is also their Tab order.
func (c *Control) ID() int { return int(c.id) }

// TextHeight returns the height in DIPs the control's text needs when it
// wraps at the control's width, as a label draws it.
func (c *Control) TextHeight() int {
	hdc, _, _ := procGetDC.Call(c.hwnd)
	if hdc == 0 {
		return 0
	}
	defer procReleaseDC.Call(c.hwnd, hdc)
	old, _, _ := procSelectObject.Call(hdc, c.currentFont())
	defer procSelectObject.Call(hdc, old)
	text := c.Text()
	if text == "" {
		text = " " // one line
	}
	r := rect{Right: int32(c.w.px(c.cx))}
	procDrawTextW.Call(hdc, uintptr(unsafe.Pointer(utf16Ptr(text))), ^uintptr(0), uintptr(unsafe.Pointer(&r)),
		dtCalcRect|dtWordBreak|dtEditControl|dtNoPrefix)
	px := int(r.Bottom - r.Top)
	return (px*96 + int(c.w.dpi) - 1) / int(c.w.dpi) // round up
}

// Move moves the control to x, y and resizes it to cx x cy (DIPs).
func (c *Control) Move(x, y, cx, cy int) {
	c.x, c.y, c.cx, c.cy = x, y, cx, cy
	procMoveWindow.Call(c.hwnd, uintptr(c.w.px(x)), uintptr(c.w.px(y)), uintptr(c.w.px(cx)), uintptr(c.w.px(cy)), 1)
	if c.kind == kindListBox {
		c.applyRegion()
		procInvalidateRect.Call(c.w.hwnd, 0, 1)
	}
}

// layout moves and sizes the control for the window's current DPI and
// gives it a font for it.
func (c *Control) layout() {
	procMoveWindow.Call(c.hwnd, uintptr(c.w.px(c.x)), uintptr(c.w.px(c.y)), uintptr(c.w.px(c.cx)), uintptr(c.w.px(c.cy)), 1)
	if c.kind == kindListBox {
		c.send(lbSetItemHeight, 0, uintptr(c.w.px(rowHeight)))
		c.applyRegion()
	}
	c.applyFont()
}

// rectPx returns the control's position in its window's client area and
// its size, in pixels.
func (c *Control) rectPx() (x, y, cx, cy int) {
	var r rect
	procGetWindowRect.Call(c.hwnd, uintptr(unsafe.Pointer(&r)))
	procMapWindowPoints.Call(0, c.w.hwnd, uintptr(unsafe.Pointer(&r)), 2)
	return int(r.Left), int(r.Top), int(r.Right - r.Left), int(r.Bottom - r.Top)
}

// free releases the control's font and brush once its window is gone.
func (c *Control) free() {
	if c.font != 0 && !c.shared {
		procDeleteObject.Call(c.font)
		c.font = 0
	}
	if c.brush != 0 {
		procDeleteObject.Call(c.brush)
		c.brush = 0
	}
}
