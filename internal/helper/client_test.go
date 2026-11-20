package helper

import (
	"context"
	"errors"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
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
}

func newClientRig(t *testing.T, opts relay.Options) *clientRig {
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
		codes: make(chan string, 10),
		done:  make(chan error, 1),
		ui:    &fakeUI{allow: true},
	}
	d := Deps{Exec: &fakeExec{stdout: "out"}, Classify: &fakeClassifier{ok: true}, UI: r.ui, Info: testInfo}
	go func() { r.done <- RunClient(ctx, ts.URL, d, func(code string) { r.codes <- code }) }()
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

func clientCtx(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestRunClientNewCodeAfterWrongCode(t *testing.T) {
	r := newClientRig(t, relay.Options{})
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
	second := r.nextCode()
	if second == first {
		t.Fatalf("second code %q equals the first", second)
	}
	if _, _, err := proto.ParseCode(second); err != nil {
		t.Fatalf("second code %q: %v", second, err)
	}
}

func TestRunClientNewCodeAfterExpiry(t *testing.T) {
	r := newClientRig(t, relay.Options{CodeTTL: 100 * time.Millisecond, Now: time.Now})
	first := r.nextCode()
	if second := r.nextCode(); second == first {
		t.Fatalf("second code %q equals the first", second)
	}
}

func TestRunClientServes(t *testing.T) {
	r := newClientRig(t, relay.Options{})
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
