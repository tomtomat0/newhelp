package update_test

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/update/updatetest"
)

// wrig is a Watchdog on fakes, in the state Check leaves: helper.exe and
// helper.old.exe are 1.0.0, helper.new.exe is 1.1.0, update.json describes
// the swap, and the old service is stopping.
type wrig struct {
	t     *testing.T
	dir   string
	rec   *updatetest.Recorder
	srv   *server
	files *updatetest.Files
	scm   *updatetest.SCM
	store *servicetest.Store
	clk   *servicetest.Clock
	w     *update.Watchdog

	mu    sync.Mutex
	logfs []string
}

var swap = update.Pending{From: "1.0.0", To: "1.1.0", Started: t0, SHA256: sum(newBody), Size: int64(len(newBody)), Skip: "0.9.0"}

func newWRig(t *testing.T) *wrig {
	t.Helper()
	r := &wrig{t: t, dir: t.TempDir(), rec: &updatetest.Recorder{}, clk: servicetest.NewClock(t0)}
	r.srv = newServer(t, r.rec)
	_, priv := newKey(t)
	r.srv.set(sign(t, manifestFor("1.1.0", newBody), priv), newBody) // the probe only needs an answer
	r.files = &updatetest.Files{Rec: r.rec}
	r.scm = &updatetest.SCM{Rec: r.rec}
	r.store = servicetest.NewStore(nil)
	writeFile(t, r.path("helper.exe"), oldBody)
	writeFile(t, r.path("helper.old.exe"), oldBody)
	writeFile(t, r.path("helper.new.exe"), newBody)
	r.store.SaveJSON(update.StateFile, swap)
	r.w = &update.Watchdog{
		Client: r.srv.client(), Files: r.files, SCM: r.scm, State: r.store, ProgramDir: r.dir,
		Logf: func(format string, args ...any) {
			r.mu.Lock()
			defer r.mu.Unlock()
			r.logfs = append(r.logfs, fmt.Sprintf(format, args...))
		},
		Now: r.clk.Now, After: r.clk.After,
	}
	return r
}

func (r *wrig) path(name string) string { return filepath.Join(r.dir, name) }

// confirm is what the new service's Confirm does to update.json.
func (r *wrig) confirm() {
	var p update.Pending
	r.store.LoadJSON(update.StateFile, &p)
	p.Confirmed = true
	r.store.SaveJSON(update.StateFile, p)
}

func (r *wrig) pending() update.Pending {
	r.t.Helper()
	var p update.Pending
	if err := r.store.LoadJSON(update.StateFile, &p); err != nil {
		r.t.Fatal(err)
	}
	return p
}

// run runs the watchdog with the clock driven (at as in drive) and returns
// its error and how long it took on the clock.
func (r *wrig) run(at func(elapsed time.Duration)) (error, time.Duration) {
	r.t.Helper()
	done := make(chan struct{})
	drive(r.clk, done, at)
	defer close(done)
	ctx, cancel := context.WithTimeout(context.Background(), 2*waitLong)
	defer cancel()
	err := r.w.Run(ctx)
	if ctx.Err() != nil {
		r.t.Fatal("Run did not finish")
	}
	return err, r.clk.Now().Sub(t0)
}

// fileCalls are the recorded calls without the probe requests.
func (r *wrig) fileCalls() []string {
	var out []string
	for _, c := range r.rec.Calls() {
		if !strings.HasPrefix(c, "GET ") {
			out = append(out, c)
		}
	}
	return out
}

func (r *wrig) is(name string, want []byte) {
	r.t.Helper()
	if got := content(r.t, r.path(name)); !bytes.Equal(got, want) {
		r.t.Fatalf("%s is %q, want %q", name, got, want)
	}
}

func TestWatchdogConfirmed(t *testing.T) {
	r := newWRig(t)
	r.scm.OnStart = r.confirm
	err, took := r.run(nil)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"WaitStopped", "Replace helper.new.exe helper.exe", "Start"}
	if calls := r.fileCalls(); !slices.Equal(calls, want) {
		t.Fatalf("calls %q, want %q", calls, want)
	}
	r.is("helper.exe", newBody)
	if took > 10*time.Second {
		t.Fatalf("took %v", took)
	}
	if r.scm.State() != install.ServiceRunning {
		t.Fatal("service not running")
	}
}

func TestWatchdogRollback(t *testing.T) {
	r := newWRig(t)
	err, took := r.run(nil)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"WaitStopped", "Replace helper.new.exe helper.exe", "Start",
		"Stop", "Copy helper.exe helper.bad.exe", "Copy helper.old.exe helper.exe.tmp",
		"Replace helper.exe.tmp helper.exe", "SaveJSON update.json", "Start"}
	calls := r.fileCalls()
	calls = slices.DeleteFunc(calls, func(c string) bool { return c == "SaveJSON update.json" })
	want = slices.DeleteFunc(want, func(c string) bool { return c == "SaveJSON update.json" })
	if !slices.Equal(calls, want) {
		t.Fatalf("calls\n%q\nwant\n%q", calls, want)
	}
	r.is("helper.exe", oldBody)
	r.is("helper.bad.exe", newBody)
	if p := r.pending(); p != (update.Pending{Skip: "1.1.0", Failed: "1.1.0", Restored: "1.0.0"}) {
		t.Fatalf("update.json %+v", p)
	}
	if took < update.ConfirmWindow || took > update.ConfirmWindow+30*time.Second {
		t.Fatalf("rolled back after %v", took)
	}
	// Probed right after the start, every 30 s during the window, and at
	// its end: 0:00, 0:30, 1:00, 1:30, 2:00.
	if n := count(r.rec.Calls(), "GET manifest"); n != 5 {
		t.Fatalf("relay probed %d times, want 5", n)
	}
	if r.scm.State() != install.ServiceRunning {
		t.Fatal("restored service not started")
	}

	// The restored service tells the client, in their language.
	u := newURig(t, "1.0.0")
	u.u.State, u.u.Lang, u.u.Pub = r.store, "de", nil
	u.u.Loop(context.Background(), func() {})
	want = []string{"Update auf 1.1.0 fehlgeschlagen; NewHelp 1.0.0 wurde wiederhergestellt"}
	if logs := u.Logs(); !slices.Equal(logs, want) {
		t.Fatalf("logs %q, want %q", logs, want)
	}

	// And that version is not tried again.
	u.u.Pub = u.pub
	u.publish("1.1.0", newBody)
	if out, err := u.check(); out != update.NoUpdate || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
}

// A relay with no update folder (404) is up: a new version that does not
// confirm with it is at fault.
func TestWatchdogRelayWithoutUpdates(t *testing.T) {
	r := newWRig(t)
	r.srv.failManifest(404)
	if err, _ := r.run(nil); err != nil {
		t.Fatal(err)
	}
	r.is("helper.exe", oldBody)
	if !r.files.Exists(r.path("helper.bad.exe")) {
		t.Error("the new version was not blamed")
	}
	if p := r.pending(); p.Skip != "1.1.0" {
		t.Errorf("update.json %+v, want 1.1.0 skipped", p)
	}
}

func TestWatchdogRelayDownNotBlamed(t *testing.T) {
	t.Run("confirmed at 10 min", func(t *testing.T) {
		r := newWRig(t)
		r.srv.failManifest(503)
		var once sync.Once
		err, took := r.run(func(elapsed time.Duration) {
			if elapsed >= 10*time.Minute {
				once.Do(r.confirm)
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		r.is("helper.exe", newBody)
		if count(r.fileCalls(), "Stop") != 0 {
			t.Fatalf("stopped the new version: %q", r.fileCalls())
		}
		if took < 10*time.Minute || took > 11*time.Minute {
			t.Fatalf("took %v", took)
		}
	})
	t.Run("never confirmed", func(t *testing.T) {
		r := newWRig(t)
		r.srv.failManifest(503)
		err, took := r.run(nil)
		if err != nil {
			t.Fatal(err)
		}
		r.is("helper.exe", oldBody)
		if r.files.Exists(r.path("helper.bad.exe")) {
			t.Fatal("blamed: helper.bad.exe kept")
		}
		if p := r.pending(); p != (update.Pending{Skip: "0.9.0"}) {
			t.Fatalf("update.json %+v, want the old skip only", p)
		}
		if took < update.MaxBlameWait || took > update.MaxBlameWait+time.Minute {
			t.Fatalf("restored after %v", took)
		}
		if calls := r.fileCalls(); calls[len(calls)-1] != "Start" {
			t.Fatalf("not started again: %q", calls)
		}
	})
	t.Run("outage ends just before the first window ends", func(t *testing.T) {
		// M1: the relay is down from the start and back at 1:50, before
		// the 2:00 probe; the new service is still in its reconnect backoff
		// and confirms at 2:40. The probe right after the start saw the
		// outage, so the version gets a fresh window and is kept.
		r := newWRig(t)
		r.srv.failManifest(503)
		var back, conf sync.Once
		err, took := r.run(func(elapsed time.Duration) {
			if elapsed >= time.Minute+50*time.Second {
				back.Do(func() { r.srv.failManifest(0) })
			}
			if elapsed >= 2*time.Minute+40*time.Second {
				conf.Do(r.confirm)
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		r.is("helper.exe", newBody)
		if count(r.fileCalls(), "Stop") != 0 || r.files.Exists(r.path("helper.bad.exe")) {
			t.Fatalf("a good version was blamed: %q", r.fileCalls())
		}
		if p := r.pending(); !p.Confirmed || p.Failed != "" || p.Skip != "0.9.0" {
			t.Fatalf("update.json %+v", p)
		}
		if took < 2*time.Minute+40*time.Second || took > 3*time.Minute {
			t.Fatalf("took %v", took)
		}
	})
	t.Run("short outage inside the first window", func(t *testing.T) {
		// Down from 0:20 to 0:40 only (seen by the 0:30 probe), never
		// confirmed: the 2:00 probe answers, so a fresh window, then
		// blamed at 4:00 with the relay answering throughout.
		r := newWRig(t)
		var down, up sync.Once
		err, took := r.run(func(elapsed time.Duration) {
			if elapsed >= 20*time.Second {
				down.Do(func() { r.srv.failManifest(503) })
			}
			if elapsed >= 40*time.Second {
				up.Do(func() { r.srv.failManifest(0) })
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		if p := r.pending(); p.Skip != "1.1.0" || p.Failed != "1.1.0" {
			t.Fatalf("update.json %+v: not blamed", p)
		}
		if took < 4*time.Minute || took > 4*time.Minute+30*time.Second {
			t.Fatalf("blamed after %v, want about 4 minutes", took)
		}
	})
	t.Run("relay flaps every window: the hard limit wins", func(t *testing.T) {
		// N1: the relay fails every probe inside a window but answers each
		// window's end (here: it answers only at whole 2 minutes), so every
		// deadline sees "up again" after a failure. A fresh window is
		// given only before MaxBlameWait; at 30:00 the old version is
		// restored without blame (the new one never had a whole window with
		// the relay answering, the same rule as for the relay-down limit),
		// and it may be tried again.
		r := newWRig(t)
		r.srv.decideManifest(func() int {
			if r.clk.Now().Sub(t0)%(2*time.Minute) == 0 {
				return 0
			}
			return 503
		})
		err, took := r.run(nil)
		if err != nil {
			t.Fatal(err)
		}
		if took < update.MaxBlameWait || took > update.MaxBlameWait+2*time.Minute+time.Minute {
			t.Fatalf("ended after %v, want by %v + the fresh window", took, update.MaxBlameWait)
		}
		r.is("helper.exe", oldBody)
		if r.files.Exists(r.path("helper.bad.exe")) {
			t.Fatal("blamed: helper.bad.exe kept")
		}
		if p := r.pending(); p != (update.Pending{Skip: "0.9.0"}) {
			t.Fatalf("update.json %+v, want the old skip only", p)
		}
		if n := count(r.rec.Calls(), "GET manifest"); n > 70 {
			t.Fatalf("%d probes", n)
		}
		if calls := r.fileCalls(); calls[len(calls)-1] != "Start" {
			t.Fatalf("not started again: %q", calls)
		}
	})
	t.Run("relay back, reconnects in the fresh window", func(t *testing.T) {
		// The relay returns at 5:30, just before the 6:00 probe; the new
		// service is still in its reconnect backoff and confirms at 6:50.
		r := newWRig(t)
		r.srv.failManifest(503)
		var back, conf sync.Once
		err, took := r.run(func(elapsed time.Duration) {
			if elapsed >= 5*time.Minute+30*time.Second {
				back.Do(func() { r.srv.failManifest(0) })
			}
			if elapsed >= 6*time.Minute+50*time.Second {
				conf.Do(r.confirm)
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		r.is("helper.exe", newBody)
		if count(r.fileCalls(), "Stop") != 0 || r.files.Exists(r.path("helper.bad.exe")) {
			t.Fatalf("a good version was blamed: %q", r.fileCalls())
		}
		if p := r.pending(); !p.Confirmed || p.Failed != "" {
			t.Fatalf("update.json %+v", p)
		}
		if took < 6*time.Minute+50*time.Second || took > 7*time.Minute {
			t.Fatalf("took %v", took)
		}
	})
	t.Run("relay back, still not confirmed", func(t *testing.T) {
		// Blamed only after a whole window with the relay answering.
		r := newWRig(t)
		r.srv.failManifest(503)
		var once sync.Once
		err, took := r.run(func(elapsed time.Duration) {
			if elapsed >= 6*time.Minute {
				once.Do(func() { r.srv.failManifest(0) })
			}
		})
		if err != nil {
			t.Fatal(err)
		}
		if p := r.pending(); p.Skip != "1.1.0" || p.Failed != "1.1.0" {
			t.Fatalf("update.json %+v: not skipped", p)
		}
		r.is("helper.exe", oldBody)
		// Probe answered at 6:00, then a fresh 2 minutes.
		if took < 8*time.Minute || took > 9*time.Minute {
			t.Fatalf("took %v, want 8 to 9 minutes", took)
		}
	})
}

func TestWatchdogConfirmDuringProbe(t *testing.T) {
	// The new version confirms while the watchdog's probe is under way:
	// kept, nothing stopped.
	r := newWRig(t)
	r.srv.onManifestRequest(r.confirm)
	if err, _ := r.run(nil); err != nil {
		t.Fatal(err)
	}
	r.is("helper.exe", newBody)
	if count(r.fileCalls(), "Stop") != 0 {
		t.Fatalf("stopped: %q", r.fileCalls())
	}
	if p := r.pending(); !p.Confirmed || p.Failed != "" || p.Skip != "0.9.0" {
		t.Fatalf("update.json %+v", p)
	}
}

func TestWatchdogConfirmBeforeStop(t *testing.T) {
	// The new version confirms just before the watchdog stops it: it is
	// started again and kept, with no failure recorded.
	r := newWRig(t)
	r.scm.OnStop = r.confirm
	if err, _ := r.run(nil); err != nil {
		t.Fatal(err)
	}
	want := []string{"WaitStopped", "Replace helper.new.exe helper.exe", "Start", "Stop", "Start"}
	if calls := r.fileCalls(); !slices.Equal(calls, want) {
		t.Fatalf("calls\n%q\nwant\n%q", calls, want)
	}
	r.is("helper.exe", newBody)
	if r.files.Exists(r.path("helper.bad.exe")) {
		t.Fatal("helper.bad.exe kept")
	}
	if p := r.pending(); !p.Confirmed || p.Failed != "" || p.Skip != "0.9.0" {
		t.Fatalf("update.json %+v", p)
	}
	if r.scm.State() != install.ServiceRunning {
		t.Fatal("not running")
	}
}

func TestWatchdogServiceWontStop(t *testing.T) {
	t.Run("stops late", func(t *testing.T) {
		r := newWRig(t)
		e := errors.New("timeout")
		r.scm.Fail("WaitStopped", e, e, e)
		err, _ := r.run(nil)
		if err == nil {
			t.Fatal("no error")
		}
		want := []string{"WaitStopped", "WaitStopped", "WaitStopped", "WaitStopped", "Start"}
		if calls := r.fileCalls(); !slices.Equal(calls, want) {
			t.Fatalf("calls %q, want %q", calls, want)
		}
		if p := r.pending(); p != swap {
			t.Fatalf("update.json changed: %+v", p)
		}
		r.is("helper.exe", oldBody)
		r.is("helper.new.exe", newBody)
		if r.scm.State() != install.ServiceRunning {
			t.Fatal("old service left stopped")
		}
	})
	t.Run("never stops", func(t *testing.T) {
		r := newWRig(t)
		r.scm.FailAlways("WaitStopped", errors.New("timeout"))
		if err, _ := r.run(nil); err == nil {
			t.Fatal("no error")
		}
		calls := r.fileCalls()
		if n := count(calls, "WaitStopped"); n != 31 || calls[len(calls)-1] != "Start" || count(calls, "Replace helper.new.exe helper.exe") != 0 {
			t.Fatalf("calls %q", calls)
		}
	})
}

func TestWatchdogReplaceFails(t *testing.T) {
	r := newWRig(t)
	e := errors.New("being used by another process")
	r.files.Fail("Replace", e, e, e)
	err, took := r.run(nil)
	if err == nil {
		t.Fatal("no error")
	}
	want := []string{"WaitStopped", "Replace helper.new.exe helper.exe", "Replace helper.new.exe helper.exe",
		"Replace helper.new.exe helper.exe", "Remove helper.new.exe", "Start"}
	if calls := r.fileCalls(); !slices.Equal(calls, want) {
		t.Fatalf("calls\n%q\nwant\n%q", calls, want)
	}
	if took != 10*time.Second {
		t.Fatalf("retried for %v, want 2×5 s", took)
	}
	r.is("helper.exe", oldBody)
	if p := r.pending(); p != (update.Pending{Skip: "0.9.0"}) {
		t.Fatalf("update.json %+v", p)
	}
	if r.scm.State() != install.ServiceRunning {
		t.Fatal("service not started again")
	}
}

func TestWatchdogReplaceRetried(t *testing.T) {
	r := newWRig(t)
	r.files.Fail("Replace", errors.New("being used by another process"))
	r.scm.OnStart = r.confirm
	if err, _ := r.run(nil); err != nil {
		t.Fatal(err)
	}
	r.is("helper.exe", newBody)
}

func TestWatchdogStartFails(t *testing.T) {
	r := newWRig(t)
	r.scm.Fail("Start", errors.New("the service did not respond in a timely fashion"))
	err, took := r.run(nil)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"WaitStopped", "Replace helper.new.exe helper.exe", "Start",
		"Stop", "Copy helper.exe helper.bad.exe", "Copy helper.old.exe helper.exe.tmp",
		"Replace helper.exe.tmp helper.exe", "Start"}
	calls := slices.DeleteFunc(r.fileCalls(), func(c string) bool { return strings.HasPrefix(c, "SaveJSON") })
	if !slices.Equal(calls, want) {
		t.Fatalf("calls\n%q\nwant\n%q", calls, want)
	}
	if took > time.Second {
		t.Fatalf("waited %v for a version that did not start", took)
	}
	r.is("helper.exe", oldBody)
	if p := r.pending(); p.Skip != "1.1.0" || p.Failed != "1.1.0" {
		t.Fatalf("update.json %+v", p)
	}
}

func TestWatchdogHashMismatch(t *testing.T) {
	r := newWRig(t)
	writeFile(t, r.path("helper.new.exe"), bytes.Repeat([]byte("y"), len(newBody)))
	if err, _ := r.run(nil); err == nil {
		t.Fatal("no error")
	}
	if calls := r.fileCalls(); !slices.Equal(calls, []string{"WaitStopped", "Remove helper.new.exe", "Start"}) {
		t.Fatalf("calls %q", calls)
	}
	r.is("helper.exe", oldBody)
}

func TestWatchdogServiceRemoved(t *testing.T) {
	// The client turned permanent access off while the new version ran:
	// the old file goes back, nothing is started or skipped.
	r := newWRig(t)
	r.scm.OnStart = func() { r.scm.SetState(install.ServiceMissing) }
	if err, _ := r.run(nil); err != nil {
		t.Fatal(err)
	}
	r.is("helper.exe", oldBody)
	if r.files.Exists(r.path("helper.bad.exe")) {
		t.Fatal("blamed")
	}
	if p := r.pending(); p != (update.Pending{Skip: "0.9.0"}) {
		t.Fatalf("update.json %+v", p)
	}
	if count(r.fileCalls(), "Start") != 1 {
		t.Fatalf("started again: %q", r.fileCalls())
	}
}

func TestWatchdogNoSwap(t *testing.T) {
	r := newWRig(t)
	r.store.SaveJSON(update.StateFile, update.Pending{Skip: "1.0.0"})
	if err := r.w.Run(context.Background()); !errors.Is(err, update.ErrNoSwap) {
		t.Fatalf("Run = %v", err)
	}
	r2 := newWRig(t)
	r2.store = servicetest.NewStore(nil)
	r2.w.State = r2.store
	if err := r2.w.Run(context.Background()); !errors.Is(err, update.ErrNoSwap) {
		t.Fatalf("Run = %v", err)
	}
	if len(r.fileCalls()) != 0 || len(r2.fileCalls()) != 0 {
		t.Fatal("did something")
	}
}

func TestSystemAdapter(t *testing.T) {
	sys := installtest.New()
	s := update.System{Sys: sys, ReplaceFile: func(from, to string) error { return nil }, Poll: time.Millisecond}
	sys.SetState(install.ServiceRunning)
	if err := s.WaitStopped(20 * time.Millisecond); err == nil {
		t.Fatal("WaitStopped while running")
	}
	sys.SetState(install.ServiceStopped)
	if err := s.WaitStopped(time.Second); err != nil {
		t.Fatal(err)
	}
	if ok, err := s.Installed(); !ok || err != nil {
		t.Fatal("Installed", ok, err)
	}
	sys.SetState(install.ServiceMissing)
	if ok, _ := s.Installed(); ok {
		t.Fatal("missing service installed")
	}
	if err := s.WaitStopped(time.Second); err != nil {
		t.Fatal("missing is stopped:", err)
	}
}
