package service_test

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/service"
)

func TestSummaryRule(t *testing.T) {
	lock := func(r *rig, locked bool) {
		r.sess.SetLocked(1, locked)
		kind := service.Unlock
		if locked {
			kind = service.Lock
		}
		r.svc.SessionEvent(kind, 1)
	}
	tests := []struct {
		name   string
		logon  bool
		during func(r *rig, p *tpart) // the session lasts 10 minutes
		want   bool                   // a summary is kept
	}{
		{"present all", true, func(r *rig, p *tpart) { r.clk.Advance(10 * time.Minute) }, false},
		{"locked 20%", true, func(r *rig, p *tpart) {
			r.clk.Advance(4 * time.Minute)
			lock(r, true)
			r.clk.Advance(2 * time.Minute)
			lock(r, false)
			r.clk.Advance(4 * time.Minute)
		}, false},
		{"locked 30%", true, func(r *rig, p *tpart) {
			r.clk.Advance(3*time.Minute + 30*time.Second)
			lock(r, true)
			r.clk.Advance(3 * time.Minute)
			lock(r, false)
			r.clk.Advance(3*time.Minute + 30*time.Second)
		}, true},
		{"locked at end", true, func(r *rig, p *tpart) {
			r.clk.Advance(9 * time.Minute)
			lock(r, true)
			r.clk.Advance(time.Minute)
		}, true},
		{"part gone at end", true, func(r *rig, p *tpart) {
			r.clk.Advance(9 * time.Minute)
			p.lc.Close()
			<-p.done
			r.clk.Advance(time.Minute)
		}, true},
		{"part came late", true, nil, true},
		{"nobody", false, func(r *rig, p *tpart) { r.clk.Advance(10 * time.Minute) }, true},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			r := newRig(t)
			if tt.logon {
				r.sess.Logon(1, alice, true)
			}
			r.start()
			var p *tpart
			if tt.logon && tt.during != nil {
				p = r.part(1, link.KindPart, nil)
			}
			s, _ := r.session(proto.ModeSupervised)
			if tt.during != nil {
				tt.during(r, p)
			} else { // the part connects after 5 of 10 minutes
				r.clk.Advance(5 * time.Minute)
				p = r.part(1, link.KindPart, nil)
				r.clk.Advance(5 * time.Minute)
			}
			s.end()
			if !tt.want {
				// The part hears the session ended after the summary rule ran.
				p.expectStatus(func(st link.Status) bool { return !st.Connected })
				if n := len(r.pending()); n != 0 {
					t.Fatalf("%d summaries, want none", n)
				}
				return
			}
			r.eventually("summary", func() bool { return len(r.pending()) == 1 })
			sum := r.pending()[0]
			if !sum.Start.Equal(t0) || !sum.End.Equal(t0.Add(10*time.Minute)) {
				t.Fatalf("summary %v – %v", sum.Start, sum.End)
			}
		})
	}
}

func TestPartGoneMidSessionSummary(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.sess.Logon(1, alice, true)
	r.start()
	<-r.launch.Launched()
	p := r.part(1, link.KindPart, capturing)
	s, _ := r.session(proto.ModeSupervised)
	if env := s.request(proto.TRun, proto.Run{Script: "a", Note: "before logoff"}); env.Type != proto.TResult {
		t.Fatalf("run: %s", env.Body)
	}
	// The user logs off: the part goes, the session stays.
	p.lc.Close()
	<-p.done
	r.sess.Logoff(1)
	r.svc.SessionEvent(service.Logoff, 1)
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrNobodyLoggedIn)
	if env := s.request(proto.TRun, proto.Run{Script: "b", Note: "after logoff"}); env.Type != proto.TResult {
		t.Fatalf("run after logoff: %s", env.Body)
	}
	s.end()
	r.eventually("summary", func() bool { return len(r.pending()) == 1 })

	// At the next logon the part comes back and shows it.
	r.sess.Logon(1, alice, true)
	r.svc.SessionEvent(service.Logon, 1)
	if proc := <-r.launch.Launched(); proc.Session != 1 {
		t.Fatalf("launched in session %d", proc.Session)
	}
	p2 := r.part(1, link.KindPart, nil)
	var sum link.Summary
	json.Unmarshal(p2.expect(link.TSummary).Body, &sum)
	joined := strings.Join(sum.Lines, "\n")
	if sum.ID != r.pending()[0].ID || !strings.Contains(joined, "before logoff") || !strings.Contains(joined, "after logoff") {
		t.Fatalf("summary = %+v", sum)
	}
}

func TestSummaryShownAndAcked(t *testing.T) {
	r := newRig(t)
	r.seedSummaries(
		link.Summary{ID: "a", Start: t0.Add(-2 * time.Hour), End: t0.Add(-time.Hour), Supporter: "Tom", Lines: []string{"x"}},
		link.Summary{ID: "b", Start: t0.Add(-time.Hour), End: t0.Add(-time.Minute), Supporter: "Tom", Lines: []string{"y"}},
	)
	r.sess.Logon(1, alice, true)
	r.sess.SetLocked(1, true)
	r.sess.Logon(2, proto.ConsoleUser{Name: `PC\Bob`}, false)
	r.start()
	p := r.part(1, link.KindPart, nil)
	other := r.part(2, link.KindPart, nil) // not the console
	p.none(link.TSummary, 50*time.Millisecond)

	r.sess.SetLocked(1, false)
	r.svc.SessionEvent(service.Unlock, 1)
	env := p.expect(link.TSummary)
	var sum link.Summary
	json.Unmarshal(env.Body, &sum)
	if sum.ID != "a" {
		t.Fatalf("first summary %q, want the oldest", sum.ID)
	}
	if n := len(r.pending()); n != 2 {
		t.Fatalf("%d pending before OK, want 2", n)
	}
	p.lc.Reply(env.ID, link.TAck, nil)
	env = p.expect(link.TSummary)
	json.Unmarshal(env.Body, &sum)
	if sum.ID != "b" {
		t.Fatalf("second summary %q", sum.ID)
	}
	r.eventually("a removed", func() bool { return len(r.pending()) == 1 && r.pending()[0].ID == "b" })
	p.lc.Reply(env.ID, link.TAck, nil)
	r.eventually("b removed", func() bool { return len(r.pending()) == 0 })
	other.none(link.TSummary, 20*time.Millisecond)

	// A session the client saw only half of: kept, and shown at its end.
	s, _ := r.session(proto.ModeSupervised)
	r.sess.SetLocked(1, true)
	r.svc.SessionEvent(service.Lock, 1)
	r.clk.Advance(5 * time.Minute)
	r.sess.SetLocked(1, false)
	r.svc.SessionEvent(service.Unlock, 1)
	r.clk.Advance(5 * time.Minute)
	s.end()
	env = p.expect(link.TSummary)
	json.Unmarshal(env.Body, &sum)
	if !sum.End.Equal(t0.Add(10*time.Minute)) || len(r.pending()) != 1 {
		t.Fatalf("summary at session end = %+v", sum)
	}
	other.none(link.TSummary, 20*time.Millisecond)
}

func TestSummaryCap(t *testing.T) {
	r := newRig(t)
	var old []link.Summary
	for i := range 20 {
		old = append(old, link.Summary{ID: fmt.Sprintf("s%d", i), Start: t0.Add(time.Duration(i-30) * time.Hour), Supporter: "Tom"})
	}
	r.seedSummaries(old...)
	r.start()
	s, _ := r.session(proto.ModeSupervised)
	for i := range 250 {
		if env := s.request(proto.TRun, proto.Run{Script: "x", Note: fmt.Sprintf("step %d", i)}); env.Type != proto.TResult {
			t.Fatalf("run %d: %s", i, env.Body)
		}
	}
	s.end()
	r.eventually("21st summary", func() bool {
		p := r.pending()
		return len(p) == 20 && p[19].Start.Equal(t0)
	})
	p := r.pending()
	if p[0].ID != "s1" {
		t.Fatalf("oldest kept = %q, want s1 (s0 dropped)", p[0].ID)
	}
	lines := p[19].Lines
	if len(lines) != 200 {
		t.Fatalf("%d lines, want 200", len(lines))
	}
	// 252 lines (start, 250 runs, end): the first 53 make way for a note.
	if lines[0] != "(53 lines were not recorded)" || !strings.HasSuffix(lines[1], "Checked: step 52") ||
		!strings.HasSuffix(lines[199], "Session with Tom ended.") {
		t.Fatalf("lines = %q … %q", lines[:2], lines[199])
	}
}

func TestSummaryWriteFailsKept(t *testing.T) {
	r := newRig(t)
	r.start()
	r.store.FailSaveJSON(errors.New("disk full"))
	s, _ := r.session(proto.ModeSupervised)
	s.end()
	r.eventually("failure logged", func() bool { return r.logged("disk full") })
	if b := r.store.File("summaries.json"); b != nil {
		t.Fatalf("summaries.json = %s", b)
	}
	// The next change writes it.
	r.store.FailSaveJSON(nil)
	r.svc.SessionEvent(service.Lock, 7)
	r.eventually("summary written", func() bool { return len(r.pending()) == 1 })

	// Read while the write fails: not shown again, removed once it works.
	r.sess.Logon(1, alice, true)
	p := r.part(1, link.KindPart, nil)
	env := p.expect(link.TSummary)
	r.store.FailSaveJSON(errors.New("disk full"))
	p.lc.Reply(env.ID, link.TAck, nil)
	p.none(link.TSummary, 50*time.Millisecond)
	if len(r.pending()) != 1 {
		t.Fatal("file changed although the write failed")
	}
	r.store.FailSaveJSON(nil)
	r.svc.SessionEvent(service.Lock, 7)
	r.eventually("removal written", func() bool { return len(r.pending()) == 0 })
}

func TestSummaryUnreadableFileKept(t *testing.T) {
	r := newRig(t)
	r.seedSummaries(link.Summary{ID: "a"}, link.Summary{ID: "b"})
	seeded := r.store.File("summaries.json")
	r.start()
	r.store.FailLoadJSON(errors.New("sharing violation"))
	s, _ := r.session(proto.ModeSupervised)
	s.end()
	r.eventually("failure logged", func() bool { return r.logged("sharing violation") })
	if b := r.store.File("summaries.json"); string(b) != string(seeded) {
		t.Fatalf("summaries.json overwritten: %s", b)
	}
	r.store.FailLoadJSON(nil)
	r.svc.SessionEvent(service.Lock, 7)
	r.eventually("all three kept", func() bool {
		p := r.pending()
		return len(p) == 3 && p[0].ID == "a" && p[1].ID == "b"
	})
}

func TestSummaryUnknownVersionKept(t *testing.T) {
	r := newRig(t)
	future := []byte(`{"v":2,"pending":[{"id":"z"}],"more":true}`)
	r.store.SetFile("summaries.json", future)
	r.sess.Logon(1, alice, true)
	r.sess.SetLocked(1, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	s, _ := r.session(proto.ModeSupervised)
	s.end()
	r.eventually("failure logged", func() bool { return r.logged("version 2") })
	if b := r.store.File("summaries.json"); string(b) != string(future) {
		t.Fatalf("summaries.json overwritten: %s", b)
	}
	// The summary in memory is still shown.
	r.sess.SetLocked(1, false)
	r.svc.SessionEvent(service.Unlock, 1)
	var sum link.Summary
	json.Unmarshal(p.expect(link.TSummary).Body, &sum)
	if sum.ID == "z" || sum.Supporter != "Tom" {
		t.Fatalf("shown %+v, want the new session", sum)
	}
}
