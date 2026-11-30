package agent

import (
	"context"
	"errors"
	"fmt"
	"reflect"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/helper"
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
		if got, want := u.ban.pill.Text(), "Tom is connected"; got != want {
			t.Errorf("banner %q, want %q", got, want)
		}
		if got, want := u.ban.mode.Text(), "changes need approval"; got != want {
			t.Errorf("banner mode %q, want %q", got, want)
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
		return u.ban.mode.Text() == "changes without asking" && !u.ban.screen.Checked()
	})

	u.SetStatus(link.Status{Supporter: "Tom"})
	waitOn(t, u.ban.w, "the banner to go", func() bool { return !u.ban.shown })
}

// endDialog opens the End confirmation (banner button or tray menu) with the
// dialog hook in place and returns what the dialog shows and a function that
// closes it with a result. Closing it with spec.CancelResult is Esc.
func endDialog(t *testing.T, tp *testPart, viaMenu bool) (winui.DialogSpec, func(int)) {
	t.Helper()
	type opened struct {
		spec  winui.DialogSpec
		press func(int)
	}
	ch := make(chan opened, 1)
	winui.SetDialogTestHook(func(s winui.DialogSpec, press func(int)) { ch <- opened{s, press} })
	t.Cleanup(func() { winui.SetDialogTestHook(nil) })
	if viaMenu {
		menuItem(t, tp, "End session")
	} else {
		on(t, tp.u.ban.w, func() { tp.u.ban.end.Click() })
	}
	select {
	case o := <-ch:
		return o.spec, o.press
	case <-time.After(10 * time.Second):
		t.Fatal("no End confirmation")
		return winui.DialogSpec{}, nil
	}
}

// waitEndClosed waits until the End confirmation is no longer open.
func waitEndClosed(t *testing.T, u *PartUI) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for u.endOpen() {
		if time.Now().After(deadline) {
			t.Fatal("End confirmation still open")
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// TestEndConfirmButtons: the confirmation is a winui dialog with the question
// and three buttons, Cancel (Secondary), the turn-off one (Danger) and End
// session (Primary); Esc is Cancel.
func TestEndConfirmButtons(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	u.SetStatus(link.Status{Supporter: "Tom", Connected: true})
	waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })

	spec, press := endDialog(t, tp, false)
	if spec.Heading != "End the session with Tom?" {
		t.Errorf("question %q", spec.Heading)
	}
	var kinds []winui.ButtonKind
	var texts []string
	for _, b := range spec.Buttons {
		kinds = append(kinds, b.Kind)
		texts = append(texts, b.Text)
	}
	if want := []winui.ButtonKind{winui.Secondary, winui.Danger, winui.Primary}; !reflect.DeepEqual(kinds, want) {
		t.Errorf("button kinds %v, want %v", kinds, want)
	}
	if want := []string{"Cancel", "End and turn off permanent access", "End session"}; !reflect.DeepEqual(texts, want) {
		t.Errorf("button texts %q, want %q", texts, want)
	}
	if len(spec.Buttons) == 3 && spec.CancelResult != spec.Buttons[0].Result {
		t.Errorf("Esc result %d is not Cancel's %d", spec.CancelResult, spec.Buttons[0].Result)
	}
	// Esc: the session continues.
	press(spec.CancelResult)
	waitEndClosed(t, u)
	expectNoCall(t, tp.a)
}

// TestPartEndConfirm: each result of the End confirmation is handled, one
// confirmation at a time, and the session ending closes an open one.
func TestPartEndConfirm(t *testing.T) {
	tp := newTestPartUI(t, "en")
	u := tp.u
	u.SetStatus(link.Status{Supporter: "Tom", Connected: true})
	waitOn(t, u.ban.w, "the banner", func() bool { return u.ban.shown })

	result := func(spec winui.DialogSpec, text string) int {
		t.Helper()
		for _, b := range spec.Buttons {
			if b.Text == text {
				return b.Result
			}
		}
		t.Errorf("no button %q", text)
		return spec.CancelResult
	}

	spec, press := endDialog(t, tp, false)
	// A second request while it is open opens nothing.
	on(t, u.ban.w, func() { u.ban.end.Click() })
	press(result(spec, "Cancel"))
	waitEndClosed(t, u)
	expectNoCall(t, tp.a)

	spec, press = endDialog(t, tp, true)
	press(result(spec, "End session"))
	expectCall(t, tp.a, "end")

	spec, press = endDialog(t, tp, false)
	press(result(spec, "End and turn off permanent access"))
	expectCall(t, tp.a, "end+turnoff")

	// The session ending closes an open confirmation without acting.
	endDialog(t, tp, false)
	u.SetStatus(link.Status{Supporter: "Tom"})
	waitEndClosed(t, u)
	expectNoCall(t, tp.a)
}

// bannerProblems returns winui.Overlaps for the banner, on its thread.
func bannerProblems(t *testing.T, u *PartUI) []string {
	t.Helper()
	var p []string
	on(t, u.ban.w, func() {
		u.layoutBanner(u.ban)
		p = winui.Overlaps(u.ban.w)
	})
	return p
}

// TestBannerNoOverlap: in German, at 100 % and 200 %, with a 120-character
// name, no banner control overlaps another or leaves the banner.
func TestBannerNoOverlap(t *testing.T) {
	long := strings.Repeat("Wolfgang ", 14)[:120]
	for _, dpi := range []uint32{96, 192} {
		t.Run(fmt.Sprintf("dpi%d", dpi), func(t *testing.T) {
			winui.SetDPIForTest(dpi)
			t.Cleanup(func() { winui.SetDPIForTest(0) })
			tp := newTestPartUI(t, "de")
			u := tp.u
			for _, name := range []string{"Tom", long} {
				for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
					u.SetStatus(link.Status{Supporter: name, Connected: true, Mode: mode, ScreenOn: true})
					waitOn(t, u.ban.w, "the banner", func() bool {
						return u.ban.shown && u.ban.pill.Text() == u.name(name)+" ist verbunden" &&
							u.ban.mode.Text() == helper.BannerMode("de", mode)
					})
					if p := bannerProblems(t, u); len(p) > 0 {
						t.Errorf("%.10q mode %v: overlaps %q", name, mode, p)
					}
				}
			}
		})
	}
}

// TestSummaryLayout: 30 activity lines, in German at 100 % and 200 %: no
// control overlaps another or leaves the window, and OK is the Primary button.
func TestSummaryLayout(t *testing.T) {
	for _, dpi := range []uint32{96, 192} {
		t.Run(fmt.Sprintf("dpi%d", dpi), func(t *testing.T) {
			winui.SetDPIForTest(dpi)
			t.Cleanup(func() { winui.SetDPIForTest(0) })
			tp := newTestPartUI(t, "de")
			u := tp.u
			start := time.Date(2026, 11, 26, 9, 5, 0, 0, time.Local)
			sum := link.Summary{ID: "1", Supporter: strings.Repeat("Wolfgang ", 14)[:120], Start: start, End: start.Add(40 * time.Minute)}
			for i := 0; i < 30; i++ {
				sum.Lines = append(sum.Lines, fmt.Sprintf("09:%02d  Geprüft: Datenträger %d prüfen", i, i))
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			go u.ShowSummary(ctx, sum)
			var s *sumWin
			deadline := time.Now().Add(10 * time.Second)
			for s == nil {
				if l := u.currentSummaries(); len(l) == 1 {
					s = l[0]
				} else if time.Now().After(deadline) {
					t.Fatal("no summary window")
				}
				time.Sleep(10 * time.Millisecond)
			}
			on(t, s.w, func() {
				s.layout()
				if p := winui.Overlaps(s.w); len(p) > 0 {
					t.Errorf("overlaps: %q", p)
				}
				if s.ok.Kind() != winui.Primary {
					t.Errorf("OK is %v, want Primary", s.ok.Kind())
				}
				if got := len(s.lines.Lines()); got != 30 {
					t.Errorf("%d lines in the list", got)
				}
			})
		})
	}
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
		var order []string
		on(t, act.w, func() {
			order = act.w.TabOrder()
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
		iAllow, iDeny := -1, -1
		for i, s := range order {
			switch s {
			case u.text("btn_allow"):
				iAllow = i
			case u.text("btn_deny"):
				iDeny = i
			}
		}
		if iAllow < 0 || iDeny < 0 || iAllow > iDeny {
			t.Errorf("Tab order %q: want Allow before Deny", order)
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
		if got, want := strings.Join(s.lines.Lines(), "\n"), "09:05  Session started with Tom (changes need approval).\n09:10  Checked: disk"; got != want {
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
		return u.ban.shown && u.ban.pill.Text() == "Tom ist verbunden" && u.ban.mode.Text() == "Änderungen nur mit Freigabe"
	})
	on(t, u.ban.w, func() {
		if u.ban.end.Text() != "Sitzung beenden" {
			t.Errorf("End button %q", u.ban.end.Text())
		}
		// The banner grows (from 600 DIPs) so the German text is not cut.
		_, _, cx, _ := u.ban.pill.Rect()
		if need := u.ban.pill.TextWidth(u.ban.pill.Text()); need > cx {
			t.Errorf("banner text needs %d DIPs, has %d", need, cx)
		}
		_, _, mx, _ := u.ban.mode.Rect()
		if need := u.ban.mode.TextWidth(u.ban.mode.Text()); need > mx || !u.ban.mode.Visible() {
			t.Errorf("banner mode needs %d DIPs, has %d (visible %v)", need, mx, u.ban.mode.Visible())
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
