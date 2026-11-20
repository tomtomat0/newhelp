package relay

import (
	"bytes"
	"context"
	"crypto/rand"
	"errors"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/transport"
)

type fakeClock struct {
	mu sync.Mutex
	t  time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.t
}

func (c *fakeClock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.t = c.t.Add(d)
}

type testRelay struct {
	url   string
	srv   *Server
	token string // token of account "Tom"
	clock *fakeClock
}

// newTestRelay starts a relay with one account "Tom". If opts.Now is nil a
// fake clock is installed.
func newTestRelay(t *testing.T, opts Options) *testRelay {
	t.Helper()
	acc, err := LoadAccounts(filepath.Join(t.TempDir(), "accounts.json"))
	if err != nil {
		t.Fatal(err)
	}
	token, err := acc.Add("Tom")
	if err != nil {
		t.Fatal(err)
	}
	tr := &testRelay{token: token}
	if opts.Now == nil {
		tr.clock = &fakeClock{t: time.Date(2026, 11, 20, 12, 0, 0, 0, time.UTC)}
		opts.Now = tr.clock.Now
	}
	tr.srv = NewServer(acc, opts)
	ts := httptest.NewUnstartedServer(tr.srv.Handler())
	ts.Config.ErrorLog = log.New(io.Discard, "", 0)
	ts.Start()
	t.Cleanup(ts.Close)
	tr.url = ts.URL
	return tr
}

func testCtx(t *testing.T) context.Context {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	return ctx
}

type helperSide struct {
	conn       transport.MsgConn
	channel    string
	waitPaired func(context.Context) (string, error)
}

func dialHelper(t *testing.T, ctx context.Context, url string) helperSide {
	t.Helper()
	conn, ch, wait, err := DialHelper(ctx, url)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	return helperSide{conn: conn, channel: ch, waitPaired: wait}
}

// pair connects a helper and the "Tom" supporter and returns both ends.
func pair(t *testing.T, ctx context.Context, tr *testRelay) (helper, supporter transport.MsgConn) {
	t.Helper()
	h := dialHelper(t, ctx, tr.url)
	type res struct {
		name string
		err  error
	}
	done := make(chan res, 1)
	go func() {
		name, err := h.waitPaired(ctx)
		done <- res{name, err}
	}()
	s, err := DialSupporter(ctx, tr.url, tr.token, h.channel)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	r := <-done
	if r.err != nil {
		t.Fatal(r.err)
	}
	if r.name != "Tom" {
		t.Fatalf("helper sees supporter %q, want Tom", r.name)
	}
	return h.conn, s
}

func TestRelayPairsAndForwards(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	helper, supporter := pair(t, ctx, tr)

	if err := helper.WriteMessage(ctx, []byte("ping")); err != nil {
		t.Fatal(err)
	}
	got, err := supporter.ReadMessage(ctx)
	if err != nil || string(got) != "ping" {
		t.Fatalf("supporter read = %q, %v", got, err)
	}

	big := make([]byte, 1<<20)
	rand.Read(big)
	if err := supporter.WriteMessage(ctx, big); err != nil {
		t.Fatal(err)
	}
	got, err = helper.ReadMessage(ctx)
	if err != nil || !bytes.Equal(got, big) {
		t.Fatalf("helper read %d bytes, %v; want the 1 MiB message", len(got), err)
	}
}

func TestRelayChannelFormat(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	if len(h.channel) != 4 {
		t.Fatalf("channel %q is not 4 digits", h.channel)
	}
	for _, r := range h.channel {
		if r < '0' || r > '9' {
			t.Fatalf("channel %q is not 4 digits", h.channel)
		}
	}
}

func TestRelayBadToken(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	_, err := DialSupporter(ctx, tr.url, "not-a-token", h.channel)
	if !errors.Is(err, ErrBadToken) {
		t.Fatalf("err = %v, want ErrBadToken", err)
	}
}

func TestRelayExpiredChannel(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	waitErr := make(chan error, 1)
	go func() {
		_, err := h.waitPaired(ctx)
		waitErr <- err
	}()

	tr.clock.Advance(11 * time.Minute)
	_, err := DialSupporter(ctx, tr.url, tr.token, h.channel)
	if !errors.Is(err, ErrNoSuchChannel) {
		t.Fatalf("err = %v, want ErrNoSuchChannel", err)
	}
	if err := <-waitErr; err == nil {
		t.Fatal("waitPaired succeeded on an expired channel")
	}
}

func TestRelayUnclaimedHelperClosedAtExpiry(t *testing.T) {
	tr := newTestRelay(t, Options{CodeTTL: 50 * time.Millisecond, Now: time.Now})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	_, err := h.waitPaired(ctx)
	if !errors.Is(err, ErrNoSuchChannel) {
		t.Fatalf("waitPaired err = %v, want ErrNoSuchChannel", err)
	}
	waitNoChannels(t, tr.srv)
}

func TestRelayChannelClaimOnce(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	go h.waitPaired(ctx)
	s, err := DialSupporter(ctx, tr.url, tr.token, h.channel)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	_, err = DialSupporter(ctx, tr.url, tr.token, h.channel)
	if !errors.Is(err, ErrNoSuchChannel) {
		t.Fatalf("second claim err = %v, want ErrNoSuchChannel", err)
	}
}

func TestRelayUnknownChannel(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	for _, ch := range []string{"0000", "12", "abcd", ""} {
		if _, err := DialSupporter(ctx, tr.url, tr.token, ch); !errors.Is(err, ErrNoSuchChannel) {
			t.Fatalf("channel %q: err = %v, want ErrNoSuchChannel", ch, err)
		}
	}
}

func TestRelayRateLimit(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	for i := 0; i < 20; i++ {
		if _, err := DialSupporter(ctx, tr.url, "wrong", h.channel); !errors.Is(err, ErrBadToken) {
			t.Fatalf("attempt %d: err = %v, want ErrBadToken", i+1, err)
		}
	}
	// The 21st attempt is refused even with a valid token.
	if _, err := DialSupporter(ctx, tr.url, tr.token, h.channel); !errors.Is(err, ErrRateLimited) {
		t.Fatalf("attempt 21: err = %v, want ErrRateLimited", err)
	}
	// A minute later the IP may try again.
	tr.clock.Advance(61 * time.Second)
	if _, err := DialSupporter(ctx, tr.url, "wrong", h.channel); !errors.Is(err, ErrBadToken) {
		t.Fatalf("after a minute: err = %v, want ErrBadToken", err)
	}
}

func TestRelayPeerCloseClosesOther(t *testing.T) {
	for _, closer := range []string{"helper", "supporter"} {
		t.Run(closer+" closes", func(t *testing.T) {
			tr := newTestRelay(t, Options{})
			ctx := testCtx(t)
			helper, supporter := pair(t, ctx, tr)
			first, other := helper, supporter
			if closer == "supporter" {
				first, other = supporter, helper
			}
			if err := first.Close(); err != nil {
				t.Fatal(err)
			}
			if _, err := other.ReadMessage(ctx); err != io.EOF {
				t.Fatalf("other side read err = %v, want io.EOF", err)
			}
			waitNoChannels(t, tr.srv)
		})
	}
}

func TestRelayHelperLeavesBeforePairing(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	h := dialHelper(t, ctx, tr.url)
	h.conn.Close()
	waitNoChannels(t, tr.srv)
	if _, err := DialSupporter(ctx, tr.url, tr.token, h.channel); !errors.Is(err, ErrNoSuchChannel) {
		t.Fatalf("err = %v, want ErrNoSuchChannel", err)
	}
}

// waitNoChannels waits until the relay has freed every channel.
func waitNoChannels(t *testing.T, s *Server) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for s.channelCount() != 0 {
		if time.Now().After(deadline) {
			t.Fatalf("relay still holds %d channel(s)", s.channelCount())
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// keepaliveOpts pings every 50 ms and gives up after 100 ms without a pong.
var keepaliveOpts = Options{PingInterval: 50 * time.Millisecond, PingTimeout: 100 * time.Millisecond}

// A peer only answers pings while it reads, so a peer that does not read
// stands in for one whose network silently went away.
func TestRelayKeepaliveDropsSilentPeer(t *testing.T) {
	for _, silent := range []string{"helper", "supporter"} {
		t.Run(silent+" silent", func(t *testing.T) {
			tr := newTestRelay(t, keepaliveOpts)
			ctx := testCtx(t)
			helper, supporter := pair(t, ctx, tr)
			live := supporter
			if silent == "supporter" {
				live = helper
			}
			start := time.Now()
			if _, err := live.ReadMessage(ctx); err != io.EOF {
				t.Fatalf("live side read err = %v, want io.EOF", err)
			}
			if d := time.Since(start); d > 2*time.Second {
				t.Fatalf("channel ended after %v", d)
			}
			waitNoChannels(t, tr.srv)
		})
	}
}

func TestRelayKeepaliveDropsSilentUnpairedHelper(t *testing.T) {
	tr := newTestRelay(t, keepaliveOpts)
	dialHelper(t, testCtx(t), tr.url) // never waits for the supporter
	waitNoChannels(t, tr.srv)
}

func TestRelayKeepaliveKeepsLivePeers(t *testing.T) {
	tr := newTestRelay(t, keepaliveOpts)
	ctx := testCtx(t)
	helper, supporter := pair(t, ctx, tr)
	got := make(chan []byte, 1)
	go func() { // reading answers the relay's pings
		b, err := supporter.ReadMessage(ctx)
		if err != nil {
			b = []byte("error: " + err.Error())
		}
		got <- b
	}()
	helperRead := make(chan error, 1)
	go func() {
		_, err := helper.ReadMessage(ctx)
		helperRead <- err
	}()
	time.Sleep(time.Second) // 20 ping intervals
	if n := tr.srv.channelCount(); n != 1 {
		t.Fatalf("relay holds %d channels, want the live one", n)
	}
	if err := helper.WriteMessage(ctx, []byte("still here")); err != nil {
		t.Fatal(err)
	}
	if b := <-got; string(b) != "still here" {
		t.Fatalf("supporter got %q", b)
	}
	select {
	case err := <-helperRead:
		t.Fatalf("helper read ended: %v", err)
	default:
	}
}
