//go:build uishots

package agent

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// TestShotsPart writes a picture of the session part's windows (the banner,
// the activity window with a question, the End session confirmation and the
// summary), in light, dark and high contrast at 96 and 192 DPI, into
// $NH_SHOTS_DIR/part-<state>-<palette>-<dpi>.png. It is skipped when
// NH_SHOTS_DIR is not set.
func TestShotsPart(t *testing.T) {
	dir := os.Getenv("NH_SHOTS_DIR")
	if dir == "" {
		t.Skip("NH_SHOTS_DIR not set")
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
					return filepath.Join(dir, fmt.Sprintf("part-%s-%s.png", state, name))
				}
				// A high-contrast picture that can't be taken is skipped, not failed.
				fail := t.Errorf
				if pal.name == "hc" {
					fail = t.Logf
				}
				shotPart(t, func(u *PartUI) {
					u.SetStatus(link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeSupervised, ScreenOn: true})
					waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })
					settle(t, u.ban.w)
					if err := winui.Capture(u.ban.w, path("banner")); err != nil {
						fail("banner: %v", err)
					}
				})
				shotPart(t, func(u *PartUI) {
					u.SetStatus(link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeSupervised})
					u.allowDelay = time.Hour // Allow stays in its disabled look
					for _, l := range []string{
						"14:03  Geprüft: Druckerwarteschlange prüfen",
						"14:08  Datei gelesen: Logdatei des Druckers lesen",
						"14:11  Geändert: Windows-Update neu gestartet, danach den Drucker-Treiber neu installiert und die Warteschlange geleert",
						"14:15  Geprüft: Datenträger prüfen",
					} {
						u.AddActivity(l)
					}
					ctx, cancel := context.WithCancel(context.Background())
					defer cancel()
					go u.AskScreen(ctx, "Tom", "Ich möchte die Fehlermeldung sehen")
					waitOn(t, u.act.w, "the question", func() bool { return u.act.asker.Open() != nil && u.act.shown })
					settle(t, u.act.w)
					if err := winui.Capture(u.act.w, path("activity")); err != nil {
						fail("activity: %v", err)
					}
				})
				shotPart(t, func(u *PartUI) {
					u.SetStatus(link.Status{Supporter: "Tom", Connected: true})
					waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })
					captured := make(chan error, 1)
					winui.SetDialogShotHook(func(w *winui.Window, press func(int)) {
						time.Sleep(100 * time.Millisecond) // Capture itself waits for a stable picture
						captured <- winui.Capture(w, path("end"))
						press(endCancel)
					})
					defer winui.SetDialogShotHook(nil)
					u.openEnd()
					select {
					case err := <-captured:
						if err != nil {
							fail("end: %v", err)
						}
					case <-time.After(20 * time.Second):
						t.Error("the End confirmation did not open")
					}
					waitEndClosed(t, u)
				})
				shotPart(t, func(u *PartUI) {
					start := time.Date(2026, 11, 26, 14, 2, 0, 0, time.Local)
					sum := link.Summary{ID: "1", Supporter: "Tom", Start: start, End: start.Add(18 * time.Minute),
						Lines: []string{
							"14:03  Geprüft: Datenträger prüfen",
							"14:05  Datei gelesen: Logdatei des Druckers lesen",
							"14:11  Geändert: Windows-Update neu gestartet",
							"14:14  Geprüft: Druckerwarteschlange prüfen",
							"14:17  Geändert: Druckerdienst neu gestartet, danach den Treiber neu installiert und die Warteschlange geleert",
						}}
					ctx, cancel := context.WithCancel(context.Background())
					defer cancel()
					go u.ShowSummary(ctx, sum)
					var s *sumWin
					deadline := time.Now().Add(10 * time.Second)
					for s == nil {
						if l := u.currentSummaries(); len(l) == 1 {
							s = l[0]
						} else if time.Now().After(deadline) {
							t.Error("no summary window")
							return
						}
						time.Sleep(10 * time.Millisecond)
					}
					on(t, s.w, func() { s.w.Show() })
					settle(t, s.w)
					if err := winui.Capture(s.w, path("summary")); err != nil {
						fail("summary: %v", err)
					}
				})
			})
		}
	}
}

// settle gives w time to paint after it was shown, then waits until what was
// posted to it has run.
func settle(t *testing.T, w *winui.Window) {
	t.Helper()
	time.Sleep(100 * time.Millisecond) // Capture itself waits for a stable picture
	on(t, w, func() {})
}

// shotPart runs f with a PartUI in German whose windows are not hidden, on
// its own thread, and turns it off after.
func shotPart(t *testing.T, f func(u *PartUI)) {
	t.Helper()
	type made struct {
		u   *PartUI
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	a := &fakeActions{calls: make(chan string, 8)}
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		u, err := newPartUI("de", a, false)
		ready <- made{u, err}
		if err == nil {
			u.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	defer func() {
		m.u.Off()
		<-loopDone
	}()
	f(m.u)
}
