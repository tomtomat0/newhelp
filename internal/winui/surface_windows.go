package winui

import (
	"unsafe"

	"golang.org/x/sys/windows"
)

// Cards, the status pill and owner-drawn list rows. A card is not a child
// window: the Window keeps a list of them and paints them when it erases its
// background, so they sit behind the child controls (the window clips its
// children). A control whose rectangle lies inside a visible card is drawn on
// the card's colour (see cardColorAt).

var (
	procCreateRoundRectRgn = gdi32.NewProc("CreateRoundRectRgn")
	procSetWindowRgn       = user32.NewProc("SetWindowRgn")
	procSetWindowTheme     = windows.NewLazySystemDLL("uxtheme.dll").NewProc("SetWindowTheme")
)

const (
	cardRadius = 8 // DIPs
	pillDot    = 6 // DIPs
	pillPad    = 10
	pillGap    = 6
	rowHeight  = 28 // a list row, DIPs
	listPadX   = 12 // space before a list row's text
	timeGap    = 10 // between a row's time and its text

	odtListBox  = 2
	odtStatic   = 5
	ssOwnerDraw = 0x000D
)

// Card is a filled, bordered, rounded panel behind other controls.
type Card struct {
	w            *Window
	x, y, cx, cy int // DIPs
	kind         CardKind
	hidden       bool
}

// Card adds a card at x, y with size cx x cy (DIPs). Controls whose
// rectangle lies inside it are drawn on its colour.
func (w *Window) Card(x, y, cx, cy int, k CardKind) *Card {
	c := &Card{w: w, x: x, y: y, cx: cx, cy: cy, kind: k}
	w.cards = append(w.cards, c)
	w.repaintAll()
	return c
}

// Move moves and resizes the card (DIPs).
func (c *Card) Move(x, y, cx, cy int) {
	c.x, c.y, c.cx, c.cy = x, y, cx, cy
	c.w.repaintAll()
}

// Show shows or hides the card (not the controls on it).
func (c *Card) Show(on bool) {
	c.hidden = !on
	c.w.repaintAll()
}

// Visible reports whether the card is shown.
func (c *Card) Visible() bool { return !c.hidden }

// repaintAll repaints the window, its cards and every control.
func (w *Window) repaintAll() {
	procRedrawWindow.Call(w.hwnd, 0, 0, rdwInvalidate|rdwErase|rdwAllChildren)
}

// cardColorAt returns the fill of the topmost visible card that contains the
// rectangle x, y, cx, cy (DIPs).
func (w *Window) cardColorAt(x, y, cx, cy int, p Palette) (uint32, bool) {
	for i := len(w.cards) - 1; i >= 0; i-- {
		c := w.cards[i]
		if c.hidden {
			continue
		}
		if x >= c.x && y >= c.y && x+cx <= c.x+c.cx && y+cy <= c.y+c.cy {
			fill, _ := cardColors(p, c.kind)
			return fill, true
		}
	}
	return 0, false
}

// cardBrush returns a brush in colour, kept until the window is gone.
func (w *Window) cardBrush(colour uint32) uintptr {
	if b, ok := w.cardBrushes[colour]; ok {
		return b
	}
	if w.cardBrushes == nil {
		w.cardBrushes = map[uint32]uintptr{}
	}
	b, _, _ := procCreateSolidBrush.Call(uintptr(colour))
	w.cardBrushes[colour] = b
	return b
}

// paintSurfaces draws the cards and the outlines of list boxes into hdc
// (the window's client area), on top of the erased background.
func (w *Window) paintSurfaces(hdc uintptr) {
	p := w.Palette()
	bw := w.border()
	for _, c := range w.cards {
		if c.hidden {
			continue
		}
		fill, border := cardColors(p, c.kind)
		r := rect{int32(w.px(c.x)), int32(w.px(c.y)), int32(w.px(c.x + c.cx)), int32(w.px(c.y + c.cy))}
		fillRoundRect(hdc, r, w.px(cardRadius), fill)
		strokeRoundRect(hdc, r, w.px(cardRadius), bw, border)
	}
	for _, c := range w.controls {
		if c.kind != kindListBox || !c.Visible() {
			continue
		}
		x, y, cx, cy := c.rectPx()
		r := rect{int32(x - bw), int32(y - bw), int32(x + cx + bw), int32(y + cy + bw)}
		strokeRoundRect(hdc, r, w.px(cardRadius), bw, p.Border)
	}
}

// applyRegion rounds the corners of a list box; its parent draws the border
// just outside.
func (c *Control) applyRegion() {
	if c.kind != kindListBox || procCreateRoundRectRgn.Find() != nil {
		return
	}
	_, _, cx, cy := c.rectPx()
	d := 2 * (c.w.px(cardRadius) - c.w.border())
	rgn, _, _ := procCreateRoundRectRgn.Call(0, 0, uintptr(cx+1), uintptr(cy+1), uintptr(d), uintptr(d))
	if rgn != 0 {
		procSetWindowRgn.Call(c.hwnd, rgn, 1) // the window owns the region now
	}
}

// applyListTheme gives a list box's scroll bars the dark look in a dark
// palette (a failure leaves the standard ones).
func (c *Control) applyListTheme() {
	if c.kind != kindListBox || procSetWindowTheme.Find() != nil {
		return
	}
	name := "Explorer"
	if c.w.Palette().Dark {
		name = "DarkMode_Explorer"
	}
	procSetWindowTheme.Call(c.hwnd, uintptr(unsafe.Pointer(utf16Ptr(name))), 0)
}

// Pill adds a status pill: a fully rounded SuccessBG shape with a dot and
// the text in SuccessText, at x, y with size cx x cy (DIPs). SetText works.
func (w *Window) Pill(x, y, cx, cy int, text string) *Control {
	c := w.add(kindPill, "STATIC", ssOwnerDraw, 0, x, y, cx, cy, text)
	c.SetStyle(stylePill)
	return c
}

// paintPill draws the pill into r (pixels) of hdc.
func (c *Control) paintPill(hdc uintptr, r rect) {
	w := c.w
	p := w.Palette()
	dc, full := hdc, r
	buf := newBuffer(hdc, r)
	if buf != nil {
		dc, full = buf.dc, rect{0, 0, buf.w, buf.h}
	}
	fillSolid(dc, full, c.backColor(p))
	radius := int(full.Bottom-full.Top) / 2
	fillRoundRect(dc, full, radius, p.SuccessBG)
	if p.HighContrast {
		strokeRoundRect(dc, full, radius, w.border(), p.SuccessText)
	}
	font := c.currentFont()
	text := c.Text()
	dot, gap := int32(w.px(pillDot)), int32(w.px(pillGap))
	flags := uintptr(dtSingleLine | dtNoPrefix)
	m := drawText(dc, text, font, p.SuccessText, rect{0, 0, full.Right - full.Left, full.Bottom - full.Top}, flags|dtCalcRect)
	tw := min(m.Right-m.Left, full.Right-full.Left-2*int32(w.px(pillPad))-dot-gap)
	x := full.Left + (full.Right-full.Left-(dot+gap+tw))/2
	cy := full.Top + (full.Bottom-full.Top)/2
	fillEllipse(dc, rect{x, cy - dot/2, x + dot, cy - dot/2 + dot}, p.SuccessText)
	drawText(dc, text, font, p.SuccessText, rect{x + dot + gap, full.Top, x + dot + gap + tw + 2, full.Bottom},
		flags|dtVCenter|dtEndEllipsis)
	if buf != nil {
		buf.flush(r.Left, r.Top)
	}
}

// measureItemStruct is MEASUREITEMSTRUCT.
type measureItemStruct struct {
	CtlType    uint32
	CtlID      uint32
	ItemID     uint32
	ItemWidth  uint32
	ItemHeight uint32
	ItemData   uintptr
}

// measureItem answers WM_MEASUREITEM for an owner-drawn list box.
func (w *Window) measureItem(lp uintptr) bool {
	mis := *(**measureItemStruct)(unsafe.Pointer(&lp))
	if mis.CtlType != odtListBox {
		return false
	}
	mis.ItemHeight = uint32(w.px(rowHeight))
	return true
}

// listScroll is the width in DIPs a row keeps free for the vertical scroll
// bar, whether it is shown or not (so a row never wraps differently when the
// bar comes).
const listScroll = 17

// rowLayout returns, for a row's text, the stamp (or ""), the rest, the
// stamp's width in pixels and the pixel width the rest wraps in.
func (c *Control) rowLayout(line string) (stamp, rest string, stampW, avail int) {
	w := c.w
	rest = line
	if st, r, ok := splitTime(line); ok {
		stamp, rest = st, r
		// A reference stamp, not the row's own: the font is proportional, and
		// every row's text must start at the same x.
		ref := "00:00"
		if len(stamp) == 8 {
			ref = "00:00:00"
		}
		stampW = max(c.textWidth(ref), c.textWidth(stamp)) + w.px(timeGap)
	}
	avail = max(w.px(c.cx)-w.px(listScroll)-w.px(2*listPadX)-stampW, w.px(40))
	return
}

// textHeightPx measures s wrapped at width px in the control's font, the way
// paintListItem draws it.
func (c *Control) textHeightPx(s string, width int) int {
	hdc, _, _ := procGetDC.Call(c.hwnd)
	if hdc == 0 {
		return 0
	}
	defer procReleaseDC.Call(c.hwnd, hdc)
	old, _, _ := procSelectObject.Call(hdc, c.currentFont())
	defer procSelectObject.Call(hdc, old)
	if s == "" {
		s = " "
	}
	r := rect{Right: int32(width)}
	procDrawTextW.Call(hdc, uintptr(unsafe.Pointer(utf16Ptr(s))), ^uintptr(0), uintptr(unsafe.Pointer(&r)),
		dtCalcRect|dtWordBreak|dtNoPrefix)
	return int(r.Bottom - r.Top)
}

// rowHeightPx is the height in pixels of a row showing line: one row, or as
// many lines as its text wraps to.
func (c *Control) rowHeightPx(line string) int {
	_, rest, _, avail := c.rowLayout(line)
	return max(c.w.px(rowHeight), c.textHeightPx(rest, avail)+c.w.px(8)+c.w.border())
}

// remeasure sets every row's height for the list box's current width and
// font, if the width changed since the last time.
func (c *Control) remeasure() {
	wpx := c.w.px(c.cx)
	if wpx == c.measuredW {
		return
	}
	c.measuredW = wpx
	for i, l := range c.Lines() {
		c.send(lbSetItemHeight, uintptr(i), uintptr(c.rowHeightPx(l)))
	}
	c.redraw()
}

// paintListItem draws one row of an owner-drawn list box: the row colour
// (accent surface when selected), a time in muted text, the text, the divider
// under the row and, for keyboard focus, the accent ring.
func (c *Control) paintListItem(dis *drawItemStruct) {
	w := c.w
	p := w.Palette()
	r := dis.RcItem
	if dis.ItemID == 0xFFFFFFFF { // an empty list with the focus
		fillSolid(dis.HDC, r, c.backColor(p))
		return
	}
	selected := dis.ItemState&odsSelected != 0
	ui := c.send(wmQueryUIState, 0, 0)
	focus := dis.ItemState&odsFocus != 0 && dis.ItemState&odsNoFocusRect == 0 && ui&uisfHideFocus == 0
	line := c.lineText(int(dis.ItemID))
	last := int(dis.ItemID) == int(c.send(lbGetCount, 0, 0))-1

	dc, full := dis.HDC, r
	buf := newBuffer(dis.HDC, r)
	if buf != nil {
		dc, full = buf.dc, rect{0, 0, buf.w, buf.h}
	}
	back, text, muted := c.backColor(p), p.Text, p.Muted
	if selected {
		back = p.AccentSurface
		if p.HighContrast {
			back, text, muted = p.Accent, p.OnAccent, p.OnAccent
		}
	}
	fillSolid(dc, full, back)
	bw := int32(w.border())
	if !last {
		fillSolid(dc, rect{full.Left, full.Bottom - bw, full.Right, full.Bottom}, p.Divider)
	}
	font := c.currentFont()
	stamp, rest, stampW, avail := c.rowLayout(line)
	x := full.Left + int32(w.px(listPadX))
	flags := uintptr(dtNoPrefix)
	// The text wraps; it and the time start at the same height, centred in
	// the row.
	th := int32(c.textHeightPx(rest, avail))
	top := full.Top + (full.Bottom-full.Top-bw-th)/2
	if stamp != "" {
		drawText(dc, stamp, font, muted, rect{x, top, x + int32(stampW), top + th}, flags|dtSingleLine)
	}
	drawText(dc, rest, font, text, rect{x + int32(stampW), top, x + int32(stampW) + int32(avail), top + th + 2}, flags|dtWordBreak)
	if focus {
		strokeRoundRect(dc, full, 0, w.px(ringWidth), p.Accent)
	}
	if buf != nil {
		buf.flush(r.Left, r.Top)
	}
}

// lineText returns line i of a list box.
func (c *Control) lineText(i int) string {
	l := int(c.send(lbGetTextLen, uintptr(i), 0))
	if l < 0 {
		return ""
	}
	buf := make([]uint16, l+1)
	c.send(lbGetText, uintptr(i), uintptr(unsafe.Pointer(&buf[0])))
	return windows.UTF16ToString(buf)
}
