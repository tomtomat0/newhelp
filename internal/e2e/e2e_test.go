// Package e2e tests the relay, helper and supporter together: a real relay
// (httptest), the real encrypted channel, helper.RunClient and
// supporter.Manager, with fake PowerShell and fake dialogs.
package e2e

import (
	"bytes"
	"context"
	"errors"
	"io"
	"log"
	"net"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

var info = proto.Hello{Computer: "OMA-PC", User: "oma", OSVersion: "Windows 11", Lang: "de"}

// echoExec returns the script it was given, or blocks until cancelled.
type echoExec struct {
	block   bool
	started chan struct{}
}

func (e *echoExec) Run(ctx context.Context, script string, _ time.Duration) (helper.ExecResult, error) {
	if e.started != nil {
		e.started <- struct{}{}
	}
	if e.block {
		<-ctx.Done()
		return helper.ExecResult{}, ctx.Err()
	}
	return helper.ExecResult{Stdout: "echo: " + script}, nil
}

type readOnly struct{}

func (readOnly) ReadOnly(context.Context, string) (bool, string, error) { return true, "", nil }

type allowUI struct{}

func (allowUI) AskAllow(string, proto.Mode) bool     { return true }
func (allowUI) Activity(helper.ActivityKind, string) {}
func (allowUI) Ended(string)                         {}

type supervised struct{}

func (supervised) ChooseMode(context.Context) (proto.Mode, error) { return proto.ModeSupervised, nil }
func (supervised) Approve(context.Context, string, string, string, string) (bool, error) {
	return false, nil
}

// tap is a TCP proxy that records every byte in both directions.
type tap struct {
	ln net.Listener
	mu sync.Mutex
	b  bytes.Buffer
}

func newTap(t *testing.T, target string) *tap {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	p := &tap{ln: ln}
	t.Cleanup(func() { ln.Close() })
	go func() {
		for {
			in, err := ln.Accept()
			if err != nil {
				return
			}
			out, err := net.Dial("tcp", target)
			if err != nil {
				in.Close()
				continue
			}
			go func() { io.Copy(io.MultiWriter(out, p), in); out.Close() }()
			go func() { io.Copy(io.MultiWriter(in, p), out); in.Close() }()
		}
	}()
	return p
}

func (p *tap) Write(b []byte) (int, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.b.Write(b)
}

func (p *tap) Bytes() []byte {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]byte(nil), p.b.Bytes()...)
}

// rig is a relay with a supporter account, reachable at URL (through a tap).
type rig struct {
	t     *testing.T
	URL   string
	token string
	tap   *tap
}

func newRig(t *testing.T) *rig {
	t.Helper()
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
	p := newTap(t, ts.Listener.Addr().String())
	return &rig{t: t, URL: "http://" + p.ln.Addr().String(), token: token, tap: p}
}

// helperRun is one helper.RunClient.
type helperRun struct {
	codes chan string
	done  chan error
	stop  context.CancelFunc
}

func (r *rig) startHelper(exec helper.Executor) *helperRun {
	r.t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	h := &helperRun{codes: make(chan string, 10), done: make(chan error, 1), stop: cancel}
	d := helper.Deps{
		Exec: exec, Classify: readOnly{}, UI: allowUI{}, Info: info,
		After: func(time.Duration) <-chan time.Time { return time.After(10 * time.Millisecond) },
	}
	go func() {
		h.done <- helper.RunClient(ctx, r.URL, d, func(c string) { h.codes <- c })
	}()
	r.t.Cleanup(func() {
		cancel()
		select {
		case <-h.done:
		case <-time.After(5 * time.Second):
			r.t.Error("helper did not stop")
		}
	})
	return h
}

func (h *helperRun) code(t *testing.T) string {
	t.Helper()
	select {
	case c := <-h.codes:
		return c
	case <-time.After(5 * time.Second):
		t.Fatal("helper showed no code")
		return ""
	}
}

func (r *rig) manager() *supporter.Manager {
	m := supporter.NewManager(&supporter.Client{RelayURL: r.URL, Token: r.token, Approver: supervised{}})
	r.t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})
	return m
}

func ctx5(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestE2EHappyPath(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.manager()

	id, hello, err := m.Connect(ctx5(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	if hello.Computer != "OMA-PC" || hello.Mode != proto.ModeSupervised {
		t.Fatalf("hello = %+v", hello)
	}
	s, err := m.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	res, err := s.Run(ctx5(t), "Get-Date", 10*time.Second)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if res.Stdout != "echo: Get-Date" {
		t.Fatalf("result = %+v", res)
	}
}

func TestE2EWrongCode(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.manager()

	first := h.code(t)
	channel, secret, err := proto.ParseCode(first)
	if err != nil {
		t.Fatal(err)
	}
	wrong := proto.FormatCode(channel, proto.NewSecret())
	if wrong == first {
		wrong = proto.FormatCode(channel, secret+"x")
	}
	_, _, err = m.Connect(ctx5(t), wrong)
	if err == nil || !errors.Is(err, secure.ErrWrongCode) || !strings.Contains(err.Error(), "wrong code") {
		t.Fatalf("Connect with a wrong code: err = %v, want wrong code", err)
	}

	second := h.code(t)
	if second == first {
		t.Fatalf("helper showed the burnt code %q again", first)
	}
	id, _, err := m.Connect(ctx5(t), second)
	if err != nil {
		t.Fatalf("Connect with the new code: %v", err)
	}
	s, _ := m.Get(id)
	if res, err := s.Run(ctx5(t), "Get-Date", 0); err != nil || res.Stdout != "echo: Get-Date" {
		t.Fatalf("Run = %+v, %v", res, err)
	}
}

func TestE2EHelperGoneMidCommand(t *testing.T) {
	r := newRig(t)
	exec := &echoExec{block: true, started: make(chan struct{}, 1)}
	h := r.startHelper(exec)
	m := r.manager()
	id, _, err := m.Connect(ctx5(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Start-Sleep 600", 0)
		errc <- err
	}()
	<-exec.started
	h.stop()
	select {
	case err := <-errc:
		if !errors.Is(err, supporter.ErrSessionEnded) {
			t.Fatalf("Run error = %v, want ErrSessionEnded", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return within 5 s of the helper going away")
	}
}

func TestE2ERelayCannotRead(t *testing.T) {
	const script = `Write-Output "Gerät: Lautsprecher"`
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.manager()
	id, _, err := m.Connect(ctx5(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)
	res, err := s.Run(ctx5(t), script, 0)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if !strings.Contains(res.Stdout, "Gerät") {
		t.Fatalf("result = %+v: the script text did not make the round trip", res)
	}
	if err := m.End(ctx5(t), id); err != nil {
		t.Fatalf("End: %v", err)
	}

	seen := r.tap.Bytes()
	if len(seen) < 100 {
		t.Fatalf("tap saw only %d bytes: not tapping the traffic", len(seen))
	}
	for _, needle := range []string{"Gerät", "Lautsprecher", "Write-Output", "OMA-PC", "echo:"} {
		if bytes.Contains(seen, []byte(needle)) {
			t.Errorf("the relay's connection carried %q in clear", needle)
		}
	}
}
