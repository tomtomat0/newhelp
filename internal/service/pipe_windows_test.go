package service

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/transport"
)

// ownSID is the SID of the user running the test.
func ownSID(t *testing.T) string {
	t.Helper()
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	return u.User.Sid.String()
}

func ownSession(t *testing.T) uint32 {
	t.Helper()
	var id uint32
	if err := windows.ProcessIdToSessionId(windows.GetCurrentProcessId(), &id); err != nil {
		t.Fatal(err)
	}
	return id
}

// testPipe is a unique pipe name.
func testPipe(t *testing.T) string {
	b := make([]byte, 8)
	rand.Read(b)
	return `\\.\pipe\RemoteHelp.test.` + hex.EncodeToString(b)
}

// testSDDL lets the test user make more instances, as SYSTEM can in
// production.
func testSDDL(t *testing.T) string { return "D:P(A;;GA;;;SY)(A;;GA;;;" + ownSID(t) + ")" }

func selfCheck(t *testing.T) ClientCheck {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return ClientCheck{Session: ownSession(t), Image: exe}
}

func selfPID() (uint32, error) { return windows.GetCurrentProcessId(), nil }

// pserver runs servePipes for a test.
type pserver struct {
	conns  chan transport.MsgConn
	logs   chan string
	cancel context.CancelFunc
	done   chan error // closed when servePipes has returned
	err    error
}

func startPipes(t *testing.T, name, sddl string, check ClientCheck, retry time.Duration) *pserver {
	t.Helper()
	return startNamedPipes(t, fixedPipe(name), sddl, check, retry)
}

// startNamedPipes is startPipes with names from n.
func startNamedPipes(t *testing.T, n pipeNamer, sddl string, check ClientCheck, retry time.Duration) *pserver {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	p := &pserver{conns: make(chan transport.MsgConn, 16), logs: make(chan string, 64), cancel: cancel, done: make(chan error, 1)}
	opts := pipeOpts{retry: retry, closeWait: 200 * time.Millisecond, logf: func(f string, a ...any) {
		select {
		case p.logs <- fmt.Sprintf(f, a...):
		default:
		}
	}}
	go func() {
		p.err = servePipes(ctx, n, sddl, check, func(c transport.MsgConn) { p.conns <- c }, opts)
		close(p.done)
	}()
	t.Cleanup(func() { p.stop(t) })
	return p
}

func (p *pserver) stop(t *testing.T) {
	t.Helper()
	p.cancel()
	select {
	case <-p.done:
		if !errors.Is(p.err, context.Canceled) {
			t.Errorf("servePipes = %v, want context.Canceled", p.err)
		}
	case <-time.After(5 * time.Second):
		t.Error("servePipes did not return")
	}
}

func (p *pserver) conn(t *testing.T) transport.MsgConn {
	t.Helper()
	select {
	case c := <-p.conns:
		t.Cleanup(func() { c.Close() })
		return c
	case <-time.After(5 * time.Second):
		t.Fatal("no connection served")
	}
	return nil
}

func (p *pserver) noConn(t *testing.T) {
	t.Helper()
	select {
	case c := <-p.conns:
		c.Close()
		t.Fatal("connection served")
	case <-time.After(200 * time.Millisecond):
	}
}

func dial(t *testing.T, name string, pid func() (uint32, error)) (transport.MsgConn, error) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	c, err := DialPipe(ctx, name, pid)
	if err == nil {
		t.Cleanup(func() { c.Close() })
	}
	return c, err
}

func exchange(t *testing.T, a, b transport.MsgConn, msg string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := a.WriteMessage(ctx, []byte(msg)); err != nil {
		t.Fatal(err)
	}
	got, err := b.ReadMessage(ctx)
	if err != nil || string(got) != msg {
		t.Fatalf("read %q, %v; want %q", got, err, msg)
	}
}

func TestPipeSDDL(t *testing.T) {
	if got := PipeSDDL("S-1-5-21-1"); got != "D:P(A;;GA;;;SY)(A;;0x12019b;;;S-1-5-21-1)" {
		t.Errorf("PipeSDDL = %q", got)
	}
}

func TestPipeServeAndVerify(t *testing.T) {
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	s := p.conn(t)
	exchange(t, c, s, `{"type":"part_hello"}`)
	exchange(t, s, c, `{"type":"status"}`)

	// There is always an instance listening: a second client while the
	// first is connected.
	c2, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	s2 := p.conn(t)
	exchange(t, c2, s2, "two")
	exchange(t, c, s, "one again")
}

func TestPipeRejectsOtherImage(t *testing.T) {
	name := testPipe(t)
	check := selfCheck(t)
	check.Image = `C:\other.exe`
	p := startPipes(t, name, testSDDL(t), check, time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if msg, err := c.ReadMessage(ctx); err == nil {
		t.Fatalf("read %q from a server that should have refused us", msg)
	}
	p.noConn(t)
}

func TestPipeRejectsOtherSession(t *testing.T) {
	name := testPipe(t)
	check := selfCheck(t)
	check.Session++
	p := startPipes(t, name, testSDDL(t), check, time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if _, err := c.ReadMessage(ctx); err == nil {
		t.Fatal("served a client from another session")
	}
	p.noConn(t)
}

func TestCheckClientImageCase(t *testing.T) {
	check := selfCheck(t)
	check.Image = strings.ToUpper(check.Image[:1]) + strings.ToLower(check.Image[1:]) + `\.\`
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), check, time.Second)
	if _, err := dial(t, name, selfPID); err != nil {
		t.Fatal(err)
	}
	p.conn(t)
}

func TestPipeDACL(t *testing.T) {
	sid := ownSID(t)
	sd, err := windows.SecurityDescriptorFromString(PipeSDDL(sid))
	if err != nil {
		t.Fatal(err)
	}
	h, err := createPipe(testPipe(t), sd, true)
	if err != nil {
		t.Fatal(err)
	}
	defer windows.CloseHandle(h)
	got, err := windows.GetSecurityInfo(h, windows.SE_KERNEL_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	ctl, _, err := got.Control()
	if err != nil {
		t.Fatal(err)
	}
	if ctl&windows.SE_DACL_PROTECTED == 0 {
		t.Error("DACL not protected")
	}
	dacl, _, err := got.DACL()
	if err != nil || dacl == nil {
		t.Fatalf("DACL %v, %v", dacl, err)
	}
	want := map[string]uint32{
		"S-1-5-18": 0x1f01ff, // GA, mapped for the pipe: FILE_ALL_ACCESS
		sid:        0x12019b,
	}
	if int(dacl.AceCount) != len(want) {
		t.Fatalf("%d ACEs, want %d", dacl.AceCount, len(want))
	}
	for i := uint32(0); i < uint32(dacl.AceCount); i++ {
		var ace *windows.ACCESS_ALLOWED_ACE
		if err := windows.GetAce(dacl, i, &ace); err != nil {
			t.Fatal(err)
		}
		if ace.Header.AceType != windows.ACCESS_ALLOWED_ACE_TYPE {
			t.Errorf("ACE %d type %d", i, ace.Header.AceType)
		}
		aceSID := (*windows.SID)(unsafe.Pointer(&ace.SidStart)).String()
		m, ok := want[aceSID]
		if !ok {
			t.Errorf("ACE for %s", aceSID)
			continue
		}
		if uint32(ace.Mask) != m {
			t.Errorf("%s has %#x, want %#x", aceSID, ace.Mask, m)
		}
		if ace.Mask&0x4 != 0 /* FILE_CREATE_PIPE_INSTANCE */ && aceSID == sid {
			t.Error("the user may make pipe instances")
		}
	}
}

func TestDialPipeChecksServer(t *testing.T) {
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	other := func() (uint32, error) { return windows.GetCurrentProcessId() + 4, nil }
	if _, err := dial(t, name, other); !errors.Is(err, ErrWrongServer) {
		t.Fatalf("dial = %v, want ErrWrongServer", err)
	}
	// The server got the connection and nothing on it.
	s := p.conn(t)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if msg, err := s.ReadMessage(ctx); err == nil {
		t.Fatalf("server read %q", msg)
	}
	failing := func() (uint32, error) { return 0, errors.New("no service") }
	if _, err := dial(t, name, failing); err == nil {
		t.Fatal("dial with no service PID worked")
	}
}

func TestDialPipeWaitsForServer(t *testing.T) {
	name := testPipe(t)
	res := make(chan error, 1)
	go func() {
		_, err := dial(t, name, selfPID)
		res <- err
	}()
	time.Sleep(200 * time.Millisecond)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	if err := <-res; err != nil {
		t.Fatal(err)
	}
	p.conn(t)

	ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
	defer cancel()
	if _, err := DialPipe(ctx, testPipe(t), selfPID); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("dial to no pipe = %v", err)
	}
}

// Closing a connection ends a read waiting on it (the handles go through
// the runtime poller), on both sides.
func TestPipeCloseUnblocksRead(t *testing.T) {
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	s := p.conn(t)
	for _, conn := range []transport.MsgConn{c, s} {
		res := make(chan error, 1)
		go func() {
			_, err := conn.ReadMessage(context.Background())
			res <- err
		}()
		time.Sleep(50 * time.Millisecond)
		conn.Close()
		select {
		case err := <-res:
			if err == nil {
				t.Error("read after close worked")
			}
		case <-time.After(2 * time.Second):
			t.Fatal("Close did not end the read")
		}
	}
}

// A frame written just before the server closes still reaches the part
// (the "off" notification), then the part reads the end.
func TestPipeLastFrameBeforeClose(t *testing.T) {
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	s := p.conn(t)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := s.WriteMessage(ctx, []byte(`{"type":"off"}`)); err != nil {
		t.Fatal(err)
	}
	s.Close()
	if msg, err := c.ReadMessage(ctx); err != nil || string(msg) != `{"type":"off"}` {
		t.Fatalf("read %q, %v", msg, err)
	}
	if _, err := c.ReadMessage(ctx); !errors.Is(err, io.EOF) {
		t.Fatalf("after the close: %v, want EOF", err)
	}
}

// Stopping the server closes connections whose serve does not end them,
// after closeWait.
func TestServePipesStopClosesConns(t *testing.T) {
	name := testPipe(t)
	p := startPipes(t, name, testSDDL(t), selfCheck(t), time.Second)
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	p.conn(t) // held by nobody: serve returned without closing it
	p.stop(t)
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if _, err := c.ReadMessage(ctx); !errors.Is(err, io.EOF) {
		t.Fatalf("client read %v, want EOF", err)
	}
}

// R14: a name taken by another process is retried; the client refuses
// that server, then reaches ours once the name is free.
func TestPipeSquatted(t *testing.T) {
	name := testPipe(t)
	cmd := exec.Command(os.Args[0], "-test.run=^TestSquatterProcess$")
	cmd.Env = append(os.Environ(), "REMOTEHELP_SQUAT="+name)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer cmd.Process.Kill()
	ready := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stdout)
		for sc.Scan() {
			if strings.HasPrefix(sc.Text(), "ready") {
				ready <- sc.Text()
			}
		}
		close(ready)
	}()
	if r := <-ready; r != "ready" {
		t.Fatalf("squatter: %q", r)
	}

	p := startPipes(t, name, testSDDL(t), selfCheck(t), 50*time.Millisecond)
	select {
	case l := <-p.logs:
		if !strings.Contains(l, name) {
			t.Errorf("log %q", l)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no retry logged")
	}
	if _, err := dial(t, name, selfPID); !errors.Is(err, ErrWrongServer) {
		t.Fatalf("dial to the squatter = %v, want ErrWrongServer", err)
	}
	p.noConn(t)

	stdin.Close() // the squatter exits
	cmd.Wait()
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	exchange(t, c, p.conn(t), "ours")
}

// TestSquatterProcess is the other process of TestPipeSquatted: it holds
// the pipe name until its stdin closes.
func TestSquatterProcess(t *testing.T) {
	name := os.Getenv("REMOTEHELP_SQUAT")
	if name == "" {
		t.Skip("helper process for TestPipeSquatted")
	}
	sd, err := windows.SecurityDescriptorFromString("D:P(A;;GA;;;WD)")
	if err != nil {
		fmt.Println("error", err)
		return
	}
	var hs []windows.Handle
	var mu sync.Mutex
	h, err := createPipe(name, sd, true)
	if err != nil {
		fmt.Println("error", err)
		return
	}
	hs = append(hs, h)
	fmt.Println("ready")
	go func() {
		for {
			mu.Lock()
			cur := hs[len(hs)-1]
			mu.Unlock()
			if connectPipe(context.Background(), cur) != nil {
				return
			}
			n, err := createPipe(name, sd, false)
			if err != nil {
				return
			}
			mu.Lock()
			hs = append(hs, n)
			mu.Unlock()
		}
	}()
	io.Copy(io.Discard, os.Stdin)
	mu.Lock()
	for _, h := range hs {
		windows.CloseHandle(h)
	}
	mu.Unlock()
}
