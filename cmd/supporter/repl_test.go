package main

import (
	"bytes"
	"context"
	"io"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

type fakeSession struct {
	mu      sync.Mutex
	scripts []string
	ended   int
	started chan struct{}
}

func (f *fakeSession) Run(ctx context.Context, script string, _ time.Duration, _ string) (proto.Result, error) {
	f.mu.Lock()
	f.scripts = append(f.scripts, script)
	f.mu.Unlock()
	if strings.HasPrefix(script, "block") {
		f.started <- struct{}{}
		<-ctx.Done()
		return proto.Result{}, ctx.Err()
	}
	return proto.Result{Stdout: "out:" + script + "\n", Stderr: "e1\r\ne2\r\n", ExitCode: 2}, nil
}

func (f *fakeSession) End(context.Context) error {
	f.mu.Lock()
	f.ended++
	f.mu.Unlock()
	return nil
}

func (f *fakeSession) snapshot() ([]string, int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.scripts...), f.ended
}

func runRepl(t *testing.T, input string) (*fakeSession, string) {
	t.Helper()
	s := &fakeSession{started: make(chan struct{}, 1)}
	var out bytes.Buffer
	if err := repl(strings.NewReader(input), &out, s, make(chan struct{})); err != nil {
		t.Fatal(err)
	}
	return s, out.String()
}

func TestReplTerminators(t *testing.T) {
	s, out := runRepl(t, "Get-Date\n.\nline1\nline2\n\n\n\nexit\nnever\n.\n")
	scripts, ended := s.snapshot()
	if len(scripts) != 2 || scripts[0] != "Get-Date" || scripts[1] != "line1\nline2" || ended != 1 {
		t.Fatalf("scripts = %q ended = %d", scripts, ended)
	}
	for _, want := range []string{"out:Get-Date", "exit code 2", "stderr: e1\n", "stderr: e2\n"} {
		if !strings.Contains(out, want) {
			t.Errorf("output lacks %q:\n%s", want, out)
		}
	}
}

func TestReplPendingScriptRunsAtEOF(t *testing.T) {
	s, out := runRepl(t, "Get-Date")
	scripts, ended := s.snapshot()
	if len(scripts) != 1 || scripts[0] != "Get-Date" || ended != 1 || !strings.Contains(out, "exit code 2") {
		t.Fatalf("scripts = %q ended = %d out:\n%s", scripts, ended, out)
	}
}

func TestReplInterruptCancelsOnlyTheRun(t *testing.T) {
	s := &fakeSession{started: make(chan struct{}, 1)}
	pr, pw := io.Pipe()
	var out bytes.Buffer
	ints := make(chan struct{}, 1)
	done := make(chan error, 1)
	go func() { done <- repl(pr, &out, s, ints) }()

	io.WriteString(pw, "block\n.\n")
	<-s.started
	ints <- struct{}{}
	io.WriteString(pw, "Get-Date\n.\n")
	pw.Close()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("repl did not finish")
	}
	scripts, ended := s.snapshot()
	if len(scripts) != 2 || scripts[1] != "Get-Date" || ended != 1 {
		t.Fatalf("scripts = %q ended = %d", scripts, ended)
	}
	if o := out.String(); !strings.Contains(o, "Interrupted.") || !strings.Contains(o, "out:Get-Date") {
		t.Fatalf("output:\n%s", o)
	}
}

func TestReplInterruptAtPromptEndsSession(t *testing.T) {
	s := &fakeSession{}
	pr, pw := io.Pipe()
	defer pw.Close()
	ints := make(chan struct{}, 1)
	ints <- struct{}{}
	var out bytes.Buffer
	done := make(chan error, 1)
	go func() { done <- repl(pr, &out, s, ints) }()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("repl did not end")
	}
	if _, ended := s.snapshot(); ended != 1 {
		t.Fatalf("ended = %d, want 1", ended)
	}
}
