package secure

import (
	"context"
	"errors"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/transport"
)

type handshakeResult struct {
	ch  *Channel
	err error
}

// pair runs both handshakes concurrently over the given connections.
func pair(ctx context.Context, h, s transport.MsgConn, helperSecret, supporterSecret string) (handshakeResult, handshakeResult) {
	hc := make(chan handshakeResult, 1)
	go func() {
		ch, err := Handshake(ctx, h, RoleHelper, helperSecret)
		hc <- handshakeResult{ch, err}
	}()
	ch, err := Handshake(ctx, s, RoleSupporter, supporterSecret)
	return <-hc, handshakeResult{ch, err}
}

func testCtx(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestHandshakeSameSecret(t *testing.T) {
	ctx := testCtx(t)
	a, b := transport.Pipe()
	h, s := pair(ctx, a, b, "1355", "1355")
	if h.err != nil || s.err != nil {
		t.Fatalf("handshake: helper %v, supporter %v", h.err, s.err)
	}
	defer h.ch.Close()
	defer s.ch.Close()

	for i, dir := range []struct{ from, to *Channel }{{h.ch, s.ch}, {s.ch, h.ch}, {h.ch, s.ch}} {
		if err := dir.from.Send(ctx, []byte("Gerät")); err != nil {
			t.Fatalf("send %d: %v", i, err)
		}
		got, err := dir.to.Recv(ctx)
		if err != nil || string(got) != "Gerät" {
			t.Fatalf("recv %d = %q, %v", i, got, err)
		}
	}
}

func TestHandshakeWrongSecret(t *testing.T) {
	ctx := testCtx(t)
	a, b := transport.Pipe()
	defer a.Close()
	defer b.Close()
	h, s := pair(ctx, a, b, "1355", "1356")
	if !errors.Is(h.err, ErrWrongCode) {
		t.Errorf("helper err = %v, want ErrWrongCode", h.err)
	}
	if !errors.Is(s.err, ErrWrongCode) {
		t.Errorf("supporter err = %v, want ErrWrongCode", s.err)
	}
}

func TestChannelRejectsOversize(t *testing.T) {
	ctx := testCtx(t)
	a, b := transport.Pipe()
	h, s := pair(ctx, a, b, "0000", "0000")
	if h.err != nil || s.err != nil {
		t.Fatalf("handshake: helper %v, supporter %v", h.err, s.err)
	}
	defer h.ch.Close()
	defer s.ch.Close()

	if err := h.ch.Send(ctx, make([]byte, MaxPlaintext+1)); !errors.Is(err, ErrTooLarge) {
		t.Fatalf("Send oversize err = %v, want ErrTooLarge", err)
	}
	// The channel stays usable after a rejected Send.
	if err := h.ch.Send(ctx, make([]byte, MaxPlaintext)); err != nil {
		t.Fatalf("Send max: %v", err)
	}
	got, err := s.ch.Recv(ctx)
	if err != nil || len(got) != MaxPlaintext {
		t.Fatalf("Recv max = %d bytes, %v", len(got), err)
	}
}

// tamperConn flips one byte of every message it reads once armed.
type tamperConn struct {
	transport.MsgConn
	armed  atomic.Bool
	closed atomic.Bool
}

func (c *tamperConn) ReadMessage(ctx context.Context) ([]byte, error) {
	b, err := c.MsgConn.ReadMessage(ctx)
	if err == nil && c.armed.Load() && len(b) > 0 {
		b[len(b)-1] ^= 0x01
	}
	return b, err
}

func (c *tamperConn) Close() error {
	c.closed.Store(true)
	return c.MsgConn.Close()
}

func TestTamperedFrameFails(t *testing.T) {
	ctx := testCtx(t)
	a, b := transport.Pipe()
	tc := &tamperConn{MsgConn: b}
	h, s := pair(ctx, a, tc, "4242", "4242")
	if h.err != nil || s.err != nil {
		t.Fatalf("handshake: helper %v, supporter %v", h.err, s.err)
	}
	defer h.ch.Close()

	tc.armed.Store(true)
	if err := h.ch.Send(ctx, []byte("Get-Date")); err != nil {
		t.Fatal(err)
	}
	if got, err := s.ch.Recv(ctx); err == nil {
		t.Fatalf("Recv of tampered frame = %q, want error", got)
	}
	if !tc.closed.Load() {
		t.Error("underlying connection not closed after auth failure")
	}

	// The channel is dead: an intact frame must not be accepted afterwards.
	tc.armed.Store(false)
	_ = h.ch.Send(ctx, []byte("again"))
	if got, err := s.ch.Recv(ctx); err == nil {
		t.Fatalf("Recv after failure = %q, want error", got)
	}
}

// replayConn delivers the first message it reads twice.
type replayConn struct {
	transport.MsgConn
	armed atomic.Bool
	dup   []byte
}

func (c *replayConn) ReadMessage(ctx context.Context) ([]byte, error) {
	if c.dup != nil {
		b := c.dup
		c.dup = nil
		return b, nil
	}
	b, err := c.MsgConn.ReadMessage(ctx)
	if err == nil && c.armed.Load() {
		c.armed.Store(false)
		c.dup = append([]byte(nil), b...)
	}
	return b, err
}

func TestReplayedFrameFails(t *testing.T) {
	ctx := testCtx(t)
	a, b := transport.Pipe()
	rc := &replayConn{MsgConn: b}
	h, s := pair(ctx, a, rc, "4242", "4242")
	if h.err != nil || s.err != nil {
		t.Fatalf("handshake: helper %v, supporter %v", h.err, s.err)
	}
	defer h.ch.Close()
	defer s.ch.Close()

	rc.armed.Store(true)
	if err := h.ch.Send(ctx, []byte("Get-Date")); err != nil {
		t.Fatal(err)
	}
	if got, err := s.ch.Recv(ctx); err != nil || string(got) != "Get-Date" {
		t.Fatalf("first Recv = %q, %v", got, err)
	}
	if got, err := s.ch.Recv(ctx); err == nil {
		t.Fatalf("Recv of replayed frame = %q, want error", got)
	}
}
