package supporter

import (
	"context"
	"errors"
	"io"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// feedReader collects a Feed subscription's events.
type feedReader struct {
	t      *testing.T
	events <-chan FeedEvent
}

func subscribe(t *testing.T, f *Feed) *feedReader {
	t.Helper()
	events, unsubscribe := f.Subscribe()
	t.Cleanup(unsubscribe)
	return &feedReader{t, events}
}

// next returns the next event, failing the test if none comes soon.
func (r *feedReader) next() FeedEvent {
	r.t.Helper()
	select {
	case e := <-r.events:
		return e
	case <-time.After(5 * time.Second):
		r.t.Fatal("no feed event")
		return FeedEvent{}
	}
}

// until returns the events up to and including the first with outcome.
func (r *feedReader) until(outcome string) []FeedEvent {
	r.t.Helper()
	var got []FeedEvent
	for {
		e := r.next()
		got = append(got, e)
		if e.Outcome == outcome {
			return got
		}
	}
}

// managedSession connects a new Manager with approver a and audit log audit
// to h, ends its sessions at cleanup and returns it with the session.
func managedSession(t *testing.T, r *rig, a Approver, h *helpee, audit io.Writer) (*Manager, *Session) {
	t.Helper()
	m := NewManager(r.client(a, audit))
	t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})
	id, _, err := m.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, err := m.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	return m, s
}

// TestStopCurrent: StopCurrent stops the command in flight, whose Run
// returns ErrStopped; with nothing in flight it only says so in the feed.
// The session goes on.
func TestStopCurrent(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{block: true, started: make(chan struct{}, 1), stdout: "done"}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	m, s := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, nil)
	feed := subscribe(t, m.Feed())
	feed.until("connected (auto)")

	if err := s.StopCurrent(ctx5(t)); err != nil {
		t.Fatalf("StopCurrent while idle: %v", err)
	}
	if e := feed.next(); e.Outcome != "nothing to stop" || e.SessionID != "s1" {
		t.Fatalf("feed event %+v, want nothing to stop", e)
	}

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx5(t), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	if e := feed.next(); e.Op != "run" || e.Outcome != "running" || e.Detail != "Start-Sleep 600" {
		t.Fatalf("feed event %+v, want the run running", e)
	}
	if err := s.StopCurrent(ctx5(t)); err != nil {
		t.Fatalf("StopCurrent: %v", err)
	}
	if e := feed.next(); e.Outcome != "stop sent" {
		t.Fatalf("feed event %+v, want stop sent", e)
	}
	select {
	case err := <-errc:
		if !errors.Is(err, ErrStopped) || !strings.Contains(err.Error(), "stopped") {
			t.Fatalf("Run = %v, want ErrStopped", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return after StopCurrent")
	}
	if e := feed.next(); e.Outcome != "stopped" {
		t.Fatalf("feed event %+v, want stopped", e)
	}

	exec.setBlock(false)
	res, err := s.Run(ctx5(t), "Get-Date", 0, "")
	if err != nil || res.Stdout != "done" {
		t.Fatalf("next Run = %+v, %v", res, err)
	}
	// Idle again: nothing to stop.
	if err := m.StopCurrent(ctx5(t), "s1"); err != nil {
		t.Fatalf("Manager.StopCurrent: %v", err)
	}
	if e := feed.until("nothing to stop"); len(e) != 3 || e[1].Outcome != "exit 3" {
		t.Fatalf("feed events %+v", e)
	}
	if err := m.StopCurrent(ctx5(t), "s9"); !errors.Is(err, ErrUnknownSession) {
		t.Fatalf("StopCurrent(s9) = %v", err)
	}
}

// TestSetSupervised: an Auto session switched to Supervised asks the
// supporter about every change from then on; Hello and List show the new
// mode. Asking again does nothing.
func TestSetSupervised(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "restarted"}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeAuto}
	m, s := managedSession(t, r, a, h, nil)
	feed := subscribe(t, m.Feed())

	if _, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, ""); err != nil {
		t.Fatalf("Run in Auto: %v", err)
	}
	if err := m.SetSupervised(ctx5(t), "s1"); err != nil {
		t.Fatalf("SetSupervised: %v", err)
	}
	if got := s.Hello().Mode; got != proto.ModeSupervised {
		t.Fatalf("Hello().Mode = %q", got)
	}
	if l := m.List(); len(l) != 1 || l[0].Mode != "supervised" {
		t.Fatalf("List = %+v", l)
	}
	if e := feed.until("now supervised"); e[len(e)-1].Mode != proto.ModeSupervised {
		t.Fatalf("mode event %+v", e[len(e)-1])
	}
	if _, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("Run after SetSupervised = %v, want ErrApprovalDeclined", err)
	}
	if n := len(a.Calls()); n != 1 {
		t.Fatalf("Approve called %d times", n)
	}
	if n := len(exec.Scripts()); n != 1 {
		t.Fatalf("executor ran %d scripts", n)
	}

	if err := s.SetSupervised(ctx5(t)); err != nil {
		t.Fatalf("second SetSupervised: %v", err)
	}
	// The next events lead to "already supervised", with no other mode
	// change.
	for _, e := range feed.until("already supervised") {
		if e.Outcome == "now supervised" {
			t.Fatalf("second SetSupervised made a feed event %+v", e)
		}
	}
	if err := m.SetSupervised(ctx5(t), "s9"); !errors.Is(err, ErrUnknownSession) {
		t.Fatalf("SetSupervised(s9) = %v", err)
	}
}

// TestFeedEvents: the feed has the connect, each request's start and
// outcome, and the end, in order; a late subscriber gets them all from the
// backlog.
func TestFeedEvents(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: false}, &fakeUI{allow: true})
	m := NewManager(r.client(&fakeApprover{mode: proto.ModeSupervised}, nil))
	live := subscribe(t, m.Feed())
	id, _, err := m.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatal(err)
	}
	s, _ := m.Get(id)
	dir := t.TempDir()
	if _, err := s.ListDir(ctx5(t), dir, ""); err != nil {
		t.Fatalf("ListDir: %v", err)
	}
	if _, err := s.Run(ctx5(t), "Restart-Service Spooler\nGet-Service", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("Run = %v", err)
	}
	if err := m.End(ctx5(t), id); err != nil {
		t.Fatal(err)
	}

	type ev struct{ op, detail, outcome string }
	want := []ev{
		{"connect", "", "connected (supervised)"},
		{"list_dir", dir, "running"},
		{"list_dir", dir, "ok"},
		{"run", "Restart-Service Spooler\nGet-Service", "running"},
		{"run", "Restart-Service Spooler\nGet-Service", "waiting for approval"},
		{"run", "Restart-Service Spooler\nGet-Service", "declined"},
		{"end", "", "ended (ended by supporter)"},
	}
	check := func(name string, got []FeedEvent) {
		t.Helper()
		if len(got) != len(want) {
			t.Fatalf("%s: %d events %+v, want %d", name, len(got), got, len(want))
		}
		for i, e := range got {
			if (ev{e.Op, e.Detail, e.Outcome}) != want[i] || e.SessionID != "s1" || e.Computer != "OMA-PC" ||
				e.Mode != proto.ModeSupervised || e.Time.IsZero() {
				t.Errorf("%s: event %d = %+v, want %+v", name, i, e, want[i])
			}
			if e.Ended != (i == len(want)-1) {
				t.Errorf("%s: event %d Ended = %v", name, i, e.Ended)
			}
		}
	}
	check("live", live.until("ended (ended by supporter)"))

	late := subscribe(t, m.Feed())
	check("late", late.until("ended (ended by supporter)"))
}

// TestFeedEndedByHelper: a session the helpee ends shows up in the feed
// with the helper's reason.
func TestFeedEndedByHelper(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	m, _ := managedSession(t, r, &fakeApprover{mode: proto.ModeAuto}, h, nil)
	feed := subscribe(t, m.Feed())
	h.stop()
	if e := feed.until("ended (helper closed)"); !e[len(e)-1].Ended {
		t.Fatalf("end event %+v", e[len(e)-1])
	}
}

// TestFeedPair: a pairing shows in the feed with the PC name, the
// supporter's confirmation and its outcome; one not confirmed as declined.
func TestFeedPair(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}
	a := &fakeApprover{mode: proto.ModeSupervised, confirm: true}
	m, id := pairingSession(t, r, a, p, nil)
	live := subscribe(t, m.Feed())
	live.until("connected (supervised)")
	if _, _, err := m.RequestPermanent(ctx5(t), id, "Office", ""); err != nil {
		t.Fatal(err)
	}
	a.mu.Lock()
	a.confirm = false
	a.mu.Unlock()
	if _, _, err := m.RequestPermanent(ctx5(t), id, "Home", ""); !errors.Is(err, ErrNotConfirmed) {
		t.Fatal(err)
	}
	type ev struct{ op, detail, outcome string }
	want := []ev{
		{"pair", "Office", "waiting for approval"},
		{"pair", "Office", "running"},
		{"pair", "Office", "ok"},
		{"pair", "Home", "waiting for approval"},
		{"pair", "Home", "declined"},
	}
	for i, w := range want {
		e := live.next()
		if (ev{e.Op, e.Detail, e.Outcome}) != w || e.SessionID != id {
			t.Errorf("event %d = %+v, want %+v", i, e, w)
		}
	}
}
