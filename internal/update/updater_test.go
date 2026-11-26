package update_test

import (
	"bytes"
	"context"
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/update"
)

// nextWait reads the next wait the updater asks the clock for.
func nextWait(t *testing.T, r *urig) time.Duration {
	t.Helper()
	select {
	case d := <-r.clk.Waits():
		return d
	case <-time.After(waitLong):
		t.Fatal("no wait")
		return 0
	}
}

func TestLoopNoKey(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.publish("1.1.0", newBody)
	r.u.Pub = nil
	done := make(chan struct{})
	go func() {
		r.u.Loop(context.Background(), func() { t.Error("exit called") })
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(waitLong):
		t.Fatal("Loop did not return")
	}
	if out, err := r.check(); out != update.NoUpdate || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if calls := r.rec.Calls(); len(calls) != 0 {
		t.Fatalf("calls without a key: %q", calls)
	}
}

func TestLoopSchedule(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.publish("1.0.0", oldBody) // nothing newer yet
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	exited := make(chan struct{})
	done := make(chan struct{})
	go func() {
		r.u.Loop(ctx, func() { r.rec.Record("exit"); close(exited) })
		close(done)
	}()
	if d := nextWait(t, r); d != update.FirstCheck {
		t.Fatalf("first wait %v, want %v", d, update.FirstCheck)
	}
	r.clk.Advance(update.FirstCheck)
	if d := nextWait(t, r); d != update.CheckInterval {
		t.Fatalf("after nothing new: wait %v, want %v", d, update.CheckInterval)
	}
	if n := count(r.rec.Calls(), "GET manifest"); n != 1 {
		t.Fatalf("%d manifest requests, want 1", n)
	}

	// A newer version while a session runs: downloaded, then retried in 10 min.
	r.publish("1.1.0", newBody)
	r.lock.Hold(true)
	r.clk.Advance(update.CheckInterval)
	if d := nextWait(t, r); d != update.BusyRetry {
		t.Fatalf("busy: wait %v, want %v", d, update.BusyRetry)
	}
	select {
	case <-exited:
		t.Fatal("exited while busy")
	default:
	}
	r.lock.Hold(false)
	r.clk.Advance(update.BusyRetry)
	select {
	case <-done:
	case <-time.After(waitLong):
		t.Fatal("Loop did not return after the update was applied")
	}
	calls := r.rec.Calls()
	if calls[len(calls)-1] != "exit" || count(calls, "exit") != 1 {
		t.Fatalf("exit not last (once): %q", calls)
	}
	if count(calls, "GET helper.exe") != 1 {
		t.Fatalf("the verified file was not kept for the retry: %q", calls)
	}
	if !r.lock.Held() {
		t.Fatal("lock released before the service exits")
	}
}

func TestLoopErrorWaitsInterval(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.srv.failManifest(503)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		r.u.Loop(ctx, func() { t.Error("exit called") })
		close(done)
	}()
	nextWait(t, r)
	r.clk.Advance(update.FirstCheck)
	if d := nextWait(t, r); d != update.CheckInterval {
		t.Fatalf("after an error: wait %v, want %v", d, update.CheckInterval)
	}
	cancel()
	<-done
	if len(r.Logs()) != 0 {
		t.Fatalf("a check error went to the client's log: %q", r.Logs())
	}
	if len(r.Logfs()) == 0 {
		t.Fatal("check error not reported")
	}
}

func TestCheckNoDowngrade(t *testing.T) {
	for _, v := range []string{"1.0.0", "0.9.9"} {
		r := newURig(t, "1.0.0")
		r.publish(v, newBody)
		if out, err := r.check(); out != update.NoUpdate || err != nil {
			t.Fatalf("%s: Check = %v, %v", v, out, err)
		}
		if calls := r.rec.Calls(); !slices.Equal(calls, []string{"GET manifest"}) {
			t.Fatalf("%s: calls %q", v, calls)
		}
	}
}

func TestCheckBadSignature(t *testing.T) {
	r := newURig(t, "1.0.0")
	_, other := newKey(t)
	r.srv.set(sign(t, manifestFor("1.1.0", newBody), other), newBody)
	out, err := r.check()
	if out != update.NoUpdate || !errors.Is(err, update.ErrBadSignature) {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if calls := r.rec.Calls(); !slices.Equal(calls, []string{"GET manifest"}) {
		t.Fatalf("calls %q, want only the manifest request", calls)
	}
	if r.lock.Tries() != 0 {
		t.Fatal("lock tried")
	}
}

func TestCheckBadHash(t *testing.T) {
	r := newURig(t, "1.0.0")
	m := manifestFor("1.1.0", newBody)
	evil := bytes.Repeat([]byte("x"), len(newBody))
	r.srv.set(sign(t, m, r.priv), evil)
	if out, err := r.check(); out != update.NoUpdate || err == nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if r.files.Exists(r.path("helper.new.exe")) {
		t.Fatal("helper.new.exe kept")
	}
	if count(r.rec.Calls(), "Copy helper.exe helper.old.exe") != 0 || r.lock.Tries() != 0 || r.lock.Held() {
		t.Fatalf("went on after a bad file: %q", r.rec.Calls())
	}
	if !bytes.Equal(content(t, r.path("helper.exe")), oldBody) {
		t.Fatal("helper.exe changed")
	}
}

func TestApplyOrder(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.setPending(update.Pending{Skip: "0.9.0"})
	before := len(r.rec.Calls()) // the SaveJSON above is recorded too
	r.publish("1.1.0", newBody)
	r.clk.Advance(time.Hour)
	out, err := r.check()
	if out != update.Applied || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	want := []string{"GET manifest", "GET helper.exe", "TryLock", "Copy helper.exe helper.old.exe",
		"SaveJSON update.json", "StartWatchdog helper.old.exe"}
	if calls := r.rec.Calls()[before:]; !slices.Equal(calls, want) {
		t.Fatalf("calls\n%q\nwant\n%q", calls, want)
	}
	if !r.lock.Held() {
		t.Fatal("lock released")
	}
	if !bytes.Equal(content(t, r.path("helper.new.exe")), newBody) || !bytes.Equal(content(t, r.path("helper.old.exe")), oldBody) {
		t.Fatal("files not in place")
	}
	p := r.pending()
	wantP := update.Pending{From: "1.0.0", To: "1.1.0", Started: t0.Add(time.Hour), SHA256: sum(newBody), Size: int64(len(newBody)), Skip: "0.9.0"}
	if p != wantP {
		t.Fatalf("update.json %+v, want %+v", p, wantP)
	}
}

func TestApplyStaleNewFileRemoved(t *testing.T) {
	r := newURig(t, "1.0.0")
	writeFile(t, r.path("helper.new.exe"), []byte("left over from an older try"))
	r.publish("1.1.0", newBody)
	if out, err := r.check(); out != update.Applied || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if !bytes.Equal(content(t, r.path("helper.new.exe")), newBody) {
		t.Fatal("stale helper.new.exe not replaced")
	}
}

func TestApplyWatchdogFails(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.setPending(update.Pending{Skip: "0.9.0"})
	r.publish("1.1.0", newBody)
	r.wdErr = errors.New("access denied")
	if out, err := r.check(); out != update.NoUpdate || err == nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if r.files.Exists(r.path("helper.new.exe")) {
		t.Fatal("helper.new.exe kept")
	}
	if p := r.pending(); p != (update.Pending{Skip: "0.9.0"}) {
		t.Fatalf("update.json %+v, want only the skip", p)
	}
	if r.lock.Held() {
		t.Fatal("lock still held")
	}
}

func TestApplyCopyFails(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.publish("1.1.0", newBody)
	r.files.Fail("Copy", errors.New("disk full"))
	if out, err := r.check(); out != update.NoUpdate || err == nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if r.files.Exists(r.path("helper.new.exe")) || r.lock.Held() || count(r.rec.Calls(), "StartWatchdog helper.old.exe") != 0 {
		t.Fatalf("not undone: %q", r.rec.Calls())
	}
}

func TestCheckBusy(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.publish("1.1.0", newBody)
	r.lock.Hold(true)
	if out, err := r.check(); out != update.Busy || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if !bytes.Equal(content(t, r.path("helper.new.exe")), newBody) {
		t.Fatal("verified file not kept")
	}
	if count(r.rec.Calls(), "Copy helper.exe helper.old.exe") != 0 || count(r.rec.Calls(), "SaveJSON update.json") != 0 {
		t.Fatalf("swap started while busy: %q", r.rec.Calls())
	}
}

func TestConfirmLogsOnce(t *testing.T) {
	r := newURig(t, "1.1.0")
	r.setPending(update.Pending{From: "1.0.0", To: "1.1.0", Started: t0})
	r.u.Confirm()
	r.u.Confirm()
	if logs := r.Logs(); !slices.Equal(logs, []string{"Updated RemoteHelp to 1.1.0"}) {
		t.Fatalf("logs %q", logs)
	}
	if !r.pending().Confirmed {
		t.Fatal("not confirmed")
	}
	if s := r.Shown(); !slices.Equal(s, []string{"1.1.0"}) {
		t.Fatalf("Apps & features version %q", s)
	}

	// A later service of the same version logs nothing.
	r2 := newURig(t, "1.1.0")
	r2.u.State = r.store
	r2.u.Confirm()
	if len(r2.Logs()) != 0 {
		t.Fatalf("logged again: %q", r2.Logs())
	}

	// The old version (not the one waited for) confirms nothing.
	r3 := newURig(t, "1.0.0")
	r3.setPending(update.Pending{From: "1.0.0", To: "1.1.0", Started: t0})
	r3.u.Confirm()
	if len(r3.Logs()) != 0 || r3.pending().Confirmed {
		t.Fatal("confirmed by the wrong version")
	}

	// German.
	r4 := newURig(t, "1.1.0")
	r4.u.Lang = "de"
	r4.setPending(update.Pending{From: "1.0.0", To: "1.1.0", Started: t0})
	r4.u.Confirm()
	if logs := r4.Logs(); !slices.Equal(logs, []string{"RemoteHelp auf 1.1.0 aktualisiert"}) {
		t.Fatalf("logs %q", logs)
	}
}

func TestConfirmSaveFailsRetried(t *testing.T) {
	r := newURig(t, "1.1.0")
	r.setPending(update.Pending{From: "1.0.0", To: "1.1.0", Started: t0})
	r.store.FailSaveJSON(errors.New("sharing violation"))
	r.u.Confirm()
	if len(r.Logs()) != 0 {
		t.Fatal("logged without saving")
	}
	r.store.FailSaveJSON(nil)
	r.u.Confirm()
	if len(r.Logs()) != 1 || !r.pending().Confirmed {
		t.Fatalf("not confirmed on the retry: %q", r.Logs())
	}
}

func TestRestoredServiceReports(t *testing.T) {
	r := newURig(t, "1.0.0")
	r.u.Lang = "de"
	r.u.Pub = nil // Loop reports, then returns
	r.setPending(update.Pending{Skip: "1.1.0", Failed: "1.1.0", Restored: "1.0.0"})
	r.u.Loop(context.Background(), func() {})
	r.u.Confirm()
	want := []string{"Update auf 1.1.0 fehlgeschlagen; RemoteHelp 1.0.0 wurde wiederhergestellt"}
	if logs := r.Logs(); !slices.Equal(logs, want) {
		t.Fatalf("logs %q, want %q", logs, want)
	}
	if p := r.pending(); p != (update.Pending{Skip: "1.1.0"}) {
		t.Fatalf("update.json %+v", p)
	}
}

func TestFailedVersionSkipped(t *testing.T) {
	r := newURig(t, "1.3.0")
	r.setPending(update.Pending{Skip: "1.4.0"})
	for _, v := range []string{"1.4.0", "1.3.5"} {
		r.publish(v, newBody)
		if out, err := r.check(); out != update.NoUpdate || err != nil {
			t.Fatalf("%s: Check = %v, %v", v, out, err)
		}
	}
	if count(r.rec.Calls(), "GET helper.exe") != 0 {
		t.Fatal("downloaded a skipped version")
	}
	r.publish("1.4.1", newBody)
	if out, err := r.check(); out != update.Applied || err != nil {
		t.Fatalf("1.4.1: Check = %v, %v", out, err)
	}
	if p := r.pending(); p.To != "1.4.1" || p.Skip != "1.4.0" {
		t.Fatalf("update.json %+v", p)
	}
}

func TestCheckWhileUnconfirmed(t *testing.T) {
	r := newURig(t, "1.1.0")
	r.publish("1.2.0", newBody)
	r.setPending(update.Pending{From: "1.0.0", To: "1.1.0", Started: t0})
	r.clk.Advance(10 * time.Minute)
	if out, err := r.check(); out != update.NoUpdate || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	if count(r.rec.Calls(), "GET helper.exe") != 0 {
		t.Fatal("downloaded while a swap is unconfirmed")
	}
	// Long after any watchdog could still wait.
	r.clk.Advance(update.MaxBlameWait)
	if out, err := r.check(); out != update.Applied || err != nil {
		t.Fatalf("later: Check = %v, %v", out, err)
	}
}
