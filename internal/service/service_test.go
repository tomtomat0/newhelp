package service_test

import (
	"context"
	"errors"
	"slices"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
)

// before checks that each event in order happened, in that order.
func before(t *testing.T, events []string, order ...string) {
	t.Helper()
	last := -1
	for _, e := range order {
		i := slices.Index(events, e)
		if i < 0 {
			t.Fatalf("event %q missing from %q", e, events)
		}
		if i < last {
			t.Fatalf("event %q out of order in %q", e, events)
		}
		last = i
	}
}

func TestTurnOffFromPart(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	tray := r.part(1, link.KindPart, nil)
	off := r.part(1, link.KindTurnOff, nil)
	logCall := r.store.OnCall
	r.store.OnCall = func(c string) {
		logCall(c)
		if c == "Delete" {
			time.Sleep(50 * time.Millisecond) // an early ack would be seen
		}
	}

	env, err := off.request(link.TTurnOff, nil)
	if err != nil || env.Type != link.TAck {
		t.Fatalf("turn_off: %+v, %v", env, err)
	}
	if _, ok := r.store.State(); ok {
		t.Fatal("turn_off acked before device.json was deleted")
	}
	if err := r.waitRun(); err != nil {
		t.Fatalf("Run = %v, want nil after turn-off", err)
	}
	tray.expect(link.TOff)
	before(t, r.Events(), "Delete", "Forget", "Log Permanent access turned off", "Remove")
	if r.Removed() != 1 || r.relay.Forgets() != 1 {
		t.Fatalf("removed %d, forgets %d", r.Removed(), r.relay.Forgets())
	}
	if r.relay.Online() {
		t.Fatal("device connection still open")
	}
	for _, p := range r.launch.Procs() {
		if !p.Exited() {
			t.Fatalf("session part in %d still running", p.Session)
		}
	}
}

// TestPartAfterTurnOffToldOff (M3): a session part that connects while the
// turn-off is under way (device.json gone, the service not stopped yet) is
// told off at once, never "Tom can connect".
func TestPartAfterTurnOffToldOff(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	off := r.part(1, link.KindTurnOff, nil)
	first := make(chan string, 1)
	r.relay.OnForget = func() { // after the Delete, before the service goes
		r.event("Forget")
		p := r.rawPart(1, nil)
		if err := p.lc.Notify(link.TPartHello, link.PartHello{Kind: link.KindPart}); err != nil {
			first <- "hello: " + err.Error()
			return
		}
		select {
		case env := <-p.msgs:
			first <- env.Type
		case <-time.After(waitLong):
			first <- "nothing"
		}
	}
	if env, err := off.request(link.TTurnOff, nil); err != nil || env.Type != link.TAck {
		t.Fatalf("turn_off: %+v, %v", env, err)
	}
	select {
	case got := <-first:
		if got != link.TOff {
			t.Fatalf("a part that connected during the turn-off got %q first, want %q", got, link.TOff)
		}
	case <-time.After(waitLong):
		t.Fatal("the late part was not served")
	}
	if err := r.waitRun(); err != nil {
		t.Fatalf("Run = %v", err)
	}
}

func TestTurnOffFromEndSession(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	s, _ := r.session(proto.ModeSupervised)
	if env, err := p.request(link.TEndSession, link.EndSession{TurnOff: true}); err != nil || env.Type != link.TAck {
		t.Fatalf("end_session: %+v, %v", env, err)
	}
	if reason := s.waitEnd(); reason != proto.ReasonEndedAtPC {
		t.Fatalf("reason %q", reason)
	}
	if err := r.waitRun(); err != nil {
		t.Fatal(err)
	}
	if _, ok := r.store.State(); ok || r.Removed() != 1 {
		t.Fatal("not turned off")
	}
}

func TestTurnOffDuringSession(t *testing.T) {
	r := newRig(t)
	r.start()
	s, _ := r.session(proto.ModeAuto)
	done := make(chan error, 1)
	go func() { done <- r.svc.TurnOff(r.ctx) }()
	if reason := s.waitEnd(); reason != proto.ReasonTurnedOff {
		t.Fatalf("end reason %q, want %q", reason, proto.ReasonTurnedOff)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if err := r.waitRun(); err != nil {
		t.Fatal(err)
	}
	before(t, r.Events(), "Delete", "Forget", "Remove")
	// Nothing can reconnect.
	if _, ok := r.store.State(); ok {
		t.Fatal("state still there")
	}
}

func TestTurnOffRelayDown(t *testing.T) {
	r := newRig(t)
	down := errors.New("connection refused")
	r.relay.FailConnect(down, down, down, down, down, down, down, down, down, down)
	r.relay.FailForget(down)
	r.startOffline()
	if !r.clk.WaitPending(time.Second, 1, waitLong) {
		t.Fatal("device loop is not waiting to reconnect")
	}
	if err := r.svc.TurnOff(r.ctx); err != nil {
		t.Fatal(err)
	}
	if err := r.waitRun(); err != nil {
		t.Fatal(err)
	}
	if _, ok := r.store.State(); ok || r.Removed() != 1 {
		t.Fatal("not turned off")
	}
	before(t, r.Events(), "Delete", "Forget", "Log Permanent access turned off", "Remove")
}

func TestTurnOffDeleteFails(t *testing.T) {
	r := newRig(t)
	r.start()
	r.store.FailDelete(errors.New("disk"))
	off := r.part(1, link.KindTurnOff, nil)
	if _, err := off.request(link.TTurnOff, nil); err == nil {
		t.Fatal("turn_off acked although device.json is still there")
	}
	if r.Removed() != 0 || r.relay.Forgets() != 0 {
		t.Fatal("went on after a failed delete")
	}
	// Still on: sessions work.
	s, _ := r.session(proto.ModeSupervised)
	s.end()
}

func TestTurnOffHelloOnly(t *testing.T) {
	r := newRig(t)
	r.start()
	off := r.part(1, link.KindTurnOff, nil)
	if _, err := off.request(link.TScreenToggle, link.ScreenToggle{On: true}); err == nil {
		t.Fatal("turn_off connection could send screen_toggle")
	}
	<-off.done
	// A connection must start with part_hello.
	raw := r.rawPart(1, nil)
	if _, err := raw.request(link.TTurnOff, nil); err == nil {
		t.Fatal("turn_off without part_hello was accepted")
	}
	<-raw.done
	if _, ok := r.store.State(); !ok {
		t.Fatal("turned off")
	}
}

func TestDeviceLoopBackoff(t *testing.T) {
	// Paired long ago: an unknown device gets its own doubling backoff.
	r := newRig(t, func(r *rig) { r.st.Pairing.Paired = t0.Add(-24 * time.Hour) })
	e := errors.New("no route")
	u := relay.ErrUnknownDevice
	r.relay.FailConnect(e, e, e, e, e, e, e, e, u, u, u, u, u, u, u, u)
	r.startOffline()
	waits := func(want time.Duration) {
		t.Helper()
		select {
		case d := <-r.clk.Waits():
			if d != want {
				t.Fatalf("waited %v, want %v", d, want)
			}
		case <-time.After(waitLong):
			t.Fatalf("no wait (want %v)", want)
		}
	}
	next := func(want time.Duration) {
		t.Helper()
		waits(want)
		r.clk.Advance(want)
	}
	for _, d := range []time.Duration{1, 2, 4, 8, 16, 32, 60, 60} {
		next(d * time.Second)
	}
	for _, d := range []time.Duration{15 * time.Second, 30 * time.Second, time.Minute, 2 * time.Minute,
		4 * time.Minute, 8 * time.Minute, 10 * time.Minute, 10 * time.Minute} {
		next(d)
	}
	r.eventually("online", r.relay.Online)

	// Up for a minute: the backoff starts again at 1 s.
	r.clk.Advance(time.Minute)
	r.relay.Drop(errors.New("gone"))
	next(time.Second)
	r.eventually("online", r.relay.Online)
	// The relay forgets the device: the unknown backoff starts again at 15 s
	// (the relay knew the device in between).
	r.relay.Drop(relay.ErrUnknownDevice)
	next(15 * time.Second)
	r.eventually("online", r.relay.Online)
	// device.json can't be read: a minute, and no self-removal.
	r.store.FailLoad(errors.New("sharing violation"))
	r.clk.Advance(time.Minute)
	r.relay.Drop(errors.New("gone"))
	next(time.Second)
	next(time.Minute)
	waits(time.Minute)
	r.store.FailLoad(nil)
	r.clk.Advance(time.Minute)
	r.eventually("online", r.relay.Online)
	if r.Removed() != 0 {
		t.Fatal("removed itself")
	}
}

// TestDeviceLoopNewPairing: setup starts the service before the supporter
// has registered the device at the relay, so its first connects find an
// unknown device. While the pairing is recent the service keeps trying
// every 15 s, so the PC is online within 30 s of the registration however
// late it comes (within those 10 minutes); after that the unknown backoff
// doubles again.
func TestDeviceLoopNewPairing(t *testing.T) {
	r := newRig(t) // paired at t0, the clock's start
	r.relay.SetUnknown(true)
	r.startOffline()
	waits := func(want time.Duration) {
		t.Helper()
		select {
		case d := <-r.clk.Waits():
			if d != want {
				t.Fatalf("waited %v, want %v", d, want)
			}
		case <-time.After(waitLong):
			t.Fatalf("no wait (want %v)", want)
		}
	}
	// The supporter is slow: four minutes and a bit go by unregistered.
	for range 17 {
		waits(15 * time.Second)
		r.clk.Advance(15 * time.Second)
	}
	waits(15 * time.Second)
	r.clk.Advance(7 * time.Second)
	if r.relay.Online() {
		t.Fatal("online before the registration")
	}
	registered := r.clk.Now()
	r.relay.SetUnknown(false)
	for !r.relay.Online() {
		if r.clk.Now().Sub(registered) > 30*time.Second {
			t.Fatalf("not online %v after the registration", r.clk.Now().Sub(registered))
		}
		r.clk.Advance(time.Second)
		time.Sleep(time.Millisecond)
	}

	// Past the recent-pairing window, an unknown device backs off again.
	r2 := newRig(t)
	r2.relay.SetUnknown(true)
	r2.startOffline()
	w2 := func(want time.Duration) {
		t.Helper()
		select {
		case d := <-r2.clk.Waits():
			if d != want {
				t.Fatalf("waited %v, want %v", d, want)
			}
		case <-time.After(waitLong):
			t.Fatalf("no wait (want %v)", want)
		}
		r2.clk.Advance(want)
	}
	for range 40 { // loaded at t0 … t0+9m45s: recent
		w2(15 * time.Second)
	}
	w2(30 * time.Second) // loaded at t0+10m: no longer recent
	w2(time.Minute)
	w2(2 * time.Minute)
}

func TestNoStateStops(t *testing.T) {
	t.Run("at start", func(t *testing.T) {
		r := newRig(t)
		r.store.Delete()
		r.sess.Logon(1, alice, true)
		r.startOffline()
		if err := r.waitRun(); !errors.Is(err, service.ErrNotPaired) {
			t.Fatalf("Run = %v, want ErrNotPaired", err)
		}
		if r.relay.Connects() != 0 || len(r.launch.Procs()) != 0 {
			t.Fatal("started anyway")
		}
	})
	t.Run("no pairing", func(t *testing.T) {
		r := newRig(t)
		st, _ := r.store.State()
		st.Pairing = nil
		r.store.Save(st)
		r.startOffline()
		if err := r.waitRun(); !errors.Is(err, service.ErrNotPaired) {
			t.Fatalf("Run = %v, want ErrNotPaired", err)
		}
	})
	t.Run("deleted later", func(t *testing.T) {
		r := newRig(t)
		r.start()
		r.store.Delete()
		r.relay.Drop(errors.New("gone"))
		if !r.clk.WaitPending(time.Second, 1, waitLong) {
			t.Fatal("no reconnect wait")
		}
		r.clk.Advance(time.Second)
		if err := r.waitRun(); !errors.Is(err, service.ErrNotPaired) {
			t.Fatalf("Run = %v, want ErrNotPaired", err)
		}
		if r.Removed() != 0 {
			t.Fatal("Run removed the service itself (the shell does that)")
		}
	})
	t.Run("store error at start", func(t *testing.T) {
		r := newRig(t)
		r.store.FailLoad(errors.New("disk"))
		r.startOffline()
		if !r.clk.WaitPending(time.Minute, 1, waitLong) {
			t.Fatal("no retry in a minute")
		}
		r.store.FailLoad(nil)
		r.clk.Advance(time.Minute)
		r.eventually("online", r.relay.Online)
	})
}

var _ device.Store = (*servicetest.Store)(nil)
var _ device.JSONStore = (*servicetest.Store)(nil)
var _ device.Lock = (*servicetest.Lock)(nil)
var _ service.Sessions = (*servicetest.Sessions)(nil)
var _ service.Launcher = (*servicetest.Launcher)(nil)
var _ service.Relay = (*servicetest.Relay)(nil)

func TestTurnOffFromEndSessionDeleteFails(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	s, _ := r.session(proto.ModeSupervised)
	r.store.FailDelete(errors.New("access denied"))
	_, err := p.request(link.TEndSession, link.EndSession{TurnOff: true})
	var re *link.RemoteError
	if !errors.As(err, &re) {
		t.Fatalf("end_session with turn-off: err = %v, want an error reply", err)
	}
	if reason := s.waitEnd(); reason != proto.ReasonEndedAtPC {
		t.Fatalf("reason %q", reason)
	}
	if _, ok := r.store.State(); !ok || r.Removed() != 0 || r.relay.Forgets() != 0 {
		t.Fatal("went on after a failed delete")
	}
}

func TestClientEndSavedLater(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	r.store.FailSave(errors.New("disk full"))
	s, _ := r.session(proto.ModeSupervised)
	if _, err := p.request(link.TEndSession, link.EndSession{}); err != nil {
		t.Fatal(err)
	}
	s.waitEnd()
	r.eventually("failure logged", func() bool { return r.logged("disk full") })
	if st, _ := r.store.State(); !st.LastClientEnd.IsZero() {
		t.Fatal("End saved although Save fails")
	}
	// Still in memory: a reconnect needs the Allow.
	r.eventually("lock released", func() bool { return !r.lock.Held() })
	p.setAnswer(no)
	s = r.connect(proto.ModeSupervised)
	p.expect(link.TAskAllow)
	if env := s.recv(); env.Type != proto.TDenied {
		t.Fatalf("%s, want denied", env.Type)
	}
	// The next change writes it.
	r.store.FailSave(nil)
	r.svc.SessionEvent(service.Lock, 7)
	r.eventually("End written", func() bool {
		st, _ := r.store.State()
		return st.LastClientEnd.Equal(t0)
	})
}

// fakeUpdater is a Deps.Updater: Loop waits for ctx or a call of exit.
type fakeUpdater struct {
	exit    chan func()
	stopped chan struct{}
}

func newFakeUpdater() *fakeUpdater {
	return &fakeUpdater{exit: make(chan func(), 1), stopped: make(chan struct{})}
}

func (u *fakeUpdater) Loop(ctx context.Context, exit func()) {
	defer close(u.stopped)
	u.exit <- exit
	<-ctx.Done()
}

func TestUpdaterExitStopsRun(t *testing.T) {
	r := newRig(t)
	u := newFakeUpdater()
	r.tweak = func(d *service.Deps) { d.Updater = u }
	r.sess.Logon(1, alice, true)
	r.start()
	var exit func()
	select {
	case exit = <-u.exit:
	case <-time.After(waitLong):
		t.Fatal("Loop not started")
	}
	exit()
	if err := r.waitRun(); err != nil {
		t.Fatalf("Run = %v, want nil (exit code 0)", err)
	}
	select {
	case <-u.stopped:
	default:
		t.Fatal("Run returned before Loop did")
	}
	if r.Removed() != 0 {
		t.Fatal("removed itself")
	}
	for _, p := range r.launch.Procs() {
		if !p.Exited() {
			t.Fatal("a session part still runs")
		}
	}
	exit() // a second call does nothing
}

func TestUpdaterNilOrReturning(t *testing.T) {
	// A Loop that returns on its own (no release key) does not end Run.
	r := newRig(t)
	r.tweak = func(d *service.Deps) { d.Updater = returningUpdater{} }
	r.start()
	r.clk.Advance(time.Hour)
	select {
	case err := <-r.runErr:
		t.Fatalf("Run ended: %v", err)
	case <-time.After(50 * time.Millisecond):
	}
}

type returningUpdater struct{}

func (returningUpdater) Loop(context.Context, func()) {}

func TestOnRelayReadyCalled(t *testing.T) {
	t.Run("ready", func(t *testing.T) {
		r := newRig(t)
		var n atomic.Int32
		r.tweak = func(d *service.Deps) { d.OnRelayReady = func() { n.Add(1) } }
		r.start()
		r.eventually("first call", func() bool { return n.Load() == 1 })
		// Each time the relay answers again.
		r.relay.Drop(errors.New("gone"))
		if !r.clk.WaitPending(time.Second, 1, waitLong) {
			t.Fatal("no reconnect wait")
		}
		r.clk.Advance(time.Second)
		r.eventually("second call", func() bool { return n.Load() == 2 })
	})
	t.Run("relay refuses the device", func(t *testing.T) {
		// The relay answered: unknown device or bad key confirm too.
		for _, e := range []error{relay.ErrUnknownDevice, relay.ErrBadDeviceKey} {
			r := newRig(t)
			var n atomic.Int32
			r.tweak = func(d *service.Deps) { d.OnRelayReady = func() { n.Add(1) } }
			r.relay.FailConnect(e)
			r.startOffline()
			r.eventually("call after "+e.Error(), func() bool { return n.Load() == 1 })
			r.stop()
		}
	})
	t.Run("relay unreachable", func(t *testing.T) {
		r := newRig(t)
		var n atomic.Int32
		r.tweak = func(d *service.Deps) { d.OnRelayReady = func() { n.Add(1) } }
		r.relay.FailConnect(errors.New("no route"))
		r.startOffline()
		if !r.clk.WaitPending(time.Second, 1, waitLong) {
			t.Fatal("no reconnect wait")
		}
		if n.Load() != 0 {
			t.Fatal("called without an answer from the relay")
		}
	})
	t.Run("not paired", func(t *testing.T) {
		r := newRig(t)
		var n atomic.Int32
		r.tweak = func(d *service.Deps) { d.OnRelayReady = func() { n.Add(1) } }
		r.store.Delete()
		r.startOffline()
		if err := r.waitRun(); !errors.Is(err, service.ErrNotPaired) {
			t.Fatalf("Run = %v", err)
		}
		if n.Load() != 1 {
			t.Fatalf("called %d times, want 1", n.Load())
		}
	})
}
