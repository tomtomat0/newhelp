//go:build uishots

package helper

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// TestShotsHelper writes a picture of the one-time helper's window in each
// state (code, connected, question, permanent access question) and of every
// page of the setup window (start, install confirm, progress, done, failed,
// uninstall confirm), in light, dark and high contrast at 96 and 192 DPI,
// into $RH_SHOTS_DIR/helper-<state>-<palette>-<dpi>.png. It is skipped when
// RH_SHOTS_DIR is not set.
func TestShotsHelper(t *testing.T) {
	dir := os.Getenv("RH_SHOTS_DIR")
	if dir == "" {
		t.Skip("RH_SHOTS_DIR not set")
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	light, dark := winui.LightPalette(), winui.DarkPalette()
	// Stand-ins for a high-contrast theme's system colours, by GetSysColor index.
	hc := winui.HighContrastPalette(func(i int) uint32 {
		switch i {
		case 5: // COLOR_WINDOW
			return winui.RGB(0, 0, 0)
		case 8: // COLOR_WINDOWTEXT
			return winui.RGB(255, 255, 255)
		case 13: // COLOR_HIGHLIGHT
			return winui.RGB(0x1A, 0xEB, 0xFF)
		case 14: // COLOR_HIGHLIGHTTEXT
			return winui.RGB(0, 0, 0)
		case 15: // COLOR_BTNFACE
			return winui.RGB(0, 0, 0)
		case 17: // COLOR_GRAYTEXT
			return winui.RGB(0x3F, 0xF2, 0x3F)
		}
		return 0
	})
	palettes := []struct {
		name string
		p    winui.Palette
	}{{"light", light}, {"dark", dark}, {"hc", hc}}

	for _, pal := range palettes {
		for _, dpi := range []uint32{96, 192} {
			name := fmt.Sprintf("%s-%d", pal.name, dpi)
			t.Run(name, func(t *testing.T) {
				p := pal.p
				winui.SetPaletteForTest(&p)
				winui.SetDPIForTest(dpi)
				defer winui.SetPaletteForTest(nil)
				defer winui.SetDPIForTest(0)
				path := func(state string) string {
					return filepath.Join(dir, fmt.Sprintf("helper-%s-%s.png", state, name))
				}
				shotHelper(t, "code", path("code"), func(u *WindowUI) {
					u.ShowCode("48210937")
					u.Status("connecting")
				})
				shotHelper(t, "connected", path("connected"), func(u *WindowUI) {
					connectedShot(u)
				})
				shotHelper(t, "question", path("question"), func(u *WindowUI) {
					connectedShot(u)
					go u.AskScreenView(context.Background(), "Tom", "Ich möchte die Fehlermeldung sehen")
				})
				shotHelper(t, "permanent", path("permanent"), func(u *WindowUI) {
					u.Activity(ActConnected, "Tom")
					go u.AskPermanent(context.Background(), install.Question{Supporter: "Tom",
						Note: "damit ich die Sicherungen weiter betreuen kann"})
				})
				shotSetup(t, path, pal.name == "hc")
			})
		}
	}
}

// connectedShot makes u look like a supervised session with a few activity lines.
func connectedShot(u *WindowUI) {
	u.Activity(ActConnected, "Tom")
	u.Activity(ActRanReadOnly, "Druckerwarteschlange prüfen")
	u.Activity(ActReadFile, "Logdatei des Druckers lesen")
	u.Activity(ActSystemInfo, "Datenträger prüfen")
}

// shotHelper opens the helper window in German, runs setup on its thread,
// waits for it to settle and captures it to path.
func shotHelper(t *testing.T, state, path string, setup func(u *WindowUI)) {
	t.Helper()
	type made struct {
		u   *WindowUI
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		u, err := newWindowUI("de", false, false)
		ready <- made{u, err}
		if err == nil {
			u.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	u := m.u
	defer func() {
		u.Destroy()
		<-loopDone
	}()
	// A long Allow delay keeps Allow in its disabled look.
	u.allowDelay, u.permDelay = time.Hour, time.Hour
	setup(u)
	if state == "question" || state == "permanent" {
		waitUI(t, u, "the question", func() bool { return promptOpen(u) || permOpen(u) })
	}
	onUI(t, u, func() { u.w.Show() })
	time.Sleep(600 * time.Millisecond)
	onUI(t, u, func() {}) // everything posted has run
	if err := winui.Capture(u.w, path); err != nil {
		t.Errorf("%s: %v", path, err)
	}
}

// shotSetup captures the setup window's pages.
func shotSetup(t *testing.T, path func(state string) string, blackWindow bool) {
	t.Helper()
	type made struct {
		s   *SetupWindow
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		s, err := NewSetupWindow(SetupOptions{Lang: "de", Version: "1.4.0"})
		ready <- made{s, err}
		if err == nil {
			s.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	s := m.s
	defer func() {
		s.Destroy()
		<-loopDone
	}()
	tr := func(k string, a ...any) string { return i18n.Tf("de", k, a...) }
	steps := []string{tr("inst_step_copy"), tr("inst_step_shortcut"), tr("inst_step_entry")}
	for _, pg := range []struct {
		state string
		show  func()
		after func()
	}{
		{"setup-start", func() { s.ShowStart(true, nil, nil) }, nil},
		{"setup-install", func() { s.ShowInstallConfirm(`C:\Program Files\RemoteHelp`, nil, nil) }, nil},
		// No step runs: a running step spins, and a spinner is never the same
		// picture twice.
		{"setup-progress", func() { s.ShowProgress(tr("inst_running"), steps) },
			func() { s.SetStep(0, winui.StepDone); s.SetStep(1, winui.StepDone) }},
		{"setup-done", func() { s.ShowDone(tr("inst_done_title"), tr("open_app"), "", nil, nil) }, nil},
		{"setup-failed", func() { s.ShowFailed(tr("inst_failed_title"), "Zugriff verweigert", nil, nil) }, nil},
		{"setup-uninstall", func() { s.ShowUninstallConfirm(nil, nil) }, nil},
	} {
		if blackWindow && pg.state == "setup-progress" {
			// Capture takes an all-black lower half for an unpainted window, and
			// this page has no button there.
			t.Log("skipping the progress page on a black window")
			continue
		}
		pg.show()
		if pg.after != nil {
			pg.after()
		}
		s.sync(t, func() {})
		s.sync(t, func() { s.w.Show() })
		time.Sleep(600 * time.Millisecond)
		if err := winui.Capture(s.w, path(pg.state)); err != nil {
			t.Errorf("%s: %v", path(pg.state), err)
		}
	}
}
