package supporter

import (
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// TestFeedWindowEndedSelection: when the selected line's session has ended,
// the buttons do nothing but say so, even if another session is open (the
// supporter meant the ended one); with nothing selected they act on the only
// open session.
func TestFeedWindowEndedSelection(t *testing.T) {
	ctl := newFakeControls("s1", "s2")
	ft := startFeedWindow(t, ctl)
	ft.feed.publish(connectEvent("s1", proto.ModeAuto))
	ft.feed.publish(connectEvent("s2", proto.ModeAuto))
	fw := ft.window()
	waitLines(t, fw, 2)

	ctl.setOpen("s2") // s1 ended
	onFeed(t, fw, func() {
		fw.list.Select(0) // s1's line
		fw.stop.Click()
	})
	select {
	case n := <-ft.notices:
		if n != "Session s1 has ended. Select a line of an open session." {
			t.Errorf("notice %q", n)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no notice for the ended session")
	}
	if c := ctl.call(100 * time.Millisecond); c != "" {
		t.Fatalf("call %q on another session than the selected one", c)
	}
	onFeed(t, fw, func() {
		fw.list.Select(-1)
		fw.stop.Click()
	})
	if c := ctl.call(5 * time.Second); c != "stop s2" {
		t.Fatalf("call %q with nothing selected, want stop s2", c)
	}

	onFeed(t, fw, func() { fw.list.Select(0) })
	ctl.setOpen("s2", "s3")
	onFeed(t, fw, func() { fw.stop.Click() })
	select {
	case n := <-ft.notices:
		if !strings.Contains(n, "has ended") {
			t.Errorf("notice %q", n)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no notice")
	}
	if c := ctl.call(100 * time.Millisecond); c != "" {
		t.Fatalf("call %q", c)
	}
}
