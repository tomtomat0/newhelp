package winui

import (
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Owner-drawn buttons (BS_OWNERDRAW, painted on WM_DRAWITEM) and custom-drawn
// check boxes (BS_AUTOCHECKBOX, painted on NM_CUSTOMDRAW). Both stay real
// BUTTON controls, so their roles, names, Tab order, Space and the
// check state stay native.

var (
	procSetWindowSubclass      = comctl32.NewProc("SetWindowSubclass")
	procDefSubclassProc        = comctl32.NewProc("DefSubclassProc")
	procRemoveWindowSubclass   = comctl32.NewProc("RemoveWindowSubclass")
	procLoadIconWithScaleDown  = comctl32.NewProc("LoadIconWithScaleDown")
	procTrackMouseEvent        = user32.NewProc("TrackMouseEvent")
	procRedrawWindow           = user32.NewProc("RedrawWindow")
	procDrawIconEx             = user32.NewProc("DrawIconEx")
	procGetSystemMetricsForDpi = user32.NewProc("GetSystemMetricsForDpi")
)

const (
	bsOwnerDraw = 0x000B
	bmClick     = 0x00F5

	wmDrawItem      = 0x002B
	wmNotify        = 0x004E
	wmMouseMove     = 0x0200
	wmLButtonDown   = 0x0201
	wmMouseLeave    = 0x02A3
	wmGetDlgCode    = 0x0087
	wmChangeUIState = 0x0127
	wmUpdateUIState = 0x0128
	wmQueryUIState  = 0x0129

	uisSet        = 1
	uisClear      = 2
	uisfHideFocus = 0x1
	uisfHideAccel = 0x2

	odtButton       = 4
	odsSelected     = 0x0001
	odsDisabled     = 0x0004
	odsFocus        = 0x0010
	odsNoAccel      = 0x0100
	odsNoFocusRect  = 0x0200
	nmCustomDraw    = ^uint32(11) // NM_CUSTOMDRAW (-12)
	cddsPrePaint    = 0x0001
	cdrfDoDefault   = 0x0000
	cdrfSkipDefault = 0x0004
	cdisSelected    = 0x0001
	cdisDisabled    = 0x0004
	cdisFocus       = 0x0010
	cdisHot         = 0x0040

	dlgcDefPushButton   = 0x0010
	dlgcUndefPushButton = 0x0020

	tmeLeave = 0x00000002

	rdwInvalidate  = 0x0001
	rdwErase       = 0x0004
	rdwUpdateNow   = 0x0100
	rdwAllChildren = 0x0080

	dtCenter      = 0x0001
	dtVCenter     = 0x0004
	dtSingleLine  = 0x0020
	dtEndEllipsis = 0x8000
	dtHidePrefix  = 0x00100000

	smCxSmIcon = 49
	diNormal   = 0x0003
	idiShield  = 32518
)

// drawItemStruct is DRAWITEMSTRUCT.
type drawItemStruct struct {
	CtlType    uint32
	CtlID      uint32
	ItemID     uint32
	ItemAction uint32
	ItemState  uint32
	HwndItem   uintptr
	HDC        uintptr
	RcItem     rect
	ItemData   uintptr
}

// nmhdr is NMHDR.
type nmhdr struct {
	HwndFrom uintptr
	IDFrom   uintptr
	Code     uint32
}

// nmCustomDrawInfo is NMCUSTOMDRAW.
type nmCustomDrawInfo struct {
	Hdr        nmhdr
	DrawStage  uint32
	HDC        uintptr
	Rc         rect
	ItemSpec   uintptr
	ItemState  uint32
	ItemLParam uintptr
}

// trackMouseEvent is TRACKMOUSEEVENT.
type trackMouseEvent struct {
	Size      uint32
	Flags     uint32
	Track     uintptr
	HoverTime uint32
}

// Layout of the drawn controls, in DIPs.
const (
	ringInset    = 3 // the shape sits this far inside the control: 2 ring + 1 gap
	ringWidth    = 2
	buttonRadius = 6
	choiceRadius = 8
	checkSize    = 16
	checkRadius  = 4
	checkGap     = 8 // between the box and the label
	glyphSize    = 32
	choicePad    = 16
	choiceGap    = 14
	shieldGap    = 6
	labelPad     = 8 // between a button's border and its text
)

// SetKind sets how a button is drawn (Secondary by default). It does
// nothing for other controls.
func (c *Control) SetKind(k ButtonKind) {
	if c.kind != kindButton {
		return
	}
	c.bkind = k
	c.redraw()
}

// Kind returns how a button is drawn.
func (c *Control) Kind() ButtonKind { return c.bkind }

// SetShield shows (on) or hides the system's administrator shield before a
// button's text.
func (c *Control) SetShield(on bool) {
	c.shield = on
	c.redraw()
}

// Shield reports whether the button shows the administrator shield.
func (c *Control) Shield() bool { return c.shield }

// SetDescription sets a Choice button's muted second line. The window text
// (and so the name screen readers announce) stays the title.
func (c *Control) SetDescription(s string) {
	c.desc = s
	c.redraw()
}

// SetGlyph sets the text a Choice button draws, centred in its glyph square, in
// place of the default chevron ("" brings the chevron back). It does nothing
// for other controls.
func (c *Control) SetGlyph(text string) {
	if c.kind != kindButton {
		return
	}
	c.glyph = text
	c.redraw()
}

// Glyph returns the text set with SetGlyph.
func (c *Control) Glyph() string { return c.glyph }

func (c *Control) redraw() {
	procInvalidateRect.Call(c.hwnd, 0, 0)
}

// TabOrder returns the texts of the controls Tab moves through, in order:
// the visible, enabled controls with a tab stop, in the order they were
// made.
func (w *Window) TabOrder() []string {
	var out []string
	for _, c := range w.controls {
		s, _, _ := procGetWindowLongPtrW.Call(c.hwnd, gwlStyle)
		if s&wsTabStop == 0 || !c.Visible() || !c.Enabled() {
			continue
		}
		out = append(out, c.Text())
	}
	return out
}

// backColor is the colour behind a control: the colour of the card it lies
// in, else the window background.
func (c *Control) backColor(p Palette) uint32 {
	if fill, ok := c.w.cardColorAt(c.x, c.y, c.cx, c.cy, p); ok {
		return fill
	}
	return p.Background
}

// Hover tracking: one subclass procedure for every button, dispatching by
// hwnd (callbacks are a limited resource and never freed).
var (
	subclassMu   sync.Mutex
	subclassed   = map[uintptr]*Control{}
	subclassProc uintptr // windows.NewCallback(buttonSubclassProc), set in init
)

func init() { subclassProc = windows.NewCallback(buttonSubclassProc) }

func (c *Control) subclass() {
	if procSetWindowSubclass.Find() != nil {
		return
	}
	subclassMu.Lock()
	subclassed[c.hwnd] = c
	subclassMu.Unlock()
	procSetWindowSubclass.Call(c.hwnd, subclassProc, 1, 0)
}

func buttonSubclassProc(hwnd, m, wp, lp, id, ref uintptr) uintptr {
	subclassMu.Lock()
	c := subclassed[hwnd]
	subclassMu.Unlock()
	switch m {
	case wmMouseMove:
		if c != nil && !c.hover {
			c.hover = true
			tme := trackMouseEvent{Flags: tmeLeave, Track: hwnd}
			tme.Size = uint32(unsafe.Sizeof(tme))
			procTrackMouseEvent.Call(uintptr(unsafe.Pointer(&tme)))
			c.redraw()
		}
	case wmMouseLeave:
		if c != nil && c.hover {
			c.hover = false
			c.redraw()
		}
	case wmGetDlgCode:
		// Answer as a push button does in a dialog: the focused button acts
		// as the default, so Enter clicks the button showing the focus ring,
		// not the DM_GETDEFID one. With no default button at all, Enter
		// clicks nothing (consent questions have none).
		r, _, _ := procDefSubclassProc.Call(hwnd, m, wp, lp)
		r &^= dlgcDefPushButton | dlgcUndefPushButton
		if f, _, _ := procGetFocus.Call(); c != nil && f == hwnd && c.w.defID != 0 {
			return r | dlgcDefPushButton
		}
		return r | dlgcUndefPushButton
	case bmSetStyle:
		// The dialog manager may try to make the button a (non-)default push
		// button; it must stay owner-drawn.
		wp = wp&^0xF | bsOwnerDraw
	case wmUpdateUIState:
		r, _, _ := procDefSubclassProc.Call(hwnd, m, wp, lp)
		if c != nil {
			c.redraw()
		}
		return r
	case wmNCDestroy:
		procRemoveWindowSubclass.Call(hwnd, subclassProc, 1)
		subclassMu.Lock()
		delete(subclassed, hwnd)
		subclassMu.Unlock()
	}
	r, _, _ := procDefSubclassProc.Call(hwnd, m, wp, lp)
	return r
}

// drawItem answers WM_DRAWITEM for an owner-drawn button.
func (w *Window) drawItem(lp uintptr) bool {
	dis := *(**drawItemStruct)(unsafe.Pointer(&lp))
	switch dis.CtlType {
	case odtStatic:
		return w.drawStatic(dis)
	case odtListBox:
		c := w.byID[uint16(dis.CtlID)]
		if c == nil || c.kind != kindListBox || c.hwnd != dis.HwndItem {
			return false
		}
		c.paintListItem(dis)
		return true
	case odtButton:
	default:
		return false
	}
	c := w.byID[uint16(dis.CtlID)]
	if c == nil || c.kind != kindButton || c.hwnd != dis.HwndItem {
		return false
	}
	c.paintButton(dis.HDC, dis.RcItem, dis.ItemState)
	return true
}

// customDraw answers WM_NOTIFY NM_CUSTOMDRAW for a check box.
func (w *Window) customDraw(lp uintptr) (uintptr, bool) {
	hdr := *(**nmhdr)(unsafe.Pointer(&lp))
	if hdr.Code != nmCustomDraw {
		return 0, false
	}
	c := w.byID[uint16(hdr.IDFrom)]
	if c == nil || c.kind != kindCheckBox || c.hwnd != hdr.HwndFrom {
		return 0, false
	}
	cd := *(**nmCustomDrawInfo)(unsafe.Pointer(&lp))
	if cd.DrawStage != cddsPrePaint {
		return cdrfDoDefault, true
	}
	c.paintCheck(cd.HDC, cd.Rc, cd.ItemState)
	return cdrfSkipDefault, true
}

// inset returns r shrunk by d pixels on every side.
func inset(r rect, d int) rect {
	return rect{r.Left + int32(d), r.Top + int32(d), r.Right - int32(d), r.Bottom - int32(d)}
}

// border is the width of a 1 DIP border in pixels.
func (w *Window) border() int { return max(1, w.px(1)) }

// drawText draws s in font and color inside r with DrawTextW flags;
// with calc it only measures and returns the height.
func drawText(hdc uintptr, s string, font uintptr, color uint32, r rect, flags uintptr) rect {
	old, _, _ := procSelectObject.Call(hdc, font)
	procSetBkMode.Call(hdc, bkTransparent)
	procSetTextColor.Call(hdc, uintptr(color))
	procDrawTextW.Call(hdc, uintptr(unsafe.Pointer(utf16Ptr(s))), ^uintptr(0), uintptr(unsafe.Pointer(&r)), flags)
	procSelectObject.Call(hdc, old)
	return r
}

// paintButton draws the button into hdc's rectangle r (double-buffered).
func (c *Control) paintButton(hdc uintptr, r rect, state uint32) {
	w := c.w
	p := w.Palette()
	st := buttonState{
		Disabled: state&odsDisabled != 0,
		Pressed:  state&odsSelected != 0,
		Hover:    c.hover,
		Focus:    state&odsFocus != 0 && state&odsNoFocusRect == 0,
	}
	c.drawFocus = st.Focus
	c.paints++
	fill, border, text := buttonColors(p, c.bkind, st)

	dc, full := hdc, r
	buf := newBuffer(hdc, r)
	if buf != nil {
		dc, full = buf.dc, rect{0, 0, buf.w, buf.h}
	}
	fillSolid(dc, full, c.backColor(p))
	radius := w.px(buttonRadius)
	if c.bkind == Choice {
		radius = w.px(choiceRadius)
	}
	in := w.px(ringInset)
	shape := inset(full, in)
	bw := w.border()
	fillRoundRect(dc, shape, radius, fill)
	strokeRoundRect(dc, shape, radius, bw, border)
	if st.Focus {
		strokeRoundRect(dc, full, radius+in, w.px(ringWidth), p.Accent)
	}

	prefix := uintptr(0)
	if state&odsNoAccel != 0 {
		prefix = dtHidePrefix
	}
	content := inset(shape, bw)
	if c.bkind == Choice {
		c.paintChoice(dc, content, p, st, text, prefix)
	} else {
		// Pad once from the control's edge (ring room, border and 8 DIPs of
		// space), so TextWidth + 24 DIPs always fits whatever the rounding.
		c.paintLabel(dc, inset(full, w.px(ringInset+1+labelPad)), text, prefix)
	}
	if buf != nil {
		buf.flush(r.Left, r.Top)
	}
}

// paintLabel draws a push button's text (and shield) centred in r.
func (c *Control) paintLabel(dc uintptr, r rect, color uint32, prefix uintptr) {
	w := c.w
	font := c.currentFont()
	s := c.Text()
	flags := dtSingleLine | dtVCenter | dtEndEllipsis | prefix
	if !c.shield {
		drawText(dc, s, font, color, r, flags|dtCenter)
		return
	}
	icon, size := shieldIcon(w.dpi)
	gap := int32(w.px(shieldGap))
	m := drawText(dc, s, font, color, r, dtSingleLine|dtCalcRect|prefix)
	tw := m.Right - m.Left
	total := min(int32(size)+gap+tw, r.Right-r.Left)
	x := r.Left + (r.Right-r.Left-total)/2
	if icon != 0 {
		y := r.Top + (r.Bottom-r.Top-int32(size))/2
		procDrawIconEx.Call(dc, uintptr(x), uintptr(y), icon, uintptr(size), uintptr(size), 0, 0, diNormal)
	}
	drawText(dc, s, font, color, rect{x + int32(size) + gap, r.Top, r.Right, r.Bottom}, flags)
}

// paintChoice draws a Choice: a glyph square, then the title over the
// muted description, left-aligned and centred vertically as a block.
func (c *Control) paintChoice(dc uintptr, r rect, p Palette, st buttonState, color uint32, prefix uintptr) {
	w := c.w
	pad, gs := int32(w.px(choicePad)), int32(w.px(glyphSize))
	gx := r.Left + pad
	gy := r.Top + (r.Bottom-r.Top-gs)/2
	glyph := rect{gx, gy, gx + gs, gy + gs}
	gfill, gmark := p.AccentSurface, p.Accent
	switch {
	case st.Disabled:
		gfill, gmark = p.Background, p.DisabledText
	case p.HighContrast:
		gfill, gmark = p.Surface, p.Text
	case st.Hover || st.Pressed:
		gfill = p.Background // the choice itself is in the accent surface now
	}
	fillRoundRect(dc, glyph, w.px(choiceRadius), gfill)
	if p.HighContrast {
		strokeRoundRect(dc, glyph, w.px(choiceRadius), w.border(), gmark)
	}
	if c.glyph != "" {
		// Text in the square (a bold mark such as ? or an arrow).
		drawText(dc, c.glyph, c.currentFont(), gmark, glyph, dtCenter|dtVCenter|dtSingleLine|dtNoPrefix)
	} else {
		// A chevron pointing right.
		k := float32(w.dpi) / 96
		cx, cy := float32(gx)+float32(gs)/2, float32(gy)+float32(gs)/2
		strokeLines(dc, []pointF{{cx - 2.5*k, cy - 5.5*k}, {cx + 3*k, cy}, {cx - 2.5*k, cy + 5.5*k}}, 2*k, gmark)
	}

	tr := rect{gx + gs + int32(w.px(choiceGap)), r.Top, r.Right - pad, r.Bottom}
	title, small := c.currentFont(), styleFont(StyleSmall, w.dpi)
	wrap := uintptr(dtWordBreak | dtEditControl)
	th := drawText(dc, c.Text(), title, color, tr, wrap|dtCalcRect|prefix)
	h := th.Bottom - th.Top
	var dh int32
	if c.desc != "" {
		d := drawText(dc, c.desc, small, color, tr, wrap|dtCalcRect|dtNoPrefix)
		dh = d.Bottom - d.Top + int32(w.px(2))
	}
	top := max(r.Top, r.Top+(r.Bottom-r.Top-h-dh)/2)
	drawText(dc, c.Text(), title, color, rect{tr.Left, top, tr.Right, top + h}, wrap|prefix)
	if c.desc != "" {
		muted := p.Muted
		if st.Disabled {
			muted = p.DisabledText
		}
		drawText(dc, c.desc, small, muted, rect{tr.Left, top + h + int32(w.px(2)), tr.Right, r.Bottom}, wrap|dtNoPrefix)
	}
}

// paintCheck draws a check box: a rounded box (accent with a tick when
// checked), the focus ring around it for keyboard focus, then the label.
func (c *Control) paintCheck(hdc uintptr, r rect, state uint32) {
	w := c.w
	p := w.Palette()
	ui := c.send(wmQueryUIState, 0, 0)
	st := buttonState{
		Disabled: state&cdisDisabled != 0 || !c.Enabled(),
		Pressed:  state&cdisSelected != 0,
		Hover:    state&cdisHot != 0,
		Focus:    state&cdisFocus != 0 && ui&uisfHideFocus == 0,
	}
	c.drawFocus = st.Focus
	c.paints++
	checked := c.Checked()
	fill, border, tick, text := checkColors(p, checked, st)
	back := c.backColor(p)
	if c.brush != 0 {
		back, text = c.bg, c.fg
	}

	dc, full := hdc, r
	buf := newBuffer(hdc, r)
	if buf != nil {
		dc, full = buf.dc, rect{0, 0, buf.w, buf.h}
	}
	fillSolid(dc, full, back)
	size, in := int32(w.px(checkSize)), int32(w.px(ringInset))
	top := full.Top + (full.Bottom-full.Top-size)/2
	box := rect{full.Left + in, top, full.Left + in + size, top + size}
	fillRoundRect(dc, box, w.px(checkRadius), fill)
	strokeRoundRect(dc, box, w.px(checkRadius), w.border(), border)
	if checked {
		k := float32(w.dpi) / 96
		x, y := float32(box.Left), float32(box.Top)
		strokeLines(dc, []pointF{{x + 3.75*k, y + 8.25*k}, {x + 6.75*k, y + 11.25*k}, {x + 12.25*k, y + 5*k}}, 1.75*k, tick)
	}
	if st.Focus {
		ring := rect{box.Left - in, box.Top - in, box.Right + in, box.Bottom + in}
		strokeRoundRect(dc, ring, w.px(checkRadius)+int(in), w.px(ringWidth), p.Accent)
	}

	prefix := uintptr(0)
	if ui&uisfHideAccel != 0 {
		prefix = dtHidePrefix
	}
	lr := rect{box.Right + int32(w.px(checkGap)), full.Top, full.Right, full.Bottom}
	font := c.currentFont()
	flags := uintptr(dtWordBreak | dtEditControl | prefix)
	m := drawText(dc, c.Text(), font, text, lr, flags|dtCalcRect)
	h := m.Bottom - m.Top
	ty := max(full.Top, full.Top+(full.Bottom-full.Top-h)/2)
	drawText(dc, c.Text(), font, text, rect{lr.Left, ty, lr.Right, ty + h}, flags)
	if buf != nil {
		buf.flush(r.Left, r.Top)
	}
}

// The shield icon, one per pixel size, kept for the life of the process.
var (
	shieldMu    sync.Mutex
	shieldIcons = map[int]uintptr{}
)

// shieldIcon returns the system shield at small-icon size for dpi (0 if it
// cannot be loaded) and that size in pixels.
func shieldIcon(dpi uint32) (uintptr, int) {
	size := scale(16, dpi)
	if procGetSystemMetricsForDpi.Find() == nil {
		if s, _, _ := procGetSystemMetricsForDpi.Call(smCxSmIcon, uintptr(dpi)); s != 0 {
			size = int(s)
		}
	}
	shieldMu.Lock()
	defer shieldMu.Unlock()
	if h, ok := shieldIcons[size]; ok {
		return h, size
	}
	var h uintptr
	if procLoadIconWithScaleDown.Find() == nil {
		procLoadIconWithScaleDown.Call(0, idiShield, uintptr(size), uintptr(size), uintptr(unsafe.Pointer(&h)))
	}
	if h == 0 {
		h, _, _ = procLoadIconW.Call(0, idiShield)
	}
	shieldIcons[size] = h
	return h, size
}
