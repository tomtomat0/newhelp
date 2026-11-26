package agent

import (
	"context"
	"errors"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// fakeActions records what the PartUI asks the service to do.
type fakeActions struct{ calls chan string }

func (a *fakeActions) EndSession(turnOff bool) {
	if turnOff {
		a.calls <- "end+turnoff"
		return
	}
	a.calls <- "end"
}
func (a *fakeActions) TurnOff() { a.calls <- "turnoff" }
func (a *fakeActions) ScreenView(on bool) {
	if on {
		a.calls <- "screen on"
		return
	}
	a.calls <- "screen off"
}

// boxCall is one message box the PartUI showed.
type boxCall struct {
	text  string
	flags uint32
}

type testPart struct {
	u     *PartUI
	a     *fakeActions
	boxes chan boxCall
	mu    sync.Mutex
	reply int // what the fake message box answers
}

// newTestPartUI makes a hidden PartUI with its loop on a locked thread,
// Allow clickable at once and fake message boxes; it is turned off when the
// test ends. It skips the test if no window can be made.
func newTestPartUI(t *testing.T, lang string) *testPart {
	t.Helper()
	tp := &testPart{a: &fakeActions{calls: make(chan string, 8)}, boxes: make(chan boxCall, 8), reply: winui.IDNo}
	type made struct {
		u   *PartUI
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		u, err := newPartUI(lang, tp.a, true)
		ready <- made{u, err}
		if err == nil {
			u.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	tp.u = m.u
	m.u.allowDelay = 0
	m.u.msgBox = func(_ *winui.Window, text string, flags uint32) int {
		tp.boxes <- boxCall{text, flags}
		tp.mu.Lock()
		defer tp.mu.Unlock()
		return tp.reply
	}
	t.Cleanup(func() {
		m.u.Off()
		select {
		case <-loopDone:
		case <-time.After(5 * time.Second):
			t.Error("Loop did not return after Off")
		}
	})
	return tp
}

func (tp *testPart) setReply(r int) {
	tp.mu.Lock()
	defer tp.mu.Unlock()
	tp.reply = r
}

// on runs f on w's UI thread and waits.
func on(t *testing.T, w *winui.Window, f func()) {
	t.Helper()
	done := make(chan struct{})
	w.Post(func() {
		defer close(done)
		f()
	})
	select {
	case <-done:
	case <-w.Destroyed():
		// f may have destroyed it (a button that closes the window).
		select {
		case <-done:
		case <-time.After(200 * time.Millisecond):
			t.Fatal("window gone")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("posted function did not run")
	}
}

// waitOn polls cond on w's UI thread until it is true.
func waitOn(t *testing.T, w *winui.Window, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for {
		var ok bool
		on(t, w, func() { ok = cond() })
		if ok {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func expectCall(t *testing.T, a *fakeActions, want string) {
	t.Helper()
	select {
	case got := <-a.calls:
		if got != want {
			t.Fatalf("action %q, want %q", got, want)
		}
	case <-time.After(10 * time.Second):
		t.Fatalf("no %q action", want)
	}
}

func expectNoCall(t *testing.T, a *fakeActions) {
	t.Helper()
	select {
	case got := <-a.calls:
		t.Fatalf("unexpected action %q", got)
	case <-time.After(150 * time.Millisecond):
	}
}

func menuTexts(items []winui.MenuItem) []string {
	var s []string
	for _, it := range items {
		if it.Checked {
			s = append(s, it.Text+" [x]")
		} else {
			s = append(s, it.Text)
		}
	}
	return s
}

// menuItem runs the OnClick of the tray menu item text on the tray's thread.
func menuItem(t *testing.T, tp *testPart, text string) {
	t.Helper()
	var f func()
	on(t, tp.u.tray, func() {
		for _, it := range tp.u.tray.TrayMenu() {
			if it.Text == text && !it.Disabled {
				f = it.OnClick
			}
		}
	})
	if f == nil {
		t.Fatalf("no menu item %q", text)
	}
	go tp.u.tray.Post(f) // a message box may block the tray thread
}

func TestPartBannerShownWhileConnected(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u

	u.SetStatus(link.Status{Supporter: "Tom\x1b[2J"})
	waitOn(t, u.tray, "the idle tooltip", func() bool {
		return u.tray.TrayTip() == "RemoteHelp: Tom[2J can connect to this PC."
	})
	on(t, u.tray, func() {
		if got := strings.Join(menuTexts(u.tray.TrayMenu()), "|"); got != "Show activity|Turn off permanent access" {
			t.Errorf("idle menu %q", got)
		}
		if k := u.tray.TrayIconKind(); k != winui.TrayIdle {
			t.Errorf("idle tray icon %v", k)
		}
	})
	on(t, u.ban.w, func() {
		if u.ban.shown {
			t.Error("banner shown while nobody is connected")
		}
	})

	u.SetStatus(link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeSupervised, ScreenOn: true})
	waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })
	on(t, u.ban.w, func() {
		if got, want := u.ban.text.Text(), "● Tom is connected – changes need approval"; got != want {
			t.Errorf("banner %q, want %q", got, want)
		}
		if !u.ban.screen.Checked() || u.ban.screen.Text() != "Allow screen view" {
			t.Errorf("screen box %q checked %v", u.ban.screen.Text(), u.ban.screen.Checked())
		}
		if u.ban.end.Text() != "End session" || !u.ban.end.Visible() || !u.ban.end.Enabled() {
			t.Error("End session not on the banner")
		}
	})
	waitOn(t, u.tray, "the connected tooltip", func() bool { return u.tray.TrayTip() == "RemoteHelp: Tom is connected" })
	on(t, u.tray, func() {
		want := "Show activity|Allow screen view [x]|Turn off permanent access|End session"
		if got := strings.Join(menuTexts(u.tray.TrayMenu()), "|"); got != want {
			t.Errorf("connected menu %q, want %q", got, want)
		}
		if k := u.tray.TrayIconKind(); k != winui.TrayConnected {
			t.Errorf("connected tray icon %v", k)
		}
	})

	// Unticking the box (banner or menu) switches screen view off.
	on(t, u.ban.w, func() { u.ban.screen.Click() })
	expectCall(t, tp.a, "screen off")
	menuItem(t, tp, "Allow screen view")
	expectCall(t, tp.a, "screen off")

	// Auto mode shows in the banner.
	u.SetStatus(link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeAuto})
	waitOn(t, u.ban.w, "the Auto banner", func() bool {
		return u.ban.text.Text() == "● Tom is connected – changes without asking" && !u.ban.screen.Checked()
	})

	u.SetStatus(link.Status{Supporter: "Tom"})
	waitOn(t, u.ban.w, "the banner to go", func() bool { return !u.ban.shown })
}

func TestPartEndConfirm(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	u.SetStatus(link.Status{Supporter: "Tom", Connected: true})
	waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })

	open := func(viaMenu bool) *endWin {
		t.Helper()
		if viaMenu {
			menuItem(t, tp, "End session")
		} else {
			on(t, u.ban.w, func() { u.ban.end.Click() })
		}
		deadline := time.Now().Add(10 * time.Second)
		for u.currentEnd() == nil {
			if time.Now().After(deadline) {
				t.Fatal("no End confirmation")
			}
			time.Sleep(10 * time.Millisecond)
		}
		e := u.currentEnd()
		on(t, e.w, func() {
			if got := e.label.Text(); got != "End the session with Tom?" {
				t.Errorf("question %q", got)
			}
			if e.end.Text() != "End session" || e.endOff.Text() != "End and turn off permanent access" || e.cancel.Text() != "Cancel" {
				t.Errorf("buttons %q %q %q", e.end.Text(), e.endOff.Text(), e.cancel.Text())
			}
			if !e.cancel.IsDefault() || e.end.IsDefault() || e.endOff.IsDefault() {
				t.Error("Cancel is not the only default button")
			}
		})
		return e
	}
	closed := func(e *endWin) {
		t.Helper()
		select {
		case <-e.w.Destroyed():
		case <-time.After(10 * time.Second):
			t.Fatal("End confirmation still open")
		}
	}

	e := open(false)
	on(t, e.w, func() { e.cancel.Click() })
	closed(e)
	expectNoCall(t, tp.a)

	e = open(true)
	on(t, e.w, func() { e.end.Click() })
	closed(e)
	expectCall(t, tp.a, "end")

	e = open(false)
	on(t, e.w, func() { e.endOff.Click() })
	closed(e)
	expectCall(t, tp.a, "end+turnoff")

	// The session ending closes an open confirmation.
	e = open(false)
	u.SetStatus(link.Status{Supporter: "Tom"})
	closed(e)
	expectNoCall(t, tp.a)
}

func TestPartAskAllow(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	act := u.act
	promptOpen := func() bool {
		return act.asker.Open() != nil && act.prompt.Visible() && act.allow.Visible() && act.deny.Visible()
	}

	for _, tc := range []struct {
		click string
		want  bool
	}{{"allow", true}, {"deny", false}} {
		ans := make(chan bool, 1)
		go func() { ans <- u.AskAllow(context.Background(), "Tom", proto.ModeAuto) }()
		waitOn(t, act.w, "the Allow prompt", promptOpen)
		on(t, act.w, func() {
			if got, want := act.prompt.Text(), "Tom wants to connect to this PC (automatic – changes without asking). Allow?"; got != want {
				t.Errorf("prompt %q, want %q", got, want)
			}
			if act.allow.IsDefault() || act.deny.IsDefault() {
				t.Error("Allow or Deny is the default button")
			}
			if !act.shown {
				t.Error("activity window not opened for the prompt")
			}
			if tc.click == "allow" {
				act.allow.Click()
			} else {
				act.deny.Click()
			}
		})
		if got := waitBool(t, ans); got != tc.want {
			t.Errorf("%s: answer %v", tc.click, got)
		}
		on(t, act.w, func() {
			if act.prompt.Visible() || act.allow.Visible() {
				t.Error("prompt still shown after the answer")
			}
		})
	}

	// ctx ending closes it with no; Allow is disabled for allowDelay.
	u.allowDelay = time.Hour
	ctx, cancel := context.WithCancel(context.Background())
	ans := make(chan bool, 1)
	go func() { ans <- u.AskScreen(ctx, "Tom", "to see the error\x1b") }()
	waitOn(t, act.w, "the screen prompt", promptOpen)
	on(t, act.w, func() {
		if got, want := act.prompt.Text(), "Tom asks to see your screen: to see the error. Allow?"; got != want {
			t.Errorf("screen prompt %q, want %q", got, want)
		}
		if act.allow.Enabled() {
			t.Error("Allow enabled at once")
		}
	})
	cancel()
	if waitBool(t, ans) {
		t.Error("a cancelled prompt answered yes")
	}
	waitOn(t, act.w, "the prompt to close", func() bool { return act.asker.Open() == nil && !act.prompt.Visible() })
}

func TestPartSummaryOK(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	start := time.Date(2026, 11, 26, 9, 5, 0, 0, time.Local)
	sum := link.Summary{ID: "1", Supporter: "Tom", Start: start, End: start.Add(40 * time.Minute),
		Lines: []string{"09:05  Session started with Tom (changes need approval).", "09:10  Checked: disk\x1b"}}

	show := func() (chan bool, *sumWin) {
		t.Helper()
		res := make(chan bool, 1)
		go func() { res <- u.ShowSummary(context.Background(), sum) }()
		deadline := time.Now().Add(10 * time.Second)
		for {
			if s := u.currentSummaries(); len(s) == 1 {
				return res, s[0]
			}
			if time.Now().After(deadline) {
				t.Fatal("no summary window")
			}
			time.Sleep(10 * time.Millisecond)
		}
	}

	res, s := show()
	on(t, s.w, func() {
		if got, want := s.head.Text(), "Tom was connected to this PC from 26 Nov 2026, 09:05 to 09:45. This was done:"; got != want {
			t.Errorf("head %q, want %q", got, want)
		}
		if got, want := s.lines.Text(), "09:05  Session started with Tom (changes need approval).\n09:10  Checked: disk"; got != want {
			t.Errorf("lines %q, want %q", got, want)
		}
		if !s.ok.IsDefault() || s.ok.Text() != "OK" || s.turnOff.Text() != "Turn off permanent access" {
			t.Errorf("buttons %q (default %v), %q", s.ok.Text(), s.ok.IsDefault(), s.turnOff.Text())
		}
		s.ok.Click()
	})
	if waitBool(t, res) {
		t.Error("OK said turn off")
	}

	// Turn off asks first: No keeps the window, Yes turns off.
	res, s = show()
	tp.setReply(winui.IDNo)
	go s.w.Post(s.turnOff.Click)
	box := <-tp.boxes
	if !strings.HasPrefix(box.text, "Turn off permanent access for Tom?") || box.flags&winui.MBDefButton2 == 0 {
		t.Errorf("turn-off question %q flags %#x", box.text, box.flags)
	}
	select {
	case <-res:
		t.Fatal("summary closed after No")
	case <-time.After(150 * time.Millisecond):
	}
	tp.setReply(winui.IDYes)
	go s.w.Post(s.turnOff.Click)
	<-tp.boxes
	if !waitBool(t, res) {
		t.Error("Turn off, Yes did not say turn off")
	}
}

// TestPartTurnOffFromMenu: the menu asks turn_off_q (No the default) before
// turning off, and the result is told plainly.
func TestPartTurnOffFromMenu(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	u.SetStatus(link.Status{Supporter: "Tom"})
	waitOn(t, u.tray, "the menu", func() bool { return len(u.tray.TrayMenu()) == 2 })

	tp.setReply(winui.IDNo)
	menuItem(t, tp, "Turn off permanent access")
	box := <-tp.boxes
	if want := "Turn off permanent access for Tom? Tom will no longer be able to connect to this PC without you."; box.text != want {
		t.Errorf("question %q, want %q", box.text, want)
	}
	if box.flags&winui.MBYesNo == 0 || box.flags&winui.MBDefButton2 == 0 {
		t.Errorf("question flags %#x, want Yes/No with No the default", box.flags)
	}
	expectNoCall(t, tp.a)

	tp.setReply(winui.IDYes)
	menuItem(t, tp, "Turn off permanent access")
	<-tp.boxes
	expectCall(t, tp.a, "turnoff")

	for _, tc := range []struct {
		err  error
		want string
	}{
		{nil, "Permanent access is off."},
		{&link.RemoteError{Message: "permanent access could not be turned off"}, "Permanent access could not be turned off. Try again in a minute."},
		{errors.New("link: connection closed"), "RemoteHelp is not responding. Try again in a minute."},
	} {
		u.TurnedOff(tc.err)
		select {
		case box := <-tp.boxes:
			if box.text != tc.want {
				t.Errorf("TurnedOff(%v) says %q, want %q", tc.err, box.text, tc.want)
			}
		case <-time.After(10 * time.Second):
			t.Fatalf("TurnedOff(%v) said nothing", tc.err)
		}
	}
	u.Wait()
}

func TestPartGerman(t *testing.T) {
	tp := newTestPartUI(t, "de")
	u := tp.u
	u.SetStatus(link.Status{Supporter: "Tom"})
	waitOn(t, u.tray, "the German idle tooltip", func() bool {
		return u.tray.TrayTip() == "RemoteHelp: Tom kann sich mit diesem PC verbinden."
	})
	u.SetStatus(link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeSupervised})
	waitOn(t, u.tray, "the German tooltip", func() bool { return u.tray.TrayTip() == "RemoteHelp: Tom ist verbunden" })
	waitOn(t, u.ban.w, "the German banner", func() bool {
		return u.ban.shown && u.ban.text.Text() == "● Tom ist verbunden – Änderungen nur mit Freigabe"
	})
	on(t, u.ban.w, func() {
		if u.ban.end.Text() != "Sitzung beenden" {
			t.Errorf("End button %q", u.ban.end.Text())
		}
		// The banner grows (from 600 DIPs) so the German text is not cut.
		_, _, cx, _ := u.ban.text.Rect()
		if need := u.ban.text.TextWidth(u.ban.text.Text()); need > cx {
			t.Errorf("banner text needs %d DIPs, has %d", need, cx)
		}
		if w, _ := u.ban.w.ClientSize(); w < bannerW {
			t.Errorf("banner %d DIPs wide, less than %d", w, bannerW)
		}
	})
	on(t, u.tray, func() {
		want := "Aktivität anzeigen|Bildschirmansicht erlauben|Dauerhaften Zugang ausschalten|Sitzung beenden"
		if got := strings.Join(menuTexts(u.tray.TrayMenu()), "|"); got != want {
			t.Errorf("German menu %q, want %q", got, want)
		}
	})
}

// TestPartActivityAndOff: lines reach the activity list (made printable);
// Off closes every window.
func TestPartActivityAndOff(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	u.AddActivity("10:00  Checked: disk\x1b")
	waitOn(t, u.act.w, "the activity line", func() bool {
		l := u.act.list.Lines()
		return len(l) == 1 && l[0] == "10:00  Checked: disk"
	})
	menuItemOrStatus := func() {
		u.SetStatus(link.Status{Supporter: "Tom"})
		waitOn(t, u.tray, "the menu", func() bool { return len(u.tray.TrayMenu()) == 2 })
	}
	menuItemOrStatus()
	menuItem(t, tp, "Show activity")
	waitOn(t, u.act.w, "the activity window", func() bool { return u.act.shown })

	u.Off()
	for _, w := range []*winui.Window{u.tray, u.ban.w, u.act.w} {
		select {
		case <-w.Destroyed():
		case <-time.After(10 * time.Second):
			t.Fatal("a window survived Off")
		}
	}
}

// TestPartRequestFailed: a failed End session or screen view switch is told
// plainly.
func TestPartRequestFailed(t *testing.T) {
	tp := newTestPartUI(t, "en")
	for _, tc := range []struct{ typ, want string }{
		{link.TEndSession, "The session could not be ended: RemoteHelp is not responding. Try again in a minute."},
		{link.TScreenToggle, "Screen view could not be switched: RemoteHelp is not responding. Try again in a minute."},
	} {
		tp.u.RequestFailed(tc.typ, errors.New("context deadline exceeded"))
		select {
		case box := <-tp.boxes:
			if box.text != tc.want {
				t.Errorf("%s failed: %q, want %q", tc.typ, box.text, tc.want)
			}
		case <-time.After(10 * time.Second):
			t.Fatalf("%s failed: nothing said", tc.typ)
		}
	}
	tp.u.Wait()
}
