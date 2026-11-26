// Package e2e tests the relay, helper and supporter together: a real relay
// (httptest), the real encrypted channel, helper.RunClient and
// supporter.Manager, with fake PowerShell and fake dialogs.
package e2e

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
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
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

func (allowUI) AskAllow(context.Context, string, proto.Mode) bool  { return true }
func (allowUI) Activity(helper.ActivityKind, string)               {}
func (allowUI) Ended(string)                                       {}
func (allowUI) ScreenViewOn() bool                                 { return false }
func (allowUI) AskScreenView(context.Context, string, string) bool { return false }
func (allowUI) ModeChanged(proto.Mode)                             {}

type supervised struct{}

func (supervised) ChooseMode(context.Context) (proto.Mode, error) { return proto.ModeSupervised, nil }
func (supervised) Approve(context.Context, supporter.Approval) (bool, error) {
	return false, nil
}
func (supervised) ConfirmPermanent(context.Context, supporter.PermanentRequest) (bool, error) {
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
// Helpers connect to helperURL, which is URL unless a test changes it.
type rig struct {
	t         *testing.T
	URL       string
	helperURL string
	relayAddr string // the relay itself, without the tap
	token     string
	tap       *tap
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
	addr := ts.Listener.Addr().String()
	p := newTap(t, addr)
	u := "http://" + p.ln.Addr().String()
	return &rig{t: t, URL: u, helperURL: u, relayAddr: addr, token: token, tap: p}
}

// helperRun is one helper.RunClient.
type helperRun struct {
	codes chan string
	done  chan error
	stop  context.CancelFunc
}

func (r *rig) startHelper(exec helper.Executor) *helperRun {
	r.t.Helper()
	return r.startHelperWith(exec, nil)
}

// startHelperWith is startHelper with a chance to change the Deps first.
func (r *rig) startHelperWith(exec helper.Executor, tweak func(*helper.Deps)) *helperRun {
	r.t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	h := &helperRun{codes: make(chan string, 10), done: make(chan error, 1), stop: cancel}
	d := helper.Deps{
		Exec: exec, Classify: readOnly{}, UI: allowUI{}, Info: info,
		After: func(time.Duration) <-chan time.Time { return time.After(10 * time.Millisecond) },
	}
	if tweak != nil {
		tweak(&d)
	}
	go func() {
		h.done <- helper.RunClient(ctx, r.helperURL, d, func(c string) { h.codes <- c })
	}()
	r.t.Cleanup(func() {
		cancel()
		select {
		case <-h.done:
		case <-time.After(10 * time.Second):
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
	case <-time.After(10 * time.Second):
		t.Fatal("helper showed no code")
		return ""
	}
}

func (r *rig) manager() *supporter.Manager { return r.managerWith(supervised{}) }

type auto struct{}

func (auto) ChooseMode(context.Context) (proto.Mode, error) { return proto.ModeAuto, nil }
func (auto) Approve(context.Context, supporter.Approval) (bool, error) {
	return false, errors.New("Auto mode must not ask for approval")
}
func (auto) ConfirmPermanent(context.Context, supporter.PermanentRequest) (bool, error) {
	return false, nil
}

func (r *rig) managerWith(a supporter.Approver) *supporter.Manager {
	m := supporter.NewManager(&supporter.Client{RelayURL: r.URL, Token: r.token, Approver: a})
	r.t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})
	return m
}

// screenUI is an allowing UI whose screen view switch the helpee controls.
type screenUI struct {
	allowUI
	on     atomic.Bool
	answer bool
}

func (u *screenUI) ScreenViewOn() bool { return u.on.Load() }
func (u *screenUI) AskScreenView(context.Context, string, string) bool {
	u.on.Store(u.answer)
	return u.answer
}

// waitCtx is a context for one request: 10 s, generous so a loaded machine
// does not fail the test.
func waitCtx(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func TestE2EHappyPath(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.manager()

	id, hello, err := m.Connect(waitCtx(t), h.code(t))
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
	res, err := s.Run(waitCtx(t), "Get-Date", 10*time.Second, "")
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
	n, err := strconv.Atoi(secret)
	if err != nil {
		t.Fatal(err)
	}
	wrong := proto.FormatCode(channel, fmt.Sprintf("%04d", (n+1)%10000))
	_, _, err = m.Connect(waitCtx(t), wrong)
	if err == nil || !errors.Is(err, secure.ErrWrongCode) || !strings.Contains(err.Error(), "wrong code") {
		t.Fatalf("Connect with a wrong code: err = %v, want wrong code", err)
	}

	second := h.code(t)
	if second == first {
		t.Fatalf("helper showed the burnt code %q again", first)
	}
	id, _, err := m.Connect(waitCtx(t), second)
	if err != nil {
		t.Fatalf("Connect with the new code: %v", err)
	}
	s, _ := m.Get(id)
	if res, err := s.Run(waitCtx(t), "Get-Date", 0, ""); err != nil || res.Stdout != "echo: Get-Date" {
		t.Fatalf("Run = %+v, %v", res, err)
	}
}

func TestE2EHelperGoneMidCommand(t *testing.T) {
	r := newRig(t)
	exec := &echoExec{block: true, started: make(chan struct{}, 1)}
	h := r.startHelper(exec)
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	h.stop()
	select {
	case err := <-errc:
		if !errors.Is(err, supporter.ErrSessionEnded) {
			t.Fatalf("Run error = %v, want ErrSessionEnded", err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("Run did not return within 10 s of the helper going away")
	}
}

func TestE2ERelayCannotRead(t *testing.T) {
	const script = `Write-Output "Gerät: Lautsprecher"`
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)
	res, err := s.Run(waitCtx(t), script, 0, "")
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if !strings.Contains(res.Stdout, "Gerät") {
		t.Fatalf("result = %+v: the script text did not make the round trip", res)
	}
	if err := m.End(waitCtx(t), id); err != nil {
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

// blackHole is a TCP proxy that, once cut, silently drops everything in both
// directions without closing either side, like a network that went away.
type blackHole struct {
	ln  net.Listener
	cut atomic.Bool

	mu    sync.Mutex
	conns []net.Conn
}

func newBlackHole(t *testing.T, target string) *blackHole {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	b := &blackHole{ln: ln}
	t.Cleanup(b.close)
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
			b.mu.Lock()
			b.conns = append(b.conns, in, out)
			b.mu.Unlock()
			go b.pipe(out, in)
			go b.pipe(in, out)
		}
	}()
	return b
}

// pipe copies from src to dst until cut; after that it reads and drops, and
// does not pass on src closing.
func (b *blackHole) pipe(dst, src net.Conn) {
	buf := make([]byte, 32<<10)
	for {
		n, err := src.Read(buf)
		if n > 0 && !b.cut.Load() {
			if _, werr := dst.Write(buf[:n]); werr != nil {
				return
			}
		}
		if err != nil {
			if !b.cut.Load() {
				dst.Close()
			}
			return
		}
	}
}

// close drops the listener and every connection.
func (b *blackHole) close() {
	b.ln.Close()
	b.mu.Lock()
	defer b.mu.Unlock()
	for _, c := range b.conns {
		c.Close()
	}
}

// TestE2ESilentNetworkDrop: the helper's network goes away mid-command
// without any connection being closed. The relay's keepalive notices and
// ends the channel, so the supporter's Run ends instead of hanging.
func TestE2ESilentNetworkDrop(t *testing.T) {
	const interval, timeout = 200 * time.Millisecond, 300 * time.Millisecond
	r := newRigWith(t, relay.Options{PingInterval: interval, PingTimeout: timeout})
	bh := newBlackHole(t, r.relayAddr)
	r.helperURL = "http://" + bh.ln.Addr().String()
	exec := &echoExec{block: true, started: make(chan struct{}, 1)}
	h := r.startHelper(exec)
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	errc := make(chan error, 1)
	go func() {
		_, err := s.Run(context.Background(), "Start-Sleep 600", 0, "")
		errc <- err
	}()
	<-exec.started
	bh.cut.Store(true)
	limit := interval + timeout + 2*time.Second
	select {
	case err := <-errc:
		if !errors.Is(err, supporter.ErrSessionEnded) {
			t.Fatalf("Run error = %v, want ErrSessionEnded", err)
		}
	case <-time.After(limit):
		t.Fatalf("Run did not return within %v of the network going away", limit)
	}
	bh.close() // let the stranded helper notice, so it stops at cleanup
}

// throttle is a TCP proxy that passes data from the client to target at
// about rate bytes per second, like a slow upload.
func newThrottle(t *testing.T, target string, rate int) net.Listener {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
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
			t.Cleanup(func() { in.Close(); out.Close() })
			go func() {
				const chunk = 4 << 10
				buf := make([]byte, chunk)
				for {
					n, err := in.Read(buf)
					if n > 0 {
						if _, werr := out.Write(buf[:n]); werr != nil {
							break
						}
						time.Sleep(time.Duration(n) * time.Second / time.Duration(rate))
					}
					if err != nil {
						break
					}
				}
				out.Close()
			}()
			go func() { io.Copy(in, out); in.Close() }()
		}
	}()
	return ln
}

// bigExec returns n bytes of output, all the character c ('a' if unset).
type bigExec struct {
	n int
	c string
}

func (b bigExec) Run(context.Context, string, time.Duration) (helper.ExecResult, error) {
	c := b.c
	if c == "" {
		c = "a"
	}
	return helper.ExecResult{Stdout: strings.Repeat(c, b.n)}, nil
}

// TestE2ELargeEscapedOutput: 1 MiB of output that JSON encodes six times
// larger than the encrypted channel takes arrives cut, and the session goes on.
func TestE2ELargeEscapedOutput(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(bigExec{n: 1 << 20, c: "<"})
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)
	for range 2 {
		res, err := s.Run(waitCtx(t), "Get-Big", 0, "")
		if err != nil {
			t.Fatalf("Run: %v", err)
		}
		if !res.Truncated || len(res.Stdout) < 500000 || strings.Trim(res.Stdout, "<") != "" {
			t.Fatalf("result: %d bytes, truncated %v", len(res.Stdout), res.Truncated)
		}
	}
}

// TestE2ESlowUploadIsNotDead: a large result on a slow upload keeps the
// helper from answering pings for longer than the ping timeout, but data is
// arriving, so the relay must not end the channel.
func TestE2ESlowUploadIsNotDead(t *testing.T) {
	r := newRigWith(t, relay.Options{PingInterval: 100 * time.Millisecond, PingTimeout: 200 * time.Millisecond})
	slow := newThrottle(t, r.relayAddr, 1<<20) // 1 MiB/s
	r.helperURL = "http://" + slow.Addr().String()
	h := r.startHelper(bigExec{n: 1 << 20})
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	res, err := s.Run(ctx, "Get-Big", 0, "")
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if len(res.Stdout) != 1<<20 {
		t.Fatalf("got %d bytes of output", len(res.Stdout))
	}
	if res, err := s.Run(ctx, "Get-Big", 0, ""); err != nil || len(res.Stdout) != 1<<20 {
		t.Fatalf("second Run: %d bytes, %v", len(res.Stdout), err)
	}
}

// TestE2EFileTools: the real file tools over the relay with encryption, in
// Auto mode: write, read back, list.
func TestE2EFileTools(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(&echoExec{})
	m := r.managerWith(auto{})
	id, hello, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	if hello.Mode != proto.ModeAuto {
		t.Fatalf("mode = %v, want auto", hello.Mode)
	}
	s, _ := m.Get(id)

	path := filepath.Join(t.TempDir(), "notes.txt")
	const text = "Grüße vom Agenten\nzweite Zeile"
	w, err := s.WriteFile(waitCtx(t), path, []byte(text), "Notiz anlegen")
	if err != nil {
		t.Fatalf("WriteFile: %v", err)
	}
	if w.Bytes != int64(len(text)) {
		t.Fatalf("written = %+v", w)
	}
	fd, err := s.ReadFile(waitCtx(t), path, 0, 0, "")
	if err != nil {
		t.Fatalf("ReadFile: %v", err)
	}
	if string(fd.Data) != text || !fd.EOF || fd.Size != int64(len(text)) {
		t.Fatalf("read = %+v", fd)
	}
	dl, err := s.ListDir(waitCtx(t), filepath.Dir(path), "")
	if err != nil {
		t.Fatalf("ListDir: %v", err)
	}
	if len(dl.Entries) != 1 || dl.Entries[0].Name != "notes.txt" || dl.Entries[0].Dir || dl.Entries[0].Size != int64(len(text)) {
		t.Fatalf("list = %+v", dl)
	}
}

// TestE2EScreenshotFlow: with screen view off a screenshot is refused; after
// the helpee allows the request it works.
func TestE2EScreenshotFlow(t *testing.T) {
	r := newRig(t)
	ui := &screenUI{answer: true}
	shot := proto.Image{MIME: "image/jpeg", Data: []byte{0xff, 0xd8, 0xff, 0xd9}, Width: 1568, Height: 882}
	h := r.startHelperWith(&echoExec{}, func(d *helper.Deps) {
		d.UI = ui
		d.Capture = func(context.Context) (proto.Image, error) { return shot, nil }
	})
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	if _, err := s.Screenshot(waitCtx(t), ""); !errors.Is(err, supporter.ErrScreenViewOff) {
		t.Fatalf("Screenshot with screen view off: err = %v, want ErrScreenViewOff", err)
	}
	on, err := s.AskScreenView(waitCtx(t), "Ich sehe mir den Fehler an")
	if err != nil || !on {
		t.Fatalf("AskScreenView = %v, %v", on, err)
	}
	img, err := s.Screenshot(waitCtx(t), "")
	if err != nil {
		t.Fatalf("Screenshot: %v", err)
	}
	if img.MIME != shot.MIME || !bytes.Equal(img.Data, shot.Data) || img.Width != shot.Width || img.Height != shot.Height {
		t.Fatalf("image = %+v", img)
	}
	ui.on.Store(false) // the helpee switches it off again
	if _, err := s.Screenshot(waitCtx(t), ""); !errors.Is(err, supporter.ErrScreenViewOff) {
		t.Fatalf("Screenshot after switching off: err = %v, want ErrScreenViewOff", err)
	}
}

// TestE2ESystemInfo: the helper's system information JSON reaches the supporter unchanged.
func TestE2ESystemInfo(t *testing.T) {
	const info = `{"os":{"caption":"Windows 11"},"disks":[{"drive":"C:","free_gb":42}],"errors":[]}`
	r := newRig(t)
	h := r.startHelperWith(&echoExec{}, func(d *helper.Deps) {
		d.SystemInfo = func(context.Context) (json.RawMessage, error) { return json.RawMessage(info), nil }
	})
	m := r.manager()
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)
	got, err := s.SystemInfo(waitCtx(t), "")
	if err != nil {
		t.Fatalf("SystemInfo: %v", err)
	}
	if string(got) != info {
		t.Fatalf("system info = %s", got)
	}
}
