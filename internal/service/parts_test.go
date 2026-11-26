package service_test

import (
	"errors"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
)

func TestPartsLaunchedAndRestarted(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.sess.Logon(2, proto.ConsoleUser{Name: `PC\Bob`}, false)
	r.start()
	launched := func(want uint32) *servicetest.Proc {
		t.Helper()
		select {
		case p := <-r.launch.Launched():
			if p.Session != want {
				t.Fatalf("launched in session %d, want %d", p.Session, want)
			}
			return p
		case <-time.After(waitLong):
			t.Fatalf("nothing launched in session %d", want)
		}
		return nil
	}
	quiet := func() {
		t.Helper()
		select {
		case p := <-r.launch.Launched():
			t.Fatalf("unexpected launch in session %d", p.Session)
		case <-time.After(50 * time.Millisecond):
		}
	}
	restartAfter := func(d time.Duration) {
		t.Helper()
		if !r.clk.WaitPending(d, 1, waitLong) {
			t.Fatalf("no %v restart wait", d)
		}
		r.clk.Advance(d)
	}

	// Both sessions at start, in either order.
	first := map[uint32]*servicetest.Proc{}
	for range 2 {
		select {
		case p := <-r.launch.Launched():
			first[p.Session] = p
		case <-time.After(waitLong):
			t.Fatal("parts not launched at start")
		}
	}
	p1, p2 := first[1], first[2]
	if p1 == nil || p2 == nil {
		t.Fatalf("launched at start: %v", first)
	}
	p1.Exit()
	restartAfter(2 * time.Second)
	p1 = launched(1)
	p1.Exit()
	restartAfter(4 * time.Second)
	p1 = launched(1)
	// Up for 10 minutes: back to 2 s.
	r.clk.Advance(10 * time.Minute)
	p1.Exit()
	restartAfter(2 * time.Second)
	p1 = launched(1)

	// A new logon gets a part, once.
	r.sess.Logon(3, proto.ConsoleUser{Name: `PC\Carl`}, false)
	r.svc.SessionEvent(service.Logon, 3)
	launched(3)
	r.svc.SessionEvent(service.Logon, 3)
	quiet()

	// After logoff the part is not started again.
	r.sess.Logoff(2)
	r.svc.SessionEvent(service.Logoff, 2)
	p2.Exit()
	quiet()
	r.clk.Advance(10 * time.Minute)
	quiet()

	// A failed launch is retried.
	r.launch.Fail(errors.New("no token yet"))
	r.sess.Logon(4, proto.ConsoleUser{Name: `PC\Dora`}, false)
	r.svc.SessionEvent(service.Logon, 4)
	if !r.clk.WaitPending(2*time.Second, 1, waitLong) {
		t.Fatal("failed launch not retried")
	}
	r.launch.Fail(nil)
	r.clk.Advance(2 * time.Second)
	launched(4)

	// When the service stops, parts that don't exit are killed.
	if err := r.stop(); err != nil {
		t.Fatal(err)
	}
	if !p1.Killed() {
		t.Fatal("part not killed at stop")
	}
	quiet()
}

func TestPartGetsStatusAndActivity(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.sess.Logon(1, alice, true)
	r.sess.Logon(2, proto.ConsoleUser{Name: `PC\Bob`}, false)
	r.start()
	a := r.part(1, link.KindPart, nil)
	b := r.part(2, link.KindPart, nil)
	s, _ := r.session(proto.ModeSupervised)
	for _, p := range []*tpart{a, b} {
		p.expectStatus(func(st link.Status) bool { return st.Connected && st.Supporter == "Tom" })
	}
	s.request(proto.TRun, proto.Run{Script: "x", Note: "look"})
	for _, p := range []*tpart{a, b} {
		p.expect(link.TActivity)
	}
	// Only the console part may switch screen view on.
	if _, err := b.request(link.TScreenToggle, link.ScreenToggle{On: false}); err != nil {
		t.Fatal(err)
	}
	a.expectStatus(func(st link.Status) bool { return !st.ScreenOn })
	b.request(link.TScreenToggle, link.ScreenToggle{On: true})
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrScreenViewOff)
	// End from any part.
	b.request(link.TEndSession, link.EndSession{})
	if reason := s.waitEnd(); reason != proto.ReasonEndedAtPC {
		t.Fatalf("reason %q", reason)
	}
}
