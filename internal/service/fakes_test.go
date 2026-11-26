package service_test

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
	"github.com/tomtomat0/newhelp/internal/transport"
)

const waitLong = 5 * time.Second

var t0 = time.Date(2026, 11, 26, 9, 0, 0, 0, time.Local)

var alice = proto.ConsoleUser{Name: `PC\Alice`, SID: "S-1-5-21-1-2-3-1001", Profile: `C:\Users\Alice`}

type fakeExec struct {
	mu      sync.Mutex
	scripts []string
}

func (f *fakeExec) Run(ctx context.Context, script string, timeout time.Duration) (helper.ExecResult, error) {
	f.mu.Lock()
	f.scripts = append(f.scripts, script)
	f.mu.Unlock()
	return helper.ExecResult{Stdout: "ok"}, nil
}

func (f *fakeExec) Calls() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.scripts)
}

type readOnly struct{}

func (readOnly) ReadOnly(ctx context.Context, script string) (bool, string, error) {
	return true, "", nil
}

// rig is a service with fakes all round.
type rig struct {
	t      *testing.T
	ctx    context.Context
	svc    *service.Service
	clk    *servicetest.Clock
	sess   *servicetest.Sessions
	launch *servicetest.Launcher
	store  *servicetest.Store
	lock   *servicetest.Lock
	relay  *servicetest.Relay
	exec   *fakeExec
	st     device.State
	supKey ed25519.PrivateKey

	mu      sync.Mutex
	events  []string // in order: store calls, Forget, Log, Remove, parts' off
	logs    []string
	logfs   []string // the service's own problems (Deps.Logf)
	removed int

	runErr chan error
	cancel context.CancelFunc

	// tweak, if set, changes the Deps before the service is made.
	tweak func(*service.Deps)
}

type rigOpt func(*rig)

func screenAway(on bool) rigOpt {
	return func(r *rig) { r.st.Pairing.ScreenAway = on }
}

func newRig(t *testing.T, opts ...rigOpt) *rig {
	t.Helper()
	id, key, err := device.NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	supPub, supKey, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	r := &rig{
		t:      t,
		clk:    servicetest.NewClock(t0),
		sess:   servicetest.NewSessions(),
		launch: servicetest.NewLauncher(),
		lock:   &servicetest.Lock{},
		relay:  servicetest.NewRelay(),
		exec:   &fakeExec{},
		supKey: supKey,
		st: device.State{DeviceID: id, Key: key, RelayURL: "ws://relay.test", Lang: "en",
			Pairing: &device.Pairing{SupporterName: "Tom", SupporterKey: supPub, Paired: t0}},
		runErr: make(chan error, 1),
	}
	for _, o := range opts {
		o(r)
	}
	r.store = servicetest.NewStore(&r.st)
	r.store.OnCall = func(c string) {
		if c == "Delete" || c == "Save" {
			r.event(c)
		}
	}
	r.relay.OnForget = func() { r.event("Forget") }
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	t.Cleanup(cancel)
	r.ctx = ctx
	return r
}

func (r *rig) event(e string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.events = append(r.events, e)
}

func (r *rig) Events() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]string(nil), r.events...)
}

func (r *rig) Logs() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]string(nil), r.logs...)
}

func (r *rig) Logfs() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]string(nil), r.logfs...)
}

// logged reports whether a Logf line contains sub.
func (r *rig) logged(sub string) bool {
	for _, l := range r.Logfs() {
		if strings.Contains(l, sub) {
			return true
		}
	}
	return false
}

func (r *rig) Removed() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.removed
}

func (r *rig) deps() service.Deps {
	d := service.Deps{
		Store: r.store, Lock: r.lock, Summaries: r.store,
		NewRelay: r.relay.New, Sessions: r.sess, Launcher: r.launch,
		Exec: r.exec, Classify: readOnly{},
		SystemInfo: func(context.Context) (json.RawMessage, error) { return json.RawMessage(`{}`), nil },
		Info: func(lang string) proto.Hello {
			return proto.Hello{Computer: "PC", User: `NT AUTHORITY\SYSTEM`, OSVersion: "10", Lang: lang}
		},
		Log: func(line string) {
			r.mu.Lock()
			r.logs = append(r.logs, line)
			r.events = append(r.events, "Log "+line)
			r.mu.Unlock()
		},
		Logf: func(format string, args ...any) {
			r.mu.Lock()
			r.logfs = append(r.logfs, fmt.Sprintf(format, args...))
			r.mu.Unlock()
		},
		Remove: func() error {
			r.mu.Lock()
			r.removed++
			r.events = append(r.events, "Remove")
			r.mu.Unlock()
			return nil
		},
		Now: r.clk.Now, After: r.clk.After,
	}
	if r.tweak != nil {
		r.tweak(&d)
	}
	return d
}

// start runs the service and waits until it is online at the relay.
func (r *rig) start() {
	r.t.Helper()
	r.startOffline()
	r.eventually("device connection", r.relay.Online)
}

func (r *rig) startOffline() {
	r.t.Helper()
	r.svc = service.New(r.deps())
	ctx, cancel := context.WithCancel(r.ctx)
	r.cancel = cancel
	go func() { r.runErr <- r.svc.Run(ctx) }()
	r.t.Cleanup(func() { r.stop() })
}

// stop ends Run (advancing the clock past the parts' grace) and returns its
// error.
func (r *rig) stop() error {
	if r.cancel == nil {
		return nil
	}
	r.cancel()
	return r.waitRun()
}

// waitRun waits for Run to return, moving the clock on so parts that do not
// exit are killed.
func (r *rig) waitRun() error {
	r.t.Helper()
	end := time.Now().Add(waitLong)
	for time.Now().Before(end) {
		select {
		case err := <-r.runErr:
			r.runErr <- err // stop may ask again
			return err
		case <-time.After(5 * time.Millisecond):
			if r.clk.Pending(5*time.Second) > 0 {
				r.clk.Advance(5 * time.Second)
			}
		}
	}
	r.t.Fatal("Run did not return")
	return nil
}

func (r *rig) eventually(what string, cond func() bool) {
	r.t.Helper()
	end := time.Now().Add(waitLong)
	for !cond() {
		if time.Now().After(end) {
			r.t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(time.Millisecond)
	}
}

func (r *rig) pending() []link.Summary {
	var f struct {
		V       int            `json:"v"`
		Pending []link.Summary `json:"pending"`
	}
	if err := r.store.LoadJSON("summaries.json", &f); err != nil {
		return nil
	}
	if f.V != 1 {
		r.t.Fatalf("summaries.json v = %d", f.V)
	}
	return f.Pending
}

func (r *rig) seedSummaries(sums ...link.Summary) {
	f := struct {
		V       int            `json:"v"`
		Pending []link.Summary `json:"pending"`
	}{1, sums}
	if err := r.store.SaveJSON("summaries.json", f); err != nil {
		r.t.Fatal(err)
	}
}

// sup is the supporter's end of a permanent session.
type sup struct {
	r  *rig
	ch *secure.Channel
	n  int
}

// dial joins a supporter with key and runs the pinned handshake.
func (r *rig) dial(key ed25519.PrivateKey) (*sup, error) {
	c := r.relay.Call()
	id, err := device.ParseID(r.st.DeviceID)
	if err != nil {
		r.t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(r.ctx, waitLong)
	defer cancel()
	ch, err := secure.PinnedHandshake(ctx, c, secure.RoleSupporter, id, key, r.st.Key.Public().(ed25519.PublicKey))
	if err != nil {
		c.Close()
		return nil, err
	}
	return &sup{r: r, ch: ch}, nil
}

// connect dials with the paired key and sends start.
func (r *rig) connect(mode proto.Mode) *sup {
	r.t.Helper()
	s, err := r.dial(r.supKey)
	if err != nil {
		r.t.Fatal(err)
	}
	s.send(proto.TStart, proto.Start{Mode: mode})
	return s
}

// session connects, waits for hello and returns it.
func (r *rig) session(mode proto.Mode) (*sup, proto.Hello) {
	r.t.Helper()
	s := r.connect(mode)
	env := s.recv()
	if env.Type != proto.THello {
		r.t.Fatalf("got %s %s, want hello", env.Type, env.Body)
	}
	var h proto.Hello
	json.Unmarshal(env.Body, &h)
	return s, h
}

func (s *sup) send(typ string, body any) string {
	s.r.t.Helper()
	s.n++
	id := "r" + strconv.Itoa(s.n)
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		s.r.t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(s.r.ctx, waitLong)
	defer cancel()
	if err := s.ch.Send(ctx, b); err != nil {
		s.r.t.Fatalf("send %s: %v", typ, err)
	}
	return id
}

func (s *sup) recv() proto.Envelope {
	s.r.t.Helper()
	env, err := s.tryRecv()
	if err != nil {
		s.r.t.Fatalf("recv: %v", err)
	}
	return env
}

func (s *sup) tryRecv() (proto.Envelope, error) {
	ctx, cancel := context.WithTimeout(s.r.ctx, waitLong)
	defer cancel()
	b, err := s.ch.Recv(ctx)
	if err != nil {
		return proto.Envelope{}, err
	}
	return proto.Decode(b)
}

// request sends typ and returns the reply.
func (s *sup) request(typ string, body any) proto.Envelope {
	s.r.t.Helper()
	id := s.send(typ, body)
	env := s.recv()
	if env.ID != id {
		s.r.t.Fatalf("reply %s %s has ID %q, want %q", env.Type, env.Body, env.ID, id)
	}
	return env
}

// wantError checks env is an error saying msg.
func wantError(t *testing.T, env proto.Envelope, msg string) {
	t.Helper()
	var e proto.Error
	json.Unmarshal(env.Body, &e)
	if env.Type != proto.TError || e.Message != msg {
		t.Fatalf("got %s %s, want error %q", env.Type, env.Body, msg)
	}
}

// end ends the session from the supporter and waits until the service has
// let the lock go.
func (s *sup) end() {
	s.r.t.Helper()
	s.send(proto.TEnd, proto.End{Reason: "done"})
	s.r.eventually("lock released", func() bool { return !s.r.lock.Held() })
}

// waitEnd reads until end and returns its reason.
func (s *sup) waitEnd() string {
	s.r.t.Helper()
	for {
		env := s.recv()
		if env.Type == proto.TEnd {
			var e proto.End
			json.Unmarshal(env.Body, &e)
			return e.Reason
		}
	}
}

// tpart is a session part on the other end of the link.
type tpart struct {
	r      *rig
	lc     *link.Conn
	msgs   chan proto.Envelope // everything the service sent, in order
	answer func(env proto.Envelope) (string, any)
	done   chan struct{} // ServePart returned
	mu     sync.Mutex
}

// part connects a session part in session id with hello kind; answer (nil:
// none) replies to the service's requests.
func (r *rig) part(id uint32, kind string, answer func(env proto.Envelope) (string, any)) *tpart {
	r.t.Helper()
	p := r.rawPart(id, answer)
	if err := p.lc.Notify(link.TPartHello, link.PartHello{Kind: kind}); err != nil {
		r.t.Fatal(err)
	}
	p.expect(link.TStatus)
	return p
}

func (r *rig) rawPart(id uint32, answer func(env proto.Envelope) (string, any)) *tpart {
	a, b := transport.Pipe()
	p := &tpart{r: r, msgs: make(chan proto.Envelope, 1024), answer: answer, done: make(chan struct{})}
	go func() {
		r.svc.ServePart(r.ctx, id, a)
		close(p.done)
	}()
	p.lc = link.NewConn(b, func(ctx context.Context, env proto.Envelope) (string, any) {
		p.msgs <- env
		p.mu.Lock()
		ans := p.answer
		p.mu.Unlock()
		if ans != nil && env.ID != "" {
			return ans(env)
		}
		return "", nil
	})
	go p.lc.Run(r.ctx)
	r.t.Cleanup(func() { p.lc.Close() })
	return p
}

func (p *tpart) setAnswer(f func(env proto.Envelope) (string, any)) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.answer = f
}

// next returns the next message from the service.
func (p *tpart) next() proto.Envelope {
	p.r.t.Helper()
	select {
	case env := <-p.msgs:
		return env
	case <-time.After(waitLong):
		p.r.t.Fatal("part: no message from the service")
	}
	return proto.Envelope{}
}

// expect skips messages until one of type typ and returns it.
func (p *tpart) expect(typ string) proto.Envelope {
	p.r.t.Helper()
	for {
		if env := p.next(); env.Type == typ {
			return env
		}
	}
}

// expectStatus skips messages until a status for which ok is true.
func (p *tpart) expectStatus(ok func(link.Status) bool) link.Status {
	p.r.t.Helper()
	for {
		env := p.expect(link.TStatus)
		var st link.Status
		json.Unmarshal(env.Body, &st)
		if ok(st) {
			return st
		}
	}
}

// none checks that no message of type typ comes within d (real time).
func (p *tpart) none(typ string, d time.Duration) {
	p.r.t.Helper()
	end := time.After(d)
	for {
		select {
		case env := <-p.msgs:
			if env.Type == typ {
				p.r.t.Fatalf("part got %s %s", env.Type, env.Body)
			}
		case <-end:
			return
		}
	}
}

// request sends a request to the service and returns the reply.
func (p *tpart) request(typ string, body any) (proto.Envelope, error) {
	ctx, cancel := context.WithTimeout(p.r.ctx, waitLong)
	defer cancel()
	return p.lc.Request(ctx, typ, body)
}

func yes(env proto.Envelope) (string, any) { return link.TAnswer, link.Answer{Yes: true} }
func no(env proto.Envelope) (string, any)  { return link.TAnswer, link.Answer{Yes: false} }
