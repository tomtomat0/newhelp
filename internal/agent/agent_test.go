package agent

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// fakeUI records what Run tells it; the ask functions answer the prompts.
type fakeUI struct {
	status    chan link.Status
	activity  chan string
	turnedOff chan error
	failed    chan string
	off       chan struct{}
	offOnce   sync.Once

	allow   func(ctx context.Context, supporter string, mode proto.Mode) bool
	screen  func(ctx context.Context, supporter, note string) bool
	summary func(ctx context.Context, s link.Summary) bool
}

func newFakeUI() *fakeUI {
	return &fakeUI{
		status:    make(chan link.Status, 16),
		activity:  make(chan string, 16),
		turnedOff: make(chan error, 4),
		failed:    make(chan string, 4),
		off:       make(chan struct{}),
	}
}

func (u *fakeUI) SetStatus(st link.Status) { u.status <- st }
func (u *fakeUI) AddActivity(line string)  { u.activity <- line }
func (u *fakeUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	return u.allow(ctx, supporter, mode)
}
func (u *fakeUI) AskScreen(ctx context.Context, supporter, note string) bool {
	return u.screen(ctx, supporter, note)
}
func (u *fakeUI) ShowSummary(ctx context.Context, s link.Summary) bool { return u.summary(ctx, s) }
func (u *fakeUI) TurnedOff(err error)                                  { u.turnedOff <- err }
func (u *fakeUI) RequestFailed(typ string, err error) {
	if err == nil {
		panic("RequestFailed(nil)")
	}
	u.failed <- typ
}
func (u *fakeUI) Off() { u.offOnce.Do(func() { close(u.off) }) }

// fakeClock is Run's After: every call gets a channel the test fires.
type fakeClock struct {
	mu    sync.Mutex
	calls chan time.Duration
	chans map[time.Duration][]chan time.Time
}

func newFakeClock() *fakeClock {
	return &fakeClock{calls: make(chan time.Duration, 64), chans: map[time.Duration][]chan time.Time{}}
}

func (c *fakeClock) After(d time.Duration) <-chan time.Time {
	ch := make(chan time.Time, 1)
	c.mu.Lock()
	c.chans[d] = append(c.chans[d], ch)
	c.mu.Unlock()
	c.calls <- d
	return ch
}

// fire fires the newest unfired timer of d.
func (c *fakeClock) fire(t *testing.T, d time.Duration) {
	t.Helper()
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.chans[d]) == 0 {
		t.Fatalf("no timer of %v to fire", d)
	}
	n := len(c.chans[d]) - 1
	c.chans[d][n] <- time.Now()
	c.chans[d] = c.chans[d][:n]
}

// waitCall waits for an After(d) call.
func (c *fakeClock) waitCall(t *testing.T, d time.Duration) {
	t.Helper()
	deadline := time.After(10 * time.Second)
	for {
		select {
		case got := <-c.calls:
			if got == d {
				return
			}
		case <-deadline:
			t.Fatalf("no After(%v)", d)
		}
	}
}

// svc is the service's end of the link in a test: every message from the
// part lands in got; requests are answered by reply (ack if nil).
type svc struct {
	lc    *link.Conn
	got   chan proto.Envelope
	reply func(env proto.Envelope) (string, any)
}

type running struct {
	svc  *svc
	ui   *fakeUI
	part *Link
	clk  *fakeClock
	done chan error
	ctx  context.Context
}

func start(t *testing.T, ui *fakeUI, capture func(context.Context) (proto.Image, error), idle func() time.Duration) *running {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	a, b := transport.Pipe()
	s := &svc{got: make(chan proto.Envelope, 32)}
	s.lc = link.NewConn(b, func(ctx context.Context, env proto.Envelope) (string, any) {
		s.got <- env
		if env.ID == "" {
			return "", nil
		}
		if s.reply != nil {
			return s.reply(env)
		}
		return link.TAck, nil
	})
	go s.lc.Run(ctx)
	t.Cleanup(func() { s.lc.Close() })

	r := &running{svc: s, ui: ui, clk: newFakeClock(), done: make(chan error, 1), ctx: ctx}
	r.part = NewLink(a)
	go func() { r.done <- r.part.Run(ctx, ui, capture, idle, r.clk.After) }()
	t.Cleanup(func() {
		s.lc.Close()
		select {
		case <-r.done:
		case <-time.After(5 * time.Second):
			t.Error("Run did not return after the link closed")
		}
	})
	hello := r.next(t, link.TPartHello)
	var h link.PartHello
	if json.Unmarshal(hello.Body, &h); h.Kind != link.KindPart {
		t.Fatalf("part_hello kind %q, want part", h.Kind)
	}
	return r
}

// next returns the next message from the part of type typ, skipping idle
// reports unless typ is idle.
func (r *running) next(t *testing.T, typ string) proto.Envelope {
	t.Helper()
	deadline := time.After(10 * time.Second)
	for {
		select {
		case env := <-r.svc.got:
			if env.Type == typ {
				return env
			}
			if env.Type == link.TIdle {
				continue
			}
			t.Fatalf("got %s from the part, want %s", env.Type, typ)
		case <-deadline:
			t.Fatalf("no %s from the part", typ)
		}
	}
}

func noIdle() time.Duration { return 0 }

func TestAgentStatusAndActivity(t *testing.T) {
	ui := newFakeUI()
	r := start(t, ui, nil, nil)
	st := link.Status{Supporter: "Tom", Connected: true, Mode: proto.ModeAuto, ScreenOn: true, Lang: "de"}
	if err := r.svc.lc.Notify(link.TStatus, st); err != nil {
		t.Fatal(err)
	}
	if err := r.svc.lc.Notify(link.TActivity, link.Activity{Line: "15:04  Checked: disk"}); err != nil {
		t.Fatal(err)
	}
	select {
	case got := <-ui.status:
		if got != st {
			t.Errorf("status %+v, want %+v", got, st)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("no status")
	}
	select {
	case got := <-ui.activity:
		if got != "15:04  Checked: disk" {
			t.Errorf("activity %q", got)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("no activity")
	}
}

func TestAgentCapture(t *testing.T) {
	var fail atomic.Bool
	capture := func(context.Context) (proto.Image, error) {
		if fail.Load() {
			return proto.Image{}, errors.New("the screen is locked")
		}
		return proto.Image{MIME: "image/jpeg", Data: []byte{1, 2, 3}, Width: 4, Height: 3}, nil
	}
	r := start(t, newFakeUI(), capture, nil)
	env, err := r.svc.lc.Request(r.ctx, link.TCapture, nil)
	if err != nil || env.Type != link.TImage {
		t.Fatalf("capture = %s, %v; want image", env.Type, err)
	}
	var img proto.Image
	if json.Unmarshal(env.Body, &img); img.MIME != "image/jpeg" || img.Width != 4 || len(img.Data) != 3 {
		t.Errorf("image %+v", img)
	}
	fail.Store(true)
	_, err = r.svc.lc.Request(r.ctx, link.TCapture, nil)
	var re *link.RemoteError
	if !errors.As(err, &re) || re.Message != "the screen is locked" {
		t.Errorf("failed capture: err %v, want the capture's error", err)
	}
}

func TestAgentAskAllowAnswer(t *testing.T) {
	ui := newFakeUI()
	type asked struct {
		supporter string
		mode      proto.Mode
	}
	got := make(chan asked, 2)
	answer := make(chan bool, 1)
	ui.allow = func(ctx context.Context, supporter string, mode proto.Mode) bool {
		got <- asked{supporter, mode}
		select {
		case a := <-answer:
			return a
		case <-ctx.Done():
			return false
		}
	}
	r := start(t, ui, nil, nil)

	ask := func() chan bool {
		res := make(chan bool, 1)
		go func() {
			env, err := r.svc.lc.Request(r.ctx, link.TAskAllow, link.AskAllow{Supporter: "Tom", Mode: proto.ModeAuto})
			var a link.Answer
			if err != nil || env.Type != link.TAnswer || json.Unmarshal(env.Body, &a) != nil {
				t.Errorf("ask_allow = %s, %v", env.Type, err)
			}
			res <- a.Yes
		}()
		return res
	}

	res := ask()
	if a := <-got; a.supporter != "Tom" || a.mode != proto.ModeAuto {
		t.Errorf("asked %+v", a)
	}
	r.clk.waitCall(t, AskTimeout)
	answer <- true
	if !waitBool(t, res) {
		t.Error("Allow answered no")
	}

	// No answer in 2 minutes is Deny: the part's own timeout closes the
	// prompt (the service does not cancel it).
	res = ask()
	<-got
	r.clk.waitCall(t, AskTimeout)
	r.clk.fire(t, AskTimeout)
	if waitBool(t, res) {
		t.Error("a timed-out prompt answered yes")
	}
}

func TestAgentAskScreen(t *testing.T) {
	ui := newFakeUI()
	ui.screen = func(ctx context.Context, supporter, note string) bool {
		return supporter == "Tom" && note == "to see the error"
	}
	r := start(t, ui, nil, nil)
	env, err := r.svc.lc.Request(r.ctx, link.TAskScreen, link.AskScreen{Supporter: "Tom", Note: "to see the error"})
	var a link.Answer
	if err != nil || json.Unmarshal(env.Body, &a) != nil || !a.Yes {
		t.Fatalf("ask_screen = %s %+v, %v; want yes", env.Type, a, err)
	}
}

func TestAgentSummaryTurnOff(t *testing.T) {
	ui := newFakeUI()
	shown := make(chan link.Summary, 2)
	var turnOff atomic.Bool
	ui.summary = func(ctx context.Context, s link.Summary) bool {
		shown <- s
		return turnOff.Load()
	}
	r := start(t, ui, nil, nil)
	sum := link.Summary{ID: "1", Supporter: "Tom", Lines: []string{"10:00  Checked: disk"},
		Start: time.Date(2026, 11, 26, 10, 0, 0, 0, time.UTC), End: time.Date(2026, 11, 26, 10, 30, 0, 0, time.UTC)}

	// OK: just the ack.
	turnOff.Store(false)
	env, err := r.svc.lc.Request(r.ctx, link.TSummary, sum)
	if err != nil || env.Type != link.TAck {
		t.Fatalf("summary = %s, %v; want ack", env.Type, err)
	}
	if s := <-shown; s.ID != "1" || s.Supporter != "Tom" || len(s.Lines) != 1 {
		t.Errorf("shown %+v", s)
	}

	// Turn off: the ack, then turn_off; the service's ack is reported.
	turnOff.Store(true)
	env, err = r.svc.lc.Request(r.ctx, link.TSummary, sum)
	if err != nil || env.Type != link.TAck {
		t.Fatalf("summary = %s, %v; want ack", env.Type, err)
	}
	r.next(t, link.TTurnOff)
	select {
	case err := <-ui.turnedOff:
		if err != nil {
			t.Errorf("TurnedOff(%v), want nil", err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("TurnedOff not called")
	}
}

func TestAgentIdleReports(t *testing.T) {
	var mu sync.Mutex
	idle := 5 * time.Second
	r := start(t, newFakeUI(), nil, func() time.Duration {
		mu.Lock()
		defer mu.Unlock()
		return idle
	})
	sec := func(env proto.Envelope) int64 {
		var i link.Idle
		json.Unmarshal(env.Body, &i)
		return i.Sec
	}
	if got := sec(r.next(t, link.TIdle)); got != 5 {
		t.Errorf("first idle %d s, want 5", got)
	}
	r.clk.waitCall(t, IdleEvery)
	mu.Lock()
	idle = 95 * time.Second
	mu.Unlock()
	select {
	case env := <-r.svc.got:
		t.Fatalf("%s before the 30 s passed", env.Type)
	case <-time.After(100 * time.Millisecond):
	}
	r.clk.fire(t, IdleEvery)
	if got := sec(r.next(t, link.TIdle)); got != 95 {
		t.Errorf("second idle %d s, want 95", got)
	}
	r.clk.waitCall(t, IdleEvery)
}

func TestAgentOff(t *testing.T) {
	ui := newFakeUI()
	r := start(t, ui, nil, nil)
	if err := r.svc.lc.Notify(link.TOff, nil); err != nil {
		t.Fatal(err)
	}
	select {
	case <-ui.off:
	case <-time.After(10 * time.Second):
		t.Fatal("UI.Off not called")
	}
	select {
	case err := <-r.done:
		if err != nil {
			t.Errorf("Run = %v after off, want nil", err)
		}
		r.done <- err // for the cleanup
	case <-time.After(10 * time.Second):
		t.Fatal("Run did not return after off")
	}
}

// TestAgentLinkClosed: a closed link ends Run with an error, closing an open
// prompt (answered no).
func TestAgentLinkClosed(t *testing.T) {
	ui := newFakeUI()
	asked := make(chan struct{})
	closed := make(chan struct{})
	ui.allow = func(ctx context.Context, _ string, _ proto.Mode) bool {
		close(asked)
		<-ctx.Done()
		close(closed)
		return false
	}
	r := start(t, ui, nil, nil)
	go r.svc.lc.Request(r.ctx, link.TAskAllow, link.AskAllow{Supporter: "Tom"})
	<-asked
	r.svc.lc.Close()
	select {
	case err := <-r.done:
		if err == nil {
			t.Error("Run = nil after the link closed, want an error")
		}
		r.done <- err
	case <-time.After(10 * time.Second):
		t.Fatal("Run did not return after the link closed")
	}
	select {
	case <-closed:
	default:
		t.Error("the prompt was still open when Run returned")
	}
}

// TestAgentActions: End session, End and turn off, Turn off and the screen
// view box send their requests; turn-off results reach the UI.
func TestAgentActions(t *testing.T) {
	ui := newFakeUI()
	r := start(t, ui, nil, nil)
	var failTurnOff atomic.Bool
	r.svc.reply = func(env proto.Envelope) (string, any) {
		if env.Type == link.TTurnOff && failTurnOff.Load() {
			return link.TError, proto.Error{Message: "permanent access could not be turned off"}
		}
		return link.TAck, nil
	}

	r.part.EndSession(false)
	var e link.EndSession
	if json.Unmarshal(r.next(t, link.TEndSession).Body, &e); e.TurnOff {
		t.Error("End session sent turn_off true")
	}

	r.part.ScreenView(true)
	var s link.ScreenToggle
	if json.Unmarshal(r.next(t, link.TScreenToggle).Body, &s); !s.On {
		t.Error("screen_toggle on = false")
	}

	r.part.EndSession(true)
	if json.Unmarshal(r.next(t, link.TEndSession).Body, &e); !e.TurnOff {
		t.Error("End and turn off sent turn_off false")
	}
	if err := waitErr(t, ui.turnedOff); err != nil {
		t.Errorf("TurnedOff(%v) after End and turn off, want nil", err)
	}

	failTurnOff.Store(true)
	r.part.TurnOff()
	r.next(t, link.TTurnOff)
	var re *link.RemoteError
	if err := waitErr(t, ui.turnedOff); !errors.As(err, &re) {
		t.Errorf("TurnedOff(%v), want the service's error", err)
	}
}

func TestTurnOffCommand(t *testing.T) {
	run := func(t *testing.T, confirm bool, reply string) (supporter string, done bool, err error, sent []string, confirmed string) {
		t.Helper()
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		a, b := transport.Pipe()
		var mu sync.Mutex
		var svcConn *link.Conn
		svcConn = link.NewConn(b, func(ctx context.Context, env proto.Envelope) (string, any) {
			mu.Lock()
			sent = append(sent, env.Type)
			mu.Unlock()
			switch env.Type {
			case link.TPartHello:
				var h link.PartHello
				if json.Unmarshal(env.Body, &h); h.Kind != link.KindTurnOff {
					t.Errorf("hello kind %q, want turn_off", h.Kind)
				}
				go svcConn.Notify(link.TStatus, link.Status{Supporter: "Tom"})
			case link.TTurnOff:
				if reply == link.TError {
					return link.TError, proto.Error{Message: "permanent access could not be turned off"}
				}
				return link.TAck, nil
			}
			return "", nil
		})
		go svcConn.Run(ctx)
		defer svcConn.Close()
		supporter, done, err = TurnOff(ctx, a, func(name string) bool {
			confirmed = name
			return confirm
		})
		mu.Lock()
		defer mu.Unlock()
		return supporter, done, err, append([]string(nil), sent...), confirmed
	}

	sup, done, err, sent, asked := run(t, true, link.TAck)
	if sup != "Tom" || !done || err != nil || asked != "Tom" {
		t.Errorf("confirmed: TurnOff = %q, %v, %v (asked about %q)", sup, done, err, asked)
	}
	if len(sent) != 2 || sent[0] != link.TPartHello || sent[1] != link.TTurnOff {
		t.Errorf("sent %v, want part_hello, turn_off", sent)
	}

	sup, done, err, sent, _ = run(t, false, link.TAck)
	if sup != "Tom" || done || err != nil {
		t.Errorf("declined: TurnOff = %q, %v, %v", sup, done, err)
	}
	for _, s := range sent {
		if s == link.TTurnOff {
			t.Error("turn_off sent although the user said No")
		}
	}

	_, done, err, _, _ = run(t, true, link.TError)
	var re *link.RemoteError
	if done || !errors.As(err, &re) {
		t.Errorf("error reply: done %v, err %v; want a RemoteError", done, err)
	}
}

func waitBool(t *testing.T, ch <-chan bool) bool {
	t.Helper()
	select {
	case v := <-ch:
		return v
	case <-time.After(10 * time.Second):
		t.Fatal("no answer within 3s")
		return false
	}
}

func waitErr(t *testing.T, ch <-chan error) error {
	t.Helper()
	select {
	case err := <-ch:
		return err
	case <-time.After(10 * time.Second):
		t.Fatal("no result within 3s")
		return nil
	}
}

func TestDisplayName(t *testing.T) {
	for _, tc := range []struct{ lang, in, want string }{
		{"en", "Tom", "Tom"},
		{"en", " \x1b[2JTom‮ ", "[2JTom"},
		{"en", "", "Your supporter"},
		{"de", "\x07", "Ihr Helfer"},
		{"en", strings.Repeat("x", 100), strings.Repeat("x", 80)},
	} {
		if got := DisplayName(tc.lang, tc.in); got != tc.want {
			t.Errorf("DisplayName(%q, %q) = %q, want %q", tc.lang, tc.in, got, tc.want)
		}
	}
}

// TestAgentRequestFailed: an End session or screen view request the service
// answers with an error is reported to the client; a good one is not.
func TestAgentRequestFailed(t *testing.T) {
	ui := newFakeUI()
	r := start(t, ui, nil, nil)
	var fail atomic.Bool
	r.svc.reply = func(env proto.Envelope) (string, any) {
		if fail.Load() {
			return link.TError, proto.Error{Message: "no"}
		}
		return link.TAck, nil
	}
	r.part.EndSession(false)
	r.next(t, link.TEndSession)
	r.part.ScreenView(false)
	r.next(t, link.TScreenToggle)
	select {
	case typ := <-ui.failed:
		t.Fatalf("RequestFailed(%s) for an acked request", typ)
	case <-time.After(150 * time.Millisecond):
	}

	fail.Store(true)
	r.part.EndSession(false)
	r.next(t, link.TEndSession)
	expectFailed(t, ui, link.TEndSession)
	r.part.ScreenView(false)
	r.next(t, link.TScreenToggle)
	expectFailed(t, ui, link.TScreenToggle)
}

func expectFailed(t *testing.T, ui *fakeUI, want string) {
	t.Helper()
	select {
	case typ := <-ui.failed:
		if typ != want {
			t.Errorf("RequestFailed(%s), want %s", typ, want)
		}
	case <-time.After(10 * time.Second):
		t.Fatalf("no RequestFailed(%s)", want)
	}
}
