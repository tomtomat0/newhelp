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
)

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
		d.Icon, _, _ = procLoadIconW.Call(0, idiInformation)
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
// (cut to 127 characters). Clicking the icon brings the window to the
// front. If the icon is already shown, only the tooltip changes.
func (w *Window) AddTray(tooltip string) error {
	if w.trayOn {
		w.SetTrayTip(tooltip)
		return nil
	}
	d := w.trayData(nifMessage|nifIcon|nifTip, tooltip)
	if r, _, err := procShellNotifyIconW.Call(nimAdd, uintptr(unsafe.Pointer(d))); r == 0 {
		if err == nil || errors.Is(err, windows.ERROR_SUCCESS) {
			err = errors.New("Shell_NotifyIcon failed")
		}
		return err
	}
	w.trayOn, w.trayTip = true, tooltip
	return nil
}

// SetTrayTip changes the tray icon's tooltip; it does nothing if there is
// no tray icon.
func (w *Window) SetTrayTip(s string) {
	if !w.trayOn {
		return
	}
	w.trayTip = s
	procShellNotifyIconW.Call(nimModify, uintptr(unsafe.Pointer(w.trayData(nifTip, s))))
}

// RemoveTray removes the tray icon, if any. Destroying the window removes
// it too.
func (w *Window) RemoveTray() {
	if !w.trayOn {
		return
	}
	w.trayOn = false
	procShellNotifyIconW.Call(nimDelete, uintptr(unsafe.Pointer(w.trayData(0, ""))))
}
