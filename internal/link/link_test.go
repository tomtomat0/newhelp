package link

import (
	"context"
	"encoding/json"
	"errors"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/transport"
)

func pair(t *testing.T, ha, hb func(context.Context, proto.Envelope) (string, any)) (*Conn, *Conn, context.Context) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	t.Cleanup(cancel)
	x, y := transport.Pipe()
	a, b := NewConn(x, ha), NewConn(y, hb)
	go a.Run(ctx)
	go b.Run(ctx)
	t.Cleanup(func() { a.Close(); b.Close() })
	return a, b, ctx
}

func TestConnRequestReply(t *testing.T) {
	a, _, ctx := pair(t, nil, func(ctx context.Context, env proto.Envelope) (string, any) {
		switch env.Type {
		case TAskAllow:
			var q AskAllow
			json.Unmarshal(env.Body, &q)
			return TAnswer, Answer{Yes: q.Supporter == "Tom"}
		case TCapture:
			return TError, proto.Error{Message: "no screen"}
		}
		return "", nil
	})

	env, err := a.Request(ctx, TAskAllow, AskAllow{Supporter: "Tom", Mode: proto.ModeAuto})
	if err != nil || env.Type != TAnswer {
		t.Fatalf("Request = %+v, %v", env, err)
	}
	var ans Answer
	if json.Unmarshal(env.Body, &ans); !ans.Yes {
		t.Fatalf("answer = %+v, want yes", ans)
	}
	// Two requests at once get their own replies.
	done := make(chan bool, 2)
	for _, name := range []string{"Tom", "Anna"} {
		go func(name string) {
			env, err := a.Request(ctx, TAskAllow, AskAllow{Supporter: name})
			var ans Answer
			json.Unmarshal(env.Body, &ans)
			done <- err == nil && ans.Yes == (name == "Tom")
		}(name)
	}
	for range 2 {
		if !<-done {
			t.Fatal("a concurrent request got the wrong reply")
		}
	}
	// An error reply is an error.
	_, err = a.Request(ctx, TCapture, nil)
	var re *RemoteError
	if !errors.As(err, &re) || re.Message != "no screen" {
		t.Fatalf("error reply: err = %v, want RemoteError{no screen}", err)
	}
}

func TestConnNotify(t *testing.T) {
	got := make(chan proto.Envelope, 4)
	a, _, ctx := pair(t, nil, func(ctx context.Context, env proto.Envelope) (string, any) {
		got <- env
		return TAck, nil // no ID: no reply is sent
	})
	if err := a.Notify(TStatus, Status{Supporter: "Tom", Connected: true}); err != nil {
		t.Fatal(err)
	}
	if err := a.Notify(TActivity, Activity{Line: "10:00  Checked: disk"}); err != nil {
		t.Fatal(err)
	}
	env := <-got
	var st Status
	json.Unmarshal(env.Body, &st)
	if env.Type != TStatus || env.ID != "" || st.Supporter != "Tom" || !st.Connected {
		t.Fatalf("first = %+v %+v", env, st)
	}
	if env := <-got; env.Type != TActivity {
		t.Fatalf("second = %+v, want activity (in order)", env)
	}
	select {
	case <-ctx.Done():
	case <-time.After(50 * time.Millisecond):
	}
	select {
	case env := <-got:
		t.Fatalf("unexpected %+v", env)
	default:
	}
}

func TestConnClosedWaiters(t *testing.T) {
	asked := make(chan struct{})
	a, b, ctx := pair(t, nil, func(ctx context.Context, env proto.Envelope) (string, any) {
		close(asked)
		return "", nil // never answers
	})
	errc := make(chan error, 1)
	go func() {
		_, err := a.Request(ctx, TSummary, Summary{ID: "1"})
		errc <- err
	}()
	<-asked
	b.Close()
	select {
	case err := <-errc:
		if !errors.Is(err, ErrClosed) {
			t.Fatalf("err = %v, want ErrClosed", err)
		}
	case <-ctx.Done():
		t.Fatal("waiter not released when the connection closed")
	}
	// Later requests fail at once.
	if _, err := a.Request(ctx, TCapture, nil); !errors.Is(err, ErrClosed) {
		t.Fatalf("after close: err = %v, want ErrClosed", err)
	}
	if err := a.Notify(TStatus, Status{}); err == nil {
		t.Fatal("Notify after close succeeded")
	}
}

func TestConnRequestContext(t *testing.T) {
	a, _, ctx := pair(t, nil, func(ctx context.Context, env proto.Envelope) (string, any) { return "", nil })
	rctx, cancel := context.WithTimeout(ctx, 30*time.Millisecond)
	defer cancel()
	if _, err := a.Request(rctx, TCapture, nil); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("err = %v, want deadline exceeded", err)
	}
	// The connection is still usable.
	if err := a.Notify(TStatus, Status{}); err != nil {
		t.Fatal(err)
	}
}

func TestConnReplyLater(t *testing.T) {
	var b *Conn
	ids := make(chan string, 1)
	a, b, ctx := pair(t, nil, func(ctx context.Context, env proto.Envelope) (string, any) {
		ids <- env.ID
		return "", nil
	})
	go func() {
		id := <-ids
		b.Reply(id, TAck, nil)
	}()
	env, err := a.Request(ctx, TTurnOff, nil)
	if err != nil || env.Type != TAck {
		t.Fatalf("Request = %+v, %v", env, err)
	}
}
