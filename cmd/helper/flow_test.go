//go:build windows

package main

import (
	"errors"
	"reflect"
	"runtime"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
)

func TestStartedArgs(t *testing.T) {
	for _, tc := range []struct{ in, want []string }{
		{[]string{"--relay", "ws://x", "--started", "--at", "1,2"}, []string{"--relay", "ws://x", "--started", "--at", "10,20"}},
		{nil, []string{"--started", "--at", "10,20"}},
		{[]string{"--lang", "de", "-at=3,4", "-started"}, []string{"--lang", "de", "--started", "--at", "10,20"}},
		{[]string{"--at", "-5,-6", "--relay", "ws://y"}, []string{"--relay", "ws://y", "--started", "--at", "10,20"}},
	} {
		if got := startedArgs(tc.in, 10, 20); !reflect.DeepEqual(got, tc.want) {
			t.Errorf("startedArgs(%q) = %q, want %q", tc.in, got, tc.want)
		}
	}
}

func TestInstallWizardArgs(t *testing.T) {
	got := installWizardArgs("wss://b", "wss://b", "de", 1, -2)
	if want := []string{"install", "--wizard", "--lang", "de", "--at", "1,-2"}; !reflect.DeepEqual(got, want) {
		t.Errorf("builtin relay: %q, want %q", got, want)
	}
	got = installWizardArgs("ws://other", "wss://b", "en", 1, 2)
	if want := []string{"install", "--wizard", "--lang", "en", "--at", "1,2", "--relay", "ws://other"}; !reflect.DeepEqual(got, want) {
		t.Errorf("other relay: %q, want %q", got, want)
	}
	if got := uninstallWizardArgs("en", 5, 6); !reflect.DeepEqual(got, []string{"uninstall", "--wizard", "--lang", "en", "--at", "5,6"}) {
		t.Errorf("uninstallWizardArgs = %q", got)
	}
}

func TestParseAt(t *testing.T) {
	for _, tc := range []struct {
		in   string
		x, y int
	}{{"10,20", 10, 20}, {"-1920,-5", -1920, -5}, {"0,0", 0, 0}} {
		x, y, err := parseAt(tc.in)
		if err != nil || x != tc.x || y != tc.y {
			t.Errorf("parseAt(%q) = %d, %d, %v", tc.in, x, y, err)
		}
	}
	for _, in := range []string{"", "a,b", "1", "1,", ",2", "1,2,3"} {
		if _, _, err := parseAt(in); err == nil {
			t.Errorf("parseAt(%q) succeeded", in)
		}
	}
}

// newSetup creates a hidden SetupWindow on its own locked thread running its
// loop, destroyed when the test ends; it skips the test if no window can be
// created.
func newSetup(t *testing.T) *helper.SetupWindow {
	t.Helper()
	type made struct {
		s   *helper.SetupWindow
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		s, err := helper.NewSetupWindow(helper.SetupOptions{Lang: "en", Version: "1.0.0", Hidden: true})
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

func waitFor(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func waitPage(t *testing.T, sw *helper.SetupWindow, p helper.SetupPage) {
	t.Helper()
	waitFor(t, "the page", func() bool { return sw.Page() == p })
}

// fakeRelaunch records the arguments it was called with and returns what
// next says.
type fakeRelaunch struct {
	mu       sync.Mutex
	calls    [][]string
	finished int
	next     func(n int) error
}

func (f *fakeRelaunch) fn(args []string) error {
	f.mu.Lock()
	f.calls = append(f.calls, args)
	n := len(f.calls)
	next := f.next
	f.mu.Unlock()
	err := next(n)
	f.mu.Lock()
	f.finished++
	f.mu.Unlock()
	return err
}

// setNext changes what the fake returns from now on.
func (f *fakeRelaunch) setNext(next func(n int) error) {
	f.mu.Lock()
	f.next = next
	f.mu.Unlock()
}

// done is the number of calls that have returned.
func (f *fakeRelaunch) done() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.finished
}

func (f *fakeRelaunch) count() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.calls)
}

func (f *fakeRelaunch) call(i int) []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls[i]
}

func newStartFlow(sw *helper.SetupWindow, r *fakeRelaunch, installed bool) *startFlow {
	f := unstartedFlow(sw, r, installed)
	f.run()
	return f
}

// unstartedFlow is a start flow whose screen is not shown yet.
func unstartedFlow(sw *helper.SetupWindow, r *fakeRelaunch, installed bool) *startFlow {
	return &startFlow{
		elevator:      elevator{sw: sw, lang: "en", relaunch: r.fn},
		args:          []string{"--relay", "ws://x"},
		relay:         "ws://x",
		builtin:       "wss://builtin",
		programDir:    `C:\Program Files\RemoteHelp`,
		installedCopy: func() bool { return installed },
	}
}

// TestStartElevationCancelled: a cancelled UAC prompt leaves the start screen
// with the admin_needed notice, and the next click asks again.
func TestStartElevationCancelled(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return windows.ERROR_CANCELLED }}
	f := newStartFlow(sw, r, false)
	waitPage(t, sw, helper.PageStart)

	want := i18n.T("en", "admin_needed")
	for n := 1; n <= 2; n++ {
		// Press only once the previous prompt is over (a press during one is
		// dropped), and start each round without a notice, so the one seen is
		// this round'"'"'s.
		waitFor(t, "no prompt open", func() bool { return !f.busy.Load() && r.done() == n-1 })
		sw.ShowNotice("")
		waitFor(t, "the notice cleared", func() bool { return sw.Notice() == "" })
		sw.PressChoice(0)
		waitFor(t, "the relauncher call", func() bool { return r.done() == n })
		waitFor(t, "the notice", func() bool { return sw.Notice() == want })
		if sw.Page() != helper.PageStart {
			t.Fatalf("page %d after a cancelled prompt, want the start page", sw.Page())
		}
	}
	args := r.call(0)
	if len(args) < 3 || args[len(args)-3] != "--started" || args[len(args)-2] != "--at" {
		t.Errorf("relaunched with %q, want ... --started --at X,Y", args)
	}
	if !reflect.DeepEqual(args[:2], []string{"--relay", "ws://x"}) {
		t.Errorf("relaunched with %q, lost the original arguments", args)
	}

	// Another failure says so generically.
	r.setNext(func(int) error { return errors.New("boom") })
	waitFor(t, "no prompt open", func() bool { return !f.busy.Load() })
	waitFor(t, "the generic notice", func() bool {
		if sw.Notice() == i18n.T("en", "error_generic") {
			return true
		}
		sw.PressChoice(0) // dropped while a prompt is still open: press again
		return false
	})
}

// TestStartHelpSuccessClosesWindow: once the elevated copy has started, the
// start screen goes.
func TestStartHelpSuccessClosesWindow(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return nil }}
	newStartFlow(sw, r, false)
	waitPage(t, sw, helper.PageStart)
	sw.PressChoice(0)
	select {
	case <-sw.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("the start screen stayed after the elevated copy started")
	}
}

// TestStartInstallCancelledReturnsToStart: Install shows the confirm page,
// Cancel goes back; Install there relaunches the install wizard.
func TestStartInstallCancelledReturnsToStart(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return windows.ERROR_CANCELLED }}
	newStartFlow(sw, r, false)
	waitPage(t, sw, helper.PageStart)

	sw.PressChoice(1)
	waitPage(t, sw, helper.PageInstallConfirm)
	sw.PressButton(0) // Cancel
	waitPage(t, sw, helper.PageStart)
	if r.count() != 0 {
		t.Fatalf("relauncher called %d times by Cancel", r.count())
	}

	sw.PressChoice(1)
	waitPage(t, sw, helper.PageInstallConfirm)
	sw.PressButton(1) // Install
	waitFor(t, "the relauncher call", func() bool { return r.count() == 1 })
	if args := r.call(0); len(args) < 2 || args[0] != "install" || args[1] != "--wizard" {
		t.Errorf("relaunched with %q, want the install wizard", args)
	}
	waitFor(t, "the notice", func() bool { return sw.Notice() == i18n.T("en", "admin_needed") })
	if sw.Page() != helper.PageInstallConfirm {
		t.Errorf("page %d after a cancelled prompt, want the confirm page", sw.Page())
	}
}

// TestStartHiddenForInstalledCopy: the installed copy offers only the help
// choice.
func TestStartHiddenForInstalledCopy(t *testing.T) {
	for _, installed := range []bool{true, false} {
		sw := newSetup(t)
		newStartFlow(sw, &fakeRelaunch{next: func(int) error { return nil }}, installed)
		waitPage(t, sw, helper.PageStart)
		want := 2
		if installed {
			want = 1
		}
		if got := sw.Choices(); got != want {
			t.Errorf("installedCopy=%v: %d choices, want %d", installed, got, want)
		}
	}
}

// TestInstallWizardFailureRetry: a failed install shows the failed page;
// Try again runs it again and ends on the done page; Open starts the
// installed program and closes the window.
func TestInstallWizardFailureRetry(t *testing.T) {
	sw := newSetup(t)
	var runs atomic.Int32
	run := func(progress func(install.Step)) error {
		if runs.Add(1) == 1 {
			progress(install.StepCopy)
			return errors.New("disk full")
		}
		progress(install.StepCopy)
		progress(install.StepShortcut)
		progress(install.StepEntry)
		return nil
	}
	type started struct {
		exe  string
		args []string
	}
	got := make(chan started, 1)
	wz := installWizard(sw, "en", run, func(exe string, args []string) error {
		got <- started{exe, args}
		return errors.New("no shell") // the window just closes
	}, `C:\Program Files\RemoteHelp\helper.exe`, []string{"--relay", "ws://x"})
	wz.start()

	waitPage(t, sw, helper.PageFailed)
	if wz.ok.Load() {
		t.Error("ok after a failure")
	}
	sw.PressButton(1) // Try again
	waitPage(t, sw, helper.PageDone)
	if n := runs.Load(); n != 2 {
		t.Errorf("install ran %d times, want 2", n)
	}
	if !wz.ok.Load() {
		t.Error("not ok after the retry")
	}

	sw.PressButton(1) // Open RemoteHelp
	select {
	case s := <-got:
		if s.exe != `C:\Program Files\RemoteHelp\helper.exe` || !reflect.DeepEqual(s.args, []string{"--relay", "ws://x"}) {
			t.Errorf("started %q %q", s.exe, s.args)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("Open did not start the program")
	}
	select {
	case <-sw.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("the window stayed after Open failed")
	}
}

// TestUninstallConfirm: Remove relaunches the uninstall wizard; Cancel
// closes the window.
func TestUninstallConfirm(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return windows.ERROR_CANCELLED }}
	e := &elevator{sw: sw, lang: "en", relaunch: r.fn}
	uninstallConfirm(e)
	waitPage(t, sw, helper.PageUninstallConfirm)
	sw.PressButton(1) // Remove
	waitFor(t, "the relauncher call", func() bool { return r.count() == 1 })
	if args := r.call(0); len(args) < 2 || args[0] != "uninstall" || args[1] != "--wizard" {
		t.Errorf("relaunched with %q, want the uninstall wizard", args)
	}
	waitFor(t, "the notice", func() bool { return sw.Notice() == i18n.T("en", "admin_needed") })
	sw.PressButton(0) // Cancel
	select {
	case <-sw.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("Cancel did not close the window")
	}
}

// TestUninstallWizard: the four steps, then the done page with no extra
// button; a failure shows the failed page and Try again runs it again.
func TestUninstallWizard(t *testing.T) {
	sw := newSetup(t)
	var runs atomic.Int32
	wz := uninstallWizard(sw, "en", func(progress func(install.Step)) error {
		if runs.Add(1) == 1 {
			progress(install.UStepService)
			return errors.New("access denied")
		}
		for _, s := range []install.Step{install.UStepService, install.UStepAccess, install.UStepShortcuts, install.UStepEntry} {
			progress(s)
		}
		return nil
	}, `C:\ProgramData\RemoteHelp`)
	if len(wz.steps) != 4 {
		t.Fatalf("%d steps, want 4", len(wz.steps))
	}
	wz.start()
	waitPage(t, sw, helper.PageFailed)
	sw.PressButton(1)
	waitPage(t, sw, helper.PageDone)
	if !wz.ok.Load() || runs.Load() != 2 {
		t.Errorf("ok=%v runs=%d", wz.ok.Load(), runs.Load())
	}
	if wz.primary != "" {
		t.Error("the uninstall done page has an extra button")
	}
}

// TestElevatedStartHelp: started already elevated, the start screen is shown
// and Help relaunches nothing: the window closes and the caller is told to
// open the code window where it was.
func TestElevatedStartHelp(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return nil }}
	f := unstartedFlow(sw, r, false)
	f.elevated = true
	f.installHere = func() { t.Error("Install ran on Help") }
	f.run()
	waitPage(t, sw, helper.PageStart)
	x, y := make(chan int, 1), make(chan int, 1)
	sw.Window().Post(func() { a, b := sw.Position(); x <- a; y <- b })
	wantX, wantY := <-x, <-y
	sw.PressChoice(0)
	select {
	case <-sw.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("the start screen stayed after Help")
	}
	if r.count() != 0 {
		t.Errorf("relauncher called %d times by Help in an elevated process", r.count())
	}
	if !f.helped.Load() || !f.helpAt.set || f.helpAt.x != wantX || f.helpAt.y != wantY {
		t.Errorf("helped=%v at %+v, want the window's position %d,%d", f.helped.Load(), f.helpAt, wantX, wantY)
	}
}

// TestElevatedStartInstall: Install, confirmed, runs the wizard pages in the
// same window with no relaunch.
func TestElevatedStartInstall(t *testing.T) {
	sw := newSetup(t)
	r := &fakeRelaunch{next: func(int) error { return nil }}
	f := unstartedFlow(sw, r, false)
	f.elevated = true
	ran := make(chan struct{}, 2)
	f.installHere = func() {
		ran <- struct{}{}
		wz := installWizard(sw, "en", func(progress func(install.Step)) error { return nil },
			func(string, []string) error { return nil }, "x.exe", nil)
		wz.start()
	}
	f.run()
	waitPage(t, sw, helper.PageStart)
	sw.PressChoice(1)
	waitPage(t, sw, helper.PageInstallConfirm)
	sw.PressButton(1) // Install
	select {
	case <-ran:
	case <-time.After(10 * time.Second):
		t.Fatal("Install did not run the wizard here")
	}
	waitPage(t, sw, helper.PageDone)
	if r.count() != 0 {
		t.Errorf("relauncher called %d times by Install in an elevated process", r.count())
	}
	if f.helped.Load() {
		t.Error("helped after Install")
	}
}

// TestFinishAfterClose: the hand-over to finish-uninstall waits until the
// wizard window has closed, runs once after a successful removal, and never
// after a failed one.
func TestFinishAfterClose(t *testing.T) {
	type result struct {
		code     int
		finished int32
		failed   []error
	}
	run := func(t *testing.T, removal error, finishErr error) (res result, beforeClose int32) {
		sw := newSetup(t)
		wz := uninstallWizard(sw, "en", func(progress func(install.Step)) error {
			if removal == nil {
				for _, s := range []install.Step{install.UStepService, install.UStepAccess, install.UStepShortcuts, install.UStepEntry} {
					progress(s)
				}
			}
			return removal
		}, `C:\ProgramData\RemoteHelp`)
		var finished atomic.Int32
		code := make(chan int, 1)
		wz.start()
		if removal == nil {
			waitPage(t, sw, helper.PageDone)
		} else {
			waitPage(t, sw, helper.PageFailed)
		}
		go func() {
			code <- finishAfterClose(wz, func() { <-sw.Done() },
				func() error { finished.Add(1); return finishErr },
				func(err error) { res.failed = append(res.failed, err) })
		}()
		time.Sleep(300 * time.Millisecond) // the done page is open: nothing may have started
		beforeClose = finished.Load()
		sw.Destroy()
		select {
		case res.code = <-code:
		case <-time.After(10 * time.Second):
			t.Fatal("finishAfterClose did not return after the window closed")
		}
		res.finished = finished.Load()
		return res, beforeClose
	}

	t.Run("success", func(t *testing.T) {
		res, before := run(t, nil, nil)
		if before != 0 {
			t.Errorf("finish ran %d times while the done page was open", before)
		}
		if res.finished != 1 || res.code != 0 || len(res.failed) != 0 {
			t.Errorf("finished %d times, code %d, failures %v; want 1, 0, none", res.finished, res.code, res.failed)
		}
	})
	t.Run("removal failed", func(t *testing.T) {
		res, before := run(t, errors.New("access denied"), nil)
		if before != 0 || res.finished != 0 || res.code != 1 {
			t.Errorf("finish ran %d+%d times, code %d; want 0, code 1", before, res.finished, res.code)
		}
	})
	t.Run("finish failed", func(t *testing.T) {
		res, _ := run(t, nil, errors.New("no copy"))
		if res.finished != 1 || res.code != 1 || len(res.failed) != 1 {
			t.Errorf("finished %d, code %d, failures %v; want 1, 1, one", res.finished, res.code, res.failed)
		}
	})
}

// TestInstallWizardOpenOnce: a double click on "Open RemoteHelp" starts the
// program once.
func TestInstallWizardOpenOnce(t *testing.T) {
	sw := newSetup(t)
	var starts atomic.Int32
	wz := installWizard(sw, "en", func(progress func(install.Step)) error { return nil },
		func(string, []string) error { starts.Add(1); return nil }, "x.exe", nil)
	wz.start()
	waitPage(t, sw, helper.PageDone)
	sw.PressButton(1)
	sw.PressButton(1)
	select {
	case <-sw.Done():
	case <-time.After(10 * time.Second):
		t.Fatal("the window stayed after Open")
	}
	time.Sleep(100 * time.Millisecond)
	if n := starts.Load(); n != 1 {
		t.Errorf("the program was started %d times, want 1", n)
	}
}

func TestFinishArgsQuiet(t *testing.T) {
	loud := finishArgs(`C:\p`, 42, "de", false)
	quiet := finishArgs(`C:\p`, 42, "de", true)
	want := []string{"finish-uninstall", "--dir", `C:\p`, "--wait", "42", "--lang", "de"}
	if !reflect.DeepEqual(loud, want) {
		t.Errorf("without quiet: %q, want %q", loud, want)
	}
	if !reflect.DeepEqual(quiet, append(want, "--quiet")) {
		t.Errorf("with quiet: %q", quiet)
	}
}
