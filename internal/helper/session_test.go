package helper

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/transport"
	"github.com/tomtomat0/newhelp/internal/version"
)

// pipeChan is a plaintext Chan over an in-memory MsgConn. Like a
// *secure.Channel, it refuses messages over secure.MaxPlaintext.
type pipeChan struct{ c transport.MsgConn }

func (p pipeChan) Send(ctx context.Context, b []byte) error {
	if len(b) > secure.MaxPlaintext {
		return secure.ErrTooLarge
	}
	return p.c.WriteMessage(ctx, b)
}

func (p pipeChan) Recv(ctx context.Context) ([]byte, error) { return p.c.ReadMessage(ctx) }

type execCall struct {
	script  string
	timeout time.Duration
}

// fakeExec records calls. If block is non-nil, Run waits for it (or ctx).
type fakeExec struct {
	mu        sync.Mutex
	calls     []execCall
	stdout    string
	err       error
	block     chan struct{}
	started   chan struct{} // receives once per call, if non-nil
	cancelled chan struct{} // closed when a blocked Run sees ctx done
	ignoreCtx bool          // a blocked Run waits for block only
}

func (f *fakeExec) Run(ctx context.Context, script string, timeout time.Duration) (ExecResult, error) {
	f.mu.Lock()
	f.calls = append(f.calls, execCall{script, timeout})
	f.mu.Unlock()
	if f.started != nil {
		f.started <- struct{}{}
	}
	if f.block != nil && f.ignoreCtx {
		<-f.block
	} else if f.block != nil {
		select {
		case <-f.block:
		case <-ctx.Done():
			close(f.cancelled)
			return ExecResult{}, ctx.Err()
		}
	}
	if f.err != nil {
		return ExecResult{}, f.err
	}
	return ExecResult{Stdout: f.stdout, Stderr: "warn", ExitCode: 3, Duration: 42 * time.Millisecond}, nil
}

func (f *fakeExec) Calls() []execCall {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]execCall(nil), f.calls...)
}

type fakeClassifier struct {
	mu     sync.Mutex
	ok     bool
	reason string
	err    error
	calls  int
}

func (f *fakeClassifier) ReadOnly(ctx context.Context, script string) (bool, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.calls++
	return f.ok, f.reason, f.err
}

func (f *fakeClassifier) Calls() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls
}

type activity struct {
	kind   ActivityKind
	detail string
}

type fakeUI struct {
	allow bool
	// If hold is set, AskAllow signals on asking, then waits for ctx to end
	// and sends what it returns on askDone.
	hold    bool
	asking  chan struct{}
	askDone chan bool

	mu           sync.Mutex
	askCalls     int // AskAllow calls
	askedBy      string
	askedMode    proto.Mode
	acts         []activity
	ended        []string
	screenOn     bool     // screen view is on
	screenChecks int      // ScreenViewOn calls
	screenAnswer bool     // AskScreenView switches it on
	screenAsks   []string // supporters AskScreenView was called with
	screenNotes  []string // the notes AskScreenView was called with
	// screenHold makes AskScreenView signal on screenAsking and wait for
	// its ctx to end.
	screenHold   bool
	screenAsking chan struct{}
	modes        []proto.Mode // ModeChanged calls
}

func (u *fakeUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	u.mu.Lock()
	u.askCalls++
	u.askedBy, u.askedMode = supporter, mode
	allow := u.allow
	u.mu.Unlock()
	if u.hold {
		u.asking <- struct{}{}
		<-ctx.Done()
		u.askDone <- false
		return false
	}
	return allow
}

func (u *fakeUI) ScreenViewOn() bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.screenChecks++
	return u.screenOn
}

func (u *fakeUI) ScreenChecks() int {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.screenChecks
}

func (u *fakeUI) AskCalls() int {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.askCalls
}

// AskScreenView records who asked. With screenHold it signals on
// screenAsking and waits for ctx to end; otherwise it switches screen view
// on if screenAnswer is set.
func (u *fakeUI) AskScreenView(ctx context.Context, supporter, note string) bool {
	u.mu.Lock()
	u.screenAsks = append(u.screenAsks, supporter)
	u.screenNotes = append(u.screenNotes, note)
	if u.screenAnswer {
		u.screenOn = true
	}
	on, hold, asking := u.screenOn, u.screenHold, u.screenAsking
	u.mu.Unlock()
	if hold {
		asking <- struct{}{}
		<-ctx.Done()
		return false
	}
	return on
}

func (u *fakeUI) setScreen(on, answer bool) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.screenOn, u.screenAnswer = on, answer
}

func (u *fakeUI) ScreenAsks() []string {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]string(nil), u.screenAsks...)
}

func (u *fakeUI) ScreenNotes() []string {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]string(nil), u.screenNotes...)
}

func (u *fakeUI) Activity(kind ActivityKind, detail string) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.acts = append(u.acts, activity{kind, detail})
}

func (u *fakeUI) Ended(reason string) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.ended = append(u.ended, reason)
}

func (u *fakeUI) ModeChanged(mode proto.Mode) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.modes = append(u.modes, mode)
}

func (u *fakeUI) Modes() []proto.Mode {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]proto.Mode(nil), u.modes...)
}

func (u *fakeUI) Acts() []activity {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]activity(nil), u.acts...)
}

func (u *fakeUI) EndedReasons() []string {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]string(nil), u.ended...)
}

// fakeClock is a manual clock: After channels fire when Advance passes their deadline.
type fakeClock struct {
	mu      sync.Mutex
	now     time.Time
	waiters []clockWaiter
}

type clockWaiter struct {
	at time.Time
	ch chan time.Time
}

func newFakeClock() *fakeClock {
	return &fakeClock{now: time.Date(2026, 11, 20, 9, 0, 0, 0, time.UTC)}
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) After(d time.Duration) <-chan time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	ch := make(chan time.Time, 1)
	at := c.now.Add(d)
	if d <= 0 {
		ch <- c.now
	} else {
		c.waiters = append(c.waiters, clockWaiter{at, ch})
	}
	return ch
}

func (c *fakeClock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
	kept := c.waiters[:0]
	for _, w := range c.waiters {
		if !w.at.After(c.now) {
			w.ch <- c.now
		} else {
			kept = append(kept, w)
		}
	}
	c.waiters = kept
}

// fakeCapture stands in for Deps.Capture. during, if set, runs inside
// each call, as if the helpee did something while the screen was read.
type fakeCapture struct {
	mu     sync.Mutex
	calls  int
	img    proto.Image
	err    error
	during func()
}

func (f *fakeCapture) Capture(ctx context.Context) (proto.Image, error) {
	f.mu.Lock()
	f.calls++
	during, img, err := f.during, f.img, f.err
	f.mu.Unlock()
	if during != nil {
		during()
	}
	return img, err
}

func (f *fakeCapture) Calls() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls
}

type harness struct {
	t      *testing.T
	peer   transport.MsgConn
	cancel context.CancelFunc
	// cancelCause cancels Serve's ctx with a cause, as the service does
	// with an EndReason.
	cancelCause context.CancelCauseFunc
	done        chan error
	ui          *fakeUI
	exec        *fakeExec
	cls         *fakeClassifier
	capt        *fakeCapture
	clock       *fakeClock
}

var testInfo = proto.Hello{Computer: "PC-OMA", User: "oma", OSVersion: "Windows 11", Lang: "de"}

// newHarness starts Serve with fakes; it does not send anything yet.
func newHarness(t *testing.T, allow bool) *harness {
	t.Helper()
	return newHarnessDeps(t, allow, nil)
}

// newHarnessDeps is newHarness with a chance to change the Deps Serve gets.
func newHarnessDeps(t *testing.T, allow bool, edit func(*Deps)) *harness {
	t.Helper()
	a, b := transport.Pipe()
	ctx, cancelCause := context.WithCancelCause(context.Background())
	cancel := func() { cancelCause(nil) }
	h := &harness{
		t: t, peer: b, cancel: cancel, cancelCause: cancelCause, done: make(chan error, 1),
		ui:    &fakeUI{allow: allow},
		exec:  &fakeExec{stdout: "fake output"},
		cls:   &fakeClassifier{ok: true},
		capt:  &fakeCapture{},
		clock: newFakeClock(),
	}
	t.Cleanup(func() {
		cancel()
		a.Close()
		b.Close()
		select {
		case <-h.done:
		case <-time.After(5 * time.Second):
			t.Error("Serve did not return")
		}
	})
	d := Deps{Exec: h.exec, Classify: h.cls, UI: h.ui, Info: testInfo, Capture: h.capt.Capture, Now: h.clock.Now, After: h.clock.After}
	if edit != nil {
		edit(&d)
	}
	go func() { h.done <- Serve(ctx, pipeChan{a}, "Tom", d) }()
	return h
}

// started returns a harness whose session is running in mode (hello received).
func started(t *testing.T, mode proto.Mode) *harness {
	t.Helper()
	return startedDeps(t, mode, nil)
}

// startedDeps is started with a chance to change the Deps Serve gets.
func startedDeps(t *testing.T, mode proto.Mode, edit func(*Deps)) *harness {
	t.Helper()
	h := newHarnessDeps(t, true, edit)
	h.send(proto.TStart, "", proto.Start{Mode: mode})
	env := h.recv()
	if env.Type != proto.THello {
		t.Fatalf("got %q, want hello", env.Type)
	}
	var hello proto.Hello
	mustBody(t, env, &hello)
	want := testInfo
	want.Mode = mode
	want.Version = version.Version
	if len(hello.Caps) == 0 {
		t.Fatalf("hello %+v lists no capabilities", hello)
	}
	want.Caps = hello.Caps // TestHelloVersionAndCaps checks them
	if !reflect.DeepEqual(hello, want) {
		t.Fatalf("hello = %+v, want %+v", hello, want)
	}
	return h
}

// helloCaps starts a session with Deps edited by edit and returns the
// capabilities its hello lists, and its version.
func helloCaps(t *testing.T, edit func(*Deps)) ([]string, string) {
	t.Helper()
	h := newHarnessDeps(t, true, edit)
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	var hello proto.Hello
	h.recvType(proto.THello, "", &hello)
	return hello.Caps, hello.Version
}

func TestHelloVersionAndCaps(t *testing.T) {
	saved := version.Version
	t.Cleanup(func() { version.Version = saved })
	version.Version = "1.4.0"
	legacy := []string{proto.CapCancel, proto.CapSetMode, proto.CapFiles, proto.CapScreenshot, proto.CapSystemInfo}

	caps, v := helloCaps(t, nil)
	if v != "1.4.0" {
		t.Fatalf("version = %q, want 1.4.0", v)
	}
	if !reflect.DeepEqual(caps, legacy) {
		t.Fatalf("caps without Pair = %q, want %q", caps, legacy)
	}

	// The one-time helper that can set up permanent access says so.
	fp := &fakePair{}
	caps, _ = helloCaps(t, func(d *Deps) { d.Pair = fp.Pair })
	if want := append(append([]string(nil), legacy...), proto.CapPermanentSetup); !reflect.DeepEqual(caps, want) {
		t.Fatalf("caps with Pair = %q, want %q", caps, want)
	}

	// A permanent session says it is one.
	caps, _ = helloCaps(t, func(d *Deps) { d.Info.Permanent = true })
	if want := append(append([]string(nil), legacy...), proto.CapPermanent); !reflect.DeepEqual(caps, want) {
		t.Fatalf("caps of a permanent session = %q, want %q", caps, want)
	}

	// Info's own version and caps are not what is sent.
	caps, v = helloCaps(t, func(d *Deps) { d.Info.Version, d.Info.Caps = "9.9.9", []string{"made_up"} })
	if v != "1.4.0" || !reflect.DeepEqual(caps, legacy) {
		t.Fatalf("hello with Info's own version and caps = %q %q", v, caps)
	}
}

func (h *harness) send(typ, id string, body any) {
	h.t.Helper()
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		h.t.Fatal(err)
	}
	h.sendRaw(b)
}

func (h *harness) sendRaw(b []byte) {
	h.t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if err := h.peer.WriteMessage(ctx, b); err != nil {
		h.t.Fatalf("send: %v", err)
	}
}

func (h *harness) recv() proto.Envelope {
	h.t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	b, err := h.peer.ReadMessage(ctx)
	if err != nil {
		h.t.Fatalf("recv: %v", err)
	}
	env, err := proto.Decode(b)
	if err != nil {
		h.t.Fatalf("decode %q: %v", b, err)
	}
	return env
}

// recvType receives one message and checks its type and ID.
func (h *harness) recvType(typ, id string, body any) {
	h.t.Helper()
	env := h.recv()
	if env.Type != typ || env.ID != id {
		h.t.Fatalf("got %s/%q body %s, want %s/%q", env.Type, env.ID, env.Body, typ, id)
	}
	if body != nil {
		mustBody(h.t, env, body)
	}
}

func (h *harness) wait() error {
	h.t.Helper()
	select {
	case err := <-h.done:
		h.done <- err // let Cleanup see it too
		return err
	case <-time.After(2 * time.Second):
		h.t.Fatal("Serve did not return")
		return nil
	}
}

func (h *harness) run(id, script string, timeoutSec int, approved string) {
	h.t.Helper()
	h.send(proto.TRun, id, proto.Run{Script: script, TimeoutSec: timeoutSec, ApprovedSHA256: approved})
}

func mustBody(t *testing.T, env proto.Envelope, v any) {
	t.Helper()
	if err := json.Unmarshal(env.Body, v); err != nil {
		t.Fatalf("body %s: %v", env.Body, err)
	}
}

func TestServeDenied(t *testing.T) {
	h := newHarness(t, false)
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.recvType(proto.TDenied, "", nil)
	if err := h.wait(); !errors.Is(err, ErrDenied) {
		t.Fatalf("Serve = %v, want ErrDenied", err)
	}
	if h.ui.askedBy != "Tom" || h.ui.askedMode != proto.ModeSupervised {
		t.Fatalf("AskAllow(%q, %q)", h.ui.askedBy, h.ui.askedMode)
	}
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called")
	}
}

func TestServeFirstMessageMustBeStart(t *testing.T) {
	h := newHarness(t, true)
	h.run("1", "Get-Date", 0, "")
	h.recvType(proto.TError, "1", nil)
	if err := h.wait(); err == nil {
		t.Fatal("Serve = nil, want error")
	}
	if h.ui.askedBy != "" || len(h.exec.Calls()) != 0 {
		t.Fatal("session went ahead without start")
	}
}

func TestServeSupervisedReadOnlyRuns(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.run("r1", "Get-Process\nGet-Service", 0, "")
	var res proto.Result
	h.recvType(proto.TResult, "r1", &res)
	want := proto.Result{Stdout: "fake output", Stderr: "warn", ExitCode: 3, DurationMs: 42}
	if res != want {
		t.Fatalf("result = %+v, want %+v", res, want)
	}
	if h.cls.Calls() != 1 {
		t.Fatalf("classifier calls = %d", h.cls.Calls())
	}
	calls := h.exec.Calls()
	if len(calls) != 1 || calls[0].script != "Get-Process\nGet-Service" || calls[0].timeout != DefaultTimeout {
		t.Fatalf("exec calls = %+v", calls)
	}
	acts := h.ui.Acts()
	if len(acts) != 2 || acts[0].kind != ActConnected || acts[1] != (activity{ActRanReadOnly, "Get-Process"}) {
		t.Fatalf("activity = %+v", acts)
	}
}

func TestServeSupervisedChangeNeedsApproval(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cls.mu.Lock()
	h.cls.ok, h.cls.reason = false, "Stop-Service changes the system"
	h.cls.mu.Unlock()
	h.run("c1", "Stop-Service Spooler", 0, "")
	var ar proto.ApprovalRequired
	h.recvType(proto.TApprovalRequired, "c1", &ar)
	if ar.Reason != "Stop-Service changes the system" {
		t.Fatalf("reason = %q", ar.Reason)
	}
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called for unapproved change")
	}
	acts := h.ui.Acts()
	if last := acts[len(acts)-1]; last != (activity{ActApprovalAsked, "Stop-Service Spooler"}) {
		t.Fatalf("activity = %+v", acts)
	}
}

func TestServeClassifierErrorNeedsApproval(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cls.mu.Lock()
	h.cls.ok, h.cls.err = true, errors.New("parser crashed")
	h.cls.mu.Unlock()
	h.run("c1", "Get-Date", 0, "")
	var ar proto.ApprovalRequired
	h.recvType(proto.TApprovalRequired, "c1", &ar)
	if ar.Reason == "" {
		t.Fatal("empty reason")
	}
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called after classifier error")
	}
}

func TestServeApprovedHashRuns(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cls.mu.Lock()
	h.cls.ok = false
	h.cls.mu.Unlock()
	script := "Restart-Service Spooler"
	h.run("a1", script, 0, proto.ScriptHash(script))
	h.recvType(proto.TResult, "a1", nil)
	if calls := h.exec.Calls(); len(calls) != 1 || calls[0].script != script {
		t.Fatalf("exec calls = %+v", calls)
	}
	acts := h.ui.Acts()
	if last := acts[len(acts)-1]; last != (activity{ActRanChange, script}) {
		t.Fatalf("activity = %+v", acts)
	}
}

func TestServeWrongHashNeedsApproval(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cls.mu.Lock()
	h.cls.ok = false
	h.cls.mu.Unlock()
	h.run("a1", "Remove-Item C:\\ -Recurse", 0, proto.ScriptHash("Restart-Service Spooler"))
	h.recvType(proto.TApprovalRequired, "a1", nil)
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called with mismatched approval")
	}
}

func TestServeAutoRunsWithoutClassifier(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.cls.mu.Lock()
	h.cls.ok = false
	h.cls.mu.Unlock()
	h.run("x1", "Restart-Service Spooler", 0, "")
	h.recvType(proto.TResult, "x1", nil)
	if h.cls.Calls() != 0 {
		t.Fatal("classifier called in auto mode")
	}
	if len(h.exec.Calls()) != 1 {
		t.Fatal("executor not called")
	}
}

func TestServeClampsTimeout(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.run("t1", "Get-Date", 99999, "")
	h.recvType(proto.TResult, "t1", nil)
	h.run("t2", "Get-Date", 5, "")
	h.recvType(proto.TResult, "t2", nil)
	calls := h.exec.Calls()
	if len(calls) != 2 || calls[0].timeout != time.Hour || calls[1].timeout != 5*time.Second {
		t.Fatalf("exec calls = %+v", calls)
	}
}

func TestServeExecutorErrorContinues(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.exec.mu.Lock()
	h.exec.err = errors.New("powershell not found")
	h.exec.mu.Unlock()
	var e proto.Error
	h.run("e1", "Get-Date", 0, "")
	h.recvType(proto.TError, "e1", &e)
	if !strings.Contains(e.Message, "powershell not found") {
		t.Fatalf("error = %q", e.Message)
	}
	h.exec.mu.Lock()
	h.exec.err = nil
	h.exec.mu.Unlock()
	h.run("e2", "Get-Date", 0, "")
	h.recvType(proto.TResult, "e2", nil)
}

func TestServeUnknownAndMalformedContinue(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.send("dance", "u1", nil)
	var e proto.Error
	h.recvType(proto.TError, "u1", &e)
	if e.Message != "unknown message type" {
		t.Fatalf("error = %q", e.Message)
	}
	h.sendRaw([]byte("{not json"))
	h.recvType(proto.TError, "", &e)
	if e.Message != "unknown message type" {
		t.Fatalf("error = %q", e.Message)
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}

func TestServeBusy(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.exec.block = make(chan struct{})
	h.exec.started = make(chan struct{}, 2)
	h.exec.cancelled = make(chan struct{})
	h.run("b1", "Start-Sleep 60", 0, "")
	<-h.exec.started
	h.run("b2", "Get-Date", 0, "")
	var e proto.Error
	h.recvType(proto.TError, "b2", &e)
	if e.Message != "busy" {
		t.Fatalf("error = %q", e.Message)
	}
	close(h.exec.block)
	h.recvType(proto.TResult, "b1", nil)
	if n := len(h.exec.Calls()); n != 1 {
		t.Fatalf("exec calls = %d", n)
	}
}

func TestServeEnd(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.send(proto.TEnd, "", proto.End{Reason: "done"})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	if ended := h.ui.EndedReasons(); len(ended) != 1 {
		t.Fatalf("Ended calls = %v", ended)
	}
}

func TestServeEndCancelsRunningCommand(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.exec.block = make(chan struct{})
	h.exec.started = make(chan struct{}, 1)
	h.exec.cancelled = make(chan struct{})
	h.run("b1", "Start-Sleep 60", 0, "")
	<-h.exec.started
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	select {
	case <-h.exec.cancelled:
	default:
		t.Fatal("running command was not cancelled before Serve returned")
	}
}

func TestServeContextCancel(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cancel()
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != "helper closed" {
		t.Fatalf("reason = %q", end.Reason)
	}
	h.wait()
	if ended := h.ui.EndedReasons(); len(ended) != 1 {
		t.Fatalf("Ended calls = %v", ended)
	}
}

func TestServeIdleTimeout(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.clock.Advance(IdleTimeout)
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != "idle" {
		t.Fatalf("reason = %q", end.Reason)
	}
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	if ended := h.ui.EndedReasons(); len(ended) != 1 || ended[0] != "idle" {
		t.Fatalf("Ended calls = %v", ended)
	}
}

func TestServeRunResetsIdle(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.clock.Advance(IdleTimeout - time.Minute)
	h.run("r1", "Get-Date", 0, "")
	h.recvType(proto.TResult, "r1", nil)
	h.clock.Advance(2 * time.Minute) // 31 min since start, 2 since the run
	h.run("r2", "Get-Date", 0, "")
	h.recvType(proto.TResult, "r2", nil) // still alive: no end arrived first
}

func TestServeMaxSession(t *testing.T) {
	h := started(t, proto.ModeAuto)
	// Stay active every 20 minutes until past the session limit.
	for i := 0; i < int(MaxSession/(20*time.Minute))-1; i++ {
		h.clock.Advance(20 * time.Minute)
		h.run("k", "Get-Date", 0, "")
		h.recvType(proto.TResult, "k", nil)
	}
	h.clock.Advance(20*time.Minute + time.Second)
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != "time limit" {
		t.Fatalf("reason = %q", end.Reason)
	}
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	if ended := h.ui.EndedReasons(); len(ended) != 1 || ended[0] != "time limit" {
		t.Fatalf("Ended calls = %v", ended)
	}
}

func TestFirstLine(t *testing.T) {
	long := strings.Repeat("ä", 70)
	for in, want := range map[string]string{
		"Get-Date":               "Get-Date",
		"\r\n  Get-Process\r\nx": "Get-Process",
		long + "\nmore":          strings.Repeat("ä", 60),
	} {
		if got := firstLine(in); got != want {
			t.Errorf("firstLine(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestServeInvalidRunBodyContinues(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.sendRaw([]byte(`{"type":"run","id":"m1","body":{"script":42}}`))
	var e proto.Error
	h.recvType(proto.TError, "m1", &e)
	if e.Message != "invalid run" {
		t.Fatalf("error = %q", e.Message)
	}
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called for invalid run")
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}

func TestServeInvalidModeRejected(t *testing.T) {
	h := newHarness(t, true)
	h.send(proto.TStart, "", proto.Start{Mode: "yolo"})
	var e proto.Error
	h.recvType(proto.TError, "", &e)
	if e.Message != "invalid mode" {
		t.Fatalf("error = %q", e.Message)
	}
	if err := h.wait(); err == nil {
		t.Fatal("Serve = nil, want error")
	}
	if h.ui.askedBy != "" {
		t.Fatal("helpee was asked to allow an invalid mode")
	}
}

// TestServeLargeOutputIsCutToFit sends output whose JSON encoding is far
// larger than the output itself (each '<' or NUL becomes a 6-byte escape):
// the result must be cut to fit the channel, and the session must go on.
func TestServeLargeOutputIsCutToFit(t *testing.T) {
	for name, out := range map[string]string{
		"angle brackets": strings.Repeat("<", 1<<20),
		"NUL bytes":      strings.Repeat("\x00", 1<<20),
		"umlauts":        strings.Repeat("\x01ä", 1<<19),
	} {
		t.Run(name, func(t *testing.T) {
			h := started(t, proto.ModeAuto)
			h.exec.mu.Lock()
			h.exec.stdout = out
			h.exec.mu.Unlock()
			h.run("big", "Get-Big", 0, "")
			env := h.recv()
			if env.Type != proto.TResult || env.ID != "big" {
				t.Fatalf("got %s/%q, want result/big", env.Type, env.ID)
			}
			var res proto.Result
			mustBody(t, env, &res)
			if !res.Truncated {
				t.Error("Truncated = false for a cut result")
			}
			if len(res.Stdout) == 0 || !strings.HasPrefix(out, res.Stdout) || !utf8.ValidString(res.Stdout) {
				t.Errorf("stdout (%d bytes) is not a non-empty, whole-character prefix of the output", len(res.Stdout))
			}
			if res.ExitCode != 3 || res.Stderr != "warn" {
				t.Errorf("result = exit %d, stderr %q", res.ExitCode, res.Stderr)
			}

			h.exec.mu.Lock()
			h.exec.stdout = "small"
			h.exec.mu.Unlock()
			h.run("next", "Get-Date", 0, "")
			var next proto.Result
			h.recvType(proto.TResult, "next", &next)
			if next.Stdout != "small" || next.Truncated {
				t.Fatalf("next result = %+v", next)
			}
			select {
			case err := <-h.done:
				t.Fatalf("Serve returned %v", err)
			default:
			}
		})
	}
}

// TestServeReplyTooLargeKeepsSession: a reply that cannot be sent even with
// no output (here because of a huge message ID) is answered with an error,
// without the ID if that is too large too, and the session goes on.
func TestServeReplyTooLargeKeepsSession(t *testing.T) {
	h := started(t, proto.ModeAuto)
	hugeID := strings.Repeat("i", secure.MaxPlaintext-40)
	h.run(hugeID, "Get-Date", 0, "")
	var e proto.Error
	h.recvType(proto.TError, "", &e)
	if e.Message != "result too large" {
		t.Fatalf("error = %q", e.Message)
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}

func TestFitResult(t *testing.T) {
	big := strings.Repeat("<", 1<<20)
	for _, tc := range []struct {
		name           string
		stdout, stderr string
	}{
		{"big stdout, small stderr", big, "warn"},
		{"small stdout, big stderr", "out", big},
		{"both big", big, big},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := fitResult("r1", proto.Result{Stdout: tc.stdout, Stderr: tc.stderr, ExitCode: 1})
			b, err := proto.Encode(proto.TResult, "r1", r)
			if err != nil {
				t.Fatal(err)
			}
			if len(b) > maxReply || len(b) < maxReply-64 {
				t.Errorf("encoded result is %d bytes, want just under %d", len(b), maxReply)
			}
			if !r.Truncated || r.ExitCode != 1 {
				t.Errorf("Truncated = %v, ExitCode = %d", r.Truncated, r.ExitCode)
			}
			if !strings.HasPrefix(tc.stdout, r.Stdout) || !strings.HasPrefix(tc.stderr, r.Stderr) {
				t.Error("output is not a prefix of the original")
			}
			for _, short := range []string{"warn", "out"} {
				if (tc.stdout == short && r.Stdout != short) || (tc.stderr == short && r.Stderr != short) {
					t.Errorf("short stream %q was cut", short)
				}
			}
			if tc.stdout == big && tc.stderr == big && (len(r.Stdout) < 300000 || len(r.Stderr) < 300000) {
				t.Errorf("streams not shared: %d and %d bytes", len(r.Stdout), len(r.Stderr))
			}
		})
	}
	small := proto.Result{Stdout: "ok", Stderr: "", ExitCode: 0}
	if got := fitResult("r1", small); got != small {
		t.Errorf("fitResult changed a small result: %+v", got)
	}
}

// TestServeSecondStartCannotChangeMode: the mode is fixed once the helpee
// allowed the session; a later start is an error and changes nothing.
func TestServeSecondStartCannotChangeMode(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.send(proto.TStart, "s2", proto.Start{Mode: proto.ModeAuto})
	var e proto.Error
	h.recvType(proto.TError, "s2", &e)
	if e.Message == "" {
		t.Fatal("empty error message")
	}
	h.cls.mu.Lock()
	h.cls.ok, h.cls.reason = false, "Restart-Service changes the system"
	h.cls.mu.Unlock()
	h.run("c1", "Restart-Service Spooler", 0, "")
	h.recvType(proto.TApprovalRequired, "c1", nil)
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor ran a change without approval after a second start")
	}
	h.ui.mu.Lock()
	asked := h.ui.askedMode
	h.ui.mu.Unlock()
	if asked != proto.ModeSupervised {
		t.Fatalf("helpee was asked about mode %q", asked)
	}
}

// holdAsk makes AskAllow wait until Serve cancels it.
func (h *harness) holdAsk() {
	h.ui.hold = true
	h.ui.asking = make(chan struct{}, 1)
	h.ui.askDone = make(chan bool, 1)
}

// waitAsking waits until the helpee is being asked to allow the session.
func (h *harness) waitAsking() {
	h.t.Helper()
	select {
	case <-h.ui.asking:
	case <-time.After(2 * time.Second):
		h.t.Fatal("helpee was not asked to allow")
	}
}

// askCancelled checks that AskAllow has returned false: Serve must not leave
// the question open when it returns.
func (h *harness) askCancelled() {
	h.t.Helper()
	select {
	case allow := <-h.ui.askDone:
		if allow {
			h.t.Fatal("AskAllow = true")
		}
	default:
		h.t.Fatal("AskAllow still open after Serve returned")
	}
}

// noMessage checks that the helper sends nothing for a short while.
func (h *harness) noMessage() {
	h.t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer cancel()
	if b, err := h.peer.ReadMessage(ctx); err == nil {
		h.t.Fatalf("helper sent %s", b)
	}
}

func TestServeAllowCancelledBySupporterEnd(t *testing.T) {
	h := newHarness(t, true)
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.waitAsking()
	h.send(proto.TEnd, "", proto.End{Reason: "gave up"})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v, want nil", err)
	}
	h.askCancelled()
	h.noMessage() // no denied: the helpee did not refuse
}

func TestServeAllowCancelledByClose(t *testing.T) {
	h := newHarness(t, true)
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.waitAsking()
	h.cancel()
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != "helper closed" {
		t.Fatalf("reason = %q", end.Reason)
	}
	if err := h.wait(); !errors.Is(err, context.Canceled) {
		t.Fatalf("Serve = %v, want context.Canceled", err)
	}
	h.askCancelled()
}

func TestServeAllowCancelledByChannelFailure(t *testing.T) {
	h := newHarness(t, true)
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.waitAsking()
	h.peer.Close()
	if err := h.wait(); err == nil {
		t.Fatal("Serve = nil, want an error")
	}
	h.askCancelled()
}

// TestServeRequestBeforeAllow: requests while the helpee is still being
// asked are refused, and the question stays open.
func TestServeRequestBeforeAllow(t *testing.T) {
	h := newHarness(t, true)
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeAuto})
	h.waitAsking()
	h.run("r1", "Get-Date", 0, "")
	var e proto.Error
	h.recvType(proto.TError, "r1", &e)
	if e.Message != "not allowed yet" {
		t.Fatalf("error = %q", e.Message)
	}
	h.send(proto.TReadFile, "f1", proto.ReadFile{Path: `C:\a.txt`})
	h.recvType(proto.TError, "f1", &e)
	if e.Message != "not allowed yet" {
		t.Fatalf("error = %q", e.Message)
	}
	select {
	case <-h.ui.askDone:
		t.Fatal("question closed by a request")
	case <-h.done:
		t.Fatal("Serve returned")
	default:
	}
	if len(h.exec.Calls()) != 0 {
		t.Fatal("executor called before the helpee allowed")
	}
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
}

func lastAct(t *testing.T, h *harness) activity {
	t.Helper()
	acts := h.ui.Acts()
	if len(acts) == 0 {
		t.Fatal("no activity")
	}
	return acts[len(acts)-1]
}

func TestRunNoteShownInActivity(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.send(proto.TRun, "n1", proto.Run{Script: "Get-PnpDevice -Class Media\nmore", Note: "Checking sound devices"})
	h.recvType(proto.TResult, "n1", nil)
	if got := lastAct(t, h); got != (activity{ActRanChange, "Checking sound devices"}) {
		t.Fatalf("activity = %+v", got)
	}
	h.send(proto.TRun, "n2", proto.Run{Script: "Get-PnpDevice -Class Media\nmore"})
	h.recvType(proto.TResult, "n2", nil)
	if got := lastAct(t, h); got != (activity{ActRanChange, "Get-PnpDevice -Class Media"}) {
		t.Fatalf("activity = %+v", got)
	}
	// Blank after sanitising: the script line is shown.
	h.send(proto.TRun, "n3", proto.Run{Script: "Get-Date", Note: " \x1b\u202e "})
	h.recvType(proto.TResult, "n3", nil)
	if got := lastAct(t, h); got != (activity{ActRanChange, "Get-Date"}) {
		t.Fatalf("activity = %+v", got)
	}
}

func TestRunNoteShownForApproval(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.cls.mu.Lock()
	h.cls.ok = false
	h.cls.mu.Unlock()
	h.send(proto.TRun, "a1", proto.Run{Script: "Restart-Service Audiosrv", Note: "Restarting the sound service"})
	h.recvType(proto.TApprovalRequired, "a1", nil)
	if got := lastAct(t, h); got != (activity{ActApprovalAsked, "Restarting the sound service"}) {
		t.Fatalf("activity = %+v", got)
	}
}

func TestNoteSanitised(t *testing.T) {
	h := started(t, proto.ModeAuto)
	note := "a\x1b[2Jb\u202e" + strings.Repeat("x", 10000)
	h.send(proto.TRun, "s1", proto.Run{Script: "Get-Date", Note: note})
	h.recvType(proto.TResult, "s1", nil)
	got := lastAct(t, h).detail
	if want := "a[2Jb" + strings.Repeat("x", 75); got != want {
		t.Fatalf("detail = %q, want %q", got, want)
	}
}

// newRequests has one valid request of each type added in M2.
var newRequests = []struct {
	typ  string
	body any
}{
	{proto.TReadFile, proto.ReadFile{Path: `C:\a.txt`}},
	{proto.TListDir, proto.ListDir{Path: `C:\`}},
	{proto.TWriteFile, proto.WriteFile{Path: `C:\a.txt`, Data: []byte("hi")}},
	{proto.TScreenshot, proto.Screenshot{}},
	{proto.TSystemInfo, proto.SystemInfo{}},
	{proto.TAskScreenView, proto.AskScreenView{}},
}

func TestDispatchBusy(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.exec.block = make(chan struct{})
	h.exec.started = make(chan struct{}, 1)
	h.exec.cancelled = make(chan struct{})
	h.run("b1", "Start-Sleep 60", 0, "")
	<-h.exec.started
	for _, req := range newRequests {
		h.send(req.typ, "x-"+req.typ, req.body)
		var e proto.Error
		h.recvType(proto.TError, "x-"+req.typ, &e)
		if e.Message != "busy" {
			t.Fatalf("%s: error = %q, want busy", req.typ, e.Message)
		}
	}
	close(h.exec.block)
	h.recvType(proto.TResult, "b1", nil)
}

// TestNewRequestsDispatched: a malformed body gets "invalid <type>" with
// its ID, and the session carries on. The tools have their own tests.
func TestNewRequestsDispatched(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.sendRaw([]byte(`{"type":"read_file","id":"bad","body":{"path":42}}`))
	var e proto.Error
	h.recvType(proto.TError, "bad", &e)
	if e.Message != "invalid read_file" {
		t.Fatalf("error = %q", e.Message)
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}

// TestRequestWithoutBody: a request with no body is read as {}, so a
// note-only request needs none; the handler still checks what it needs.
func TestRequestWithoutBody(t *testing.T) {
	h := started(t, proto.ModeAuto)
	var e proto.Error
	h.sendRaw([]byte(`{"type":"screenshot","id":"s1"}`))
	h.recvType(proto.TError, "s1", &e)
	if e.Message != proto.ErrScreenViewOff {
		t.Fatalf("screenshot: error = %q, want %q", e.Message, proto.ErrScreenViewOff)
	}
	h.sendRaw([]byte(`{"type":"list_dir","id":"l1"}`))
	h.recvType(proto.TError, "l1", &e)
	if !strings.Contains(e.Message, "full local path") {
		t.Fatalf("list_dir: error = %q, want the path error", e.Message)
	}
	h.sendRaw([]byte(`{"type":"read_file","id":"r1","body":null}`))
	h.recvType(proto.TError, "r1", &e)
	if !strings.Contains(e.Message, "full local path") {
		t.Fatalf("read_file: error = %q, want the path error", e.Message)
	}
}

// gatedChan is a pipeChan whose next Send can be held until the test
// releases it.
type gatedChan struct {
	pipeChan
	mu      sync.Mutex
	entered chan struct{} // signalled when a held Send starts
	release chan struct{} // the held Send goes on when this is closed
}

// holdNextSend makes the next Send wait until release is closed.
func (g *gatedChan) holdNextSend() (entered <-chan struct{}, release chan struct{}) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.entered, g.release = make(chan struct{}, 1), make(chan struct{})
	return g.entered, g.release
}

func (g *gatedChan) Send(ctx context.Context, b []byte) error {
	g.mu.Lock()
	entered, release := g.entered, g.release
	g.entered, g.release = nil, nil
	g.mu.Unlock()
	if release != nil {
		entered <- struct{}{}
		<-release
	}
	return g.pipeChan.Send(ctx, b)
}

// TestServeCloseWhileAskingIsNotDenied: when Serve's ctx ends, AskAllow
// returns false at about the same moment. Serve is held in a send while both
// happen, so both are ready when it looks again; it must report the close
// (end{helper closed}, ctx.Err()), not a refusal. Run with -count=50.
func TestServeCloseWhileAskingIsNotDenied(t *testing.T) {
	a, b := transport.Pipe()
	defer a.Close()
	defer b.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	ui := &fakeUI{hold: true, asking: make(chan struct{}, 1), askDone: make(chan bool, 1)}
	ch := &gatedChan{pipeChan: pipeChan{a}}
	d := Deps{Exec: &fakeExec{}, Classify: &fakeClassifier{ok: true}, UI: ui, Info: testInfo}
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, ch, "Tom", d) }()
	h := &harness{t: t, peer: b}

	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	<-ui.asking
	entered, release := ch.holdNextSend()
	h.run("r1", "Get-Date", 0, "") // answered "not allowed yet": held
	<-entered
	cancel()
	<-ui.askDone
	time.Sleep(20 * time.Millisecond) // let AskAllow's answer reach askAllow
	close(release)

	var e proto.Error
	h.recvType(proto.TError, "r1", &e)
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != "helper closed" {
		t.Fatalf("reason = %q", end.Reason)
	}
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("Serve = %v, want context.Canceled", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Serve did not return")
	}
	h.noMessage()
}

// hasAct reports whether the helpee's activity list has an entry of kind.
func hasAct(h *harness, kind ActivityKind) bool {
	for _, a := range h.ui.Acts() {
		if a.kind == kind {
			return true
		}
	}
	return false
}

var testImage = proto.Image{MIME: "image/jpeg", Data: []byte{0xff, 0xd8, 1, 2}, Width: 2, Height: 1}

// TestScreenshot: with screen view on, a screenshot needs no approval in
// either mode; the picture is sent and the note logged.
func TestScreenshot(t *testing.T) {
	for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
		h := started(t, mode)
		h.ui.setScreen(true, false)
		h.capt.img = testImage
		h.send(proto.TScreenshot, "s1", proto.Screenshot{Note: "Looking at the error"})
		var im proto.Image
		h.recvType(proto.TImage, "s1", &im)
		if im.MIME != testImage.MIME || string(im.Data) != string(testImage.Data) || im.Width != 2 || im.Height != 1 {
			t.Fatalf("%s: image = %+v", mode, im)
		}
		if got := lastAct(t, h); got != (activity{ActScreenshot, "Looking at the error"}) {
			t.Fatalf("%s: activity = %+v", mode, got)
		}
		h.send(proto.TScreenshot, "s2", proto.Screenshot{})
		h.recvType(proto.TImage, "s2", nil)
		if got := lastAct(t, h); got != (activity{ActScreenshot, ""}) {
			t.Fatalf("%s: activity = %+v", mode, got)
		}
		if h.cls.Calls() != 0 || h.capt.Calls() != 2 {
			t.Fatalf("%s: classifier calls %d, capture calls %d", mode, h.cls.Calls(), h.capt.Calls())
		}
	}
}

func TestScreenshotOff(t *testing.T) {
	for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
		h := started(t, mode)
		h.capt.img = testImage
		h.send(proto.TScreenshot, "s1", proto.Screenshot{Note: "peek"})
		var e proto.Error
		h.recvType(proto.TError, "s1", &e)
		if e.Message != proto.ErrScreenViewOff {
			t.Fatalf("%s: error = %q", mode, e.Message)
		}
		if h.capt.Calls() != 0 {
			t.Fatalf("%s: Capture called while screen view is off", mode)
		}
		if hasAct(h, ActScreenshot) {
			t.Fatalf("%s: screenshot logged without a picture", mode)
		}
	}
}

// TestScreenshotOffAfterToggle: the helpee switches screen view off while
// the screen is being read; the picture is dropped.
func TestScreenshotOffAfterToggle(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.ui.setScreen(true, false)
	h.capt.img = testImage
	h.capt.during = func() { h.ui.setScreen(false, false) }
	h.send(proto.TScreenshot, "s1", proto.Screenshot{})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != proto.ErrScreenViewOff {
		t.Fatalf("error = %q", e.Message)
	}
	if h.capt.Calls() != 1 || hasAct(h, ActScreenshot) {
		t.Fatalf("capture calls %d, acts %+v", h.capt.Calls(), h.ui.Acts())
	}
}

func TestScreenshotCaptureError(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.ui.setScreen(true, false)
	h.capt.err = errors.New("the desktop could not be read")
	h.send(proto.TScreenshot, "s1", proto.Screenshot{})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != "screen could not be captured: the desktop could not be read" {
		t.Fatalf("error = %q", e.Message)
	}
	if hasAct(h, ActScreenshot) {
		t.Fatal("screenshot logged without a picture")
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}

func TestScreenshotNoCapture(t *testing.T) {
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Capture = nil })
	h.ui.setScreen(true, false)
	h.send(proto.TScreenshot, "s1", proto.Screenshot{})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != "screen capture is not available" {
		t.Fatalf("error = %q", e.Message)
	}
}

func TestAskScreenView(t *testing.T) {
	h := started(t, proto.ModeSupervised)

	// Refused: off, and the question is logged.
	h.send(proto.TAskScreenView, "a1", proto.AskScreenView{Note: "To see the error"})
	var sv proto.ScreenView
	h.recvType(proto.TScreenView, "a1", &sv)
	if sv.On {
		t.Fatal("on after the helpee said no")
	}
	if got := lastAct(t, h); got != (activity{ActScreenViewAsked, "To see the error"}) {
		t.Fatalf("activity = %+v", got)
	}

	// Allowed.
	h.ui.setScreen(false, true)
	h.send(proto.TAskScreenView, "a2", proto.AskScreenView{})
	h.recvType(proto.TScreenView, "a2", &sv)
	if !sv.On {
		t.Fatal("off after the helpee allowed")
	}
	if got := lastAct(t, h); got != (activity{ActScreenViewAsked, ""}) {
		t.Fatalf("activity = %+v", got)
	}
	if asks := h.ui.ScreenAsks(); len(asks) != 2 || asks[0] != "Tom" || asks[1] != "Tom" {
		t.Fatalf("asked with %q", asks)
	}
	// The helpee's prompt gets the note, made printable and cut like the
	// activity line's.
	if notes := h.ui.ScreenNotes(); len(notes) != 2 || notes[0] != "To see the error" || notes[1] != "" {
		t.Fatalf("asked with notes %q", notes)
	}

	// Already on: answered without asking or logging.
	acts := len(h.ui.Acts())
	h.send(proto.TAskScreenView, "a3", proto.AskScreenView{Note: "again"})
	h.recvType(proto.TScreenView, "a3", &sv)
	if !sv.On || len(h.ui.ScreenAsks()) != 2 || len(h.ui.Acts()) != acts {
		t.Fatalf("on %v, asks %q, acts %+v", sv.On, h.ui.ScreenAsks(), h.ui.Acts())
	}
	if h.cls.Calls() != 0 {
		t.Fatal("ask_screen_view went through the script classifier")
	}

	// Screenshots now work.
	h.capt.img = testImage
	h.send(proto.TScreenshot, "s1", proto.Screenshot{})
	h.recvType(proto.TImage, "s1", nil)
}

// TestAskScreenViewNoteIsPrintable: the note reaches the prompt made
// printable and cut to 80 characters.
func TestAskScreenViewNoteIsPrintable(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.send(proto.TAskScreenView, "a1", proto.AskScreenView{Note: "\x1b[2JBitte\u202e " + strings.Repeat("x", 100)})
	h.recvType(proto.TScreenView, "a1", nil)
	notes := h.ui.ScreenNotes()
	if len(notes) != 1 || strings.ContainsAny(notes[0], "\x1b\u202e") || utf8.RuneCountInString(notes[0]) != 80 {
		t.Fatalf("note %q", notes)
	}
}

// TestAskScreenViewTimesOut: an unanswered screen view question closes after
// AskScreenViewTimeout and is answered off, so the session is free for the
// next request.
func TestAskScreenViewTimesOut(t *testing.T) {
	h := started(t, proto.ModeSupervised)
	h.ui.mu.Lock()
	h.ui.screenHold, h.ui.screenAsking = true, make(chan struct{}, 1)
	h.ui.mu.Unlock()
	h.send(proto.TAskScreenView, "a1", proto.AskScreenView{})
	select {
	case <-h.ui.screenAsking:
	case <-time.After(2 * time.Second):
		t.Fatal("the helpee was not asked")
	}
	h.clock.Advance(AskScreenViewTimeout - time.Second)
	h.run("r1", "Get-Date", 0, "")
	h.recvType(proto.TError, "r1", nil) // busy: still asking
	h.clock.Advance(time.Second)
	var sv proto.ScreenView
	h.recvType(proto.TScreenView, "a1", &sv)
	if sv.On {
		t.Fatal("screen view on after the question timed out")
	}
	h.ui.mu.Lock()
	h.ui.screenHold = false
	h.ui.mu.Unlock()
	h.run("r2", "Get-Date", 0, "")
	h.recvType(proto.TResult, "r2", nil)
}

// TestAskScreenViewClosedByEnd: when the supporter ends the session while
// the helpee is being asked, the question is closed and Serve returns.
func TestAskScreenViewClosedByEnd(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.ui.mu.Lock()
	h.ui.screenHold, h.ui.screenAsking = true, make(chan struct{}, 1)
	h.ui.mu.Unlock()
	h.send(proto.TAskScreenView, "a1", proto.AskScreenView{})
	select {
	case <-h.ui.screenAsking:
	case <-time.After(2 * time.Second):
		t.Fatal("the helpee was not asked")
	}
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
}

// TestSystemInfoNoClassifier: system_info runs without the classifier in
// every mode and is logged; failures become errors and are not logged.
func TestSystemInfoNoClassifier(t *testing.T) {
	for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
		h := startedDeps(t, mode, func(d *Deps) {
			d.SystemInfo = func(ctx context.Context) (json.RawMessage, error) {
				return json.RawMessage(`{"os":{"build":"26100"}}`), nil
			}
		})
		h.cls.ok = false
		h.send(proto.TSystemInfo, "s1", proto.SystemInfo{Note: "Checking the PC"})
		var got proto.SysInfo
		h.recvType(proto.TSysInfo, "s1", &got)
		if string(got.Info) != `{"os":{"build":"26100"}}` {
			t.Fatalf("%s: info = %s", mode, got.Info)
		}
		if h.cls.Calls() != 0 {
			t.Fatalf("%s: classifier called", mode)
		}
		if a := lastAct(t, h); a != (activity{ActSystemInfo, "Checking the PC"}) {
			t.Fatalf("%s: activity = %+v", mode, a)
		}
	}
}

func TestSystemInfoErrors(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.send(proto.TSystemInfo, "s1", proto.SystemInfo{})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != "system information is not available" {
		t.Fatalf("error = %q", e.Message)
	}
	h = startedDeps(t, proto.ModeAuto, func(d *Deps) {
		d.SystemInfo = func(ctx context.Context) (json.RawMessage, error) { return nil, errors.New("boom") }
	})
	h.send(proto.TSystemInfo, "s2", proto.SystemInfo{})
	h.recvType(proto.TError, "s2", &e)
	if e.Message != "could not read system information: boom" {
		t.Fatalf("error = %q", e.Message)
	}
}

// blockExec makes the harness's executor wait until it is released or its
// ctx ends.
func (h *harness) blockExec() {
	h.exec.block = make(chan struct{})
	h.exec.started = make(chan struct{}, 1)
	h.exec.cancelled = make(chan struct{})
}

func (h *harness) waitStarted() {
	h.t.Helper()
	select {
	case <-h.exec.started:
	case <-time.After(2 * time.Second):
		h.t.Fatal("the command did not start")
	}
}

// TestCancelStopsRunningCommand: cancel with the running request's ID stops
// it; the request is answered "stopped by the supporter", the helpee sees
// it in the activity list, and the next request runs as usual.
func TestCancelStopsRunningCommand(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.blockExec()
	h.run("r1", "Start-Sleep 600", 0, "")
	h.waitStarted()
	h.send(proto.TCancel, "r1", nil)
	var e proto.Error
	h.recvType(proto.TError, "r1", &e)
	if e.Message != proto.ErrStopped {
		t.Fatalf("error %q, want %q", e.Message, proto.ErrStopped)
	}
	select {
	case <-h.exec.cancelled:
	default:
		t.Fatal("the command's ctx was not cancelled")
	}
	acts := h.ui.Acts()
	if last := acts[len(acts)-1]; last.kind != ActStopped {
		t.Fatalf("activity = %+v, want ActStopped last", acts)
	}
	if line, ok := activityText("de", proto.ModeAuto, ActStopped, ""); !ok || line != "Vom Helfer gestoppt" {
		t.Fatalf("German activity line %q, %v", line, ok)
	}
	if line, _ := activityText("en", proto.ModeAuto, ActStopped, ""); line != "Stopped by the supporter" {
		t.Fatalf("English activity line %q", line)
	}

	h.exec.block = nil
	h.run("r2", "Get-Date", 0, "")
	var res proto.Result
	h.recvType(proto.TResult, "r2", &res)
	if res.Stdout != "fake output" {
		t.Fatalf("next run = %+v", res)
	}
}

// TestCancelOtherIDIgnored: a cancel for any ID but the running request's,
// or while nothing runs, is ignored and gets no reply.
func TestCancelOtherIDIgnored(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.send(proto.TCancel, "r0", nil) // nothing runs
	h.blockExec()
	h.run("r1", "Start-Sleep 600", 0, "")
	h.waitStarted()
	h.send(proto.TCancel, "r9", nil)
	h.send(proto.TCancel, "", nil)
	// The next message's answer comes first: the cancels got none, and r1
	// still runs.
	h.run("r2", "Get-Date", 0, "")
	var e proto.Error
	h.recvType(proto.TError, "r2", &e)
	if e.Message != "busy" {
		t.Fatalf("r2 error %q, want busy", e.Message)
	}
	close(h.exec.block)
	h.recvType(proto.TResult, "r1", nil)
	select {
	case <-h.exec.cancelled:
		t.Fatal("a cancel for another ID stopped the command")
	default:
	}
	for _, a := range h.ui.Acts() {
		if a.kind == ActStopped {
			t.Fatalf("activity %+v logs a stop", h.ui.Acts())
		}
	}
}

// TestSetModeSupervised: set_mode supervised in an Auto session is answered
// at once, even while a command runs (which keeps its mode); every later
// change needs approval, and the helpee is told.
func TestSetModeSupervised(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.cls.mu.Lock()
	h.cls.ok, h.cls.reason = false, "Stop-Service changes the system"
	h.cls.mu.Unlock()

	h.blockExec()
	h.run("r1", "Restart-Service Spooler", 0, "")
	h.waitStarted()
	h.send(proto.TSetMode, "m1", proto.SetMode{Mode: proto.ModeSupervised})
	var ms proto.ModeSet
	h.recvType(proto.TModeSet, "m1", &ms)
	if ms.Mode != proto.ModeSupervised {
		t.Fatalf("mode_set %+v", ms)
	}
	close(h.exec.block)
	h.recvType(proto.TResult, "r1", nil) // started in Auto: not affected
	if n := h.cls.Calls(); n != 0 {
		t.Fatalf("classifier called %d times for the Auto run", n)
	}
	if got := h.ui.Modes(); len(got) != 1 || got[0] != proto.ModeSupervised {
		t.Fatalf("ModeChanged calls %v", got)
	}
	var found bool
	for _, a := range h.ui.Acts() {
		found = found || a.kind == ActModeSupervised
	}
	if !found {
		t.Fatalf("activity %+v has no ActModeSupervised", h.ui.Acts())
	}
	if line, _ := activityText("de", proto.ModeSupervised, ActModeSupervised, ""); line != "Änderungen brauchen jetzt die Freigabe des Helfers" {
		t.Fatalf("German activity line %q", line)
	}
	if line, _ := activityText("en", proto.ModeSupervised, ActModeSupervised, ""); line != "Changes now need the supporter's approval" {
		t.Fatalf("English activity line %q", line)
	}

	h.exec.block = nil
	h.run("c1", "Stop-Service Spooler", 0, "")
	var ar proto.ApprovalRequired
	h.recvType(proto.TApprovalRequired, "c1", &ar)
	if ar.Reason != "Stop-Service changes the system" {
		t.Fatalf("reason %q", ar.Reason)
	}
	h.send(proto.TWriteFile, "w1", proto.WriteFile{Path: `C:\Users\Public\x.txt`, Data: []byte("x")})
	h.recvType(proto.TApprovalRequired, "w1", nil)
	if n := len(h.exec.Calls()); n != 1 {
		t.Fatalf("executor called %d times", n)
	}

	// Asking again changes nothing and tells the helpee nothing new.
	h.send(proto.TSetMode, "m2", proto.SetMode{Mode: proto.ModeSupervised})
	h.recvType(proto.TModeSet, "m2", nil)
	if got := h.ui.Modes(); len(got) != 1 {
		t.Fatalf("ModeChanged calls %v after a second set_mode", got)
	}
}

// TestSetModeAutoRejected: only supervised can be set, so a session never
// becomes Auto after the helpee allowed it.
func TestSetModeAutoRejected(t *testing.T) {
	for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
		h := started(t, mode)
		h.cls.mu.Lock()
		h.cls.ok = false
		h.cls.mu.Unlock()
		for i, body := range []any{proto.SetMode{Mode: proto.ModeAuto}, proto.SetMode{}, map[string]any{"mode": 7}} {
			id := fmt.Sprintf("m%d", i)
			h.send(proto.TSetMode, id, body)
			var e proto.Error
			h.recvType(proto.TError, id, &e)
			want := proto.ErrOnlySupervised
			if i == 2 {
				want = "invalid set_mode"
			}
			if e.Message != want {
				t.Fatalf("%s session, set_mode %v: error %q, want %q", mode, body, e.Message, want)
			}
		}
		if got := h.ui.Modes(); len(got) != 0 {
			t.Fatalf("%s session: ModeChanged %v", mode, got)
		}
		// The mode is as before.
		h.run("c1", "Stop-Service Spooler", 0, "")
		want := proto.TApprovalRequired
		if mode == proto.ModeAuto {
			want = proto.TResult
		}
		h.recvType(want, "c1", nil)
	}
}

// --- Permanent access (M3a) ---

var testSupporterKey = []byte("0123456789abcdef0123456789abcdef") // 32 bytes

// fakePair stands in for Deps.Pair. With hold set, it signals on started and
// waits for its ctx to end, then returns holdRes and holdErr.
type fakePair struct {
	mu        sync.Mutex
	calls     int
	supporter string
	req       proto.PairRequest
	res       proto.PairResult
	err       error

	hold    bool
	started chan struct{}
	ctxDone chan struct{} // closed when a held Pair saw its ctx end
	holdRes proto.PairResult
	holdErr error
}

func (f *fakePair) Pair(ctx context.Context, supporter string, r proto.PairRequest) (proto.PairResult, error) {
	f.mu.Lock()
	f.calls++
	f.supporter, f.req = supporter, r
	res, err, hold := f.res, f.err, f.hold
	f.mu.Unlock()
	if hold {
		f.started <- struct{}{}
		<-ctx.Done()
		close(f.ctxDone)
		return f.holdRes, f.holdErr
	}
	return res, err
}

func (f *fakePair) Calls() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls
}

// fakePresence stands in for Deps.Presence.
type fakePresence struct {
	mu sync.Mutex
	p  Presence
}

func (f *fakePresence) Presence() Presence {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.p
}

func (f *fakePresence) set(p Presence) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.p = p
}

func TestPairRequestAllowed(t *testing.T) {
	for _, mode := range []proto.Mode{proto.ModeSupervised, proto.ModeAuto} {
		devKey := []byte("fedcba9876543210fedcba9876543210")
		fp := &fakePair{res: proto.PairResult{Allowed: true, DeviceID: "dev-1", DeviceKey: devKey, ScreenAway: true}}
		var logMu sync.Mutex
		var logged []string
		h := startedDeps(t, mode, func(d *Deps) {
			d.Pair = fp.Pair
			d.Log = func(line string) {
				logMu.Lock()
				defer logMu.Unlock()
				logged = append(logged, line)
			}
		})
		req := proto.PairRequest{PCName: "Müller office", SupporterKey: testSupporterKey}
		h.send(proto.TPairRequest, "p1", req)
		var res proto.PairResult
		h.recvType(proto.TPairResult, "p1", &res)
		if !res.Allowed || res.DeviceID != "dev-1" || string(res.DeviceKey) != string(devKey) || !res.ScreenAway {
			t.Fatalf("%s: pair_result = %+v", mode, res)
		}
		fp.mu.Lock()
		if fp.supporter != "Tom" || fp.req.PCName != req.PCName || string(fp.req.SupporterKey) != string(req.SupporterKey) {
			t.Fatalf("%s: Pair(%q, %+v)", mode, fp.supporter, fp.req)
		}
		fp.mu.Unlock()
		if got := lastAct(t, h); got != (activity{ActPermanentOn, "Tom"}) {
			t.Fatalf("%s: activity = %+v", mode, got)
		}
		if h.cls.Calls() != 0 || len(h.exec.Calls()) != 0 {
			t.Fatalf("%s: pairing was classified or ran something", mode)
		}
		logMu.Lock()
		if last := logged[len(logged)-1]; last != "Dauerhafter Zugang für Tom eingerichtet" {
			t.Fatalf("%s: log line %q", mode, last)
		}
		logMu.Unlock()

		// The note is shown printable and cut, after the supporter's name.
		h.send(proto.TPairRequest, "p2", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey, Note: " For\x1b[2J updates‮ "})
		h.recvType(proto.TPairResult, "p2", nil)
		if got := lastAct(t, h); got != (activity{ActPermanentOn, "Tom\nFor[2J updates"}) {
			t.Fatalf("%s: activity with note = %+v", mode, got)
		}
		long := strings.Repeat("x", 100)
		h.send(proto.TPairRequest, "p3", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey, Note: long})
		h.recvType(proto.TPairResult, "p3", nil)
		if got := lastAct(t, h); got != (activity{ActPermanentOn, "Tom\n" + long[:maxNote]}) {
			t.Fatalf("%s: activity with long note = %+v", mode, got)
		}
	}
}

func TestPairRequestDenied(t *testing.T) {
	fp := &fakePair{res: proto.PairResult{Allowed: false}}
	h := startedDeps(t, proto.ModeSupervised, func(d *Deps) { d.Pair = fp.Pair })
	h.send(proto.TPairRequest, "p1", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey})
	var res proto.PairResult
	h.recvType(proto.TPairResult, "p1", &res)
	if res.Allowed {
		t.Fatalf("pair_result = %+v", res)
	}
	if hasAct(h, ActPermanentOn) {
		t.Fatalf("activity %+v says permanent access is on", h.ui.Acts())
	}
}

func TestPairRequestNoPair(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.send(proto.TPairRequest, "p1", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey})
	var e proto.Error
	h.recvType(proto.TError, "p1", &e)
	if e.Message != "permanent access cannot be set up from this helper" {
		t.Fatalf("error = %q", e.Message)
	}
	if hasAct(h, ActPermanentOn) {
		t.Fatal("permanent access logged")
	}
}

func TestPairRequestBadKey(t *testing.T) {
	fp := &fakePair{res: proto.PairResult{Allowed: true}}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Pair = fp.Pair })
	for i, key := range [][]byte{nil, testSupporterKey[:31], append(append([]byte(nil), testSupporterKey...), 0)} {
		id := fmt.Sprintf("p%d", i)
		h.send(proto.TPairRequest, id, proto.PairRequest{PCName: "PC", SupporterKey: key})
		var e proto.Error
		h.recvType(proto.TError, id, &e)
		if e.Message != "invalid supporter key" {
			t.Fatalf("key of %d bytes: error = %q", len(key), e.Message)
		}
	}
	h.sendRaw([]byte(`{"type":"pair_request","id":"bad","body":{"supporter_key":42}}`))
	var e proto.Error
	h.recvType(proto.TError, "bad", &e)
	if e.Message != "invalid pair_request" {
		t.Fatalf("error = %q", e.Message)
	}
	if fp.Calls() != 0 {
		t.Fatalf("Pair called %d times", fp.Calls())
	}
}

func TestPairRequestFails(t *testing.T) {
	fp := &fakePair{err: errors.New("the service could not be installed")}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Pair = fp.Pair })
	h.send(proto.TPairRequest, "p1", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey})
	var e proto.Error
	h.recvType(proto.TError, "p1", &e)
	if e.Message != "setup failed: the service could not be installed" {
		t.Fatalf("error = %q", e.Message)
	}
	if hasAct(h, ActPermanentOn) {
		t.Fatal("permanent access logged")
	}
}

// TestPairRequestCancelled: pairing runs on the worker, so another request
// meanwhile is busy, and cancel ends Pair's ctx. A Pair that returns
// {Allowed:false} or an error because of it was cut short: the supporter
// stopped it, the helpee did not refuse.
func TestPairRequestCancelled(t *testing.T) {
	for _, holdErr := range []error{nil, context.Canceled} {
		fp := &fakePair{hold: true, started: make(chan struct{}, 1), ctxDone: make(chan struct{}), holdErr: holdErr}
		h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Pair = fp.Pair })
		h.send(proto.TPairRequest, "p1", proto.PairRequest{PCName: "PC", SupporterKey: testSupporterKey})
		<-fp.started
		h.run("r1", "Get-Date", 0, "")
		var e proto.Error
		h.recvType(proto.TError, "r1", &e)
		if e.Message != "busy" {
			t.Fatalf("run during pairing: error = %q, want busy", e.Message)
		}
		h.send(proto.TCancel, "p1", nil)
		h.recvType(proto.TError, "p1", &e)
		if e.Message != proto.ErrStopped {
			t.Fatalf("Pair returning (%v): error = %q, want %q", holdErr, e.Message, proto.ErrStopped)
		}
		select {
		case <-fp.ctxDone:
		default:
			t.Fatal("Pair's ctx did not end")
		}
		if !hasAct(h, ActStopped) || hasAct(h, ActPermanentOn) {
			t.Fatalf("activity = %+v", h.ui.Acts())
		}
	}
}

func TestScreenshotNobody(t *testing.T) {
	testScreenshotAway(t, PresenceNobody, proto.ErrNobodyLoggedIn)
}

func TestScreenshotLocked(t *testing.T) {
	testScreenshotAway(t, PresenceLocked, proto.ErrScreenLocked)
}

// testScreenshotAway: with nobody at an unlocked screen, a screenshot is
// refused before screen view is even looked at.
func testScreenshotAway(t *testing.T, p Presence, want string) {
	t.Helper()
	fp := &fakePresence{p: p}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Presence = fp.Presence })
	h.ui.setScreen(true, false)
	h.capt.img = testImage
	checks := h.ui.ScreenChecks()
	h.send(proto.TScreenshot, "s1", proto.Screenshot{Note: "Looking"})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != want {
		t.Fatalf("error = %q, want %q", e.Message, want)
	}
	if h.capt.Calls() != 0 || h.ui.ScreenChecks() != checks {
		t.Fatalf("capture calls %d, ScreenViewOn calls %d", h.capt.Calls(), h.ui.ScreenChecks()-checks)
	}
	if hasAct(h, ActScreenshot) {
		t.Fatal("screenshot logged")
	}

	// Back at the PC: screenshots work again.
	fp.set(PresenceUser)
	h.send(proto.TScreenshot, "s2", proto.Screenshot{})
	h.recvType(proto.TImage, "s2", nil)
}

// TestScreenshotLockedDuringCapture: a picture taken while the screen was
// being locked is dropped.
func TestScreenshotLockedDuringCapture(t *testing.T) {
	fp := &fakePresence{}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Presence = fp.Presence })
	h.ui.setScreen(true, false)
	h.capt.img = testImage
	h.capt.during = func() { fp.set(PresenceLocked) }
	h.send(proto.TScreenshot, "s1", proto.Screenshot{})
	var e proto.Error
	h.recvType(proto.TError, "s1", &e)
	if e.Message != proto.ErrScreenLocked {
		t.Fatalf("error = %q, want %q", e.Message, proto.ErrScreenLocked)
	}
	if hasAct(h, ActScreenshot) {
		t.Fatal("screenshot logged")
	}
}

func TestAskScreenViewNobody(t *testing.T) {
	for _, p := range []Presence{PresenceNobody, PresenceLocked} {
		for _, on := range []bool{false, true} {
			fp := &fakePresence{p: p}
			h := startedDeps(t, proto.ModeSupervised, func(d *Deps) { d.Presence = fp.Presence })
			h.ui.setScreen(on, true)
			h.send(proto.TAskScreenView, "a1", proto.AskScreenView{Note: "To see the error"})
			var e proto.Error
			h.recvType(proto.TError, "a1", &e)
			if e.Message != proto.ErrNobodyAtPC {
				t.Fatalf("presence %d, screen view %v: error = %q, want %q", p, on, e.Message, proto.ErrNobodyAtPC)
			}
			if asks := h.ui.ScreenAsks(); len(asks) != 0 {
				t.Fatalf("helpee asked: %v", asks)
			}
			if hasAct(h, ActScreenViewAsked) {
				t.Fatal("question logged")
			}
		}
	}
}

// TestEndReasonFromCause: Serve's ctx cancelled with an EndReason sends that
// reason as end's; any other cancel says "helper closed".
func TestEndReasonFromCause(t *testing.T) {
	for _, tc := range []struct {
		cause error
		want  string
	}{
		{EndReason(proto.ReasonEndedAtPC), "ended at the PC"},
		{fmt.Errorf("turning off: %w", EndReason(proto.ReasonTurnedOff)), "permanent access turned off"},
		{nil, "helper closed"},
		{errors.New("shutting down"), "helper closed"},
	} {
		h := started(t, proto.ModeSupervised)
		h.cancelCause(tc.cause)
		var end proto.End
		h.recvType(proto.TEnd, "", &end)
		if end.Reason != tc.want {
			t.Fatalf("cause %v: reason = %q, want %q", tc.cause, end.Reason, tc.want)
		}
		if err := h.wait(); err != nil {
			t.Fatalf("Serve = %v", err)
		}
		if ended := h.ui.EndedReasons(); len(ended) != 1 || ended[0] != tc.want {
			t.Fatalf("Ended calls = %v", ended)
		}
	}
	if got := EndReason(proto.ReasonEndedAtPC).Error(); got != "ended at the PC" {
		t.Fatalf("Error() = %q", got)
	}
}

// TestEndReasonBeforeAllow: the reason is also sent when the session ends
// while waiting for start or for the helpee's answer.
func TestEndReasonBeforeAllow(t *testing.T) {
	h := newHarness(t, true)
	h.cancelCause(EndReason(proto.ReasonTurnedOff))
	var end proto.End
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != proto.ReasonTurnedOff {
		t.Fatalf("before start: reason = %q", end.Reason)
	}

	h = newHarness(t, true)
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.waitAsking()
	h.cancelCause(EndReason(proto.ReasonEndedAtPC))
	h.recvType(proto.TEnd, "", &end)
	if end.Reason != proto.ReasonEndedAtPC {
		t.Fatalf("while asking: reason = %q", end.Reason)
	}
	if err := h.wait(); !errors.Is(err, context.Canceled) {
		t.Fatalf("Serve = %v, want context.Canceled", err)
	}
	h.askCancelled()
}

// fakeLock stands in for Deps.Lock.
type fakeLock struct {
	mu       sync.Mutex
	err      error
	calls    int
	releases int
}

func (f *fakeLock) Lock() (func(), error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.calls++
	if f.err != nil {
		return nil, f.err
	}
	return func() {
		f.mu.Lock()
		defer f.mu.Unlock()
		f.releases++
	}, nil
}

func (f *fakeLock) counts() (calls, releases int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls, f.releases
}

func TestSessionLockRefusesBusy(t *testing.T) {
	// Taken: the supporter is told, the helpee is never asked.
	fl := &fakeLock{err: &BusyError{}}
	h := newHarnessDeps(t, true, func(d *Deps) { d.Lock = fl.Lock })
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeAuto})
	var e proto.Error
	h.recvType(proto.TError, "", &e)
	if e.Message != "someone else is connected to this PC" {
		t.Fatalf("error = %q", e.Message)
	}
	if err := h.wait(); !errors.Is(err, ErrPCBusy) {
		t.Fatalf("Serve = %v, want ErrPCBusy", err)
	}
	if h.ui.AskCalls() != 0 {
		t.Fatal("AskAllow called")
	}
	if calls, _ := fl.counts(); calls != 1 {
		t.Fatalf("Lock called %d times", calls)
	}
	h.noMessage()

	// Free, and the helpee denies: released once.
	fl = &fakeLock{}
	h = newHarnessDeps(t, false, func(d *Deps) { d.Lock = fl.Lock })
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.recvType(proto.TDenied, "", nil)
	if err := h.wait(); !errors.Is(err, ErrDenied) {
		t.Fatalf("Serve = %v, want ErrDenied", err)
	}
	if calls, releases := fl.counts(); calls != 1 || releases != 1 {
		t.Fatalf("denied: Lock calls %d, releases %d", calls, releases)
	}

	// Free, and the session runs: held until it ends, then released once.
	fl = &fakeLock{}
	h = startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Lock = fl.Lock })
	if calls, releases := fl.counts(); calls != 1 || releases != 0 {
		t.Fatalf("running: Lock calls %d, releases %d", calls, releases)
	}
	h.run("r1", "Get-Date", 0, "")
	h.recvType(proto.TResult, "r1", nil)
	h.send(proto.TEnd, "", proto.End{Reason: "done"})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	if calls, releases := fl.counts(); calls != 1 || releases != 1 {
		t.Fatalf("ended: Lock calls %d, releases %d", calls, releases)
	}

	// The supporter gives up before the helpee answers: released once.
	fl = &fakeLock{}
	h = newHarnessDeps(t, true, func(d *Deps) { d.Lock = fl.Lock })
	h.holdAsk()
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.waitAsking()
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatalf("Serve = %v", err)
	}
	if calls, releases := fl.counts(); calls != 1 || releases != 1 {
		t.Fatalf("ended while asking: Lock calls %d, releases %d", calls, releases)
	}
}

// TestSessionLockFailsNotBusy: a Lock error that is not a *BusyError (the
// data folder is unsafe, or anything else) still refuses the session before
// the helpee is asked, but is not "busy": Serve returns ErrSessionLock (so
// the PC shows the general error) and the supporter gets a message naming
// the problem.
func TestSessionLockFailsNotBusy(t *testing.T) {
	for _, c := range []struct {
		err  error
		want string
	}{
		{fmt.Errorf("device: C:\\ProgramData\\RemoteHelp: %w", device.ErrUnsafe), proto.ErrDataFolderUnsafe},
		{fmt.Errorf("service: session lock: %w", device.ErrUnsafe), proto.ErrDataFolderUnsafe},
		{errors.New("access is denied"), proto.ErrSessionLock},
	} {
		fl := &fakeLock{err: c.err}
		h := newHarnessDeps(t, true, func(d *Deps) { d.Lock = fl.Lock })
		h.send(proto.TStart, "", proto.Start{Mode: proto.ModeAuto})
		var e proto.Error
		h.recvType(proto.TError, "", &e)
		if e.Message != c.want {
			t.Fatalf("%v: error = %q, want %q", c.err, e.Message, c.want)
		}
		err := h.wait()
		if !errors.Is(err, ErrSessionLock) || errors.Is(err, ErrPCBusy) || !errors.Is(err, c.err) {
			t.Fatalf("Serve = %v, want ErrSessionLock wrapping %v, not ErrPCBusy", err, c.err)
		}
		if h.ui.AskCalls() != 0 {
			t.Fatal("AskAllow called")
		}
		h.noMessage()
	}
}

// TestSessionLockBusyErrorKept: the *BusyError Lock returns is kept in
// Serve's error, so the helpee is told who is connected.
func TestSessionLockBusyErrorKept(t *testing.T) {
	fl := &fakeLock{err: &BusyError{Supporter: "Anna"}}
	h := newHarnessDeps(t, true, func(d *Deps) { d.Lock = fl.Lock })
	h.send(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	h.recvType(proto.TError, "", nil)
	err := h.wait()
	var be *BusyError
	if !errors.Is(err, ErrPCBusy) || !errors.As(err, &be) || be.Supporter != "Anna" {
		t.Fatalf("Serve = %v, want ErrPCBusy with BusyError{Anna}", err)
	}
}

// TestSessionLockNotBeforeStart: the lock is taken only once a valid start
// has come, never for a bad first message.
func TestSessionLockNotBeforeStart(t *testing.T) {
	fl := &fakeLock{}
	h := newHarnessDeps(t, true, func(d *Deps) { d.Lock = fl.Lock })
	h.run("1", "Get-Date", 0, "")
	h.recvType(proto.TError, "1", nil)
	if err := h.wait(); err == nil {
		t.Fatal("Serve = nil, want error")
	}
	if calls, _ := fl.counts(); calls != 0 {
		t.Fatalf("Lock called %d times", calls)
	}
}

func TestActivityLine(t *testing.T) {
	for _, tc := range []struct {
		lang   string
		mode   proto.Mode
		kind   ActivityKind
		detail string
		want   string
	}{
		{"en", proto.ModeAuto, ActConnected, "Tom", "Session started with Tom (automatic – changes without asking)."},
		{"de", proto.ModeSupervised, ActConnected, "Tom", "Sitzung mit Tom begonnen (Änderungen nur mit Freigabe)."},
		{"en", proto.ModeAuto, ActEnded, "ended at the PC", "Session with Tom ended."},
		{"de", proto.ModeAuto, ActEnded, "idle", "Sitzung mit Tom beendet."},
		{"en", proto.ModeAuto, ActRanChange, "Restart-Service Spooler", "Ran: Restart-Service Spooler"},
		{"en", proto.ModeSupervised, ActRanChange, "Restart-Service Spooler", "Changed: Restart-Service Spooler"},
		{"de", proto.ModeAuto, ActStopped, "", "Vom Helfer gestoppt"},
		{"en", proto.ModeAuto, ActPermanentOn, "Tom", "Permanent access set up for Tom"},
		{"de", proto.ModeAuto, ActPermanentOn, "Tom", "Dauerhafter Zugang für Tom eingerichtet"},
		{"en", proto.ModeAuto, ActPermanentOn, "Tom\nfor updates", "Permanent access set up for Tom: for updates"},
		{"de", proto.ModeAuto, ActPermanentOn, "Tom\nfür Updates", "Dauerhafter Zugang für Tom eingerichtet: für Updates"},
		{"en", proto.ModeAuto, ActivityKind(999), "x", ""},
	} {
		if got := ActivityLine(tc.lang, tc.mode, "Tom", tc.kind, tc.detail); got != tc.want {
			t.Errorf("ActivityLine(%s, %s, %d, %q) = %q, want %q", tc.lang, tc.mode, tc.kind, tc.detail, got, tc.want)
		}
	}
	// The window's own line for ActConnected is unchanged.
	if line, ok := activityText("en", proto.ModeAuto, ActConnected, "Tom"); !ok || !strings.HasPrefix(line, "Connected: Tom.") {
		t.Fatalf("activityText(ActConnected) = %q, %v", line, ok)
	}
}
