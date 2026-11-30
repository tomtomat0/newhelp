package supporter

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// fakeControls stands in for the Manager behind the feed window.
type fakeControls struct {
	mu      sync.Mutex
	open    []SessionInfo
	stopErr error
	calls   chan string // "stop s1", "supervise s2", "end s1"
}

func newFakeControls(ids ...string) *fakeControls {
	f := &fakeControls{calls: make(chan string, 10)}
	f.setOpen(ids...)
	return f
}

func (f *fakeControls) setOpen(ids ...string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.open = nil
	for _, id := range ids {
		f.open = append(f.open, SessionInfo{ID: id, Computer: "PC-" + id, Mode: "auto"})
	}
}

func (f *fakeControls) List() []SessionInfo {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]SessionInfo(nil), f.open...)
}

func (f *fakeControls) StopCurrent(ctx context.Context, id string) error {
	f.calls <- "stop " + id
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.stopErr
}

func (f *fakeControls) SetSupervised(ctx context.Context, id string) error {
	f.calls <- "supervise " + id
	return nil
}

func (f *fakeControls) End(ctx context.Context, id string) error {
	f.calls <- "end " + id
	return nil
}

// call waits for the next call; "" if none comes soon.
func (f *fakeControls) call(wait time.Duration) string {
	select {
	case c := <-f.calls:
		return c
	case <-time.After(wait):
		return ""
	}
}

// feedWindowTest runs a hidden feed window on feed and ctl.
type feedWindowTest struct {
	t       *testing.T
	feed    *Feed
	ctl     *fakeControls
	opened  chan *feedWindow
	notices chan string
	cancel  context.CancelFunc
	done    chan error
}

func startFeedWindow(t *testing.T, ctl *fakeControls) *feedWindowTest {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	ft := &feedWindowTest{
		t: t, feed: NewFeed(), ctl: ctl, cancel: cancel,
		opened: make(chan *feedWindow, 1), notices: make(chan string, 10), done: make(chan error, 1),
	}
	opts := feedWindowOpts{
		hidden: true,
		notice: func(s string) { ft.notices <- s },
		opened: func(fw *feedWindow) { ft.opened <- fw },
	}
	go func() { ft.done <- runFeedWindow(ctx, ft.feed, ctl, opts) }()
	t.Cleanup(func() {
		cancel()
		select {
		case <-ft.done:
		case <-time.After(5 * time.Second):
			t.Error("runFeedWindow did not return")
		}
	})
	return ft
}

// window waits for the window to open; it skips the test if no window can
// be made.
func (ft *feedWindowTest) window() *feedWindow {
	ft.t.Helper()
	select {
	case fw := <-ft.opened:
		return fw
	case err := <-ft.done:
		ft.t.Skipf("no window: %v", err)
	case <-time.After(5 * time.Second):
		ft.t.Fatal("the feed window did not open")
	}
	return nil
}

// onFeed runs f on fw's UI thread and waits for it.
func onFeed(t *testing.T, fw *feedWindow, f func()) {
	t.Helper()
	ran := make(chan struct{})
	fw.w.Post(func() {
		defer close(ran)
		f()
	})
	select {
	case <-ran:
	case <-fw.w.Destroyed():
		t.Fatal("the feed window is gone")
	}
}

// waitLines waits until fw shows n lines and returns them.
func waitLines(t *testing.T, fw *feedWindow, n int) []string {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for {
		var lines []string
		onFeed(t, fw, func() { lines = fw.list.Lines() })
		if len(lines) >= n || time.Now().After(deadline) {
			if len(lines) != n {
				t.Fatalf("feed window lines %q, want %d", lines, n)
			}
			return lines
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func connectEvent(id string, mode proto.Mode) FeedEvent {
	return FeedEvent{Time: time.Now(), SessionID: id, Computer: "PC-" + id, Op: opConnect, Outcome: "connected (" + string(mode) + ")", Mode: mode}
}

// TestFeedWindowLines: the window opens with the first connect, shows each
// event's line with what the agent sent escaped, keeps the last 500 lines,
// is minimised (never hidden or destroyed) when closed and is shown again by
// the next connect.
func TestFeedWindowLines(t *testing.T) {
	ft := startFeedWindow(t, newFakeControls("s1"))
	select {
	case <-ft.opened:
		t.Fatal("the window opened before any session connected")
	case <-time.After(100 * time.Millisecond):
	}
	events := []FeedEvent{
		connectEvent("s1", proto.ModeAuto),
		{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Get-Service\n\x1b[2JRemove-Item C:\\x", Outcome: outcomeRunning},
		{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Get-Service\n\x1b[2JRemove-Item C:\\x", Outcome: "exit 1"},
	}
	for _, e := range events {
		ft.feed.publish(e)
	}
	fw := ft.window()
	lines := waitLines(t, fw, 3)
	for i, e := range events {
		if lines[i] != e.Line() {
			t.Errorf("line %d = %q, want %q", i, lines[i], e.Line())
		}
	}
	if !strings.Contains(lines[1], `run  Get-Service ⏎ \x1b[2JRemove-Item C:\x  → running`) {
		t.Errorf("line %q does not show the script escaped on one line", lines[1])
	}
	onFeed(t, fw, func() {
		if cx, cy := fw.w.ClientSize(); cx > feedWidth || cy > feedHeight || cx < 300 || cy < 200 {
			t.Errorf("client size %d x %d, want %d x %d (or less on a small screen)", cx, cy, feedWidth, feedHeight)
		}
		if fw.stop.Text() != "Stop current command" || fw.supervise.Text() != "Require approval (Supervised)" || fw.end.Text() != "End session" {
			t.Errorf("buttons %q, %q, %q", fw.stop.Text(), fw.supervise.Text(), fw.end.Text())
		}
		if fw.shown != 1 {
			t.Errorf("shown %d times, want 1", fw.shown)
		}
		_, ly, _, lh := fw.list.Rect()
		_, by, _, _ := fw.stop.Rect()
		if ly+lh > by || lh < 200 {
			t.Errorf("list at y %d, height %d; buttons at %d", ly, lh, by)
		}
	})

	// Closing minimises the window; the next connect shows it again.
	testPostMessageW.Call(fw.w.Handle(), testWMClose, 0, 0)
	ft.feed.publish(FeedEvent{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opStop, Outcome: outcomeNothingToStop})
	waitLines(t, fw, 4)
	onFeed(t, fw, func() {
		if fw.shown != 1 {
			t.Errorf("shown %d times before the next connect", fw.shown)
		}
		if fw.minimized != 1 {
			t.Errorf("minimised %d times after one close, want 1", fw.minimized)
		}
	})
	ft.feed.publish(connectEvent("s2", proto.ModeSupervised))
	waitLines(t, fw, 5)
	onFeed(t, fw, func() {
		if fw.shown != 2 {
			t.Errorf("shown %d times after the next connect, want 2", fw.shown)
		}
	})

	// Only the last 500 lines stay, each with its session.
	for i := range 600 {
		ft.feed.publish(FeedEvent{Time: time.Now(), SessionID: fmt.Sprint("s", i), Op: opListDir, Detail: fmt.Sprint(i), Outcome: outcomeOK})
	}
	lines = waitLines(t, fw, 500)
	onFeed(t, fw, func() {
		if len(fw.sessions) != 500 || fw.sessions[0] != "s100" || fw.sessions[499] != "s599" {
			t.Errorf("%d sessions from %q to %q", len(fw.sessions), fw.sessions[0], fw.sessions[len(fw.sessions)-1])
		}
	})
	if !strings.Contains(lines[0], "s100") || !strings.Contains(lines[499], "s599") {
		t.Errorf("lines from %q to %q", lines[0], lines[499])
	}

	ft.cancel()
	select {
	case <-fw.w.Destroyed():
	case <-time.After(5 * time.Second):
		t.Fatal("the window stayed after ctx ended")
	}
}

// TestFeedWindowStopButton: the buttons act on the session of the selected
// line, or on the only open session; with several open and none selected,
// the supporter is asked to select a line.
func TestFeedWindowStopButton(t *testing.T) {
	ctl := newFakeControls("s1")
	ft := startFeedWindow(t, ctl)
	ft.feed.publish(connectEvent("s1", proto.ModeAuto))
	fw := ft.window()
	waitLines(t, fw, 1)

	// One session open, nothing selected: Stop stops it.
	onFeed(t, fw, func() { fw.stop.Click() })
	if c := ctl.call(5 * time.Second); c != "stop s1" {
		t.Fatalf("call %q, want stop s1", c)
	}

	// Two open, nothing selected: nothing is done, the supporter is asked.
	ctl.setOpen("s1", "s2")
	ft.feed.publish(connectEvent("s2", proto.ModeAuto))
	ft.feed.publish(FeedEvent{Time: time.Now(), SessionID: "s1", Computer: "PC-s1", Op: opRun, Detail: "Get-Date", Outcome: outcomeRunning})
	waitLines(t, fw, 3)
	onFeed(t, fw, func() { fw.stop.Click() })
	select {
	case n := <-ft.notices:
		if !strings.Contains(n, "Select a line") {
			t.Errorf("notice %q", n)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no notice with two sessions and no selection")
	}
	if c := ctl.call(100 * time.Millisecond); c != "" {
		t.Fatalf("call %q with no session chosen", c)
	}

	// A line of s2 selected: every button acts on s2; then s1's line.
	onFeed(t, fw, func() {
		fw.list.Select(1)
		fw.stop.Click()
		fw.supervise.Click()
		fw.end.Click()
	})
	got := map[string]bool{}
	for range 3 {
		got[ctl.call(5*time.Second)] = true
	}
	if !got["stop s2"] || !got["supervise s2"] || !got["end s2"] {
		t.Fatalf("calls %v, want stop, supervise and end of s2", got)
	}
	onFeed(t, fw, func() {
		fw.list.Select(2)
		fw.stop.Click()
	})
	if c := ctl.call(5 * time.Second); c != "stop s1" {
		t.Fatalf("call %q, want stop s1", c)
	}

	// A failed stop gets a line of its own.
	ctl.mu.Lock()
	ctl.stopErr = errors.New("session s1: session ended: idle")
	ctl.mu.Unlock()
	onFeed(t, fw, func() { fw.stop.Click() })
	ctl.call(5 * time.Second)
	lines := waitLines(t, fw, 4)
	if !strings.HasSuffix(lines[3], "  s1  Stop current command failed: session s1: session ended: idle") {
		t.Errorf("error line %q", lines[3])
	}

	// No session open and nothing selected: the supporter is told.
	ctl.setOpen()
	onFeed(t, fw, func() {
		fw.list.Select(-1)
		fw.end.Click()
	})
	select {
	case n := <-ft.notices:
		if n != "No session is open." {
			t.Errorf("notice %q", n)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no notice with no session open")
	}
}

// TestFeedWindowCloseMinimises: closing the shown window minimises it, so
// the buttons stay one click away for the open session; the next connect
// restores it.
func TestFeedWindowCloseMinimises(t *testing.T) {
	ctl := newFakeControls("s1")
	ctx, cancel := context.WithCancel(context.Background())
	opened := make(chan *feedWindow, 1)
	done := make(chan error, 1)
	feed := NewFeed()
	go func() {
		done <- runFeedWindow(ctx, feed, ctl, feedWindowOpts{notice: func(string) {}, opened: func(fw *feedWindow) { opened <- fw }})
	}()
	t.Cleanup(func() {
		cancel()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			t.Error("runFeedWindow did not return")
		}
	})
	feed.publish(connectEvent("s1", proto.ModeAuto))
	var fw *feedWindow
	select {
	case fw = <-opened:
	case err := <-done:
		t.Skipf("no window: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("the feed window did not open")
	}
	waitLines(t, fw, 1)
	onFeed(t, fw, func() {
		if !fw.w.Visible() || fw.w.Minimized() {
			t.Errorf("visible %v, minimised %v after connect", fw.w.Visible(), fw.w.Minimized())
		}
	})
	testPostMessageW.Call(fw.w.Handle(), testWMClose, 0, 0)
	deadline := time.Now().Add(5 * time.Second)
	for {
		var vis, min bool
		onFeed(t, fw, func() { vis, min = fw.w.Visible(), fw.w.Minimized() })
		if vis && min {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("after close: visible %v, minimised %v; want a minimised window", vis, min)
		}
		time.Sleep(10 * time.Millisecond)
	}
	select {
	case <-fw.w.Destroyed():
		t.Fatal("closing destroyed the window")
	default:
	}
	feed.publish(connectEvent("s2", proto.ModeAuto))
	waitLines(t, fw, 2)
	onFeed(t, fw, func() {
		if !fw.w.Visible() || fw.w.Minimized() {
			t.Errorf("visible %v, minimised %v after the next connect", fw.w.Visible(), fw.w.Minimized())
		}
	})
}

// TestFeedNoOverlap: no control overlaps another or leaves the window, at
// 100 % and 200 %.
func TestFeedNoOverlap(t *testing.T) {
	for _, dpi := range []uint32{96, 192} {
		t.Run(fmt.Sprint(dpi), func(t *testing.T) {
			winui.SetDPIForTest(dpi)
			defer winui.SetDPIForTest(0)
			ft := startFeedWindow(t, newFakeControls("s1"))
			ft.feed.publish(connectEvent("s1", proto.ModeAuto))
			fw := ft.window()
			waitLines(t, fw, 1)
			var overlaps []string
			onFeed(t, fw, func() { overlaps = winui.Overlaps(fw.w) })
			if len(overlaps) != 0 {
				t.Errorf("overlapping controls: %q", overlaps)
			}
		})
	}
}
