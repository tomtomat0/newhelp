package agent

import (
	"runtime"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// FallbackUI is what the session part shows when it cannot reach a
// verified RemoteHelp service (another program holds the pipe, or there is
// no pipe) although the service is installed: permanent access may be on,
// so the client must still see a tray icon, saying so honestly, with a
// way to read what it means and to try turning permanent access off. It
// owns a hidden window for the tray icon, on the thread that made it.
type FallbackUI struct {
	lang, reason string
	turnOff      func()
	// msgBox shows a message box (tests replace it).
	msgBox func(text string, flags uint32) int

	tray      *winui.Window
	boxes     sync.WaitGroup
	closeOnce sync.Once
	retrying  bool // tray thread
}

// NewFallbackUI makes the fallback tray in lang; reason says in lang what
// failed (for the details), turnOff runs the turn-off flow (on a goroutine
// of its own). The calling goroutine must have called runtime.LockOSThread
// and must then call Loop.
func NewFallbackUI(lang, reason string, turnOff func()) (*FallbackUI, error) {
	f := &FallbackUI{lang: lang, reason: reason, turnOff: turnOff}
	f.msgBox = func(text string, flags uint32) int { return winui.MessageBox(nil, title, text, flags) }
	tray, err := winui.NewWindow(winui.Options{Title: title, Width: 200, Height: 100, Hidden: true,
		OnClose: func() {}}) // never shown; only Close closes it
	if err != nil {
		return nil, err
	}
	f.tray = tray
	tray.Post(f.show)
	return f, nil
}

// show adds the tray icon and its menu (tray thread).
func (f *FallbackUI) show() {
	f.tray.SetTrayIcon(winui.TrayIdle)
	f.tray.SetTrayMenu([]winui.MenuItem{
		{Text: i18n.T(f.lang, "menu_details"), OnClick: f.details},
		{Text: i18n.T(f.lang, "menu_turn_off"), OnClick: func() { go f.turnOff() }},
	})
	if err := f.tray.AddTray(i18n.T(f.lang, "tray_service_failed")); err != nil {
		f.retryTray()
	}
}

// retryTray tries the tray icon again every trayRetry until it shows (tray
// thread), as PartUI does at logon.
func (f *FallbackUI) retryTray() {
	if f.retrying {
		return
	}
	f.retrying = true
	time.AfterFunc(trayRetry, func() {
		f.tray.Post(func() {
			f.retrying = false
			if !f.tray.TrayOn() && f.tray.AddTray(f.tray.TrayTip()) != nil {
				f.retryTray()
			}
		})
	})
}

// details explains what the icon means, in a message box on a thread of
// its own.
func (f *FallbackUI) details() {
	text := i18n.Tf(f.lang, "service_failed_info", f.reason)
	f.boxes.Add(1)
	go func() {
		defer f.boxes.Done()
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		f.msgBox(text, winui.MBOK|winui.MBIconWarning|winui.MBSetForeground|winui.MBTopMost)
	}()
}

// Loop handles the tray until Close. Call it on the goroutine that called
// NewFallbackUI.
func (f *FallbackUI) Loop() { f.tray.Loop() }

// Close removes the icon; Loop returns. Any goroutine may call it.
func (f *FallbackUI) Close() { f.closeOnce.Do(func() { f.tray.Destroy() }) }

// Wait waits until the details boxes shown are closed.
func (f *FallbackUI) Wait() { f.boxes.Wait() }
