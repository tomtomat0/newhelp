package winui

import (
	"runtime"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/i18n"
)

// DialogIcon is the coloured bar a dialog shows left of its heading.
type DialogIcon int

const (
	DialogNone DialogIcon = iota
	DialogInfo
	DialogWarning
	DialogError
	DialogQuestion
)

// DialogButton is one button of a dialog: its text, how it is drawn, and
// the value Dialog returns when it is clicked.
type DialogButton struct {
	Text   string
	Kind   ButtonKind
	Result int
}

// DialogSpec describes a dialog. Buttons are right-aligned in the order
// given; none is the default button, so Enter does nothing. Esc and the
// close box return CancelResult.
type DialogSpec struct {
	Title, Heading, Text string
	Icon                 DialogIcon
	Buttons              []DialogButton
	CancelResult         int
	TopMost              bool
	// Close, if not nil, closes the dialog with CancelResult once it is
	// closed (what the dialog asks about is gone).
	Close <-chan struct{}
}

// Layout of a dialog, in DIPs.
const (
	dialogWidth  = 400
	dialogPad    = 24 // left, right and top margin
	dialogBar    = 4  // the icon bar's width
	dialogBarGap = 12
	dialogGap    = 8  // between heading and text
	dialogAbove  = 24 // between the text and the buttons
	dialogBtnH   = 40 // a button's height; 3 DIPs of it on each side are room for the focus ring
	dialogBtnGap = 8
	dialogRing   = 3
	dialogBelow  = dialogPad - dialogRing
	dialogMinBtn = 100
	dialogMinBox = 60 // the least height of a scrolling text box
)

// dialogWarning is the warning bar's colour, RGB(0x9A,0x67,0x00).
var dialogWarning = RGB(0x9A, 0x67, 0x00)

var dialogLang atomic.Pointer[string]

// SetLanguage sets the language ("de" or "en") of the OK, Yes and No
// buttons MessageBox shows; unset (or ""), it is the Windows display
// language.
func SetLanguage(lang string) {
	if lang == "" {
		dialogLang.Store(nil)
		return
	}
	dialogLang.Store(&lang)
}

func dialogText(key string) string {
	if p := dialogLang.Load(); p != nil {
		return i18n.T(*p, key)
	}
	return i18n.T(i18n.Detect(), key)
}

var (
	// dialogOpened, if not nil, is called on a dialog's UI thread once it is
	// laid out and its owner disabled, before its message loop starts (for
	// tests). It must not block.
	dialogOpened func(d *dialogWin)
	// dialogHidden keeps dialogs hidden (for tests).
	dialogHidden bool

	dialogHook atomic.Pointer[func(s DialogSpec, press func(result int))]
	shotHook   atomic.Pointer[func(w *Window, press func(result int))]
)

// SetDialogShotHook makes every dialog that opens call h, on a new
// goroutine, with its window (to Capture it once it is shown) and a press
// function that closes it with the given result. nil clears it. For the
// pictures of the uishots tests.
func SetDialogShotHook(h func(w *Window, press func(result int))) {
	if h == nil {
		shotHook.Store(nil)
		return
	}
	shotHook.Store(&h)
}

// SetDialogTestHook makes every dialog that opens call h, on a new
// goroutine, with its spec and a press function that closes that dialog
// with the given result (safe to call from any goroutine). nil clears it.
func SetDialogTestHook(h func(s DialogSpec, press func(result int))) {
	if h == nil {
		dialogHook.Store(nil)
		return
	}
	dialogHook.Store(&h)
}

// dialogWin is an open dialog. Its fields are used on its UI thread only.
type dialogWin struct {
	w        *Window
	owner    *Window
	spec     DialogSpec
	result   int
	done     bool
	disabled bool // the owner is disabled by this dialog

	buttons []*Control
	text    *Control // the text: a label, or textBox
	textBox *Control // the scrolling text box, if the text is too long for a label
}

// press closes the dialog with result. It may be called from any goroutine.
func (d *dialogWin) press(result int) {
	d.w.Post(func() { d.finish(result) })
}

// finish closes the dialog with result (UI thread).
func (d *dialogWin) finish(result int) {
	if d.done {
		return
	}
	d.done = true
	d.result = result
	d.release()
	d.w.Destroy()
}

// release enables the owner again, before the dialog goes so the owner
// gets the activation.
func (d *dialogWin) release() {
	if d.disabled {
		d.disabled = false
		procEnableWindow.Call(d.owner.hwnd, 1)
	}
}

// Dialog shows a modal dialog and returns the result of the button clicked,
// or CancelResult for Esc or the close box. It may be called from any
// goroutine: it locks its own OS thread and runs its own window and message
// loop. With an owner (not nil), the owner is disabled while the dialog is
// open and the dialog is centred on it; without, it is centred on the
// screen.
func Dialog(owner *Window, s DialogSpec) int {
	r, _ := dialog(owner, s)
	return r
}

// dialog is Dialog; ok is false if no window could be made.
func dialog(owner *Window, s DialogSpec) (result int, ok bool) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	if owner != nil && owner.isDestroyed() {
		owner = nil
	}
	d := &dialogWin{owner: owner, spec: s, result: s.CancelResult}
	w, err := NewWindow(Options{
		Title:      s.Title,
		Width:      dialogWidth,
		Height:     200,
		TopMost:    s.TopMost,
		EscCloses:  true,
		NoMinimize: true,
		Hidden:     dialogHidden || dialogHook.Load() != nil, // a test hook: no window flashes up
		OnClose:    func() { d.finish(s.CancelResult) },
	})
	if err != nil {
		return s.CancelResult, false
	}
	d.w = w
	if owner != nil {
		// Owned: stays above its owner.
		procSetWindowLongPtrW.Call(w.hwnd, gwlpHwndParent, owner.hwnd)
	}
	d.build()
	d.centre()
	if owner != nil {
		procEnableWindow.Call(owner.hwnd, 0)
		d.disabled = true
	}
	if dialogOpened != nil {
		dialogOpened(d)
	}
	if s.Close != nil {
		go func() {
			select {
			case <-s.Close:
				d.press(s.CancelResult)
			case <-w.Destroyed():
			}
		}()
	}
	if h := dialogHook.Load(); h != nil {
		go (*h)(s, d.press)
	}
	if h := shotHook.Load(); h != nil {
		go (*h)(w, d.press)
	}
	w.Loop()
	d.release()
	// A dialog opened from its owner's own callback runs nested on the
	// owner's thread. If the owner was destroyed meanwhile, the WM_QUIT its
	// WM_NCDESTROY posted ended this loop instead of the owner's: post it
	// again, so the owner's Loop returns too. (Not on another thread: its
	// quit flag would outlive the dialog on a pooled thread.)
	if owner != nil && owner.isDestroyed() && owner.thread == windows.GetCurrentThreadId() {
		procPostQuitMessage.Call(0)
	}
	return d.result, true
}

// gwlpHwndParent is GWLP_HWNDPARENT (-8), which sets a window's owner.
const gwlpHwndParent = ^uintptr(7)

// barColor is the icon bar's colour in palette p.
func barColor(icon DialogIcon, p Palette) uint32 {
	switch icon {
	case DialogWarning:
		if p.HighContrast {
			return p.Accent
		}
		return dialogWarning
	case DialogError:
		return p.Danger
	}
	return p.Accent
}

// maxClient is the most height in DIPs the client area may have: the
// window, frame included, stays within 70 % of the work area.
func (d *dialogWin) maxClient() int {
	work, ok := workAreaOf(d.w.hwnd)
	if !ok {
		return 560
	}
	_, wh := d.w.windowSizePx()
	_, ch := d.w.clientSizePx()
	limit := int(work.Bottom-work.Top)*70/100 - (wh - ch)
	return limit * 96 / int(d.w.dpi)
}

// build adds the controls and sizes the window to fit them.
func (d *dialogWin) build() {
	w, s := d.w, d.spec
	// The buttons first, to know how wide the dialog must be: it grows past
	// dialogWidth (as far as the screen allows) rather than let them leave it.
	widths := make([]int, len(s.Buttons))
	need := 2*dialogPad - 2*dialogRing - dialogBtnGap
	for i, b := range s.Buttons {
		result := b.Result
		c := w.Button(0, 0, dialogMinBtn, dialogBtnH, b.Text, func() { d.finish(result) })
		c.SetKind(b.Kind)
		widths[i] = max(dialogMinBtn, c.TextWidth(b.Text)+2*20+2*dialogRing)
		need += widths[i] + dialogBtnGap
		d.buttons = append(d.buttons, c)
	}
	width := max(dialogWidth, need)
	if work, ok := workAreaOf(w.hwnd); ok {
		width = max(dialogWidth, min(width, (int(work.Right-work.Left)-40)*96/int(w.dpi)))
	}

	x := dialogPad
	if s.Icon != DialogNone {
		x += dialogBar + dialogBarGap
	}
	cw := width - dialogPad - x
	y := dialogPad

	barH := 0
	if s.Heading != "" {
		h := w.Label(x, y, cw, 22, s.Heading)
		h.SetStyle(StyleHeading)
		hh := h.TextHeight()
		h.Move(x, y, cw, hh)
		y += hh
		barH = hh
		if s.Text != "" {
			y += dialogGap
		}
	}
	if s.Text != "" {
		t := w.Label(x, y, cw, 20, s.Text)
		t.SetStyle(StyleBody)
		th := t.TextHeight()
		room := d.maxClient() - y - dialogAbove - dialogBtnH - dialogBelow
		if th > room {
			// Too much text: a read-only box that scrolls instead.
			room = max(room, dialogMinBox)
			t.Show(false)
			tb := w.WrapTextBox(x, y, cw, room, true)
			tb.SetStyle(StyleBody)
			tb.SetText(s.Text)
			d.text, d.textBox = tb, tb
			th = room
		} else {
			t.Move(x, y, cw, th)
			d.text = t
		}
		y += th
		if barH == 0 {
			barH = th
		}
	}
	if s.Icon != DialogNone {
		bar := w.Label(dialogPad, dialogPad, dialogBar, max(barH, 22), "")
		bar.SetColors(0, barColor(s.Icon, w.Palette()))
	}

	y += dialogAbove
	right := width - dialogPad + dialogRing
	for i := len(d.buttons) - 1; i >= 0; i-- {
		right -= widths[i]
		d.buttons[i].Move(right, y, widths[i], dialogBtnH)
		right -= dialogBtnGap
	}
	w.SetClientSize(width, y+dialogBtnH+dialogBelow)
}

// centre moves the dialog to the centre of its owner, or of the screen's
// work area, and inside the work area.
func (d *dialogWin) centre() {
	var r rect
	procGetWindowRect.Call(d.w.hwnd, uintptr(unsafe.Pointer(&r)))
	cx, cy := r.Right-r.Left, r.Bottom-r.Top
	var area, ref rect
	var haveArea bool
	if o := d.owner; o != nil && !o.Minimized() {
		procGetWindowRect.Call(o.hwnd, uintptr(unsafe.Pointer(&ref)))
		area, haveArea = workAreaOf(o.hwnd)
	} else {
		area, haveArea = primaryWorkArea()
		ref = area
	}
	if !haveArea && ref == (rect{}) {
		return
	}
	x := ref.Left + (ref.Right-ref.Left-cx)/2
	y := ref.Top + (ref.Bottom-ref.Top-cy)/2
	if haveArea {
		x = max(area.Left, min(x, area.Right-cx))
		y = max(area.Top, min(y, area.Bottom-cy))
	}
	procSetWindowPos.Call(d.w.hwnd, 0, uintptr(x), uintptr(y), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
}
