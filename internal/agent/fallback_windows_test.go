package agent

import (
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/winui"
)

// newTestFallback makes a FallbackUI with its loop on a locked thread and a
// fake message box; it is closed when the test ends.
func newTestFallback(t *testing.T, lang, reason string, turnOff func()) (*FallbackUI, chan string) {
	t.Helper()
	boxes := make(chan string, 4)
	type made struct {
		f   *FallbackUI
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		f, err := NewFallbackUI(lang, reason, turnOff)
		if err == nil {
			f.msgBox = func(text string, flags uint32) int { boxes <- text; return winui.IDOK }
		}
		ready <- made{f, err}
		if err == nil {
			f.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	t.Cleanup(func() {
		m.f.Close()
		select {
		case <-loopDone:
		case <-time.After(5 * time.Second):
			t.Error("Loop did not return after Close")
		}
	})
	return m.f, boxes
}

// TestFallbackTray: the part that cannot reach the service shows a tray
// icon saying permanent access may be on, with the details (naming what
// failed) and turning off in its menu, in German and English; Close ends
// Loop.
func TestFallbackTray(t *testing.T) {
	for _, c := range []struct{ lang, tip, details, turnOff, info string }{
		{"en", "RemoteHelp: permanent access may be on; the connection to the service failed.",
			"What does this mean?", "Turn off permanent access", "your supporter may be able to connect"},
		{"de", "RemoteHelp: Der dauerhafte Zugang ist vielleicht an; die Verbindung zum Dienst ist fehlgeschlagen.",
			"Was bedeutet das?", "Dauerhaften Zugang ausschalten", "Ihr Helfer kann sich dann möglicherweise"},
	} {
		turnedOff := make(chan struct{}, 1)
		f, boxes := newTestFallback(t, c.lang, "REASON", func() { turnedOff <- struct{}{} })
		waitOn(t, f.tray, "the fallback tooltip", func() bool { return f.tray.TrayTip() == c.tip })
		var items []winui.MenuItem
		on(t, f.tray, func() { items = f.tray.TrayMenu() })
		if got := strings.Join(menuTexts(items), "|"); got != c.details+"|"+c.turnOff {
			t.Fatalf("%s menu %q", c.lang, got)
		}
		f.tray.Post(items[0].OnClick)
		select {
		case text := <-boxes:
			if !strings.Contains(text, "(REASON)") || !strings.Contains(text, c.info) {
				t.Errorf("%s details %q", c.lang, text)
			}
		case <-time.After(10 * time.Second):
			t.Fatal("no details box")
		}
		f.tray.Post(items[1].OnClick)
		select {
		case <-turnedOff:
		case <-time.After(10 * time.Second):
			t.Fatal("turn off not run")
		}
		f.Wait()
	}
}
