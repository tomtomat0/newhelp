package supporter

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/version"
)

var testInfo = proto.Hello{Computer: "OMA-PC", User: "oma", OSVersion: "Windows 11", Lang: "de"}

// fakeExec is the helper's executor. If block is set, Run waits until its
// context ends; if release is set, it waits until release is closed (or
// its context ends).
type fakeExec struct {
	stdout  string
	err     error
	block   bool
	delay   time.Duration
	release chan struct{}

	mu      sync.Mutex
	scripts []string
	started chan struct{}
}

func (f *fakeExec) Run(ctx context.Context, script string, timeout time.Duration) (helper.ExecResult, error) {
	f.mu.Lock()
	f.scripts = append(f.scripts, script)
	block := f.block
	f.mu.Unlock()
	if f.started != nil {
		f.started <- struct{}{}
	}
	if block {
		<-ctx.Done()
		return helper.ExecResult{}, ctx.Err()
	}
	if f.release != nil {
		select {
		case <-f.release:
		case <-ctx.Done():
			return helper.ExecResult{}, ctx.Err()
		}
	}
	time.Sleep(f.delay)
	if f.err != nil {
		return helper.ExecResult{}, f.err
	}
	return helper.ExecResult{Stdout: f.stdout, ExitCode: 3}, nil
}

func (f *fakeExec) setBlock(on bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.block = on
}

func (f *fakeExec) Scripts() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.scripts...)
}

// fakeClassifier calls every script read-only if ok, else a change.
type fakeClassifier struct{ ok bool }

func (f fakeClassifier) ReadOnly(context.Context, string) (bool, string, error) {
	if f.ok {
		return true, "", nil
	}
	return false, "it restarts a service", nil
}

// fakeUI is the helpee. If hold is set, AskAllow waits until it is closed or
// ctx ends.
type fakeUI struct {
	allow    bool
	hold     chan struct{}
	screenOn bool // screen view is on; AskScreenView answers it too

	mu    sync.Mutex
	ended []string
}

func (u *fakeUI) AskAllow(ctx context.Context, _ string, _ proto.Mode) bool {
	if u.hold != nil {
		select {
		case <-u.hold:
		case <-ctx.Done():
			return false
		}
	}
	return u.allow
}
func (u *fakeUI) Activity(helper.ActivityKind, string)               {}
func (u *fakeUI) Ended(reason string)                                { u.mu.Lock(); u.ended = append(u.ended, reason); u.mu.Unlock() }
func (u *fakeUI) ScreenViewOn() bool                                 { return u.screenOn }
func (u *fakeUI) AskScreenView(context.Context, string, string) bool { return u.screenOn }
func (u *fakeUI) ModeChanged(proto.Mode)                             {}
func (u *fakeUI) Endeds() []string {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]string(nil), u.ended...)
}

var _ helper.UI = (*fakeUI)(nil)

// fakeApprover is the human supporter.
type fakeApprover struct {
	mode     proto.Mode
	modeErr  error
	approve  bool
	approErr error
	// onChoose and onApprove, if set, run when the human is asked.
	onChoose, onApprove func()
	// confirm and confirmErr answer ConfirmPermanent.
	confirm    bool
	confirmErr error

	mu    sync.Mutex
	calls []Approval
	perms []PermanentRequest
}

func (a *fakeApprover) ConfirmPermanent(_ context.Context, r PermanentRequest) (bool, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.perms = append(a.perms, r)
	return a.confirm, a.confirmErr
}

func (a *fakeApprover) Perms() []PermanentRequest {
	a.mu.Lock()
	defer a.mu.Unlock()
	return append([]PermanentRequest(nil), a.perms...)
}

func (a *fakeApprover) ChooseMode(context.Context) (proto.Mode, error) {
	if a.onChoose != nil {
		a.onChoose()
	}
	return a.mode, a.modeErr
}

func (a *fakeApprover) Approve(_ context.Context, ap Approval) (bool, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.calls = append(a.calls, ap)
	if a.onApprove != nil {
		a.onApprove()
	}
	return a.approve, a.approErr
}

func (a *fakeApprover) Calls() []Approval {
	a.mu.Lock()
	defer a.mu.Unlock()
	return append([]Approval(nil), a.calls...)
}

// rig is an in-process relay plus a supporter account on it.
type rig struct {
	t     *testing.T
	ts    *httptest.Server
	token string
}

func newRig(t *testing.T) *rig {
	t.Helper()
	return newRigWith(t, relay.Options{})
}

func newRigWith(t *testing.T, opts relay.Options) *rig {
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
	return &rig{t: t, ts: ts, token: token}
}

// helpee is one helper.RunClient on the rig's relay.
type helpee struct {
	code string
	exec *fakeExec
	ui   *fakeUI
	done chan error
	stop context.CancelFunc
}

func (r *rig) helpee(exec *fakeExec, cls fakeClassifier, ui *fakeUI) *helpee {
	r.t.Helper()
	h := r.helpeeUI(exec, cls, ui)
	h.ui = ui
	return h
}

// helpeeUI is helpee with any helpee UI; the result's ui field is nil.
func (r *rig) helpeeUI(exec *fakeExec, cls fakeClassifier, ui helper.UI) *helpee {
	r.t.Helper()
	return r.helpeeDeps(helper.Deps{Exec: exec, Classify: cls, UI: ui})
}

// helpeeDeps is helpee with any helper dependencies; Info is set to
// testInfo, and the result's ui field is nil.
func (r *rig) helpeeDeps(d helper.Deps) *helpee {
	r.t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	exec, _ := d.Exec.(*fakeExec)
	h := &helpee{exec: exec, done: make(chan error, 1), stop: cancel}
	codes := make(chan string, 10)
	d.Info = testInfo
	go func() {
		h.done <- helper.RunClient(ctx, r.ts.URL, d, func(c string) {
			select {
			case codes <- c:
			default:
			}
		})
	}()
	r.t.Cleanup(func() {
		cancel()
		select {
		case <-h.done:
		case <-time.After(5 * time.Second):
			r.t.Error("helper did not stop")
		}
	})
	select {
	case h.code = <-codes:
	case <-time.After(5 * time.Second):
		r.t.Fatal("helper showed no code")
	}
	return h
}

func (r *rig) client(a Approver, audit io.Writer) *Client {
	return &Client{RelayURL: r.ts.URL, Token: r.token, Approver: a, Audit: audit}
}

func ctx5(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	t.Cleanup(cancel)
	return ctx
}

// connect connects c to h and ends the session at cleanup.
func connect(t *testing.T, c *Client, h *helpee) *Session {
	t.Helper()
	s, err := c.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	t.Cleanup(func() { s.End(context.Background()) })
	return s
}

func TestConnectHello(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)

	want := testInfo
	want.Mode = proto.ModeSupervised
	want.Version = version.Version
	want.Caps = proto.LegacyCaps
	if got := s.Hello(); !reflect.DeepEqual(got, want) {
		t.Fatalf("Hello() = %+v, want %+v", got, want)
	}
}

func TestConnectDenied(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: false})
	_, err := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil).Connect(ctx5(t), h.code)
	if !errors.Is(err, ErrDenied) {
		t.Fatalf("Connect error = %v, want ErrDenied", err)
	}
}

func TestConnectErrors(t *testing.T) {
	r := newRig(t)
	c := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil)
	if _, err := c.Connect(ctx5(t), "12ab"); !errors.Is(err, proto.ErrBadCode) {
		t.Errorf("bad code: err = %v, want ErrBadCode", err)
	}
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	c.Token = "wrong"
	if _, err := c.Connect(ctx5(t), h.code); !errors.Is(err, relay.ErrBadToken) {
		t.Errorf("bad token: err = %v, want ErrBadToken", err)
	}
}

func TestRunReadOnly(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "hello"}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeSupervised}
	s := connect(t, r.client(a, nil), h)

	res, err := s.Run(ctx5(t), "Get-Date", 10*time.Second, "")
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if res.Stdout != "hello" || res.ExitCode != 3 {
		t.Fatalf("result = %+v", res)
	}
	if n := len(a.Calls()); n != 0 {
		t.Fatalf("Approve called %d times for a read-only script", n)
	}
}

func TestRunApprovalFlow(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "restarted"}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeSupervised, approve: true}
	s := connect(t, r.client(a, nil), h)
	script := "Restart-Service Spooler\n# ünïcode"

	res, err := s.Run(ctx5(t), script, 0, "")
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if res.Stdout != "restarted" {
		t.Fatalf("result = %+v", res)
	}
	calls := a.Calls()
	if len(calls) != 1 {
		t.Fatalf("Approve called %d times, want 1", len(calls))
	}
	if c := calls[0]; c.Body != script || c.Computer != "OMA-PC" || c.Reason != "it restarts a service" ||
		c.Action != "run a PowerShell script" || c.SessionID != s.id {
		t.Fatalf("Approve(%+v)", c)
	}
	if got := exec.Scripts(); len(got) != 1 || got[0] != script {
		t.Fatalf("executor ran %q", got)
	}
}

func TestRunApprovalDeclined(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeSupervised, approve: false}
	s := connect(t, r.client(a, nil), h)

	if _, err := s.Run(ctx5(t), "Remove-Item C:\\x", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("Run error = %v, want ErrApprovalDeclined", err)
	}
	if got := exec.Scripts(); len(got) != 0 {
		t.Fatalf("executor ran %q", got)
	}
}

func TestAutoModeSkipsApprover(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "done"}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeAuto}
	s := connect(t, r.client(a, nil), h)
	if s.Hello().Mode != proto.ModeAuto {
		t.Fatalf("mode = %q, want auto", s.Hello().Mode)
	}
	if _, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, ""); err != nil {
		t.Fatalf("Run: %v", err)
	}
	if n := len(a.Calls()); n != 0 {
		t.Fatalf("Approve called %d times in auto mode", n)
	}
}

func TestApproverErrorsFailClosed(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeAuto, modeErr: errors.New("no dialog"), approve: true, approErr: errors.New("no dialog")}
	s := connect(t, r.client(a, nil), h)
	if s.Hello().Mode != proto.ModeSupervised {
		t.Fatalf("mode = %q after ChooseMode failed, want supervised", s.Hello().Mode)
	}
	if _, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("Run error = %v, want ErrApprovalDeclined", err)
	}
	if got := exec.Scripts(); len(got) != 0 {
		t.Fatalf("executor ran %q", got)
	}
}

func TestRunHelperError(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{err: errors.New("powershell missing")}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	_, err := s.Run(ctx5(t), "Get-Date", 0, "")
	if err == nil || !strings.Contains(err.Error(), "powershell missing") || errors.Is(err, ErrSessionEnded) {
		t.Fatalf("Run error = %v, want the helper's message", err)
	}
}

func TestRunSerialises(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "ok", delay: 100 * time.Millisecond}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)

	errs := make(chan error, 3)
	for range 3 {
		go func() {
			_, err := s.Run(ctx5(t), "Get-Date", 0, "")
			errs <- err
		}()
	}
	for range 3 {
		if err := <-errs; err != nil {
			t.Errorf("Run: %v", err)
		}
	}
	if n := len(exec.Scripts()); n != 3 {
		t.Fatalf("executor ran %d scripts, want 3", n)
	}
}

func TestConnectHelpeeDoesNotAnswer(t *testing.T) {
	old := helloTimeout
	helloTimeout = 200 * time.Millisecond
	t.Cleanup(func() { helloTimeout = old })

	r := newRig(t)
	ui := &fakeUI{allow: true, hold: make(chan struct{})}
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, ui)
	_, err := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil).Connect(ctx5(t), h.code)
	if !errors.Is(err, ErrNoAnswer) || err.Error() != "helpee did not answer" {
		t.Fatalf("Connect error = %v, want ErrNoAnswer", err)
	}
	close(ui.hold) // the helpee allows too late: the helper sees the end
	select {
	case err := <-h.done:
		if err != nil {
			t.Fatalf("helper returned %v", err)
		}
		h.done <- nil
	case <-time.After(5 * time.Second):
		t.Fatal("helper did not see the end")
	}
}

func TestRunCancelledDoesNotMakeNextRunBusy(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "ok", delay: 300 * time.Millisecond}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)

	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	if _, err := s.Run(ctx, "Get-Date", 0, ""); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("first Run error = %v, want DeadlineExceeded", err)
	}
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); err != nil {
		t.Fatalf("second Run: %v", err)
	}
}

// tcpProxy forwards to target until kill drops every connection.
type tcpProxy struct {
	ln    net.Listener
	mu    sync.Mutex
	conns []net.Conn
}

func newTCPProxy(t *testing.T, target string) *tcpProxy {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	p := &tcpProxy{ln: ln}
	t.Cleanup(p.kill)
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
			p.mu.Lock()
			p.conns = append(p.conns, in, out)
			p.mu.Unlock()
			go func() { io.Copy(out, in); out.Close() }()
			go func() { io.Copy(in, out); in.Close() }()
		}
	}()
	return p
}

func (p *tcpProxy) kill() {
	p.ln.Close()
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, c := range p.conns {
		c.Close()
	}
}

func TestRunSessionEndedWhenConnectionDrops(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{block: true, started: make(chan struct{}, 1)}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	proxy := newTCPProxy(t, r.ts.Listener.Addr().String())
	c := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil)
	c.RelayURL = "http://" + proxy.ln.Addr().String()
	s := connect(t, c, h)

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	proxy.kill()
	select {
	case err := <-errc:
		if !errors.Is(err, ErrSessionEnded) {
			t.Fatalf("Run error = %v, want ErrSessionEnded", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return within 5 s of the connection dropping")
	}
	select {
	case <-s.readerDone:
	case <-time.After(5 * time.Second):
		t.Fatal("reader goroutine did not exit")
	}
}

func TestRunSessionEndedByHelper(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{block: true, started: make(chan struct{}, 1)}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	h.stop() // the helpee closes the helper
	select {
	case err := <-errc:
		if !errors.Is(err, ErrSessionEnded) {
			t.Fatalf("Run error = %v, want ErrSessionEnded", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return within 5 s of the helper ending")
	}
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); !errors.Is(err, ErrSessionEnded) {
		t.Fatalf("Run after end: %v, want ErrSessionEnded", err)
	}
}

func TestSessionEnd(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	if err := s.End(ctx5(t)); err != nil {
		t.Fatalf("End: %v", err)
	}
	select {
	case err := <-h.done:
		if err != nil {
			t.Fatalf("helper returned %v", err)
		}
		h.done <- nil // for cleanup
	case <-time.After(5 * time.Second):
		t.Fatal("helper did not see the end")
	}
	if got := h.ui.Endeds(); len(got) != 1 || got[0] != "ended by supporter" {
		t.Fatalf("helpee saw end reasons %q", got)
	}
	select {
	case <-s.readerDone:
	default:
		t.Fatal("reader still running after End")
	}
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); !errors.Is(err, ErrSessionEnded) {
		t.Fatalf("Run after End: %v, want ErrSessionEnded", err)
	}
}

func TestManagerIDs(t *testing.T) {
	r := newRig(t)
	h1 := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	h2 := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	m := NewManager(r.client(&fakeApprover{mode: proto.ModeSupervised}, nil))
	t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})

	id1, hello, err := m.Connect(ctx5(t), h1.code)
	if err != nil || id1 != "s1" || hello.Computer != "OMA-PC" {
		t.Fatalf("Connect 1 = %q, %+v, %v", id1, hello, err)
	}
	id2, _, err := m.Connect(ctx5(t), h2.code)
	if err != nil || id2 != "s2" {
		t.Fatalf("Connect 2 = %q, %v", id2, err)
	}
	list := m.List()
	if len(list) != 2 || list[0].ID != "s1" || list[1].ID != "s2" {
		t.Fatalf("List = %+v", list)
	}
	if i := list[0]; i.Computer != "OMA-PC" || i.User != "oma" || i.Mode != "supervised" || i.Started.IsZero() {
		t.Fatalf("List[0] = %+v", i)
	}
	if _, err := m.Get("s2"); err != nil {
		t.Fatalf("Get(s2): %v", err)
	}
	if err := m.End(ctx5(t), "s1"); err != nil {
		t.Fatalf("End(s1): %v", err)
	}
	if list := m.List(); len(list) != 1 || list[0].ID != "s2" {
		t.Fatalf("List after End = %+v", list)
	}
	if _, err := m.Get("s1"); err == nil {
		t.Fatal("Get(s1) after End succeeded")
	}
	if _, err := m.Get("s9"); err == nil {
		t.Fatal("Get(s9) succeeded")
	}
}

func TestConfigRoundTrip(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("APPDATA", dir)
	t.Setenv("HOME", dir)
	if !strings.HasPrefix(ConfigPath(), dir) {
		t.Fatalf("ConfigPath() = %q, want it under %q", ConfigPath(), dir)
	}
	if _, err := LoadConfig(); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("LoadConfig before save: %v, want ErrNotExist", err)
	}
	want := Config{RelayURL: "https://relay.example", Token: "secret-token"}
	if err := SaveConfig(want); err != nil {
		t.Fatalf("SaveConfig: %v", err)
	}
	got, err := LoadConfig()
	if err != nil || got != want {
		t.Fatalf("LoadConfig = %+v, %v; want %+v", got, err, want)
	}
	if runtime.GOOS != "windows" {
		fi, err := os.Stat(ConfigPath())
		if err != nil || fi.Mode().Perm() != 0o600 {
			t.Fatalf("config mode = %v, %v; want 0600", fi.Mode().Perm(), err)
		}
	}
	if filepath.Dir(AuditPath()) != filepath.Dir(ConfigPath()) {
		t.Fatalf("AuditPath() = %q, want next to %q", AuditPath(), ConfigPath())
	}
}

type auditLine struct {
	Time     string `json:"time"`
	Session  string `json:"session"`
	Computer string `json:"computer"`
	Mode     string `json:"mode"`
	Op       string `json:"op"`
	Script   string `json:"script"`
	Path     string `json:"path"`
	Bytes    *int64 `json:"bytes"`
	Approval string `json:"approval"`
	ExitCode *int   `json:"exit_code"`
	TimedOut bool   `json:"timed_out"`
	Error    string `json:"error"`
	Request  string `json:"request"`
	Outcome  string `json:"outcome"`
	Device   string `json:"device"`
}

func readAudit(t *testing.T, buf *bytes.Buffer) []auditLine {
	t.Helper()
	var out []auditLine
	for _, line := range strings.Split(strings.TrimSpace(buf.String()), "\n") {
		if line == "" {
			continue
		}
		var l auditLine
		if err := json.Unmarshal([]byte(line), &l); err != nil {
			t.Fatalf("audit line %q: %v", line, err)
		}
		if _, err := time.Parse(time.RFC3339, l.Time); err != nil {
			t.Fatalf("audit time %q: %v", l.Time, err)
		}
		out = append(out, l)
	}
	return out
}

func TestAuditLogsApproval(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{stdout: "ok"}, fakeClassifier{ok: false}, &fakeUI{allow: true})
	var buf bytes.Buffer
	m := NewManager(r.client(&fakeApprover{mode: proto.ModeSupervised, approve: true}, &buf))
	id, _, err := m.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { m.End(context.Background(), id) })
	s, err := m.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	script := "Restart-Service \"Spooler\"\r\n"
	if _, err := s.Run(ctx5(t), script, 0, ""); err != nil {
		t.Fatal(err)
	}
	lines := readAudit(t, &buf)
	if len(lines) != 1 {
		t.Fatalf("audit has %d lines, want 1:\n%s", len(lines), buf.String())
	}
	l := lines[0]
	if l.Session != "s1" || l.Computer != "OMA-PC" || l.Mode != "supervised" || l.Op != "run" || l.Script != script ||
		l.Approval != "given" || l.ExitCode == nil || *l.ExitCode != 3 || l.TimedOut || l.Error != "" {
		t.Fatalf("audit line = %+v", l)
	}
}

func TestAuditLogsDeclinedAndReadOnly(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{stdout: "ok"}, fakeClassifier{ok: false}, &fakeUI{allow: true})
	var buf bytes.Buffer
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised, approve: false}, &buf), h)
	s.Run(ctx5(t), "Remove-Item x", 0, "")

	h2 := r.helpee(&fakeExec{stdout: "ok"}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	s2 := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, &buf), h2)
	s2.Run(ctx5(t), "Get-Date", 0, "")

	lines := readAudit(t, &buf)
	if len(lines) != 2 {
		t.Fatalf("audit has %d lines, want 2:\n%s", len(lines), buf.String())
	}
	if l := lines[0]; l.Approval != "declined" || l.ExitCode != nil || l.Error == "" || l.Script != "Remove-Item x" {
		t.Fatalf("declined line = %+v", l)
	}
	if l := lines[1]; l.Approval != "not_needed" || l.ExitCode == nil || l.Error != "" {
		t.Fatalf("read-only line = %+v", l)
	}
}

func TestApprovalText(t *testing.T) {
	short := approvalText(runApproval("Restart-Service Spooler", "it restarts a service"))
	for _, want := range []string{"OMA-PC", "s1", "it restarts a service", "Restart-Service Spooler"} {
		if !strings.Contains(short, want) {
			t.Errorf("approval text lacks %q:\n%s", want, short)
		}
	}
	if strings.Contains(short, "truncated") {
		t.Errorf("short script marked truncated:\n%s", short)
	}

	line := strings.Repeat("ä", 49) + "\n"
	long := strings.Repeat(line, 30) + "TAIL" // 30 lines of 50 characters, then TAIL
	text := approvalText(runApproval(long, "r"))
	if !strings.Contains(text, long) || strings.Contains(text, "truncated") || strings.Contains(text, "Only") {
		t.Errorf("a 1500-character script is not shown whole:\n%s", text)
	}
}

// TestApprovalTextFullBody: the approval shows the whole script however
// many and however long its lines are, still escaped.
func TestApprovalTextFullBody(t *testing.T) {
	lines := numberedLines(70)
	lines[2] = "Remove-Item " + strings.Repeat("a", 288) // 300 characters
	lines[5] = "Get-Date \u202eetad-teG\x1b[2K"
	text := approvalText(runApproval(strings.Join(lines, "\n"), "r"))
	lines[5] = `Get-Date \u202eetad-teG\x1b[2K`
	if !strings.Contains(text, "Script (70 lines, 1.4 KB):\n"+strings.Join(lines, "\n")+"\n\nAllow this change?") {
		t.Errorf("approval text does not show all 70 lines in full:\n%s", text)
	}
	if strings.ContainsAny(text, "\u202e\x1b") {
		t.Errorf("bidi or control character not escaped:\n%s", text)
	}
	for _, unwanted := range []string{"Only", "truncated", "chars]", "Decline unless"} {
		if strings.Contains(text, unwanted) {
			t.Errorf("a whole script has %q:\n%s", unwanted, text)
		}
	}
}

// TestApprovalTextCollapsesLongBlanks: a long run of spaces or tabs cannot
// push the rest of a line out of view: it is shown as a marker.
func TestApprovalTextCollapsesLongBlanks(t *testing.T) {
	script := `Write-Output "ok"` + strings.Repeat(" ", 3000) + `; Remove-Item C:\ -Recurse -Force`
	text := approvalText(runApproval(script, "r"))
	if !strings.Contains(text, `Write-Output "ok"[3000 spaces]; Remove-Item C:\ -Recurse -Force`) || strings.Contains(text, "        ") {
		t.Errorf("3000 spaces not collapsed:\n%s", text)
	}
	if !strings.Contains(text, "Script (1 line, 3.0 KB):\n") {
		t.Errorf("title of a 3050-byte, one-line script:\n%s", text)
	}
	for in, want := range map[string]string{
		"a\t\t\t\t\t\t\t\tb":          "a[8 tabs]b",
		"a \t \t \t \t b":             "a[9 spaces and tabs]b",
		"a       b":                   "a       b", // 7 spaces stay
		"x = 1;       # seven\ny":     "x = 1;       # seven\ny",
		"        indented":            "        indented", // indentation up to 32 columns stays
		"\t\t\t\tindented":            "\t\t\t\tindented",
		strings.Repeat(" ", 32) + "x": strings.Repeat(" ", 32) + "x",
		strings.Repeat(" ", 33) + "x": "[33 spaces]x",
		"\t\t\t\t\tx":                 "[5 tabs]x",
		"a\n" + strings.Repeat(" ", 40) + "b\nc        d": "a\n[40 spaces]b\nc[8 spaces]d",
		"ok": "ok",
	} {
		if got := collapseBlanks(in); got != want {
			t.Errorf("collapseBlanks(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestApprovalTitle(t *testing.T) {
	for _, tc := range []struct {
		a    Approval
		want string
	}{
		{runApproval("Get-Date", "r"), "Script (1 line, 8 bytes):"},
		{runApproval("a\r\nb\nc", "r"), "Script (3 lines, 6 bytes):"},
		{runApproval(strings.Repeat("x", 1023), "r"), "Script (1 line, 1023 bytes):"},
		{runApproval(strings.Repeat("x\n", 3226), "r"), "Script (3227 lines, 6.3 KB):"},
		{Approval{Action: ActionWrite, Body: strings.Repeat("x", 3<<20)}, "File (1 line, 3.0 MB):"},
	} {
		if got := approvalTitle(tc.a); got != tc.want {
			t.Errorf("approvalTitle = %q, want %q", got, tc.want)
		}
	}
}

// TestWrapField: a field is broken where fits says, preferably after a
// backslash or space, never losing a character, and each further line
// starts with the marker.
func TestWrapField(t *testing.T) {
	fits := func(n int) func(string) bool {
		return func(s string) bool { return utf8.RuneCountInString(s) <= n }
	}
	got := wrapField(headerField{label: "Path: ", value: `C:\abc\defghij\klm`}, fits(13))
	want := []string{`Path: C:\abc\`, `  ↳ defghij\`, `  ↳ klm`}
	if strings.Join(got, "|") != strings.Join(want, "|") {
		t.Errorf("wrapField = %q, want %q", got, want)
	}
	// No break character in the second half: cut where it stops fitting.
	got = wrapField(headerField{label: "Reason: ", value: "abcdefghijkl"}, fits(12))
	if want := []string{"Reason: abcd", "  ↳ efghijkl"}; strings.Join(got, "|") != strings.Join(want, "|") {
		t.Errorf("wrapField = %q, want %q", got, want)
	}
	// Nothing fits: one character a line, still all of it.
	got = wrapField(headerField{label: "Note: ", value: "xyz"}, fits(2))
	if strings.Join(got, "") != "Note: x  ↳ y  ↳ z" {
		t.Errorf("wrapField with no room = %q", got)
	}
	if got := wrapField(headerField{label: "Path: ", value: ""}, fits(2)); len(got) != 1 || got[0] != "Path: " {
		t.Errorf("wrapField of an empty value = %q", got)
	}
}

// TestApprovalTextBodyCap: a body over 256 KiB is cut there, with a warning
// above it saying how much is shown.
func TestApprovalTextBodyCap(t *testing.T) {
	long := strings.Repeat(strings.Repeat("x", 1023)+"\n", 300) + "TAIL" // 307204 bytes
	text := approvalText(runApproval(long, "r"))
	want := "Only the first 256 KiB (262144 of 307204 bytes) of the script are shown. Decline unless you have reviewed the full script.\n\nScript (301 lines, 300.0 KB):\n"
	if !strings.Contains(text, want) {
		t.Errorf("long script approval lacks %q", want)
	}
	if strings.Contains(text, "TAIL") || !strings.Contains(text, long[:256<<10]+"\n… (truncated)") {
		t.Errorf("long script not cut at 256 KiB with a marker")
	}

	// Exactly 256 KiB is shown whole; a cut never splits a character.
	exact := strings.Repeat("y", 256<<10)
	if text := approvalText(runApproval(exact, "r")); strings.Contains(text, "Only the first") || !strings.Contains(text, exact+"\n\nAllow") {
		t.Errorf("a 256 KiB script was cut")
	}
	multi := "a" + strings.Repeat("ä", 200<<10) // 409601 bytes
	text = approvalText(runApproval(multi, "r"))
	if !utf8.ValidString(text) || !strings.Contains(text, "a"+strings.Repeat("ä", (256<<10-2)/2)+"\n… (truncated)") ||
		!strings.Contains(text, "(262143 of 409601 bytes)") {
		t.Errorf("multi-byte script not cut at a character boundary below 256 KiB")
	}
	if short := approvalText(runApproval("Get-Date", "r")); strings.Contains(short, "Only the first") {
		t.Errorf("short script has a truncation warning:\n%s", short)
	}
}

func TestApprovalTextShowsControlCharacters(t *testing.T) {
	for _, tc := range []struct{ name, script, want, unwanted string }{
		{"carriage return", "Remove-Item C:\\Users -Recurse\rGet-Date", `-Recurse\rGet-Date`, "\r"},
		{"escape", "Remove-Item x\x1b[1A\x1b[2KGet-Date", `\x1b[1A\x1b[2KGet-Date`, "\x1b"},
		{"bidi override", "Get-Date \u202eetad-teG", `\u202eetad-teG`, "\u202e"},
		{"zero width", "Remove\u200b-Item", `Remove\u200b-Item`, "\u200b"},
		{"C1 control", "a\u009bb", `a\u009bb`, "\u009b"},
		{"delete", "a\x7fb", `a\x7fb`, "\x7f"},
		{"line separator", "a\u2028b", `a\u2028b`, "\u2028"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			text := approvalText(runApproval(tc.script, "r"))
			if !strings.Contains(text, tc.want) || strings.Contains(text, tc.unwanted) {
				t.Errorf("approval text for %q:\n%s\nwant it to contain %q and no raw %q", tc.script, text, tc.want, tc.unwanted)
			}
		})
	}

	// Reason and computer name come from the helper side, the note from the
	// agent; they are escaped too.
	text := approvalText(Approval{SessionID: "s1", Computer: "PC\rEVIL", Action: ActionRun, Body: "Get-Date",
		Reason: "reads\x1b[2K only", Note: "note\u202e\x1b"})
	if !strings.Contains(text, `PC\rEVIL`) || !strings.Contains(text, `reads\x1b[2K only`) || !strings.Contains(text, `note\u202e\x1b`) ||
		strings.ContainsAny(text, "\r\x1b\u202e") {
		t.Errorf("computer, reason or note not escaped:\n%s", text)
	}

	// CRLF line endings are ordinary newlines; tabs stay.
	text = approvalText(runApproval("Get-Date\r\n\tGet-Service", "r"))
	if !strings.Contains(text, "Get-Date\n\tGet-Service") {
		t.Errorf("CRLF or tab mangled:\n%s", text)
	}
}

func TestApprovalTextCollapsesBlankLines(t *testing.T) {
	text := approvalText(runApproval("Get-Date"+strings.Repeat("\n", 51)+"Remove-Item x", "r"))
	if !strings.Contains(text, "Get-Date\n[50 blank lines]\nRemove-Item x") {
		t.Errorf("blank lines not collapsed:\n%s", text)
	}
	text = approvalText(runApproval("a\n  \n\t\n \nb", "r")) // whitespace-only lines count as blank
	if !strings.Contains(text, "a\n[3 blank lines]\nb") {
		t.Errorf("whitespace-only lines not collapsed:\n%s", text)
	}
	text = approvalText(runApproval("a\n\n\nb", "r")) // two blank lines are kept
	if !strings.Contains(text, "a\n\n\nb") {
		t.Errorf("two blank lines changed:\n%s", text)
	}
}

func TestNilApproverIsSupervisedAndDeclines(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	s := connect(t, r.client(nil, nil), h)
	if s.Hello().Mode != proto.ModeSupervised {
		t.Fatalf("mode = %q with no Approver, want supervised", s.Hello().Mode)
	}
	if _, err := s.Run(ctx5(t), "Restart-Service Spooler", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("Run error = %v, want ErrApprovalDeclined", err)
	}
	if got := exec.Scripts(); len(got) != 0 {
		t.Fatalf("executor ran %q", got)
	}
}

func TestHelloModeMismatchAborts(t *testing.T) {
	r := newRig(t)
	ctx := ctx5(t)
	conn, channel, waitPaired, err := relay.DialHelper(ctx, r.ts.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	secret := proto.NewSecret()

	// A helper that answers start with hello in auto mode, then reports what
	// it receives next.
	afterHello := make(chan string, 1)
	go func() {
		defer close(afterHello)
		if _, err := waitPaired(ctx); err != nil {
			return
		}
		ch, err := secure.Handshake(ctx, conn, secure.RoleHelper, secret)
		if err != nil {
			return
		}
		defer ch.Close()
		if _, err := ch.Recv(ctx); err != nil { // start
			return
		}
		hello := testInfo
		hello.Mode = proto.ModeAuto
		b, _ := proto.Encode(proto.THello, "", hello)
		if ch.Send(ctx, b) != nil {
			return
		}
		b, err = ch.Recv(ctx)
		if err != nil {
			return
		}
		env, _ := proto.Decode(b)
		afterHello <- env.Type
		if _, err := ch.Recv(ctx); err != nil {
			afterHello <- "closed"
		}
	}()

	c := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil)
	_, err = c.Connect(ctx, proto.FormatCode(channel, secret))
	if err == nil || !strings.Contains(err.Error(), "mode") {
		t.Fatalf("Connect error = %v, want a mode mismatch", err)
	}
	var got []string
	for typ := range afterHello {
		got = append(got, typ)
	}
	if len(got) != 2 || got[0] != proto.TEnd || got[1] != "closed" {
		t.Fatalf("helper saw %q after hello, want end then the connection closed", got)
	}
}

// numberedLines returns n lines "Write-Output 1" … "Write-Output n".
func numberedLines(n int) []string {
	lines := make([]string, n)
	for i := range lines {
		lines[i] = fmt.Sprintf("Write-Output %d", i+1)
	}
	return lines
}

// TestConnectAnswersPingsDuringModeChoice: the relay's keepalive pings the
// supporter while the human picks the mode, which can take a while.
func TestConnectAnswersPingsDuringModeChoice(t *testing.T) {
	r := newRigWith(t, relay.Options{PingInterval: 50 * time.Millisecond, PingTimeout: 100 * time.Millisecond})
	exec := &fakeExec{stdout: "ok"}
	h := r.helpee(exec, fakeClassifier{ok: true}, &fakeUI{allow: true})
	a := &fakeApprover{mode: proto.ModeSupervised, onChoose: func() { time.Sleep(time.Second) }}
	s := connect(t, r.client(a, nil), h)
	if res, err := s.Run(ctx5(t), "Get-Date", 0, ""); err != nil || res.Stdout != "ok" {
		t.Fatalf("Run = %+v, %v", res, err)
	}
}

// TestRunApprovedAfterCancelDoesNotRun: a Yes that comes after the tool call
// was cancelled must not send the approved run.
func TestRunApprovedAfterCancelDoesNotRun(t *testing.T) {
	r := newRig(t)
	exec := &fakeExec{stdout: "ok"}
	h := r.helpee(exec, fakeClassifier{ok: false}, &fakeUI{allow: true})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	a := &fakeApprover{mode: proto.ModeSupervised, approve: true, onApprove: cancel}
	s := connect(t, r.client(a, nil), h)

	if _, err := s.Run(ctx, "Restart-Service Spooler", 0, ""); !errors.Is(err, context.Canceled) {
		t.Fatalf("Run error = %v, want context.Canceled", err)
	}
	a.onApprove = nil
	a.approve = false
	// The next run is answered (declined) rather than finding the session
	// busy, and the cancelled one never reached the executor.
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("next Run error = %v, want ErrApprovalDeclined", err)
	}
	if got := exec.Scripts(); len(got) != 0 {
		t.Fatalf("executor ran %q after the approval came too late", got)
	}
}

// TestConnectCancelledDuringModeChoice: if the tool call is cancelled while
// the supporter picks the mode, no session is requested.
func TestConnectCancelledDuringModeChoice(t *testing.T) {
	r := newRig(t)
	asked := make(chan struct{}, 1)
	ui := &askRecorder{asked: asked}
	exec := &fakeExec{}
	h := r.helpeeUI(exec, fakeClassifier{ok: true}, ui)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	a := &fakeApprover{mode: proto.ModeAuto, onChoose: cancel}
	if _, err := r.client(a, nil).Connect(ctx, h.code); !errors.Is(err, context.Canceled) {
		t.Fatalf("Connect error = %v, want context.Canceled", err)
	}
	select {
	case <-asked:
		t.Fatal("the helpee was asked to allow a session after Connect was cancelled")
	case err := <-h.done:
		h.done <- err
	case <-time.After(5 * time.Second):
		t.Fatal("helper still waiting for start after the supporter gave up")
	}
}

// askRecorder is a helpee UI that reports being asked to allow.
type askRecorder struct{ asked chan struct{} }

func (u *askRecorder) AskAllow(context.Context, string, proto.Mode) bool {
	u.asked <- struct{}{}
	return true
}
func (u *askRecorder) Activity(helper.ActivityKind, string)               {}
func (u *askRecorder) Ended(string)                                       {}
func (u *askRecorder) ScreenViewOn() bool                                 { return false }
func (u *askRecorder) AskScreenView(context.Context, string, string) bool { return false }
func (u *askRecorder) ModeChanged(proto.Mode)                             {}

func TestConnectErrorsHaveOnePrefix(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	c := r.client(&fakeApprover{mode: proto.ModeSupervised}, nil)
	c.Token = "wrong"
	_, err := c.Connect(ctx5(t), h.code)
	if !errors.Is(err, relay.ErrBadToken) || strings.Contains(err.Error(), "relay: relay:") {
		t.Fatalf("Connect error = %q, want ErrBadToken with one prefix", err)
	}
}

func TestSessionEndedErrorCarriesReason(t *testing.T) {
	err := fmt.Errorf("session s1: %w", &SessionEndedError{Reason: "idle"})
	if !errors.Is(err, ErrSessionEnded) {
		t.Fatal("SessionEndedError is not ErrSessionEnded")
	}
	if got := err.Error(); got != "session s1: session ended: idle" {
		t.Fatalf("Error() = %q", got)
	}
	var e *SessionEndedError
	if !errors.As(err, &e) || e.Reason != "idle" {
		t.Fatalf("reason not found in %v", err)
	}
}

// runApproval is an approval for script on OMA-PC in session s1.
func runApproval(script, reason string) Approval {
	return Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionRun, Body: script, Reason: reason}
}

func TestApprovalTextHeader(t *testing.T) {
	text := approvalText(Approval{SessionID: "s2", Computer: "OMA-PC", Action: ActionWrite,
		Body: "Size: 2 bytes\n\nhi", Reason: "writes a file", Note: "Drucker  \n reparieren"})
	for _, want := range []string{"write a file on OMA-PC (session s2)", "Reason: writes a file",
		"Agent's note: Drucker reparieren", "File (3 lines, 17 bytes):\nSize: 2 bytes\n\nhi"} {
		if !strings.Contains(text, want) {
			t.Errorf("approval text lacks %q:\n%s", want, text)
		}
	}
	if text := approvalText(runApproval("Get-Date", "r")); strings.Contains(text, "note") || !strings.Contains(text, "run a PowerShell script on OMA-PC") {
		t.Errorf("approval text without a note:\n%s", text)
	}
	long := approvalText(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionRun, Body: "x", Reason: "r", Note: strings.Repeat("n", 1000)})
	if strings.Contains(long, strings.Repeat("n", 201)) {
		t.Errorf("a long note is not cut:\n%s", long)
	}
	file := approvalText(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Body: strings.Repeat("y\n", 200<<10), Reason: "writes a file"})
	if !strings.Contains(file, "of the file are shown") || !strings.Contains(file, "reviewed the full file.\n\nFile (204801 lines, 400.0 KB):\n") {
		t.Errorf("a cut file preview does not say so")
	}

	// Computer and reason come from the helper side: a line break in them
	// stays escaped, so they cannot add a line that looks like the header's.
	text = approvalText(Approval{SessionID: "s1", Computer: "PC\nPath: C:\\safe.txt", Action: ActionRun, Body: "x",
		Reason: "reads only\r\n\r\nPath: C:\\safe.txt\tx"})
	if strings.Contains(text, "\nPath:") || !strings.Contains(text, `on PC\x0aPath: C:\safe.txt (session s1)`) ||
		!strings.Contains(text, `Reason: reads only\x0d\x0a\x0d\x0aPath: C:\safe.txt\x09x`) {
		t.Errorf("a line break in the computer or reason is not escaped:\n%s", text)
	}
}

// fileHelpee is a helpee whose screen view is on if screenOn, with a fake
// screen capture and system information.
func fileHelpee(r *rig, screenOn bool) *helpee {
	r.t.Helper()
	return r.helpeeDeps(helper.Deps{
		Exec: &fakeExec{stdout: "ok"}, Classify: fakeClassifier{ok: true}, UI: &fakeUI{allow: true, screenOn: screenOn},
		Capture: func(context.Context) (proto.Image, error) {
			return proto.Image{MIME: "image/jpeg", Data: []byte{0xff, 0xd8, 0xff, 0xd9}, Width: 640, Height: 480}, nil
		},
		SystemInfo: func(context.Context) (json.RawMessage, error) { return json.RawMessage(`{"os":"Windows 11"}`), nil },
	})
}

func TestWriteFileApprovalFlow(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	a := &fakeApprover{mode: proto.ModeSupervised, approve: true}
	s := connect(t, r.client(a, nil), h)
	path := filepath.Join(t.TempDir(), "hosts.txt")

	w, err := s.WriteFile(ctx5(t), path, []byte("127.0.0.1 ü"), "Hosts-Datei")
	if err != nil {
		t.Fatalf("WriteFile: %v", err)
	}
	if w.Bytes != 12 {
		t.Fatalf("Written = %+v", w)
	}
	if b, err := os.ReadFile(path); err != nil || string(b) != "127.0.0.1 ü" {
		t.Fatalf("file = %q, %v", b, err)
	}
	calls := a.Calls()
	if len(calls) != 1 {
		t.Fatalf("Approve called %d times, want 1", len(calls))
	}
	c := calls[0]
	if c.Action != "write a file" || c.Reason != "writes a file" || c.Note != "Hosts-Datei" || c.Computer != "OMA-PC" || c.SessionID != s.id {
		t.Fatalf("Approve(%+v)", c)
	}
	if want := "Size: 12 bytes\n\n127.0.0.1 ü"; c.Body != want {
		t.Fatalf("approval body = %q, want %q", c.Body, want)
	}

	// Binary content is shown as hex.
	a.mu.Lock()
	a.approve = false
	a.mu.Unlock()
	if _, err := s.WriteFile(ctx5(t), path, []byte{0xff, 0xfe, 0x00}, ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("binary WriteFile error = %v, want ErrApprovalDeclined", err)
	}
	if c := a.Calls()[1]; !strings.HasPrefix(c.Body, "Size: 3 bytes\n\nNot UTF-8 text; all 3 bytes as hex:\n00000000  ff fe 00 ") {
		t.Fatalf("binary approval body = %q", c.Body)
	}
}

// TestWriteApprovalBody: a write approval shows UTF-8 text as it is, UTF-16
// text with a BOM decoded, and anything else as hex (the first 256 bytes).
func TestWriteApprovalBody(t *testing.T) {
	utf16le := []byte{0xff, 0xfe, 'G', 0, 'r', 0, 0xfc, 0, 0xdf, 0, 'e', 0, '\r', 0, '\n', 0}
	utf16be := []byte{0xfe, 0xff, 0, 'G', 0, 'r', 0, 0xfc, 0, 0xdf, 0, 'e'}
	bin := make([]byte, 300)
	for i := range bin {
		bin[i] = byte(i)
	}
	for _, tc := range []struct {
		name string
		data []byte
		want []string // the body starts with want[0] and contains the rest
		not  string
	}{
		{"utf-8", []byte("Grüße"), []string{"Size: 7 bytes\n\nGrüße"}, ""},
		{"utf-16 le", utf16le, []string{"Size: 16 bytes, UTF-16 LE text (shown decoded)\n\nGrüße\r\n"}, ""},
		{"utf-16 be", utf16be, []string{"Size: 12 bytes, UTF-16 BE text (shown decoded)\n\nGrüße"}, ""},
		{"odd utf-16", utf16le[:5], []string{"Size: 5 bytes\n\nNot UTF-8 text; all 5 bytes as hex:\n00000000  ff fe 47 00 72 "}, ""},
		{"binary", bin, []string{"Size: 300 bytes\n\nNot UTF-8 text; the first 256 of 300 bytes as hex:\n00000000  00 01 02 03",
			"000000f0  f0 f1 f2 f3 f4 f5 f6 f7  f8 f9 fa fb fc fd fe ff", "… (44 more bytes not shown)"}, "00000100"},
	} {
		got := writeApprovalBody(tc.data)
		if !strings.HasPrefix(got, tc.want[0]) {
			t.Errorf("%s: body %q, want it to start with %q", tc.name, got, tc.want[0])
		}
		for _, w := range tc.want[1:] {
			if !strings.Contains(got, w) {
				t.Errorf("%s: body %q lacks %q", tc.name, got, w)
			}
		}
		if tc.not != "" && strings.Contains(got, tc.not) {
			t.Errorf("%s: body %q has %q", tc.name, got, tc.not)
		}
	}
}

// screenHoldUI asks for screen view until its ctx ends, then says so on
// closed.
type screenHoldUI struct {
	fakeUI
	asking chan struct{}
	closed chan struct{}
}

func (u *screenHoldUI) AskScreenView(ctx context.Context, _, _ string) bool {
	u.asking <- struct{}{}
	<-ctx.Done()
	close(u.closed)
	return false
}

// TestAbandonedScreenViewRequest: when the agent gives up on
// request_screen_view (Esc in Claude Code), the helpee's question closes and
// the next request is answered at once.
func TestAbandonedScreenViewRequest(t *testing.T) {
	r := newRig(t)
	ui := &screenHoldUI{fakeUI: fakeUI{allow: true}, asking: make(chan struct{}, 1), closed: make(chan struct{})}
	h := r.helpeeUI(&fakeExec{stdout: "ok"}, fakeClassifier{ok: true}, ui)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() {
		_, err := s.AskScreenView(ctx, "Ich sehe mir den Fehler an")
		errc <- err
	}()
	select {
	case <-ui.asking:
	case <-time.After(5 * time.Second):
		t.Fatal("the helpee was not asked")
	}
	cancel()
	if err := <-errc; !errors.Is(err, context.Canceled) {
		t.Fatalf("AskScreenView = %v, want context.Canceled", err)
	}
	select {
	case <-ui.closed:
	case <-time.After(2 * time.Second):
		t.Fatal("the helpee's question stayed open")
	}
	start := time.Now()
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); err != nil {
		t.Fatalf("next Run: %v", err)
	}
	if d := time.Since(start); d > 2*time.Second {
		t.Fatalf("next Run took %v", d)
	}
}

// waitApprover waits in Approve until its ctx ends, and says it was asked.
type waitApprover struct {
	asked chan struct{}
}

func (a *waitApprover) ChooseMode(context.Context) (proto.Mode, error) {
	return proto.ModeSupervised, nil
}

func (a *waitApprover) Approve(ctx context.Context, _ Approval) (bool, error) {
	a.asked <- struct{}{}
	<-ctx.Done()
	return false, ctx.Err()
}

func (a *waitApprover) ConfirmPermanent(ctx context.Context, _ PermanentRequest) (bool, error) {
	a.asked <- struct{}{}
	<-ctx.Done()
	return false, ctx.Err()
}

// TestApprovalClosedWhenSessionEnds: the approval dialog closes (declining)
// when the session ends while the supporter is being asked.
func TestApprovalClosedWhenSessionEnds(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{stdout: "ok"}, fakeClassifier{ok: false}, &fakeUI{allow: true})
	a := &waitApprover{asked: make(chan struct{}, 1)}
	s := connect(t, r.client(a, nil), h)
	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Restart-Service Spooler", 0, "")
		errc <- err
	}()
	select {
	case <-a.asked:
	case <-time.After(5 * time.Second):
		t.Fatal("the supporter was not asked")
	}
	h.stop() // the helpee closes the helper: the session ends
	select {
	case err := <-errc:
		if !errors.Is(err, ErrSessionEnded) {
			t.Fatalf("Run = %v, want ErrSessionEnded", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the approval stayed open after the session ended")
	}
}

func TestWriteFileDeclined(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised, approve: false}, nil), h)
	path := filepath.Join(t.TempDir(), "x.txt")
	if _, err := s.WriteFile(ctx5(t), path, []byte("x"), ""); !errors.Is(err, ErrApprovalDeclined) {
		t.Fatalf("WriteFile error = %v, want ErrApprovalDeclined", err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("file written after decline: %v", err)
	}
}

func TestWriteFileAutoMode(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	a := &fakeApprover{mode: proto.ModeAuto}
	s := connect(t, r.client(a, nil), h)
	path := filepath.Join(t.TempDir(), "x.txt")
	if _, err := s.WriteFile(ctx5(t), path, []byte("x"), ""); err != nil {
		t.Fatalf("WriteFile: %v", err)
	}
	if n := len(a.Calls()); n != 0 {
		t.Fatalf("Approve called %d times in auto mode", n)
	}
}

func TestScreenshotOffError(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	if _, err := s.Screenshot(ctx5(t), ""); !errors.Is(err, ErrScreenViewOff) {
		t.Fatalf("Screenshot error = %v, want ErrScreenViewOff", err)
	}
	if on, err := s.AskScreenView(ctx5(t), "Bitte"); err != nil || on {
		t.Fatalf("AskScreenView = %v, %v; want false", on, err)
	}
}

func TestScreenshotAndScreenView(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, true)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	if on, err := s.AskScreenView(ctx5(t), ""); err != nil || !on {
		t.Fatalf("AskScreenView = %v, %v; want true", on, err)
	}
	img, err := s.Screenshot(ctx5(t), "Bildschirm")
	if err != nil {
		t.Fatalf("Screenshot: %v", err)
	}
	if img.MIME != "image/jpeg" || img.Width != 640 || img.Height != 480 || !bytes.Equal(img.Data, []byte{0xff, 0xd8, 0xff, 0xd9}) {
		t.Fatalf("image = %+v", img)
	}
}

func TestReadFileRoundTrip(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised}, nil), h)
	dir := t.TempDir()
	path := filepath.Join(dir, "log.txt")
	if err := os.WriteFile(path, []byte("0123456789"), 0o644); err != nil {
		t.Fatal(err)
	}
	fd, err := s.ReadFile(ctx5(t), path, 2, 3, "Log lesen")
	if err != nil {
		t.Fatalf("ReadFile: %v", err)
	}
	if string(fd.Data) != "234" || fd.Size != 10 || fd.Offset != 2 || fd.EOF {
		t.Fatalf("FileData = %+v", fd)
	}
	fd, err = s.ReadFile(ctx5(t), path, 5, 0, "")
	if err != nil || string(fd.Data) != "56789" || !fd.EOF {
		t.Fatalf("FileData = %+v, %v", fd, err)
	}
	if _, err := s.ReadFile(ctx5(t), filepath.Join(dir, "missing.txt"), 0, 0, ""); err == nil || errors.Is(err, ErrSessionEnded) {
		t.Fatalf("ReadFile of a missing file: %v, want the helper's error", err)
	}

	dl, err := s.ListDir(ctx5(t), dir, "")
	if err != nil {
		t.Fatalf("ListDir: %v", err)
	}
	if len(dl.Entries) != 1 || dl.Entries[0].Name != "log.txt" || dl.Entries[0].Size != 10 || dl.Truncated {
		t.Fatalf("DirList = %+v", dl)
	}

	info, err := s.SystemInfo(ctx5(t), "")
	if err != nil || string(info) != `{"os":"Windows 11"}` {
		t.Fatalf("SystemInfo = %s, %v", info, err)
	}
}

// TestRequestTooLargeKeepsSession: a request too large for one message is an
// error for that request only.
func TestRequestTooLargeKeepsSession(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeAuto}, nil), h)
	dir := t.TempDir()
	_, err := s.ReadFile(ctx5(t), `C:\`+strings.Repeat("a", 5<<20), 0, 0, "")
	if err == nil || errors.Is(err, ErrSessionEnded) || !strings.Contains(err.Error(), "too large") {
		t.Fatalf("ReadFile with a 5 MiB path: %v, want a too-large error", err)
	}
	if _, err := s.ListDir(ctx5(t), dir, ""); err != nil {
		t.Fatalf("ListDir after a too-large request: %v", err)
	}
}

// TestWriteFileOver2MiB: a write over the helper's limit is refused before
// it is sent or the supporter is asked.
func TestWriteFileOver2MiB(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	a := &fakeApprover{mode: proto.ModeSupervised, approve: true}
	var buf bytes.Buffer
	s := connect(t, r.client(a, &buf), h)
	path := filepath.Join(t.TempDir(), "big.bin")
	_, err := s.WriteFile(ctx5(t), path, make([]byte, 2<<20+1), "")
	if err == nil || err.Error() != "data is 2097153 bytes; write_file writes at most 2 MiB (2097152 bytes)" {
		t.Fatalf("WriteFile of 2 MiB + 1: %v", err)
	}
	if n := len(a.Calls()); n != 0 {
		t.Fatalf("Approve called %d times for a write over 2 MiB", n)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("file written: %v", err)
	}
	if lines := readAudit(t, &buf); len(lines) != 1 || lines[0].Op != "write_file" || lines[0].Error == "" {
		t.Fatalf("audit = %+v", lines)
	}
	// Exactly 2 MiB is still sent.
	if _, err := s.WriteFile(ctx5(t), path, make([]byte, 2<<20), ""); err != nil {
		t.Fatalf("WriteFile of 2 MiB: %v", err)
	}
}

// TestWriteFileApprovedAfterCancelDoesNotWrite: a Yes that comes after the
// tool call was cancelled must not send the approved write, and the session
// goes on.
func TestWriteFileApprovedAfterCancelDoesNotWrite(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	a := &fakeApprover{mode: proto.ModeSupervised, approve: true, onApprove: cancel}
	s := connect(t, r.client(a, nil), h)
	dir := t.TempDir()
	path := filepath.Join(dir, "x.txt")
	if _, err := s.WriteFile(ctx, path, []byte("x"), ""); !errors.Is(err, context.Canceled) {
		t.Fatalf("WriteFile error = %v, want context.Canceled", err)
	}
	if dl, err := s.ListDir(ctx5(t), dir, ""); err != nil || len(dl.Entries) != 0 {
		t.Fatalf("ListDir after the cancelled write = %+v, %v; want an empty folder", dl, err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("file written after the approval came too late: %v", err)
	}
}

// TestApprovalShowsWholePath: a write's path is shown in full in the header,
// however long, with where it really goes once ".." is resolved.
func TestApprovalShowsWholePath(t *testing.T) {
	raw := `C:\Users\Public\Documents\` + strings.Repeat(`Projektordner-mit-langem-Namen\`, 6) +
		strings.Repeat(`..\`, 9) + `ProgramData\Microsoft\Windows\Start Menu\Programs\StartUp\x.bat`
	dest := `C:\ProgramData\Microsoft\Windows\Start Menu\Programs\StartUp\x.bat`
	text := approvalText(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: raw,
		Body: writeApprovalBody([]byte("echo hi")), Reason: "writes a file"})
	header, body, _ := strings.Cut(text, "\nFile (3 lines, 22 bytes):\n")
	if header != approvalHeader(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: raw, Reason: "writes a file"})+"\n" {
		t.Errorf("approvalText's header differs from approvalHeader:\n%s", header)
	}
	if !strings.HasPrefix(body, "Size: 7 bytes\n\necho hi\n") {
		t.Errorf("write body %q, want the size and the content (the path is in the header)", body)
	}
	joined := strings.ReplaceAll(header, "\n  ↳ ", "")
	if !strings.Contains(joined, "\n\nDestination: "+dest+"\nAs sent: "+raw+"\n") {
		t.Fatalf("header does not show the destination, then the full path as sent:\n%s", header)
	}
	for _, l := range strings.Split(header, "\n") {
		if n := utf8.RuneCountInString(l); n > pathLineLen {
			t.Errorf("header line of %d characters: %q", n, l)
		}
	}

	// However long the path, the destination comes right after the action
	// and the reason.
	huge := `C:\Users\Public\` + strings.Repeat(`Ordner-mit-einem-sehr-langen-Namen\`, 30) + strings.Repeat(`..\`, 32) + `Windows\System32\drivers\etc\hosts`
	if len(huge) <= 1000 || cleanPath(huge) != `C:\Windows\System32\drivers\etc\hosts` {
		t.Fatalf("bad test path %d %q", len(huge), cleanPath(huge))
	}
	lines := strings.Split(strings.ReplaceAll(approvalHeader(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: huge, Reason: "writes a file"}), "\n\n", "\n"), "\n")
	if lines[2] != `Destination: C:\Windows\System32\drivers\etc\hosts` || !strings.HasPrefix(lines[3], "As sent: ") {
		t.Errorf("destination not among the first 3 header lines: %q", lines[:4])
	}

	// A path cannot make a line of its own that looks like a Destination
	// line: every further line of a path starts with the marker.
	fake := `C:\` + strings.Repeat("a", 90) + `\Destination: C:\safe.txt`
	header = approvalHeader(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: fake, Reason: "writes a file"})
	if !strings.Contains(header, "Path: C:\\"+strings.Repeat("a", 90)+"\\\n  ↳ Destination: C:\\safe.txt") || strings.Contains(header, "\nDestination") {
		t.Errorf("a path imitates a Destination line:\n%s", header)
	}

	// A plain path has no Destination line; one with control characters
	// stays on its line, escaped.
	text = approvalText(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: `C:\x.txt`, Reason: "writes a file"})
	if !strings.Contains(text, "Path: C:\\x.txt\n") || strings.Contains(text, "Destination") {
		t.Errorf("plain path:\n%s", text)
	}
	text = approvalText(Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: "C:\\a\nb\r\x1b.txt", Reason: "writes a file"})
	if !strings.Contains(text, `Path: C:\a\x0ab\x0d\x1b.txt`) {
		t.Errorf("path with control characters:\n%s", text)
	}
	for in, want := range map[string]string{`C:/a/./b/../c.txt`: `C:\a\c.txt`, `C:\..\..\x`: `C:\x`, `relative\x`: `relative\x`, `\\srv\share\x`: `\\srv\share\x`} {
		if got := cleanPath(in); got != want {
			t.Errorf("cleanPath(%q) = %q, want %q", in, got, want)
		}
	}
}

// TestAuditRunLineShape: run lines always have script, exit_code (null when
// unknown) and timed_out; other lines have none of them.
func TestAuditRunLineShape(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{stdout: "ok"}, fakeClassifier{ok: false}, &fakeUI{allow: true})
	var buf bytes.Buffer
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised, approve: false}, &buf), h)
	s.Run(ctx5(t), "", 0, "")
	s.ListDir(ctx5(t), t.TempDir(), "")
	lines := strings.Split(strings.TrimSpace(buf.String()), "\n")
	if len(lines) != 2 {
		t.Fatalf("audit:\n%s", buf.String())
	}
	var run, list map[string]any
	if err := json.Unmarshal([]byte(lines[0]), &run); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal([]byte(lines[1]), &list); err != nil {
		t.Fatal(err)
	}
	if v, ok := run["exit_code"]; !ok || v != nil {
		t.Errorf("run line exit_code = %v, %v; want null", v, ok)
	}
	if v, ok := run["timed_out"]; !ok || v != false {
		t.Errorf("run line timed_out = %v, %v; want false", v, ok)
	}
	if v, ok := run["script"]; !ok || v != "" {
		t.Errorf("run line script = %v, %v; want \"\"", v, ok)
	}
	for _, k := range []string{"exit_code", "timed_out", "script"} {
		if _, ok := list[k]; ok {
			t.Errorf("list_dir line has %s: %s", k, lines[1])
		}
	}
}

func TestAuditLogsOps(t *testing.T) {
	r := newRig(t)
	h := fileHelpee(r, false)
	var buf bytes.Buffer
	s := connect(t, r.client(&fakeApprover{mode: proto.ModeSupervised, approve: true}, &buf), h)
	dir := t.TempDir()
	path := filepath.Join(dir, "a.txt")

	if _, err := s.WriteFile(ctx5(t), path, []byte("hello"), ""); err != nil {
		t.Fatal(err)
	}
	if _, err := s.ReadFile(ctx5(t), path, 0, 0, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := s.ListDir(ctx5(t), dir, ""); err != nil {
		t.Fatal(err)
	}
	s.Screenshot(ctx5(t), "")
	if _, err := s.SystemInfo(ctx5(t), ""); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AskScreenView(ctx5(t), ""); err != nil {
		t.Fatal(err)
	}

	lines := readAudit(t, &buf)
	if len(lines) != 6 {
		t.Fatalf("audit has %d lines, want 6:\n%s", len(lines), buf.String())
	}
	for i, tc := range []struct {
		op, path string
		bytes    int64 // -1: none
		approval string
		failed   bool
	}{
		{"write_file", path, 5, "given", false},
		{"read_file", path, 5, "not_needed", false},
		{"list_dir", dir, -1, "not_needed", false},
		{"screenshot", "", -1, "not_needed", true},
		{"system_info", "", 19, "not_needed", false},
		{"ask_screen_view", "", -1, "not_needed", false},
	} {
		l := lines[i]
		okBytes := (tc.bytes < 0 && l.Bytes == nil) || (l.Bytes != nil && *l.Bytes == tc.bytes)
		if l.Op != tc.op || l.Path != tc.path || !okBytes || l.Approval != tc.approval || (l.Error != "") != tc.failed ||
			l.Session != s.id || l.Computer != "OMA-PC" || l.Mode != "supervised" || l.Script != "" || l.ExitCode != nil {
			t.Errorf("audit line %d = %+v (bytes %v), want %+v", i, l, l.Bytes, tc)
		}
	}
	if l := lines[3]; l.Error != "screen view is off" {
		t.Errorf("screenshot error = %q", l.Error)
	}
}

func TestManagerUnknownSession(t *testing.T) {
	m := NewManager(&Client{})
	if _, err := m.Get("s9"); !errors.Is(err, ErrUnknownSession) {
		t.Fatalf("Get(s9) = %v, want ErrUnknownSession", err)
	}
	if err := m.End(context.Background(), "s9"); !errors.Is(err, ErrUnknownSession) {
		t.Fatalf("End(s9) = %v, want ErrUnknownSession", err)
	}
}

func TestManagerEndEndedSession(t *testing.T) {
	r := newRig(t)
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	m := NewManager(r.client(&fakeApprover{mode: proto.ModeSupervised}, nil))
	id, _, err := m.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatal(err)
	}
	s, err := m.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	h.stop()
	select {
	case <-s.done:
	case <-time.After(5 * time.Second):
		t.Fatal("session did not end")
	}
	var ended *SessionEndedError
	if err := m.End(ctx5(t), id); !errors.As(err, &ended) || ended.Reason != "helper closed" {
		t.Fatalf("End of an ended session = %v, want SessionEndedError(helper closed)", err)
	}
	if err := m.End(ctx5(t), id); !errors.Is(err, ErrUnknownSession) {
		t.Fatalf("second End = %v, want ErrUnknownSession", err)
	}
}
