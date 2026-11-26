package winui

import (
	"errors"
	"unsafe"

	"golang.org/x/sys/windows"
)

const (
	nimAdd    = 0
	nimModify = 1
	nimDelete = 2

	nifMessage = 0x1
	nifIcon    = 0x2
	nifTip     = 0x4

	trayID = 1

	mfString    = 0x0000
	mfGrayed    = 0x0001
	mfChecked   = 0x0008
	mfByCommand = 0x0000

	tpmRightButton = 0x0002
	tpmBottomAlign = 0x0020
	tpmNoNotify    = 0x0080
	tpmReturnCmd   = 0x0100

	wmNull = 0x0000

	// menuFirstID is the command ID of the tray menu's first item; control
	// IDs count up from firstControlID, far below.
	menuFirstID = 0xE000
	// maxMenuItems is the most items a tray menu has.
	maxMenuItems = 64
)

var (
	procCreatePopupMenu = user32.NewProc("CreatePopupMenu")
	procAppendMenuW     = user32.NewProc("AppendMenuW")
	procTrackPopupMenu  = user32.NewProc("TrackPopupMenu")
	procDestroyMenu     = user32.NewProc("DestroyMenu")
	procGetCursorPos    = user32.NewProc("GetCursorPos")
)

// TrayIcon is which icon the tray shows.
type TrayIcon int

const (
	// TrayIdle is the plain program icon (IDI_APPLICATION): permanent
	// access is on, nobody is connected.
	TrayIdle TrayIcon = iota
	// TrayConnected is the information icon (IDI_INFORMATION): someone is
	// connected. A new window's tray uses it until SetTrayIcon.
	TrayConnected
)

// MenuItem is one entry of the tray icon's menu.
type MenuItem struct {
	Text    string
	OnClick func() // run on the UI thread when the item is chosen
	// Disabled greys the item out; choosing it does nothing. Checked ticks it.
	Disabled, Checked bool
}

// notifyIconData is NOTIFYICONDATAW.
type notifyIconData struct {
	Size            uint32
	Hwnd            uintptr
	ID              uint32
	Flags           uint32
	CallbackMessage uint32
	Icon            uintptr
	Tip             [128]uint16
	State           uint32
	StateMask       uint32
	Info            [256]uint16
	Version         uint32
	InfoTitle       [64]uint16
	InfoFlags       uint32
	GUIDItem        windows.GUID
	BalloonIcon     uintptr
}

func (w *Window) trayData(flags uint32, tip string) *notifyIconData {
	d := &notifyIconData{Hwnd: w.hwnd, ID: trayID, Flags: flags, CallbackMessage: wmTray}
	d.Size = uint32(unsafe.Sizeof(*d))
	if flags&nifIcon != 0 {
		id := uintptr(idiInformation)
		if w.trayIcon == TrayIdle {
			id = idiApplication
		}
		d.Icon, _, _ = procLoadIconW.Call(0, id)
	}
	u := windows.StringToUTF16(tip)
	if len(u) > len(d.Tip) {
		u = u[:len(d.Tip)-1]
		u = append(u, 0)
	}
	copy(d.Tip[:], u)
	return d
}

// AddTray shows the window's icon in the notification area with tooltip
// (cut to 127 characters). Clicking the icon opens the tray menu if there is
// one (SetTrayMenu), else brings the window to the front. If the icon is
// already shown, only the tooltip changes. If it can't be shown (no taskbar
// yet, as at logon), the error is returned and the icon is added when
// Explorer's taskbar starts.
func (w *Window) AddTray(tooltip string) error {
	if w.trayOn {
		w.SetTrayTip(tooltip)
		return nil
	}
	w.trayTip, w.trayWanted = tooltip, true
	d := w.trayData(nifMessage|nifIcon|nifTip, tooltip)
	if r, _, err := procShellNotifyIconW.Call(nimAdd, uintptr(unsafe.Pointer(d))); r == 0 {
		if err == nil || errors.Is(err, windows.ERROR_SUCCESS) {
			err = errors.New("Shell_NotifyIcon failed")
		}
		return err
	}
	w.trayOn = true
	return nil
}

// TrayOn reports whether the tray icon is shown.
func (w *Window) TrayOn() bool { return w.trayOn }

// TrayTip returns the tray icon's tooltip (the one AddTray or SetTrayTip
// set last).
func (w *Window) TrayTip() string { return w.trayTip }

// SetTrayTip changes the tray icon's tooltip; it does nothing if there is
// no tray icon.
func (w *Window) SetTrayTip(s string) {
	if !w.trayOn && !w.trayWanted {
		return
	}
	w.trayTip = s
	if w.trayOn {
		procShellNotifyIconW.Call(nimModify, uintptr(unsafe.Pointer(w.trayData(nifTip, s))))
	}
}

// SetTrayIcon picks the tray icon, shown or not yet.
func (w *Window) SetTrayIcon(k TrayIcon) {
	w.trayIcon = k
	if w.trayOn {
		procShellNotifyIconW.Call(nimModify, uintptr(unsafe.Pointer(w.trayData(nifIcon, ""))))
	}
}

// RemoveTray removes the tray icon, if any. Destroying the window removes
// it too.
func (w *Window) RemoveTray() {
	w.trayWanted = false
	if !w.trayOn {
		return
	}
	w.trayOn = false
	procShellNotifyIconW.Call(nimDelete, uintptr(unsafe.Pointer(w.trayData(0, ""))))
}

// SetTrayMenu sets the menu a left or right click on the tray icon opens
// (nil: none, a click brings the window to the front). At most 64 items.
func (w *Window) SetTrayMenu(items []MenuItem) {
	w.trayMenu = append([]MenuItem(nil), items[:min(len(items), maxMenuItems)]...)
}

// TrayMenu returns the tray menu's items.
func (w *Window) TrayMenu() []MenuItem { return append([]MenuItem(nil), w.trayMenu...) }

func menuID(i int) uint16 { return uint16(menuFirstID + i) }

// buildMenu makes a popup menu of items; the caller destroys it.
func buildMenu(items []MenuItem) uintptr {
	m, _, _ := procCreatePopupMenu.Call()
	if m == 0 {
		return 0
	}
	for i, it := range items {
		flags := uintptr(mfString)
		if it.Disabled {
			flags |= mfGrayed
		}
		if it.Checked {
			flags |= mfChecked
		}
		procAppendMenuW.Call(m, flags, uintptr(menuID(i)), uintptr(unsafe.Pointer(utf16Ptr(it.Text))))
	}
	return m
}

// runMenuItem runs the OnClick of the item with command id in items; a
// disabled item, or an id that is no item's, does nothing.
func runMenuItem(items []MenuItem, id uint16) bool {
	if id < menuFirstID || int(id-menuFirstID) >= len(items) {
		return false
	}
	if it := items[id-menuFirstID]; !it.Disabled && it.OnClick != nil {
		it.OnClick()
	}
	return true
}

// showTrayMenu opens the tray menu at the mouse pointer and runs the item
// chosen (UI thread). The items are the ones at the moment it opened, even
// if SetTrayMenu changes them meanwhile.
func (w *Window) showTrayMenu() {
	items := w.trayMenu
	m := buildMenu(items)
	if m == 0 {
		return
	}
	defer procDestroyMenu.Call(m)
	var pt struct{ X, Y int32 }
	procGetCursorPos.Call(uintptr(unsafe.Pointer(&pt)))
	// The menu closes on a click elsewhere only if the window is in front.
	procSetForegroundWindow.Call(w.hwnd)
	cmd, _, _ := procTrackPopupMenu.Call(m, tpmRightButton|tpmBottomAlign|tpmNoNotify|tpmReturnCmd,
		uintptr(pt.X), uintptr(pt.Y), 0, w.hwnd, 0)
	procPostMessageW.Call(w.hwnd, wmNull, 0, 0)
	if cmd != 0 && !w.isDestroyed() {
		runMenuItem(items, uint16(cmd))
	}
}

// TrayIconKind returns the tray icon SetTrayIcon picked.
func (w *Window) TrayIconKind() TrayIcon { return w.trayIcon }
