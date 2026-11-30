package supporter

import (
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/winui"
)

var (
	feUser32          = windows.NewLazySystemDLL("user32.dll")
	feGetDlgItem      = feUser32.NewProc("GetDlgItem")
	feGetWindowLong   = feUser32.NewProc("GetWindowLongPtrW")
	feSetWindowLong   = feUser32.NewProc("SetWindowLongPtrW")
	feSetWindowPos    = feUser32.NewProc("SetWindowPos")
	feGwlExStyle      = ^uintptr(19) // -20
	feExClientEdge    = uintptr(0x200)
	feGwlStyle        = ^uintptr(15) // -16
	feHScroll         = uintptr(0x00100000)
	feSetWindowTheme  = windows.NewLazySystemDLL("uxtheme.dll").NewProc("SetWindowTheme")
	feSwpFrameChanged = uintptr(0x0020 | 0x0001 | 0x0002 | 0x0004 | 0x0010) // + NOSIZE, NOMOVE, NOZORDER, NOACTIVATE
)

// flatEdit takes the sunken 3-D edge off a text box, which sits on a card
// that draws the border, and gives its scroll bars the dark look in a dark
// palette (as at the time of the call). noHScroll also takes off its
// horizontal scroll bar (for a box whose lines are wrapped to fit). A failed
// call leaves the standard look.
func flatEdit(w *winui.Window, c *winui.Control, noHScroll bool) {
	h, _, _ := feGetDlgItem.Call(w.Handle(), uintptr(c.ID()))
	if h == 0 {
		return
	}
	ex, _, _ := feGetWindowLong.Call(h, feGwlExStyle)
	feSetWindowLong.Call(h, feGwlExStyle, ex&^feExClientEdge)
	if noHScroll {
		st, _, _ := feGetWindowLong.Call(h, feGwlStyle)
		feSetWindowLong.Call(h, feGwlStyle, st&^feHScroll)
	}
	feSetWindowPos.Call(h, 0, 0, 0, 0, 0, feSwpFrameChanged)
	if feSetWindowTheme.Find() == nil {
		name := "Explorer"
		if winui.CurrentPalette().Dark {
			name = "DarkMode_Explorer"
		}
		if n, err := windows.UTF16PtrFromString(name); err == nil {
			feSetWindowTheme.Call(h, uintptr(unsafe.Pointer(n)), 0)
		}
	}
}
