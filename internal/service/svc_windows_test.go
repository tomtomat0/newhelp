package service

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/svc"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// hSessions is a fake Sessions for the handler: active sessions with a
// user, and logged-on (maybe disconnected) ones.
type hSessions struct {
	mu     sync.Mutex
	active map[uint32]bool
	users  map[uint32]string // session → SID, logged on
}

func newHSessions() *hSessions {
	return &hSessions{active: map[uint32]bool{}, users: map[uint32]string{}}
}

func (f *hSessions) logon(id uint32, sid string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.active[id], f.users[id] = true, sid
}

func (f *hSessions) disconnect(id uint32) {
	f.mu.Lock()
	defer f.mu.Unlock()
	delete(f.active, id)
}

func (f *hSessions) logoff(id uint32) {
	f.mu.Lock()
	defer f.mu.Unlock()
	delete(f.active, id)
	delete(f.users, id)
}

func (f *hSessions) Interactive() []uint32 {
	f.mu.Lock()
	defer f.mu.Unlock()
	var ids []uint32
	for id := range f.active {
		ids = append(ids, id)
	}
	slices.Sort(ids)
	return ids
}

func (f *hSessions) Console() (uint32, bool) { return 0, false }

func (f *hSessions) User(id uint32) (proto.ConsoleUser, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	sid, ok := f.users[id]
	if !ok {
		return proto.ConsoleUser{}, fmt.Errorf("nobody in session %d", id)
	}
	return proto.ConsoleUser{Name: `PC\u`, SID: sid}, nil
}

func (f *hSessions) Locked(uint32) bool { return false }

// hrig runs a handler with fakes.
type hrig struct {
	t        *testing.T
	sess     *hSessions
	h        *handler
	runErr   chan error // what run returns, when it is sent
	runCtx   chan context.Context
	events   chan string
	pipes    chan string
	removed  atomic.Int32
	closedAt atomic.Int64 // order stamp of closing
	stamp    atomic.Int64
	r        chan svc.ChangeRequest
	s        chan svc.Status
	done     chan [2]any
}

func newHRig(t *testing.T) *hrig {
	g := &hrig{
		t:      t,
		sess:   newHSessions(),
		runErr: make(chan error, 1),
		runCtx: make(chan context.Context, 1),
		events: make(chan string, 64),
		pipes:  make(chan string, 64),
		r:      make(chan svc.ChangeRequest),
		s:      make(chan svc.Status, 64),
		done:   make(chan [2]any, 1),
	}
	g.h = &handler{
		run: func(ctx context.Context) error {
			g.runCtx <- ctx
			select {
			case <-ctx.Done():
				return nil
			case err := <-g.runErr:
				return err
			}
		},
		event: func(k EventKind, id uint32) {
			g.events <- fmt.Sprintf("%s %d", []string{"logon", "logoff", "lock", "unlock"}[k], id)
		},
		remove: func() error {
			g.removed.Add(1)
			return nil
		},
		sessions: g.sess,
		pipes: func(ctx context.Context, id uint32, sid string) {
			g.pipes <- fmt.Sprintf("start %d %s", id, sid)
			<-ctx.Done()
			g.pipes <- fmt.Sprintf("stop %d", id)
		},
		closing: func() { g.closedAt.Store(g.stamp.Add(1)) },
		every:   time.Hour,
	}
	return g
}

func (g *hrig) start() {
	go func() {
		ssec, code := g.h.Execute(nil, g.r, g.s)
		g.done <- [2]any{ssec, code}
	}()
	g.wantStatus(svc.StartPending)
	st := g.wantStatus(svc.Running)
	want := svc.AcceptStop | svc.AcceptShutdown | svc.AcceptSessionChange
	if st.Accepts != want {
		g.t.Errorf("accepts %v, want %v", st.Accepts, want)
	}
	select {
	case <-g.runCtx:
	case <-time.After(5 * time.Second):
		g.t.Fatal("run not called")
	}
}

func (g *hrig) wantStatus(state svc.State) svc.Status {
	g.t.Helper()
	select {
	case st := <-g.s:
		if st.State != state {
			g.t.Fatalf("status %v, want %v", st.State, state)
		}
		return st
	case <-time.After(5 * time.Second):
		g.t.Fatalf("no status %v", state)
	}
	return svc.Status{}
}

func (g *hrig) want(ch chan string, what string) {
	g.t.Helper()
	select {
	case got := <-ch:
		if got != what {
			g.t.Fatalf("got %q, want %q", got, what)
		}
	case <-time.After(5 * time.Second):
		g.t.Fatalf("no %q", what)
	}
}

func (g *hrig) none(ch chan string) {
	g.t.Helper()
	select {
	case got := <-ch:
		g.t.Fatalf("unexpected %q", got)
	case <-time.After(50 * time.Millisecond):
	}
}

// change sends a session change for session id.
func (g *hrig) change(event uint32, id uint32) {
	n := &windows.WTSSESSION_NOTIFICATION{Size: uint32(unsafe.Sizeof(windows.WTSSESSION_NOTIFICATION{})), SessionID: id}
	g.r <- svc.ChangeRequest{Cmd: svc.SessionChange, EventType: event, EventData: uintptr(unsafe.Pointer(n))}
	// The handler reads it before it takes the next request.
	g.r <- svc.ChangeRequest{Cmd: svc.Interrogate, CurrentStatus: svc.Status{State: svc.Running}}
	g.wantStatus(svc.Running)
	runtime.KeepAlive(n)
}

func (g *hrig) stop(cmd svc.Cmd) (bool, uint32) {
	g.r <- svc.ChangeRequest{Cmd: cmd}
	g.wantStatus(svc.StopPending)
	return g.wait()
}

func (g *hrig) wait() (bool, uint32) {
	g.t.Helper()
	select {
	case d := <-g.done:
		return d[0].(bool), d[1].(uint32)
	case <-time.After(5 * time.Second):
		g.t.Fatal("Execute did not return")
	}
	return false, 0
}

func TestHandlerSessionChange(t *testing.T) {
	g := newHRig(t)
	g.sess.logon(1, "S-1-5-21-1")
	g.start()
	g.want(g.pipes, "start 1 S-1-5-21-1") // the sessions there at start, no event: Run starts their parts
	g.none(g.events)

	g.sess.logon(3, "S-1-5-21-3")
	g.change(windows.WTS_SESSION_LOGON, 3)
	g.want(g.pipes, "start 3 S-1-5-21-3")
	g.want(g.events, "logon 3")

	g.change(windows.WTS_SESSION_LOCK, 3)
	g.want(g.events, "lock 3")
	g.change(windows.WTS_SESSION_UNLOCK, 3)
	g.want(g.events, "unlock 3")

	g.sess.logoff(3)
	g.change(windows.WTS_SESSION_LOGOFF, 3)
	g.want(g.events, "logoff 3")
	g.want(g.pipes, "stop 3")

	ssec, code := g.stop(svc.Stop)
	if ssec || code != 0 {
		t.Errorf("Execute = %v, %d", ssec, code)
	}
	g.want(g.pipes, "stop 1")
	if g.closedAt.Load() == 0 {
		t.Error("closing not called")
	}
	if g.removed.Load() != 0 {
		t.Error("Remove called on a stop")
	}
}

func TestHandlerShutdown(t *testing.T) {
	g := newHRig(t)
	g.start()
	if ssec, code := g.stop(svc.Shutdown); ssec || code != 0 {
		t.Errorf("Execute = %v, %d", ssec, code)
	}
}

func TestHandlerNotPairedRemoves(t *testing.T) {
	g := newHRig(t)
	g.start()
	g.runErr <- ErrNotPaired
	g.wantStatus(svc.StopPending)
	if ssec, code := g.wait(); ssec || code != 0 {
		t.Errorf("Execute = %v, %d", ssec, code)
	}
	if n := g.removed.Load(); n != 1 {
		t.Errorf("Remove called %d times", n)
	}
	if g.closedAt.Load() == 0 {
		t.Error("closing not called")
	}

	// Turned off: Run returns nil, TurnOff has removed the service already.
	g = newHRig(t)
	g.start()
	g.runErr <- nil
	g.wantStatus(svc.StopPending)
	if ssec, code := g.wait(); ssec || code != 0 {
		t.Errorf("Execute = %v, %d", ssec, code)
	}
	if n := g.removed.Load(); n != 0 {
		t.Errorf("Remove called %d times after a turn-off", n)
	}
}

func TestHandlerRunErrorFails(t *testing.T) {
	g := newHRig(t)
	g.start()
	g.runErr <- errors.New("boom")
	g.wantStatus(svc.StopPending)
	if ssec, code := g.wait(); !ssec || code != 1 {
		t.Errorf("Execute = %v, %d, want a service-specific exit code 1 (restarted by recovery)", ssec, code)
	}
	if g.removed.Load() != 0 {
		t.Error("Remove called after an error")
	}
}

// A disconnected session keeps its part (it is still logged on) but is not
// someone at the PC; reconnecting re-checks presence.
func TestHandlerConnectDisconnect(t *testing.T) {
	g := newHRig(t)
	g.sess.logon(2, "S-1-5-21-2")
	g.start()
	g.want(g.pipes, "start 2 S-1-5-21-2")

	g.sess.disconnect(2)
	g.change(windows.WTS_REMOTE_DISCONNECT, 2)
	g.want(g.events, "lock 2")
	g.none(g.pipes) // still logged on: the part stays

	g.sess.logon(2, "S-1-5-21-2")
	g.change(windows.WTS_REMOTE_CONNECT, 2)
	g.want(g.events, "unlock 2") // presence and summaries again; same user, same pipe
	g.none(g.pipes)

	// The console connects before anyone has logged on there: nothing yet.
	g.change(windows.WTS_CONSOLE_CONNECT, 5)
	g.none(g.events)
	g.none(g.pipes)

	// A disconnected session found at start gets no part until it connects.
	g.stop(svc.Stop)
	g.want(g.pipes, "stop 2")

	g = newHRig(t)
	g.sess.logon(4, "S-1-5-21-4")
	g.sess.disconnect(4)
	g.start()
	g.none(g.pipes)
	g.sess.logon(4, "S-1-5-21-4")
	g.change(windows.WTS_REMOTE_CONNECT, 4)
	g.want(g.pipes, "start 4 S-1-5-21-4")
	g.want(g.events, "logon 4")
	g.stop(svc.Stop)
}

// A session ID reused by another user (a missed logoff) gets a new pipe
// for that user; sessions the events missed are found by the periodic check.
func TestHandlerReconcile(t *testing.T) {
	g := newHRig(t)
	g.h.every = 20 * time.Millisecond
	g.sess.logon(1, "S-1-5-21-1")
	g.start()
	g.want(g.pipes, "start 1 S-1-5-21-1")

	g.sess.logon(1, "S-1-5-21-9")
	g.change(windows.WTS_SESSION_LOGON, 1)
	g.want(g.events, "logoff 1")
	g.want(g.pipes, "stop 1")
	g.want(g.pipes, "start 1 S-1-5-21-9")
	g.want(g.events, "logon 1")

	// A logon whose event was lost (or carried a wrong session ID).
	g.sess.logon(7, "S-1-5-21-7")
	g.want(g.pipes, "start 7 S-1-5-21-7")
	g.want(g.events, "logon 7")

	// A logoff whose event was lost: nobody is logged on there any more.
	g.sess.logoff(7)
	g.want(g.events, "logoff 7")
	g.want(g.pipes, "stop 7")
	g.stop(svc.Stop)
}
