package helper

import (
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/winui"
)

var procSendMessageSetup = windows.NewLazySystemDLL("user32.dll").NewProc("SendMessageW")

const (
	testWMClose   = 0x0010
	testWMCommand = 0x0111
	testDMGetDef  = 0x0400
	testIDOK      = 1
	testIDCancel  = 2
)

// newTestSetup creates a hidden SetupWindow on its own locked thread running
// its loop, and destroys it when the test ends. It skips the test if no
// window can be created.
func newTestSetup(t *testing.T, o SetupOptions) *SetupWindow {
	t.Helper()
	o.Hidden = true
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
		s, err := NewSetupWindow(o)
		ready <- made{s, err}
		if err == nil {
			s.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	t.Cleanup(func() {
		m.s.Destroy()
		select {
		case <-loopDone:
		case <-time.After(5 * time.Second):
			t.Error("Loop did not return after Destroy")
		}
	})
	return m.s
}

// sync waits until everything posted so far has run, then runs f on the UI
// thread. f must not call t.Fatal.
func (s *SetupWindow) sync(t *testing.T, f func()) {
	t.Helper()
	if !s.w.Call(f) {
		t.Fatal("window gone")
	}
}

func sendSetup(s *SetupWindow, m uint32, wp uintptr) uintptr {
	r, _, _ := procSendMessageSetup.Call(s.w.Handle(), uintptr(m), wp, 0)
	return r
}

func waitCh(t *testing.T, ch <-chan string, what string) string {
	t.Helper()
	select {
	case v := <-ch:
		return v
	case <-time.After(5 * time.Second):
		t.Fatalf("%s: nothing happened", what)
		return ""
	}
}

func noCh(t *testing.T, ch <-chan string, what string) {
	t.Helper()
	select {
	case v := <-ch:
		t.Errorf("%s: unexpected %q", what, v)
	case <-time.After(100 * time.Millisecond):
	}
}

var setupLangs = []string{"en", "de"}

func TestSetupStartChoices(t *testing.T) {
	for _, lang := range setupLangs {
		t.Run(lang, func(t *testing.T) {
			s := newTestSetup(t, SetupOptions{Lang: lang, Version: "1.2.3"})
			calls := make(chan string, 10)
			s.ShowStart(true, func() { calls <- "help" }, func() { calls <- "install" })
			var order []string
			var footer, sub string
			s.sync(t, func() {
				order = s.w.TabOrder()
				for _, c := range s.choice {
					if c.IsDefault() {
						t.Errorf("choice %q is the default button", c.Text())
					}
				}
				footer, sub = s.footer.Text(), s.text.Text()
				if s.choice[0].Glyph() != "?" || s.choice[1].Glyph() != "\u2193" {
					t.Errorf("glyphs %q %q", s.choice[0].Glyph(), s.choice[1].Glyph())
				}
				if s.title.Text() != "RemoteHelp" || !s.footer.Visible() {
					t.Errorf("title %q footer visible %v", s.title.Text(), s.footer.Visible())
				}
			})
			want := []string{i18n.T(lang, "start_help"), i18n.T(lang, "start_install")}
			if !reflect.DeepEqual(order, want) {
				t.Fatalf("tab order %q, want %q", order, want)
			}
			if got := s.Page(); got != PageStart {
				t.Errorf("Page() = %v", got)
			}
			if footer != i18n.Tf(lang, "version", "1.2.3") || sub != i18n.T(lang, "start_sub") {
				t.Errorf("footer %q, sub %q", footer, sub)
			}
			if def := sendSetup(s, testDMGetDef, 0); def != 0 {
				t.Errorf("DM_GETDEFID = %#x, want no default button", def)
			}
			sendSetup(s, testWMCommand, testIDOK) // Enter: nothing
			noCh(t, calls, "Enter")

			s.sync(t, func() { s.choice[0].Click() })
			if got := waitCh(t, calls, "first choice"); got != "help" {
				t.Errorf("clicked %q", got)
			}
			s.sync(t, func() { s.choice[1].Click() })
			if got := waitCh(t, calls, "second choice"); got != "install" {
				t.Errorf("clicked %q", got)
			}

			s.ShowStart(false, nil, nil)
			s.sync(t, func() { order = s.w.TabOrder() })
			if !reflect.DeepEqual(order, want[:1]) {
				t.Errorf("without install: tab order %q, want %q", order, want[:1])
			}
		})
	}
}

func TestSetupStartCloseDestroys(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	s.ShowStart(true, nil, nil)
	s.sync(t, func() {})
	sendSetup(s, testWMClose, 0)
	select {
	case <-s.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("closing the start page did not end the window")
	}
}

func TestSetupInstallConfirm(t *testing.T) {
	for _, lang := range setupLangs {
		t.Run(lang, func(t *testing.T) {
			s := newTestSetup(t, SetupOptions{Lang: lang})
			calls := make(chan string, 10)
			dir := `C:\Program Files\RemoteHelp`
			s.ShowInstallConfirm(dir, func() { calls <- "install" }, func() { calls <- "cancel" })
			var order []string
			s.sync(t, func() {
				order = s.w.TabOrder()
				b := s.btn[1]
				if b.Kind() != winui.Primary || !b.Shield() {
					t.Errorf("install button kind %d shield %v", b.Kind(), b.Shield())
				}
				if k := s.btn[0].Kind(); k != winui.Secondary || s.btn[0].Shield() {
					t.Errorf("cancel button kind %d shield %v", k, s.btn[0].Shield())
				}
				if s.title.Text() != i18n.T(lang, "inst_title") || s.text.Text() != i18n.T(lang, "inst_text") {
					t.Errorf("title %q text %q", s.title.Text(), s.text.Text())
				}
				if want := i18n.Tf(lang, "inst_location", dir); s.loc.Text() != want || !s.loc.Visible() {
					t.Errorf("location %q", s.loc.Text())
				}
			})
			want := []string{i18n.T(lang, "cancel"), i18n.T(lang, "inst_button")}
			if !reflect.DeepEqual(order, want) {
				t.Fatalf("tab order %q, want %q", order, want)
			}
			s.sync(t, func() { s.btn[1].Click() })
			if got := waitCh(t, calls, "install"); got != "install" {
				t.Errorf("got %q", got)
			}
			sendSetup(s, testWMCommand, testIDCancel) // Esc
			if got := waitCh(t, calls, "Esc"); got != "cancel" {
				t.Errorf("Esc: got %q", got)
			}
			sendSetup(s, testWMClose, 0)
			if got := waitCh(t, calls, "close box"); got != "cancel" {
				t.Errorf("close box: got %q", got)
			}
		})
	}
}

func TestSetupUninstallConfirm(t *testing.T) {
	for _, lang := range setupLangs {
		t.Run(lang, func(t *testing.T) {
			s := newTestSetup(t, SetupOptions{Lang: lang})
			calls := make(chan string, 10)
			s.ShowUninstallConfirm(func() { calls <- "remove" }, func() { calls <- "cancel" })
			var order []string
			s.sync(t, func() {
				order = s.w.TabOrder()
				b := s.btn[1]
				if b.Kind() != winui.Danger || !b.Shield() {
					t.Errorf("remove button kind %d shield %v", b.Kind(), b.Shield())
				}
				if s.loc.Visible() {
					t.Error("location shown on the uninstall page")
				}
				if s.title.Text() != i18n.T(lang, "uninst_title") || s.text.Text() != i18n.T(lang, "uninst_text") {
					t.Errorf("title %q text %q", s.title.Text(), s.text.Text())
				}
				s.btn[1].Click()
			})
			want := []string{i18n.T(lang, "cancel"), i18n.T(lang, "uninst_button")}
			if !reflect.DeepEqual(order, want) {
				t.Fatalf("tab order %q, want %q", order, want)
			}
			if got := waitCh(t, calls, "remove"); got != "remove" {
				t.Errorf("got %q", got)
			}
			sendSetup(s, testWMCommand, testIDCancel)
			if got := waitCh(t, calls, "Esc"); got != "cancel" {
				t.Errorf("Esc: got %q", got)
			}
		})
	}
}

func TestSetupProgressNotClosable(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	closed := make(chan string, 10)
	s.ShowProgress("Installing...", []string{"a", "b", "c"})
	s.sync(t, func() {
		if len(s.w.TabOrder()) != 0 {
			t.Errorf("buttons on the progress page: %q", s.w.TabOrder())
		}
	})
	sendSetup(s, testWMClose, 0)
	sendSetup(s, testWMCommand, testIDCancel)
	select {
	case <-s.Done():
		t.Fatal("the progress page was closed")
	case <-time.After(150 * time.Millisecond):
	}
	if got := s.Page(); got != PageProgress {
		t.Errorf("Page() = %v", got)
	}
	s.ShowDone("Done", "text", "", nil, func() { closed <- "close" })
	s.sync(t, func() {})
	sendSetup(s, testWMClose, 0)
	if got := waitCh(t, closed, "close after done"); got != "close" {
		t.Errorf("got %q", got)
	}
}

func TestSetupDoneAndFailed(t *testing.T) {
	for _, lang := range setupLangs {
		t.Run(lang, func(t *testing.T) {
			s := newTestSetup(t, SetupOptions{Lang: lang})
			calls := make(chan string, 10)
			s.ShowDone("T", "body", "Open", func() { calls <- "primary" }, func() { calls <- "close" })
			var order []string
			s.sync(t, func() {
				order = s.w.TabOrder()
				if s.btn[1].Kind() != winui.Primary || s.btn[0].Kind() != winui.Secondary {
					t.Errorf("kinds %d %d", s.btn[0].Kind(), s.btn[1].Kind())
				}
				if s.title.Danger() {
					t.Error("done title is red")
				}
				s.btn[1].Click()
			})
			if want := []string{i18n.T(lang, "close"), "Open"}; !reflect.DeepEqual(order, want) {
				t.Errorf("tab order %q, want %q", order, want)
			}
			if got := waitCh(t, calls, "primary"); got != "primary" {
				t.Errorf("got %q", got)
			}

			// Without a primary action, Close is the only button, drawn Primary.
			s.ShowDone("T", "body", "", nil, func() { calls <- "close" })
			s.sync(t, func() {
				order = s.w.TabOrder()
				if s.btn[1].Kind() != winui.Primary {
					t.Errorf("lone close button kind %d", s.btn[1].Kind())
				}
			})
			if want := []string{i18n.T(lang, "close")}; !reflect.DeepEqual(order, want) {
				t.Errorf("tab order %q, want %q", order, want)
			}
			s.sync(t, func() { s.btn[1].Click() })
			if got := waitCh(t, calls, "close"); got != "close" {
				t.Errorf("got %q", got)
			}

			s.ShowFailed("Failed", "why", func() { calls <- "retry" }, func() { calls <- "close" })
			s.sync(t, func() {
				order = s.w.TabOrder()
				if !s.title.Danger() {
					t.Error("failed title is not red")
				}
				if s.btn[1].Kind() != winui.Primary {
					t.Errorf("retry kind %d", s.btn[1].Kind())
				}
				s.btn[1].Click()
			})
			if want := []string{i18n.T(lang, "close"), i18n.T(lang, "try_again")}; !reflect.DeepEqual(order, want) {
				t.Errorf("tab order %q, want %q", order, want)
			}
			if got := waitCh(t, calls, "retry"); got != "retry" {
				t.Errorf("got %q", got)
			}
			sendSetup(s, testWMCommand, testIDCancel)
			if got := waitCh(t, calls, "Esc"); got != "close" {
				t.Errorf("Esc: got %q", got)
			}
			s.ShowDone("T", "b", "", nil, nil)
			s.sync(t, func() {
				if s.title.Danger() {
					t.Error("the red heading stayed after the next page")
				}
			})
		})
	}
}

func TestSetupSteps(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	s.SetStep(0, winui.StepDone) // no steps yet: ignored
	s.ShowProgress("Installing...", []string{"a", "b", "c"})
	s.SetStep(0, winui.StepDone)
	s.SetStep(1, winui.StepFailed)
	s.SetStep(7, winui.StepDone) // out of range: ignored
	s.sync(t, func() {
		for i, want := range []winui.StepState{winui.StepDone, winui.StepFailed, winui.StepTodo} {
			if got := s.steps.State(i); got != want {
				t.Errorf("State(%d) = %v, want %v", i, got, want)
			}
		}
	})
	// A new progress page starts clean.
	s.ShowProgress("Again", []string{"a", "b"})
	s.sync(t, func() {
		if got := s.steps.State(0); got != winui.StepTodo {
			t.Errorf("State(0) on the new page = %v", got)
		}
	})
}

func TestSetupNotice(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	s.ShowInstallConfirm(`C:\x`, nil, nil)
	s.ShowNotice("x")
	s.sync(t, func() {
		if !s.notice.Visible() || s.notice.Text() != "x" {
			t.Errorf("notice visible %v text %q", s.notice.Visible(), s.notice.Text())
		}
		if o := winui.Overlaps(s.w); len(o) != 0 {
			t.Errorf("overlaps with a notice: %q", o)
		}
	})
	s.ShowUninstallConfirm(nil, nil)
	s.sync(t, func() {
		if s.notice.Visible() || s.notice.Text() != "" {
			t.Errorf("the notice stayed: visible %v text %q", s.notice.Visible(), s.notice.Text())
		}
	})
}

func TestSetupPosition(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en", X: 300, Y: 200})
	s.ShowStart(true, nil, nil)
	s.sync(t, func() {})
	if x, y := s.Position(); x != 300 || y != 200 {
		t.Errorf("Position() = %d, %d, want 300, 200", x, y)
	}
	c := newTestSetup(t, SetupOptions{Lang: "en"})
	if x, y := c.Position(); x == 0 && y == 0 {
		t.Error("a window without a position was not centred")
	}
}

func TestSetupFixedSize(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	s.ShowStart(true, nil, nil)
	var cx, cy int
	s.sync(t, func() { cx, cy = s.w.ClientSize() })
	if cx != 440 || cy != 380 {
		t.Errorf("client size %dx%d DIPs, want 440x380", cx, cy)
	}
}

// showEveryPage shows each page in turn on s, with a notice, and calls f
// once it is up.
func showEveryPage(t *testing.T, s *SetupWindow, long string, f func(name string)) {
	t.Helper()
	pages := []struct {
		name string
		show func()
	}{
		{"start", func() { s.ShowStart(true, nil, nil) }},
		{"install", func() { s.ShowInstallConfirm(`C:\Program Files\RemoteHelp`, nil, nil) }},
		{"uninstall", func() { s.ShowUninstallConfirm(nil, nil) }},
		{"progress", func() { s.ShowProgress("Installing...", []string{"Copy", "Add", "Register", "Four"}) }},
		{"done", func() { s.ShowDone("Done", long, "Open RemoteHelp", nil, nil) }},
		{"failed", func() { s.ShowFailed("Failed", long, nil, nil) }},
	}
	for _, p := range pages {
		p.show()
		s.ShowNotice("Notice " + p.name)
		s.sync(t, func() {})
		f(p.name)
	}
}

func TestSetupLongTextFits(t *testing.T) {
	long := strings.Repeat("Es ist ein Fehler aufgetreten, bitte versuchen Sie es erneut. ", 10)[:600]
	for _, dpi := range []uint32{96, 192} {
		t.Run(fmt.Sprint(dpi), func(t *testing.T) {
			winui.SetDPIForTest(dpi)
			defer winui.SetDPIForTest(0)
			s := newTestSetup(t, SetupOptions{Lang: "de", Version: "1.0.0"})
			showEveryPage(t, s, long, func(name string) {
				var overlaps []string
				s.sync(t, func() { overlaps = winui.Overlaps(s.w) })
				if len(overlaps) != 0 {
					t.Errorf("%s: overlapping controls: %q", name, overlaps)
				}
			})
		})
	}
}

// TestSetupShots writes a picture of every page to the folder named by
// SETUP_SHOTS (skipped without it), for looking at.
func TestSetupShots(t *testing.T) {
	dir := os.Getenv("SETUP_SHOTS")
	if dir == "" {
		t.Skip("SETUP_SHOTS not set")
	}
	lang := os.Getenv("SETUP_LANG")
	if lang == "" {
		lang = "en"
	}
	s := newTestSetup(t, SetupOptions{Lang: lang, Version: "1.0.0", X: 100, Y: 100, Caption: i18n.T(lang, "inst_title")})
	s.sync(t, func() { s.w.Show() })
	shot := func(name string) {
		t.Helper()
		s.sync(t, func() {})
		time.Sleep(300 * time.Millisecond)
		if err := winui.Capture(s.w, filepath.Join(dir, "task7-"+name+".png")); err != nil {
			t.Errorf("%s: %v", name, err)
		}
	}
	s.ShowStart(true, nil, nil)
	shot("start")
	s.ShowInstallConfirm(`C:\Program Files\RemoteHelp`, nil, nil)
	shot("install-confirm")
	s.ShowProgress(i18n.T(lang, "inst_running"), []string{i18n.T(lang, "inst_step_copy"), i18n.T(lang, "inst_step_shortcut"), i18n.T(lang, "inst_step_entry")})
	s.SetStep(0, winui.StepDone)
	s.SetStep(1, winui.StepDone)
	shot("progress")
	s.ShowDone(i18n.T(lang, "inst_done_title"), i18n.T(lang, "installed"), i18n.T(lang, "open_app"), nil, nil)
	shot("done")
	s.ShowFailed(i18n.T(lang, "inst_failed_title"), i18n.Tf(lang, "install_failed", "Access denied."), nil, nil)
	shot("failed")
	s.ShowUninstallConfirm(nil, nil)
	shot("uninstall-confirm")
}

func captionOf(s *SetupWindow) string {
	p := windows.NewLazySystemDLL("user32.dll").NewProc("GetWindowTextW")
	buf := make([]uint16, 256)
	n, _, _ := p.Call(s.w.Handle(), uintptr(unsafe.Pointer(&buf[0])), 256)
	return windows.UTF16ToString(buf[:n])
}

func TestSetupCaption(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en", Caption: "X"})
	s.ShowProgress("p", []string{"a"})
	s.sync(t, func() {})
	if got := captionOf(s); got != "X" {
		t.Errorf("progress caption %q", got)
	}
	s.ShowDone("d", "t", "", nil, nil)
	s.sync(t, func() {})
	if got := captionOf(s); got != "X" {
		t.Errorf("done caption %q", got)
	}
	s.ShowFailed("f", "t", nil, nil)
	s.sync(t, func() {})
	if got := captionOf(s); got != "X" {
		t.Errorf("failed caption %q", got)
	}
	d := newTestSetup(t, SetupOptions{Lang: "en"})
	if got := captionOf(d); got != "RemoteHelp" {
		t.Errorf("default caption %q", got)
	}
	d.ShowInstallConfirm(`C:\x`, nil, nil)
	d.sync(t, func() {})
	if got := captionOf(d); got != i18n.T("en", "inst_title") {
		t.Errorf("install caption %q", got)
	}
}

func TestSetupDoneNilCloseDestroys(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	s.ShowDone("d", "t", "", nil, nil)
	s.w.Post(func() { s.btn[1].Click() })
	select {
	case <-s.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("Close with no callback did not end the window")
	}
}

// TestSetupEnterDefault: Enter clicks the Primary button on the done and
// failed pages; the start page and both confirm pages (which lead to UAC or
// a consequential action) have no default button.
func TestSetupEnterDefault(t *testing.T) {
	s := newTestSetup(t, SetupOptions{Lang: "en"})
	var got []string
	check := func(name string, want bool) {
		s.sync(t, func() {
			def := s.btn[1].IsDefault() && s.btn[1].Visible()
			if def != want {
				got = append(got, fmt.Sprintf("%s: default=%v, want %v", name, def, want))
			}
			if !want && s.w.DefaultID() != 0 {
				got = append(got, name+": a default button exists")
			}
		})
	}
	s.ShowStart(true, func() {}, func() {})
	check("start", false)
	s.ShowInstallConfirm("dir", func() {}, func() {})
	check("install confirm", false)
	s.ShowUninstallConfirm(func() {}, func() {})
	check("uninstall confirm", false)
	s.ShowProgress("run", []string{"a"})
	check("progress", false)
	s.ShowDone("T", "b", "Open", func() {}, nil)
	check("done", true)
	s.ShowDone("T", "b", "", nil, nil)
	check("done, lone Close", true)
	s.ShowFailed("F", "why", func() {}, nil)
	check("failed", true)
	s.ShowStart(true, func() {}, func() {})
	check("start again", false)
	for _, g := range got {
		t.Error(g)
	}
}
