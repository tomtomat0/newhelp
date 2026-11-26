package helper

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// permOpen reports whether the permanent access setup panel is shown.
func permOpen(u *WindowUI) bool {
	return u.permQ.Visible() && u.permBody.Visible() && u.permHonest.Visible() &&
		u.permScreen.Visible() && u.allow.Visible() && u.deny.Visible()
}

// permClosed reports whether every part of the setup panel is hidden.
func permClosed(u *WindowUI) bool {
	for _, c := range []*winui.Control{u.permQ, u.permBody, u.permHonest, u.permNote, u.permReplaces, u.permScreen, u.allow, u.deny} {
		if c.Visible() {
			return false
		}
	}
	return true
}

type permAnswer struct{ allow, screenAway bool }

func askPermanent(ctx context.Context, u *WindowUI, q install.Question) <-chan permAnswer {
	ans := make(chan permAnswer, 1)
	go func() {
		a, s := u.AskPermanent(ctx, q)
		ans <- permAnswer{a, s}
	}()
	return ans
}

func waitPerm(t *testing.T, ans <-chan permAnswer) permAnswer {
	t.Helper()
	select {
	case a := <-ans:
		return a
	case <-time.After(10 * time.Second):
		t.Fatal("no answer within 3s")
		return permAnswer{}
	}
}

// TestWindowUIAskPermanent: the setup panel says what permanent access
// means; Allow is ignored for PermanentAllowDelay, the screen view box is
// unticked, and ctx ending closes the panel and answers no.
func TestWindowUIAskPermanent(t *testing.T) {
	if PermanentAllowDelay != 2*time.Second {
		t.Fatalf("PermanentAllowDelay = %v, want 2s", PermanentAllowDelay)
	}
	u := newTestWindowUI(t, "en")
	u.Activity(ActConnected, "Tom")
	const delay = 300 * time.Millisecond
	onUI(t, u, func() {
		if u.permDelay != PermanentAllowDelay {
			t.Errorf("permDelay = %v, want PermanentAllowDelay", u.permDelay)
		}
		u.permDelay = delay
	})
	q := install.Question{Supporter: "Tom", PCName: "Müller office"}

	// Allow early is ignored; after the delay, Allow with the box unticked.
	opened := time.Now()
	ans := askPermanent(context.Background(), u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		for _, c := range []struct{ name, got, want string }{
			{"question", u.permQ.Text(), "Let Tom connect to this PC later, even when you're not here?"},
			{"body", u.permBody.Text(), "Tom will be able to fix problems on this PC without you, also with changes made without asking first. You'll see an icon in the taskbar while this is on, and a summary of what was done. You can turn it off at any time."},
			{"honest", u.permHonest.Text(), "Screen view only governs screenshots: with administrator rights, Tom can do anything on this PC. Only allow this for someone you trust."},
			{"check box", u.permScreen.Text(), "Also allow screen view when I'm not there"},
			{"Allow", u.allow.Text(), "Allow"},
			{"Deny", u.deny.Text(), "Deny"},
		} {
			if c.got != c.want {
				t.Errorf("%s %q, want %q", c.name, c.got, c.want)
			}
		}
		if u.permNote.Visible() || u.permReplaces.Visible() {
			t.Error("note or replaces line shown without a note or an old pairing")
		}
		if u.prompt.Visible() {
			t.Error("the Allow/Deny question label is shown with the setup panel")
		}
		if u.permScreen.Checked() || !u.permScreen.Enabled() {
			t.Error("screen view box ticked or disabled at the start")
		}
		if u.allow.Enabled() {
			t.Error("Allow enabled as the panel opened")
		}
		if !u.deny.Enabled() {
			t.Error("Deny disabled")
		}
		u.allow.Click() // too early: ignored
	})
	select {
	case a := <-ans:
		t.Fatalf("an early click on Allow answered %+v", a)
	case <-time.After(50 * time.Millisecond):
	}
	waitUI(t, u, "Allow to be enabled", func() bool { return u.allow.Enabled() })
	if d := time.Since(opened); d < delay {
		t.Fatalf("Allow enabled after %v, want at least %v", d, delay)
	}
	onUI(t, u, func() { u.allow.Click() })
	if a := waitPerm(t, ans); a != (permAnswer{true, false}) {
		t.Fatalf("Allow, box unticked: %+v, want (true, false)", a)
	}
	onUI(t, u, func() {
		if !permClosed(u) {
			t.Error("setup panel still shown after the answer")
		}
	})

	onUI(t, u, func() { u.permDelay = 0 })
	// Ticked, then Allow.
	ans = askPermanent(context.Background(), u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) && u.allow.Enabled() })
	onUI(t, u, func() {
		u.permScreen.Click()
		u.allow.Click()
	})
	if a := waitPerm(t, ans); a != (permAnswer{true, true}) {
		t.Fatalf("Allow, box ticked: %+v, want (true, true)", a)
	}
	if u.ScreenViewOn() {
		t.Error("the setup box switched this session's screen view on")
	}

	// The box starts unticked again; ticked, then Deny.
	ans = askPermanent(context.Background(), u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		if u.permScreen.Checked() {
			t.Error("screen view box still ticked from the last question")
		}
		u.permScreen.Click()
		u.deny.Click()
	})
	if a := waitPerm(t, ans); a != (permAnswer{false, false}) {
		t.Fatalf("Deny: %+v, want (false, false)", a)
	}

	// ctx ends: no, and the panel goes.
	ctx, cancel := context.WithCancel(context.Background())
	ans = askPermanent(ctx, u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() { u.permScreen.Click() })
	cancel()
	if a := waitPerm(t, ans); a != (permAnswer{false, false}) {
		t.Fatalf("ctx ended: %+v, want (false, false)", a)
	}
	onUI(t, u, func() {
		if !permClosed(u) {
			t.Error("setup panel still shown after ctx ended")
		}
		u.allow.Click() // a late click on the hidden button answers nothing
	})

	// Already ended: not shown.
	if a, s := u.AskPermanent(ctx, q); a || s {
		t.Fatal("answer true with ctx done")
	}
	onUI(t, u, func() {
		if !permClosed(u) {
			t.Error("setup panel shown although ctx had ended")
		}
	})
}

// TestWindowUIAskPermanentReplaces: the panel names the supporter whose
// access is replaced, and the supporter's note, only when there are some.
func TestWindowUIAskPermanentReplaces(t *testing.T) {
	u := newTestWindowUI(t, "en")
	ans := askPermanent(context.Background(), u, install.Question{Supporter: "Tom", Note: "for the printer", Replaces: "Anna"})
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		if !u.permReplaces.Visible() {
			t.Error("replaces line hidden")
		}
		if got, want := u.permReplaces.Text(), "This replaces access for Anna."; got != want {
			t.Errorf("replaces line %q, want %q", got, want)
		}
		if !u.permNote.Visible() {
			t.Error("note hidden")
		}
		if got, want := u.permNote.Text(), "Note from Tom: for the printer"; got != want {
			t.Errorf("note %q, want %q", got, want)
		}
		u.deny.Click()
	})
	waitPerm(t, ans)

	ans = askPermanent(context.Background(), u, install.Question{Supporter: "Tom"})
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		if u.permReplaces.Visible() || u.permNote.Visible() {
			t.Error("replaces line or note shown for a question without them")
		}
		u.deny.Click()
	})
	waitPerm(t, ans)
}

// TestWindowUIAskPermanentGerman: the German panel, with the longest
// supporter texts, fits above End session; an Allow question coming
// meanwhile replaces it (answering it no).
func TestWindowUIAskPermanentGerman(t *testing.T) {
	u := newTestWindowUI(t, "de")
	u.Activity(ActConnected, "Tom")
	u.Activity(ActRanReadOnly, "Get-Date")
	q := install.Question{Supporter: "Tom", Note: "Drucker einrichten", Replaces: "Anna"}
	ans := askPermanent(context.Background(), u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		for _, c := range []struct{ name, got, want string }{
			{"question", u.permQ.Text(), "Darf Tom sich später mit diesem PC verbinden, auch wenn Sie nicht da sind?"},
			{"body", u.permBody.Text(), "Tom kann dann Probleme auf diesem PC ohne Sie beheben, auch mit Änderungen ohne vorherige Rückfrage. Solange das eingeschaltet ist, sehen Sie ein Symbol in der Taskleiste und eine Zusammenfassung dessen, was gemacht wurde. Sie können es jederzeit ausschalten."},
			{"honest", u.permHonest.Text(), "Die Bildschirmansicht regelt nur Bildschirmfotos: Mit Administratorrechten kann Tom auf diesem PC alles tun. Erlauben Sie das nur jemandem, dem Sie vertrauen."},
			{"note", u.permNote.Text(), "Hinweis von Tom: Drucker einrichten"},
			{"replaces", u.permReplaces.Text(), "Das ersetzt den Zugang für Anna."},
			{"check box", u.permScreen.Text(), "Bildschirmansicht auch erlauben, wenn ich nicht da bin"},
			{"Allow", u.allow.Text(), "Erlauben"},
			{"Deny", u.deny.Text(), "Ablehnen"},
		} {
			if c.got != c.want {
				t.Errorf("%s %q, want %q", c.name, c.got, c.want)
			}
		}
		u.deny.Click()
	})
	waitPerm(t, ans)

	// The longest texts: every label as high as its text, nothing below End.
	long := strings.Repeat("Wolfgang ", 9)
	q = install.Question{Supporter: long, Note: strings.Repeat("Drucker ", 10), Replaces: long}
	ans = askPermanent(context.Background(), u, q)
	waitUI(t, u, "the setup panel", func() bool { return permOpen(u) })
	onUI(t, u, func() {
		bottom := 0
		for _, c := range []*winui.Control{u.permQ, u.permNote, u.permBody, u.permHonest, u.permReplaces} {
			_, y, _, h := c.Rect()
			if need := c.TextHeight(); h < need {
				t.Errorf("label %q is %d DIPs high, its text needs %d", c.Text(), h, need)
			}
			if y < bottom {
				t.Errorf("label %q at y=%d overlaps the one above ending at %d", c.Text(), y, bottom)
			}
			bottom = y + h
		}
		_, sy, _, sh := u.permScreen.Rect()
		_, ay, _, ah := u.allow.Rect()
		if sy < bottom || ay < sy+sh {
			t.Errorf("check box at %d or Allow at %d overlaps the text above", sy, ay)
		}
		if _, ey, _, _ := u.end.Rect(); ay+ah > ey {
			t.Errorf("Allow ends at %d, below End session (%d)", ay+ah, ey)
		}
		// What is below the panel waits until it is answered.
		for _, c := range []*winui.Control{u.status, u.screen, u.actTitle, u.activity} {
			if c.Visible() {
				t.Errorf("%q shown under the setup panel", c.Text())
			}
		}
		if u.permScreen.ID() > u.deny.ID() || u.deny.ID() > u.allow.ID() {
			t.Error("Tab order is not check box, Deny, Allow")
		}
	})

	// An Allow question coming meanwhile replaces it, answering it no.
	allow := make(chan bool, 1)
	go func() { allow <- u.AskAllow(context.Background(), "Tom", proto.ModeSupervised) }()
	if a := waitPerm(t, ans); a != (permAnswer{false, false}) {
		t.Fatalf("replaced setup question: %+v, want (false, false)", a)
	}
	waitUI(t, u, "the Allow prompt", func() bool { return promptOpen(u) })
	onUI(t, u, func() {
		if u.permQ.Visible() || u.permScreen.Visible() {
			t.Error("setup panel still shown under the Allow question")
		}
		for _, c := range []*winui.Control{u.status, u.screen, u.actTitle, u.activity} {
			if !c.Visible() {
				t.Errorf("%q still hidden after the setup panel closed", c.Text())
			}
		}
		u.deny.Click()
	})
	waitBool(t, allow)
}

// TestWindowUIInstallLink: SetInstall shows "Install RemoteHelp on this PC"
// under the code; a click runs f once and says it is installed; nil hides it.
func TestWindowUIInstallLink(t *testing.T) {
	u := newTestWindowUI(t, "en")
	u.ShowCode("1234 5678")
	onUI(t, u, func() {
		if u.install.Visible() {
			t.Error("install link shown before SetInstall")
		}
	})
	calls := make(chan struct{}, 10)
	release := make(chan struct{})
	u.SetInstall(func() error {
		calls <- struct{}{}
		<-release
		return nil
	})
	waitUI(t, u, "the install link", func() bool { return u.install.Visible() })
	onUI(t, u, func() {
		if got := u.install.Text(); got != "Install RemoteHelp on this PC" {
			t.Errorf("link %q", got)
		}
		_, cy, _, ch := u.code.Rect()
		if _, ly, _, _ := u.install.Rect(); ly < cy+ch {
			t.Errorf("link at y=%d is not under the code (ends at %d)", ly, cy+ch)
		}
		u.install.Click()
		u.install.Click() // a second click while installing does nothing
	})
	select {
	case <-calls:
	case <-time.After(10 * time.Second):
		t.Fatal("install not called")
	}
	onUI(t, u, func() { u.install.Click() })
	close(release)
	waitUI(t, u, "the installed message", func() bool {
		return u.status.Text() == "RemoteHelp is installed. You find it in the Start menu."
	})
	onUI(t, u, func() {
		if u.install.Visible() {
			t.Error("install link still shown after installing")
		}
	})
	if n := len(calls); n != 0 {
		t.Fatalf("install called %d more times", n)
	}
	u.ShowCode("2345 6789")
	onUI(t, u, func() {
		if u.install.Visible() {
			t.Error("install link back with the next code after installing")
		}
	})

	// A failure says so and lets the helpee try again.
	u2 := newTestWindowUI(t, "de")
	u2.ShowCode("1234 5678")
	u2.SetInstall(func() error { return errors.New("Zugriff verweigert") })
	waitUI(t, u2, "the install link", func() bool { return u2.install.Visible() })
	onUI(t, u2, func() {
		if got := u2.install.Text(); got != "RemoteHelp auf diesem PC installieren" {
			t.Errorf("link %q", got)
		}
		u2.install.Click()
	})
	waitUI(t, u2, "the failure", func() bool {
		return u2.status.Text() == "RemoteHelp konnte nicht installiert werden: Zugriff verweigert"
	})
	waitUI(t, u2, "the link to come back", func() bool { return u2.install.Visible() && u2.install.Enabled() })

	// nil hides it; the code panel going hides it too.
	u2.SetInstall(nil)
	waitUI(t, u2, "the link to go", func() bool { return !u2.install.Visible() })
	u2.SetInstall(func() error { return nil })
	waitUI(t, u2, "the install link", func() bool { return u2.install.Visible() })
	u2.Finished(nil)
	waitUI(t, u2, "the link to go after Finished", func() bool { return !u2.install.Visible() })
}

// TestWindowUIBusyStatus: a session refused because the PC is busy ends
// the run, naming the supporter who is connected.
func TestWindowUIBusyStatus(t *testing.T) {
	for _, tc := range []struct {
		lang string
		err  error
		want string
	}{
		{"en", fmt.Errorf("%w (%w)", ErrPCBusy, &BusyError{Supporter: "Anna"}),
			"Anna is connected right now. Close RemoteHelp and start it again when that session has ended."},
		{"de", fmt.Errorf("%w (%w)", ErrPCBusy, &BusyError{Supporter: "Anna"}),
			"Anna ist gerade verbunden. Schließen Sie RemoteHelp und starten Sie es neu, wenn diese Sitzung beendet ist."},
		{"en", fmt.Errorf("%w (%w)", ErrPCBusy, &BusyError{}),
			"Your supporter is connected right now. Close RemoteHelp and start it again when that session has ended."},
		{"de", fmt.Errorf("%w (in use)", ErrPCBusy),
			"Ihr Helfer ist gerade verbunden. Schließen Sie RemoteHelp und starten Sie es neu, wenn diese Sitzung beendet ist."},
		{"en", fmt.Errorf("%w (%w)", ErrPCBusy, &BusyError{Supporter: "An‮na\r\n"}),
			"Anna is connected right now. Close RemoteHelp and start it again when that session has ended."},
		// A lock that failed is not "busy": the general error.
		{"en", fmt.Errorf("%w (%w)", ErrSessionLock, device.ErrUnsafe), i18n.T("en", "error_generic")},
		{"de", fmt.Errorf("%w (disk)", ErrSessionLock), i18n.T("de", "error_generic")},
	} {
		u := newTestWindowUI(t, tc.lang)
		u.ShowCode("1234 5678")
		u.Finished(tc.err)
		onUI(t, u, func() {
			if got := u.status.Text(); got != tc.want {
				t.Errorf("status %q, want %q", got, tc.want)
			}
			if got := u.end.Text(); got != i18n.T(tc.lang, "btn_close") {
				t.Errorf("End button %q after Finished", got)
			}
		})
	}
}
