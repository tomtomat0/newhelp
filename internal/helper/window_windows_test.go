package helper

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"runtime"
	"strings"
	"testing"
	"time"
	"unsafe"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// newTestWindowUI creates a hidden WindowUI on its own locked thread running
// its loop, and destroys it when the test ends. It skips the test if no
// window can be created.
func newTestWindowUI(t *testing.T, lang string) *WindowUI {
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
		u, err := newWindowUI(lang, false, true)
		ready <- made{u, err}
		if err == nil {
			u.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	// Allow is clickable at once, so tests need not wait; TestWindowUIAllowDelay
	// sets the delay back.
	m.u.allowDelay = 0
	t.Cleanup(func() {
		m.u.Destroy()
		select {
		case <-loopDone:
		case <-time.After(5 * time.Second):
			t.Error("Loop did not return after Destroy")
		}
	})
	return m.u
}

// onUI runs f on u's UI thread and waits for it.
func onUI(t *testing.T, u *WindowUI, f func()) {
	t.Helper()
	if !u.call(f) {
		t.Fatal("window gone")
	}
}

// waitUI polls cond on the UI thread until it is true.
func waitUI(t *testing.T, u *WindowUI, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for {
		var ok bool
		onUI(t, u, func() { ok = cond() })
		if ok {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func promptOpen(u *WindowUI) bool {
	return u.prompt.Visible() && u.allow.Visible() && u.deny.Visible()
}

func promptClosed(u *WindowUI) bool {
	return !u.prompt.Visible() && !u.allow.Visible() && !u.deny.Visible()
}

func waitBool(t *testing.T, ch <-chan bool) bool {
	t.Helper()
	select {
	case v := <-ch:
		return v
	case <-time.After(10 * time.Second):
		t.Fatal("no answer within 3s")
		return false
	}
}

func TestWindowUIAskAllow(t *testing.T) {
	u := newTestWindowUI(t, "en")
	for _, tc := range []struct {
		click string
		want  bool
	}{{"allow", true}, {"deny", false}} {
		ans := make(chan bool, 1)
		go func() { ans <- u.AskAllow(context.Background(), "Tom", proto.ModeSupervised) }()
		waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
		onUI(t, u, func() {
			if got, want := u.prompt.Text(), "Tom wants to connect to this PC (changes need approval). Allow?"; got != want {
				t.Errorf("prompt %q, want %q", got, want)
			}
			if got := u.allow.Text(); got != "Allow" {
				t.Errorf("Allow button %q", got)
			}
			if got := u.deny.Text(); got != "Deny" {
				t.Errorf("Deny button %q", got)
			}
			if tc.click == "allow" {
				u.allow.Click()
			} else {
				u.deny.Click()
			}
		})
		if got := waitBool(t, ans); got != tc.want {
			t.Fatalf("%s: AskAllow = %v, want %v", tc.click, got, tc.want)
		}
		onUI(t, u, func() {
			if !promptClosed(u) {
				t.Errorf("%s: prompt still shown after the answer", tc.click)
			}
		})
	}
}

// TestWindowUIAllowDelay: Allow stays disabled for a while after the Allow
// and screen view prompts open, so a click meant for something else can't
// consent; Deny works at once.
func TestWindowUIAllowDelay(t *testing.T) {
	if allowDelay != time.Second {
		t.Fatalf("allowDelay = %v, want 1s", allowDelay)
	}
	u := newTestWindowUI(t, "en")
	const delay = 300 * time.Millisecond
	onUI(t, u, func() { u.allowDelay = delay })
	for _, screen := range []bool{false, true} {
		ans := make(chan bool, 1)
		opened := time.Now()
		if screen {
			go func() { ans <- u.AskScreenView(context.Background(), "Tom", "") }()
		} else {
			go func() { ans <- u.AskAllow(context.Background(), "Tom", proto.ModeSupervised) }()
		}
		waitUI(t, u, "the prompt", func() bool { return promptOpen(u) })
		onUI(t, u, func() {
			if u.allow.Enabled() {
				t.Errorf("screen %v: Allow enabled as the prompt opened", screen)
			}
			if !u.deny.Enabled() {
				t.Errorf("screen %v: Deny disabled", screen)
			}
			u.allow.Click() // too early: ignored
		})
		select {
		case <-ans:
			t.Fatalf("screen %v: an early click on Allow answered", screen)
		case <-time.After(50 * time.Millisecond):
		}
		waitUI(t, u, "Allow to be enabled", func() bool { return u.allow.Enabled() })
		if d := time.Since(opened); d < delay {
			t.Fatalf("screen %v: Allow enabled after %v, want at least %v", screen, d, delay)
		}
		onUI(t, u, func() { u.allow.Click() })
		if !waitBool(t, ans) {
			t.Fatalf("screen %v: Allow after the delay answered false", screen)
		}
	}
}

func TestWindowUICloseDuringPrompt(t *testing.T) {
	u := newTestWindowUI(t, "en")
	ctx, cancel := context.WithCancel(context.Background())
	ans := make(chan bool, 1)
	go func() { ans <- u.AskAllow(ctx, "Tom", proto.ModeAuto) }()
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })

	// End session while the prompt is open: Done is closed, so main cancels ctx.
	onUI(t, u, func() { u.end.Click() })
	select {
	case <-u.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("Done not closed by End session")
	}
	cancel()
	if waitBool(t, ans) {
		t.Fatal("AskAllow = true after ctx ended")
	}
	onUI(t, u, func() {
		if !promptClosed(u) {
			t.Error("prompt still shown after ctx ended")
		}
		// A late click on the hidden buttons answers nothing.
		u.allow.Click()
	})
}

func TestWindowUIClosedWindowAnswersNo(t *testing.T) {
	u := newTestWindowUI(t, "en")
	u.Destroy()
	<-u.w.Destroyed()
	done := make(chan bool, 1)
	go func() { done <- u.AskAllow(context.Background(), "Tom", proto.ModeSupervised) }()
	if waitBool(t, done) {
		t.Fatal("AskAllow = true on a closed window")
	}
	if err := u.WaitRetry(context.Background()); err == nil {
		t.Fatal("WaitRetry = nil on a closed window")
	}
}

func TestWindowUIScreenToggle(t *testing.T) {
	u := newTestWindowUI(t, "en")
	if u.ScreenViewOn() {
		t.Fatal("screen view on at start")
	}
	onUI(t, u, func() {
		if u.screen.Enabled() || u.screen.Checked() {
			t.Error("screen view check box enabled or checked before anyone connected")
		}
		if got := u.screen.Text(); got != "Allow screen view" {
			t.Errorf("check box text %q", got)
		}
	})
	u.Activity(ActConnected, "Tom")
	waitUI(t, u, "the check box to be enabled", func() bool { return u.screen.Enabled() })

	onUI(t, u, func() { u.screen.Click() })
	if !u.ScreenViewOn() {
		t.Fatal("screen view off after ticking the check box")
	}
	onUI(t, u, func() { u.screen.Click() })
	if u.ScreenViewOn() {
		t.Fatal("screen view still on right after unticking the check box")
	}

	// Asked by the supporter: Allow switches it on and ticks the check box.
	ans := make(chan bool, 1)
	go func() { ans <- u.AskScreenView(context.Background(), "Tom", "Den Fehler ansehen") }()
	waitUI(t, u, "the screen view prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() {
		if got, want := u.prompt.Text(), "Tom asks to see your screen: Den Fehler ansehen. Allow?"; got != want {
			t.Errorf("prompt %q, want %q", got, want)
		}
		u.allow.Click()
	})
	if !waitBool(t, ans) {
		t.Fatal("AskScreenView = false after Allow")
	}
	if !u.ScreenViewOn() {
		t.Fatal("screen view off after Allow")
	}
	onUI(t, u, func() {
		if !u.screen.Checked() {
			t.Error("check box not ticked after Allow")
		}
		u.screen.Click()
	})
	if u.ScreenViewOn() {
		t.Fatal("screen view on after unticking")
	}

	// Deny leaves it off.
	go func() { ans <- u.AskScreenView(context.Background(), "Tom", "") }()
	waitUI(t, u, "the screen view prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() {
		if got, want := u.prompt.Text(), "Tom asks to see your screen. Allow?"; got != want {
			t.Errorf("prompt without a note %q, want %q", got, want)
		}
		u.deny.Click()
	})
	if waitBool(t, ans) || u.ScreenViewOn() {
		t.Fatal("screen view on after Deny")
	}

	// Ticking the check box while asked answers the question.
	go func() { ans <- u.AskScreenView(context.Background(), "Tom", "") }()
	waitUI(t, u, "the screen view prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() { u.screen.Click() })
	if !waitBool(t, ans) {
		t.Fatal("AskScreenView = false after ticking the check box")
	}
	onUI(t, u, func() {
		if !promptClosed(u) {
			t.Error("prompt still open after ticking the check box")
		}
	})

	// The session ending switches it off and disables the check box.
	u.Ended("done")
	waitUI(t, u, "the check box to be disabled", func() bool { return !u.screen.Enabled() })
	if u.ScreenViewOn() {
		t.Fatal("screen view on after the session ended")
	}
}

var activityLine = regexp.MustCompile(`^\d\d:\d\d  `)

func TestWindowUIActivityGerman(t *testing.T) {
	u := newTestWindowUI(t, "de")
	ans := make(chan bool, 1)
	go func() { ans <- u.AskAllow(context.Background(), "Tom", proto.ModeAuto) }()
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() {
		if got, want := u.prompt.Text(), "Tom möchte sich mit diesem PC verbinden (automatisch – Änderungen ohne Rückfrage). Erlauben?"; got != want {
			t.Errorf("prompt %q, want %q", got, want)
		}
		if u.allow.Text() != "Erlauben" || u.deny.Text() != "Ablehnen" {
			t.Errorf("buttons %q / %q", u.allow.Text(), u.deny.Text())
		}
		if got := u.bannerText.Text(); got != "Nicht verbunden" {
			t.Errorf("banner %q before connecting", got)
		}
		u.allow.Click()
	})
	waitBool(t, ans)

	u.Activity(ActConnected, "Tom")
	u.Activity(ActRanChange, "Get-Service")
	u.Activity(ActReadFile, `C:\a.txt`)
	u.Activity(ActScreenshot, "")
	u.Activity(ActSystemInfo, "Treiber prüfen")
	onUI(t, u, func() {
		if got, want := u.bannerText.Text(), "● Verbunden: Tom – Änderungen ohne Rückfrage"; got != want {
			t.Errorf("banner %q, want %q", got, want)
		}
		if got := u.end.Text(); got != "Sitzung beenden" {
			t.Errorf("End button %q", got)
		}
		if got := u.screen.Text(); got != "Bildschirmansicht erlauben" {
			t.Errorf("check box %q", got)
		}
		if got := u.actTitle.Text(); got != "Aktivität" {
			t.Errorf("activity title %q", got)
		}
		if got, want := u.status.Text(), "Verbunden: Tom. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden."; got != want {
			t.Errorf("status %q, want %q", got, want)
		}
		lines := u.activity.Lines()
		want := []string{
			"Verbunden: Tom. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden.",
			"Ausgeführt: Get-Service",
			`Datei gelesen: C:\a.txt`,
			"Bildschirmfoto aufgenommen",
			"Systeminformationen gelesen: Treiber prüfen",
		}
		if len(lines) != len(want) {
			t.Fatalf("activity %q, want %d lines", lines, len(want))
		}
		for i, l := range lines {
			if !activityLine.MatchString(l) || l[7:] != want[i] {
				t.Errorf("activity line %q, want \"hh:mm  %s\"", l, want[i])
			}
		}
	})

	u.Activity(ActEnded, "done")
	u.Ended("done")
	onUI(t, u, func() {
		if got := u.bannerText.Text(); got != "Nicht verbunden" {
			t.Errorf("banner %q after the end", got)
		}
		if got := u.status.Text(); got != "Sitzung beendet." {
			t.Errorf("status %q after the end", got)
		}
		lines := u.activity.Lines()
		if last := lines[len(lines)-1]; !strings.HasSuffix(last, "  Sitzung beendet.") {
			t.Errorf("last activity line %q", last)
		}
	})
}

func TestWindowUISupporterTextSanitised(t *testing.T) {
	u := newTestWindowUI(t, "en")
	name := "Tom\x1b[2J\u202e\r\n" + strings.Repeat("x", 200)
	ans := make(chan bool, 1)
	go func() { ans <- u.AskAllow(context.Background(), name, proto.ModeSupervised) }()
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() { u.allow.Click() })
	waitBool(t, ans)
	u.Activity(ActConnected, name)
	u.Activity(ActRanReadOnly, "a\x1b[31mb\u202ec")
	onUI(t, u, func() {
		texts := append([]string{u.prompt.Text(), u.bannerText.Text(), u.status.Text()}, u.activity.Lines()...)
		for _, s := range texts {
			if strings.ContainsAny(s, "\x1b\u202e\r\n") {
				t.Errorf("control or bidi characters in %q", s)
			}
			if strings.Contains(s, strings.Repeat("x", 78)) {
				t.Errorf("supporter name not cut to 80 characters in %q", s)
			}
		}
	})
}

func TestWindowUICodeAndRetry(t *testing.T) {
	u := newTestWindowUI(t, "en")
	u.Status("connecting")
	u.ShowCode("1234 5678")
	onUI(t, u, func() {
		if got := u.codeTitle.Text(); got != "Your code:" {
			t.Errorf("code title %q", got)
		}
		if got := u.code.Text(); got != "1234 5678" {
			t.Errorf("code %q", got)
		}
		if got := u.hint.Text(); got != "Read this code to your supporter." {
			t.Errorf("hint %q", got)
		}
		if !u.code.Visible() || u.newCode.Visible() {
			t.Error("code hidden or New code shown")
		}
	})
	u.ShowCode("2345 6789")
	onUI(t, u, func() {
		if got := u.codeTitle.Text(); got != "That code didn't work. New code:" {
			t.Errorf("second code title %q", got)
		}
	})

	errc := make(chan error, 1)
	go func() { errc <- u.WaitRetry(context.Background()) }()
	waitUI(t, u, "the New code button", func() bool { return u.newCode.Visible() })
	onUI(t, u, func() {
		if u.code.Visible() {
			t.Error("old code still shown while waiting for New code")
		}
		if got := u.hint.Text(); got != `Several connection attempts failed. Click "New code".` {
			t.Errorf("hint %q", got)
		}
		if got := u.newCode.Text(); got != "New code" {
			t.Errorf("button %q", got)
		}
		u.newCode.Click()
	})
	select {
	case err := <-errc:
		if err != nil {
			t.Fatalf("WaitRetry = %v after New code", err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("WaitRetry did not return after New code")
	}

	ctx, cancel := context.WithCancel(context.Background())
	go func() { errc <- u.WaitRetry(ctx) }()
	waitUI(t, u, "the New code button", func() bool { return u.newCode.Visible() })
	cancel()
	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("WaitRetry = %v after ctx ended", err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("WaitRetry did not return after ctx ended")
	}
	onUI(t, u, func() {
		if u.newCode.Visible() {
			t.Error("New code still shown after ctx ended")
		}
	})
}

func TestWindowUIFinished(t *testing.T) {
	for _, tc := range []struct {
		name string
		err  error
		want string
	}{
		{"denied", ErrDenied, "You did not allow the connection."},
		{"ended", nil, "Session ended."},
		{"relay down", fmt.Errorf("%w: dial tcp: refused", ErrRelayUnreachable),
			"RemoteHelp could not reach its server. Please check the internet connection and try again."},
		{"other error", errors.New("helper: first message was not start"),
			"Something went wrong. Please close RemoteHelp and start it again."},
	} {
		t.Run(tc.name, func(t *testing.T) {
			u := newTestWindowUI(t, "en")
			u.ShowCode("1234 5678")
			u.Finished(tc.err)
			onUI(t, u, func() {
				if got := u.status.Text(); got != tc.want {
					t.Errorf("status %q, want %q", got, tc.want)
				}
				if got := u.end.Text(); got != "Close" {
					t.Errorf("End button %q after Finished, want Close", got)
				}
				if u.code.Visible() {
					t.Error("code still shown after Finished")
				}
				if got := u.bannerText.Text(); got != "Not connected" {
					t.Errorf("banner %q", got)
				}
			})
			select {
			case <-u.Done():
				t.Fatal("Done closed before Close was clicked")
			default:
			}
			onUI(t, u, func() { u.end.Click() })
			select {
			case <-u.Done():
			case <-time.After(10 * time.Second):
				t.Fatal("Done not closed by Close")
			}
		})
	}
}

// TestWindowUIEndBeforeConnect: with the code shown and nobody connected,
// End session closes the program (Done), as closing the window does.
func TestWindowUIEndBeforeConnect(t *testing.T) {
	u := newTestWindowUI(t, "en")
	u.ShowCode("1234 5678")
	onUI(t, u, func() {
		if got := u.end.Text(); got != "End session" {
			t.Errorf("End button %q", got)
		}
		u.close() // the window's close box
	})
	select {
	case <-u.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("Done not closed by closing the window")
	}
}

func TestWindowUIFinishedGerman(t *testing.T) {
	u := newTestWindowUI(t, "de")
	u.Finished(fmt.Errorf("%w: x", ErrRelayUnreachable))
	onUI(t, u, func() {
		if got, want := u.status.Text(), "RemoteHelp konnte seinen Server nicht erreichen. Bitte prüfen Sie die Internetverbindung und versuchen Sie es erneut."; got != want {
			t.Errorf("status %q, want %q", got, want)
		}
		if got := u.end.Text(); got != "Schließen" {
			t.Errorf("button %q", got)
		}
	})
}

// TestWindowUIClosingShowsStatus: while the session ends after End session,
// the window says so.
func TestWindowUIClosingShowsStatus(t *testing.T) {
	u := newTestWindowUI(t, "de")
	u.Activity(ActConnected, "Tom")
	onUI(t, u, func() { u.end.Click() })
	onUI(t, u, func() {
		if got := u.status.Text(); got != "Sitzung wird beendet…" {
			t.Errorf("status %q while closing", got)
		}
		if !u.status.Visible() {
			t.Error("status hidden while closing")
		}
	})
}

// TestWindowUIAskAfterCtxDone: a question whose ctx has already ended is
// not shown.
func TestWindowUIAskAfterCtxDone(t *testing.T) {
	u := newTestWindowUI(t, "en")
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if u.AskAllow(ctx, "Tom", proto.ModeSupervised) || u.AskScreenView(ctx, "Tom", "") {
		t.Fatal("answer true with ctx done")
	}
	onUI(t, u, func() {
		if !promptClosed(u) {
			t.Error("prompt shown although ctx had ended")
		}
	})
}

// TestWindowUILongPromptFits: a long supporter name with the German text
// fits the question label (nothing is cut), Deny comes before Allow in the
// Tab order, and End stays inside the client area.
func TestWindowUILongPromptFits(t *testing.T) {
	u := newTestWindowUI(t, "de")
	name := strings.Repeat("Wolfgang ", 9) // 80 characters after cutting
	ans := make(chan bool, 1)
	go func() { ans <- u.AskAllow(context.Background(), name, proto.ModeSupervised) }()
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() {
		_, _, _, h := u.prompt.Rect()
		if need := u.prompt.TextHeight(); h < need {
			t.Errorf("prompt label %d DIPs high, text needs %d", h, need)
		}
		_, ay, _, _ := u.allow.Rect()
		_, py, _, _ := u.prompt.Rect()
		if ay < py+h {
			t.Errorf("Allow at y=%d overlaps the prompt ending at %d", ay, py+h)
		}
		if u.deny.ID() > u.allow.ID() {
			t.Error("Allow is created before Deny, so it is the first Tab stop")
		}
		_, ey, _, eh := u.end.Rect()
		if _, ch := u.w.ClientSize(); ey+eh > ch {
			t.Errorf("End ends at %d, below the client area (%d)", ey+eh, ch)
		}
		u.deny.Click()
	})
	waitBool(t, ans)
}

// TestWindowUIModeChanged: when the supporter switches an Auto session to
// Supervised, the banner says so and the activity list has a line for it;
// a stop gets its own line.
func TestWindowUIModeChanged(t *testing.T) {
	u := newTestWindowUI(t, "de")
	ans := make(chan bool, 1)
	go func() { ans <- u.AskAllow(context.Background(), "Tom", proto.ModeAuto) }()
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() { u.allow.Click() })
	waitBool(t, ans)
	u.Activity(ActConnected, "Tom")
	u.Activity(ActStopped, "")
	u.Activity(ActModeSupervised, "")
	u.ModeChanged(proto.ModeSupervised)
	onUI(t, u, func() {
		if got, want := u.bannerText.Text(), "● Verbunden: Tom – Änderungen nur mit Freigabe"; got != want {
			t.Errorf("banner %q, want %q", got, want)
		}
		lines := u.activity.Lines()
		want := []string{"Vom Helfer gestoppt", "Änderungen brauchen jetzt die Freigabe des Helfers"}
		if len(lines) != 3 || lines[1][7:] != want[0] || lines[2][7:] != want[1] {
			t.Errorf("activity %q, want the connected line then %q", lines, want)
		}
	})
	// After the end the banner stays grey.
	u.Ended("done")
	u.ModeChanged(proto.ModeSupervised)
	onUI(t, u, func() {
		if got := u.bannerText.Text(); got != "Nicht verbunden" {
			t.Errorf("banner %q after the end", got)
		}
	})
}

// TestWindowUIMoveTo: a one-time helper started with --at opens its window at
// that position, where the start screen was.
func TestWindowUIMoveTo(t *testing.T) {
	u := newTestWindowUI(t, "en")
	onUI(t, u, func() {
		u.MoveTo(120, 80)
		var r struct{ Left, Top, Right, Bottom int32 }
		getWinRect.Call(u.w.Handle(), uintptr(unsafe.Pointer(&r)))
		if r.Left != 120 || r.Top != 80 {
			t.Errorf("window at %d,%d, want 120,80", r.Left, r.Top)
		}
	})
}
