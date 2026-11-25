package supporter

import (
	"bytes"
	"context"
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// auditOps returns the audit lines with op.
func auditOps(lines []auditLine, op string) []auditLine {
	var out []auditLine
	for _, l := range lines {
		if l.Op == op {
			out = append(out, l)
		}
	}
	return out
}

// TestAuditModeAtStart: a request is recorded, in the audit log and the
// feed, in the mode it started in, even when the supporter switches to
// Supervised while it runs; the switch has an audit line of its own.
func TestAuditModeAtStart(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{release: make(chan struct{}), started: make(chan struct{}, 1)}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	var audit bytes.Buffer
	m, s := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, &audit)
	feed := subscribe(t, m.Feed())

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, "")
		errc <- err
	}()
	<-exec.started
	if err := m.SetSupervised(ctx5(t), "s1"); err != nil {
		t.Fatalf("SetSupervised: %v", err)
	}
	close(exec.release)
	if err := <-errc; err != nil {
		t.Fatalf("Run: %v", err)
	}
	for _, e := range feed.until("exit 3") {
		if e.Op == opRun && e.Mode != proto.ModeAuto {
			t.Errorf("run event %+v not in auto mode", e)
		}
	}

	lines := readAudit(t, &audit)
	runs := auditOps(lines, "run")
	if len(runs) != 1 || runs[0].Mode != "auto" || runs[0].Approval != "not_needed" {
		t.Fatalf("run audit lines %+v, want one in auto mode", runs)
	}
	sets := auditOps(lines, "set_mode")
	if len(sets) != 1 || sets[0].Mode != "supervised" || sets[0].Session != "s1" || sets[0].Computer != "OMA-PC" ||
		sets[0].Error != "" || sets[0].Outcome != "now supervised" {
		t.Fatalf("set_mode audit lines %+v", sets)
	}

	// Asking again is logged as such.
	if err := s.SetSupervised(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	if sets := auditOps(readAudit(t, &audit), "set_mode"); len(sets) != 2 || sets[1].Outcome != "already supervised" {
		t.Fatalf("set_mode audit lines %+v", sets)
	}
}

// TestAuditSetModeFailed: a switch that fails is logged with its error.
func TestAuditSetModeFailed(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	var audit bytes.Buffer
	_, s := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, &audit)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := s.SetSupervised(ctx); !errors.Is(err, context.Canceled) {
		t.Fatalf("SetSupervised = %v", err)
	}
	if got := s.Hello().Mode; got != proto.ModeAuto {
		t.Fatalf("mode %q after a failed switch", got)
	}
	sets := auditOps(readAudit(t, &audit), "set_mode")
	if len(sets) != 1 || sets[0].Mode != "auto" || sets[0].Error != "context canceled" {
		t.Fatalf("set_mode audit lines %+v", sets)
	}
}

// TestAuditStop: every press of Stop has an audit line, with the stopped
// request's ID or "nothing to stop".
func TestAuditStop(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{block: true, started: make(chan struct{}, 1)}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	var audit bytes.Buffer
	_, s := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, &audit)

	if err := s.StopCurrent(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx5(t), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	s.mu.Lock()
	id := s.current
	s.mu.Unlock()
	if err := s.StopCurrent(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	if err := <-errc; !errors.Is(err, ErrStopped) {
		t.Fatalf("Run = %v", err)
	}
	lines := readAudit(t, &audit)
	stops := auditOps(lines, "stop")
	if len(stops) != 2 || stops[0].Outcome != "nothing to stop" || stops[0].Request != "" ||
		stops[1].Outcome != "stop sent" || stops[1].Request != id || id == "" ||
		stops[1].Session != "s1" || stops[1].Computer != "OMA-PC" || stops[1].Mode != "auto" {
		t.Fatalf("stop audit lines %+v (request %q)", stops, id)
	}
	if runs := auditOps(lines, "run"); len(runs) != 1 || runs[0].Error != "stopped by the supporter" {
		t.Fatalf("run audit lines %+v", runs)
	}
}

// TestStopAbandonedRequest: a request whose call was given up still runs on
// the helper; Stop reaches it, and the feed says the stop was sent.
func TestStopAbandonedRequest(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{block: true, started: make(chan struct{}, 1)}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	m, s := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, nil)
	feed := subscribe(t, m.Feed())
	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx, "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	cancel()
	if err := <-errc; !errors.Is(err, context.Canceled) {
		t.Fatalf("Run = %v", err)
	}
	feed.until("error: context canceled")
	if err := s.StopCurrent(ctx5(t)); err != nil {
		t.Fatal(err)
	}
	if e := feed.next(); e.Outcome != "stop sent" {
		t.Fatalf("feed event %+v, want stop sent", e)
	}
	// The helper is free again once the stopped request is answered.
	exec.setBlock(false)
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); err != nil {
		t.Fatalf("next Run: %v", err)
	}
}
