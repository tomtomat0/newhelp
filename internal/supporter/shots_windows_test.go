//go:build uishots

package supporter

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// TestShotsSupporter writes a picture of the approval dialog (Approve enabled
// and still disabled) and the feed window in light, dark and high contrast at
// 96 and 192 DPI into $NH_SHOTS_DIR/supporter-<state>-<palette>-<dpi>.png. It
// is skipped when NH_SHOTS_DIR is not set.
func TestShotsSupporter(t *testing.T) {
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
	script := strings.Join([]string{
		`$svc = Get-Service -Name Spooler`,
		`if ($svc.Status -ne 'Running') {`,
		`    Restart-Service -Name Spooler -Force`,
		`}`,
		`Get-Service Spooler | Select-Object Name, Status`,
	}, "\n")
	approval := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionRun, Body: script,
		Reason: "the printer does not respond", Note: "Ich starte den Druckerdienst neu, damit der Drucker wieder reagiert."}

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
					return filepath.Join(dir, fmt.Sprintf("supporter-%s-%s.png", state, name))
				}
				shotApproval(t, approval, 0, path("approval"))
				shotApproval(t, approval, time.Hour, path("approval-wait"))
				shotFeed(t, path("feed"))
			})
		}
	}
}

// shotApproval shows the approval dialog (Approve disabled for delay), waits
// for it to settle and captures it to path.
func shotApproval(t *testing.T, a Approval, delay time.Duration, path string) {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	opened := make(chan *approvalDialog, 1)
	done := make(chan struct{})
	go func() {
		defer close(done)
		runApprovalDialog(ctx, a, delay, false, func(d *approvalDialog) { opened <- d })
	}()
	defer func() {
		cancel()
		<-done
	}()
	select {
	case d := <-opened:
		time.Sleep(100 * time.Millisecond) // Capture itself waits for a stable picture
		if err := winui.Capture(d.w, path); err != nil {
			t.Errorf("%s: %v", path, err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the dialog did not open")
	}
}

// shotFeed shows the feed window with a few lines and captures it to path.
func shotFeed(t *testing.T, path string) {
	t.Helper()
	fw, loopDone, err := openFeedWindow(newFakeControls("s1"), feedWindowOpts{notice: func(string) {}})
	if err != nil {
		t.Skipf("no window: %v", err)
	}
	defer func() {
		fw.w.Destroy()
		<-loopDone
	}()
	events := []FeedEvent{
		connectEvent("s1", proto.ModeSupervised),
		{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Get-Service Spooler", Outcome: outcomeRunning},
		{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Get-Service Spooler", Outcome: "exit 0"},
		{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Restart-Service Spooler -Force", Outcome: "exit 1"},
	}
	for _, e := range events {
		fw.w.Post(func() { fw.show(e) })
	}
	fw.w.Post(func() { fw.list.Select(2) })
	time.Sleep(100 * time.Millisecond) // Capture itself waits for a stable picture
	if err := winui.Capture(fw.w, path); err != nil {
		t.Errorf("%s: %v", path, err)
	}
}
