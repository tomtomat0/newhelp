package helper

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strconv"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// clientRig runs RunClient against an in-process relay.
type clientRig struct {
	t      *testing.T
	url    string
	token  string
	codes  chan string
	done   chan error
	cancel context.CancelFunc
	ui     *fakeUI
	// retryAsked receives when RunClient asks the helpee before showing a
	// new code; a send on retryOK lets it go on.
	retryAsked chan struct{}
	retryOK    chan struct{}
}

// sleepRecorder is a Deps.After that records each wait and returns at once.
type sleepRecorder struct {
	mu     sync.Mutex
	sleeps []time.Duration
}

func (s *sleepRecorder) After(d time.Duration) <-chan time.Time {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.sleeps = append(s.sleeps, d)
	c := make(chan time.Time, 1)
	c <- time.Time{}
	return c
}

func (s *sleepRecorder) Sleeps() []time.Duration {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.sleeps)
}

// newClientRig starts RunClient against a fresh relay. If sleeps is non-nil
// it replaces the clock, so backoffs return at once and are recorded;
// otherwise the real clock is used (needed when a session is served).
func newClientRig(t *testing.T, opts relay.Options, sleeps *sleepRecorder) *clientRig {
	t.Helper()
	acc, err := relay.LoadAccounts(filepath.Join(t.TempDir(), "accounts.json"))
	if err != nil {
		t.Fatal(err)
	}
	token, err := acc.Add("Tom")
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewUnstartedServer(relay.NewServer(acc, opts).Handler())
	ts.Config.ErrorLog = log.New(io.Discard, "", 0)
	ts.Start()
	t.Cleanup(ts.Close)

	ctx, cancel := context.WithCancel(context.Background())
	r := &clientRig{
		t: t, url: ts.URL, token: token, cancel: cancel,
		codes:      make(chan string, 100),
		done:       make(chan error, 1),
		ui:         &fakeUI{allow: true},
		retryAsked: make(chan struct{}, 10),
		retryOK:    make(chan struct{}),
	}
	d := Deps{Exec: &fakeExec{stdout: "out"}, Classify: &fakeClassifier{ok: true}, UI: r.ui, Info: testInfo}
	d.WaitRetry = func(ctx context.Context) error {
		r.retryAsked <- struct{}{}
		select {
		case <-r.retryOK:
			return nil
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	if sleeps != nil {
		d.After = sleeps.After
	}
	onCode := func(code string) {
		select {
		case r.codes <- code:
		default: // a test that stopped reading codes must not block RunClient
		}
	}
	go func() { r.done <- RunClient(ctx, ts.URL, d, onCode) }()
	t.Cleanup(func() {
		cancel()
		select {
		case <-r.done:
		case <-time.After(5 * time.Second):
			t.Error("RunClient did not return")
		}
	})
	return r
}

func (r *clientRig) nextCode() string {
	r.t.Helper()
	select {
	case c := <-r.codes:
		return c
	case <-time.After(5 * time.Second):
		r.t.Fatal("no code shown")
		return ""
	}
}

// supporter claims code's channel and handshakes with secret.
func (r *clientRig) supporter(ctx context.Context, code, secret string) (*secure.Channel, error) {
	r.t.Helper()
	channel, _, err := proto.ParseCode(code)
	if err != nil {
		r.t.Fatalf("code %q: %v", code, err)
	}
	conn, err := relay.DialSupporter(ctx, r.url, r.token, channel)
	if err != nil {
		r.t.Fatal(err)
	}
	ch, err := secure.Handshake(ctx, conn, secure.RoleSupporter, secret)
	if err != nil {
		conn.Close()
		return nil, err
	}
	return ch, nil
}

// claim claims code's channel as the supporter without handshaking.
func (r *clientRig) claim(ctx context.Context, code string) transport.MsgConn {
	r.t.Helper()
	channel, _, err := proto.ParseCode(code)
	if err != nil {
		r.t.Fatalf("code %q: %v", code, err)
	}
	conn, err := relay.DialSupporter(ctx, r.url, r.token, channel)
	if err != nil {
		r.t.Fatal(err)
	}
	return conn
}

// nextNewCode waits for the code after prev and checks it is a different, valid code.
func (r *clientRig) nextNewCode(prev string) string {
	r.t.Helper()
	next := r.nextCode()
	if next == prev {
		r.t.Fatalf("new code %q equals the previous one", next)
	}
	if _, _, err := proto.ParseCode(next); err != nil {
		r.t.Fatalf("new code %q: %v", next, err)
	}
	return next
}

func wantSleeps(t *testing.T, got []time.Duration, want ...time.Duration) {
	t.Helper()
	if !slices.Equal(got, want) {
		t.Fatalf("backoff sleeps = %v, want %v", got, want)
	}
}

func clientCtx(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestRunClientNewCodeAfterWrongCode(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{}, sleeps)
	ctx := clientCtx(t)
	first := r.nextCode()
	_, secret, err := proto.ParseCode(first)
	if err != nil {
		t.Fatal(err)
	}
	wrong := "0000"
	if secret == wrong {
		wrong = "1111"
	}
	if _, err := r.supporter(ctx, first, wrong); !errors.Is(err, secure.ErrWrongCode) {
		t.Fatalf("supporter handshake err = %v, want ErrWrongCode", err)
	}
	r.nextNewCode(first)
	wantSleeps(t, sleeps.Sleeps(), time.Second)
}

func TestRunClientNewCodeAfterExpiry(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{CodeTTL: 100 * time.Millisecond, Now: time.Now}, sleeps)
	code := r.nextCode()
	for range 4 {
		code = r.nextNewCode(code)
	}
	// A code nobody claimed is no failure: the next one comes at once.
	wantSleeps(t, sleeps.Sleeps())
}

func TestRunClientSupporterDropsBeforeHandshake(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{}, sleeps)
	ctx := clientCtx(t)
	first := r.nextCode()
	r.claim(ctx, first).Close()
	r.nextNewCode(first)
	wantSleeps(t, sleeps.Sleeps(), time.Second)
}

func TestRunClientSupporterDropsMidHandshake(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{}, sleeps)
	ctx := clientCtx(t)
	code := r.nextCode()
	for range 2 {
		conn := r.claim(ctx, code)
		if _, err := conn.ReadMessage(ctx); err != nil { // the helper's PAKE message
			t.Fatal(err)
		}
		conn.Close()
		code = r.nextNewCode(code)
	}
	// Claiming a code is not a successful handshake: the backoff doubles.
	wantSleeps(t, sleeps.Sleeps(), time.Second, 2*time.Second)
	select {
	case err := <-r.done:
		t.Fatalf("RunClient returned %v, want it to keep going", err)
	default:
	}
}

func TestRunClientBackoffGrowsAcrossClaimAndDrop(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{}, sleeps)
	ctx := clientCtx(t)
	code := r.nextCode()
	for range 3 {
		r.claim(ctx, code).Close()
		code = r.nextNewCode(code)
	}
	wantSleeps(t, sleeps.Sleeps(), time.Second, 2*time.Second, 4*time.Second)
}

// wrongCode handshakes with a secret that is not code's.
func (r *clientRig) wrongCode(ctx context.Context, code string) {
	r.t.Helper()
	_, secret, err := proto.ParseCode(code)
	if err != nil {
		r.t.Fatal(err)
	}
	n, _ := strconv.Atoi(secret)
	wrong := fmt.Sprintf("%04d", (n+1)%10000)
	if _, err := r.supporter(ctx, code, wrong); !errors.Is(err, secure.ErrWrongCode) {
		r.t.Fatalf("supporter handshake err = %v, want ErrWrongCode", err)
	}
}

func TestRunClientAsksHelpeeAfterFiveFailedHandshakes(t *testing.T) {
	sleeps := &sleepRecorder{}
	r := newClientRig(t, relay.Options{}, sleeps)
	ctx := clientCtx(t)
	code := r.nextCode()
	for i := range 5 {
		r.wrongCode(ctx, code)
		if i < 4 {
			code = r.nextNewCode(code)
		}
	}
	select {
	case <-r.retryAsked:
	case <-time.After(5 * time.Second):
		t.Fatal("helpee not asked after 5 failed handshakes")
	}
	select {
	case c := <-r.codes:
		t.Fatalf("code %q shown before the helpee asked for one", c)
	case <-time.After(200 * time.Millisecond):
	}
	wantSleeps(t, sleeps.Sleeps(), time.Second, 2*time.Second, 4*time.Second, 8*time.Second)

	r.retryOK <- struct{}{}
	code = r.nextNewCode(code)
	// The helpee asked for a new code: failures count from zero again.
	for range 4 {
		r.wrongCode(ctx, code)
		code = r.nextNewCode(code)
	}
	select {
	case <-r.retryAsked:
		t.Fatal("helpee asked again after only 4 more failures")
	default:
	}
	s := sleeps.Sleeps()
	wantSleeps(t, s[4:], time.Second, 2*time.Second, 4*time.Second, 8*time.Second)
}

func TestRunClientGivesUpAfterFailedHandshakesWithoutWaitRetry(t *testing.T) {
	acc, err := relay.LoadAccounts(filepath.Join(t.TempDir(), "accounts.json"))
	if err != nil {
		t.Fatal(err)
	}
	token, err := acc.Add("Tom")
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewUnstartedServer(relay.NewServer(acc, relay.Options{}).Handler())
	ts.Config.ErrorLog = log.New(io.Discard, "", 0)
	ts.Start()
	t.Cleanup(ts.Close)
	r := &clientRig{t: t, url: ts.URL, token: token, codes: make(chan string, 100)}

	sleeps := &sleepRecorder{}
	d := Deps{Exec: &fakeExec{}, Classify: &fakeClassifier{}, UI: &fakeUI{}, Info: testInfo, After: sleeps.After}
	ctx := clientCtx(t)
	done := make(chan error, 1)
	go func() { done <- RunClient(ctx, ts.URL, d, func(c string) { r.codes <- c }) }()
	for range 5 {
		r.wrongCode(ctx, r.nextCode())
	}
	select {
	case err := <-done:
		if err == nil || ctx.Err() != nil {
			t.Fatalf("RunClient = %v, want an error about failed attempts", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("RunClient kept showing codes after 5 failed handshakes with no WaitRetry")
	}
}

func TestRunClientGivesUpAfterDialFailures(t *testing.T) {
	dead := httptest.NewServer(nil)
	url := dead.URL
	dead.Close() // nothing listens there now

	sleeps := &sleepRecorder{}
	codes := 0
	d := Deps{Exec: &fakeExec{}, Classify: &fakeClassifier{}, UI: &fakeUI{}, Info: testInfo, After: sleeps.After}
	err := RunClient(clientCtx(t), url, d, func(string) { codes++ })
	if !errors.Is(err, ErrRelayUnreachable) {
		t.Fatalf("RunClient = %v without a relay, want ErrRelayUnreachable", err)
	}
	if codes != 0 {
		t.Fatalf("onCode called %d times", codes)
	}
	s := 30 * time.Second
	wantSleeps(t, sleeps.Sleeps(), time.Second, 2*time.Second, 4*time.Second, 8*time.Second, 16*time.Second, s, s, s, s)
}

func TestRunClientServes(t *testing.T) {
	r := newClientRig(t, relay.Options{}, nil)
	ctx := clientCtx(t)
	code := r.nextCode()
	_, secret, err := proto.ParseCode(code)
	if err != nil {
		t.Fatal(err)
	}
	ch, err := r.supporter(ctx, code, secret)
	if err != nil {
		t.Fatalf("supporter handshake: %v", err)
	}
	defer ch.Close()

	start, err := proto.Encode(proto.TStart, "", proto.Start{Mode: proto.ModeSupervised})
	if err != nil {
		t.Fatal(err)
	}
	if err := ch.Send(ctx, start); err != nil {
		t.Fatal(err)
	}
	b, err := ch.Recv(ctx)
	if err != nil {
		t.Fatal(err)
	}
	env, err := proto.Decode(b)
	if err != nil {
		t.Fatal(err)
	}
	if env.Type != proto.THello {
		t.Fatalf("got %q, want hello", env.Type)
	}
	var hello proto.Hello
	mustBody(t, env, &hello)
	if hello.Computer != testInfo.Computer || hello.Mode != proto.ModeSupervised {
		t.Fatalf("hello = %+v", hello)
	}
	r.ui.mu.Lock()
	askedBy := r.ui.askedBy
	r.ui.mu.Unlock()
	if askedBy != "Tom" {
		t.Fatalf("asked by %q, want Tom", askedBy)
	}

	end, err := proto.Encode(proto.TEnd, "", proto.End{Reason: "done"})
	if err != nil {
		t.Fatal(err)
	}
	if err := ch.Send(ctx, end); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-r.done:
		r.done <- err // for Cleanup
		if err != nil {
			t.Fatalf("RunClient = %v, want nil", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("RunClient did not return after end")
	}
	if got := r.ui.EndedReasons(); len(got) != 1 || got[0] != "done" {
		t.Fatalf("Ended = %v", got)
	}
	select {
	case c := <-r.codes:
		t.Fatalf("unexpected second code %q", c)
	default:
	}
}
