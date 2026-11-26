package service

import (
	"bufio"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

func TestNewPipeName(t *testing.T) {
	a, err := NewPipeName(3)
	if err != nil {
		t.Fatal(err)
	}
	b, _ := NewPipeName(3)
	if a == b {
		t.Fatal("two names are the same")
	}
	if !strings.HasPrefix(a, `\\.\pipe\RemoteHelp.3.`) || len(a) != len(`\\.\pipe\RemoteHelp.3.`)+32 {
		t.Fatalf("name %q", a)
	}
	if !ValidPipeName(3, a) || ValidPipeName(4, a) {
		t.Fatalf("ValidPipeName(%q) wrong", a)
	}
	for _, bad := range []string{
		`\\.\pipe\RemoteHelp.3`, // the old fixed name
		`\\.\pipe\RemoteHelp.3.`,
		`\\.\pipe\RemoteHelp.3.0123456789abcdef0123456789abcdeF`,
		`\\.\pipe\RemoteHelp.3.0123456789abcdef0123456789abcde`,
		`\\.\pipe\RemoteHelp.3.0123456789abcdef0123456789abcdef0`,
		`\\.\pipe\RemoteHelp.33.0123456789abcdef0123456789abcdef`,
		`\\.\pipe\Other.3.0123456789abcdef0123456789abcdef`,
		`\\.\pipe\RemoteHelp.3.0123456789abcdef 123456789abcdef`,
	} {
		if ValidPipeName(3, bad) {
			t.Errorf("ValidPipeName(%q) = true", bad)
		}
	}
}

// memDir is a PipeDirectory in memory.
type memDir struct {
	mu      sync.Mutex
	names   map[uint32]string
	clears  int
	publish chan string // each published name (if not nil)
}

func newMemDir() *memDir { return &memDir{names: map[uint32]string{}, publish: make(chan string, 16)} }

func (d *memDir) Publish(id uint32, name string) error {
	d.mu.Lock()
	d.names[id] = name
	d.mu.Unlock()
	d.publish <- name
	return nil
}

func (d *memDir) Unpublish(id uint32, name string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.names[id] == name {
		delete(d.names, id)
	}
	return nil
}

func (d *memDir) Clear() error {
	d.mu.Lock()
	defer d.mu.Unlock()
	clear(d.names)
	d.clears++
	return nil
}

func (d *memDir) Lookup(id uint32) (string, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if n, ok := d.names[id]; ok {
		return n, nil
	}
	return "", ErrNoPipe
}

// TestPipeTable: a session's name is made up before its pipe exists (for
// the launcher), published only once the pipe is ready, and a server that
// ends late withdraws only its own name.
func TestPipeTable(t *testing.T) {
	d := newMemDir()
	tb := NewPipeTable(d)
	if _, ok := tb.Name(5); ok {
		t.Fatal("a name before any")
	}
	n1, err := tb.fresh(5)
	if err != nil || !ValidPipeName(5, n1) {
		t.Fatalf("fresh = %q, %v", n1, err)
	}
	if got, ok := tb.Name(5); !ok || got != n1 {
		t.Fatalf("Name = %q", got)
	}
	if _, err := d.Lookup(5); !errors.Is(err, ErrNoPipe) {
		t.Fatal("published before the pipe is ready")
	}
	nm := tb.namer(5)
	if got, _ := nm.first(); got != n1 {
		t.Fatalf("first = %q, want %q", got, n1)
	}
	nm.ready(n1)
	if got, _ := d.Lookup(5); got != n1 {
		t.Fatalf("published %q", got)
	}
	// The user changes: a new name, while the old server is still ending.
	n2, _ := tb.fresh(5)
	nm.gone(n1)
	if got, ok := tb.Name(5); !ok || got != n2 {
		t.Fatalf("the late gone took the new name: %q", got)
	}
	nm.ready(n1) // a stale ready does not publish
	if got, err := d.Lookup(5); err == nil {
		t.Fatalf("stale name published: %q", got)
	}
	nm.ready(n2)
	// Taken: withdrawn, and a new one.
	n3, err := nm.taken(n2)
	if err != nil || n3 == n2 || !ValidPipeName(5, n3) {
		t.Fatalf("taken = %q, %v", n3, err)
	}
	if _, err := d.Lookup(5); !errors.Is(err, ErrNoPipe) {
		t.Fatal("the taken name is still published")
	}
	tb.clear()
	if _, ok := tb.Name(5); ok || d.clearCount() != 1 {
		t.Fatal("clear left a name")
	}
}

// testRegistry is a RegistryPipes under a key of its own in HKCU (never
// HKLM), deleted at the end; its access adds the test user.
func testRegistry(t *testing.T) *RegistryPipes {
	t.Helper()
	b := make([]byte, 8)
	rand.Read(b)
	base := `Software\RemoteHelpTest-` + hex.EncodeToString(b)
	r := &RegistryPipes{Root: registry.CURRENT_USER, Path: base + `\Pipes`,
		SDDL: PipesKeySDDL + "(A;OICI;KA;;;" + ownSID(t) + ")"}
	t.Cleanup(func() {
		registry.DeleteKey(registry.CURRENT_USER, r.Path)
		registry.DeleteKey(registry.CURRENT_USER, base)
	})
	return r
}

func TestRegistryPipes(t *testing.T) {
	if p := PipeRegistry(); p.Root != registry.LOCAL_MACHINE || p.Path != `SOFTWARE\RemoteHelp\Pipes` || p.SDDL != PipesKeySDDL {
		t.Fatalf("production directory %+v", p)
	}
	if !strings.Contains(PipesKeySDDL, "(A;OICI;KR;;;BU)") || strings.Contains(PipesKeySDDL, "KA;;;BU") || !strings.HasPrefix(PipesKeySDDL, "D:P") {
		t.Fatalf("PipesKeySDDL %q: Users must only read", PipesKeySDDL)
	}
	r := testRegistry(t)
	if _, err := r.Lookup(2); !errors.Is(err, ErrNoPipe) {
		t.Fatalf("Lookup with no key = %v", err)
	}
	if err := r.Unpublish(2, "x"); err != nil {
		t.Fatalf("Unpublish with no key = %v", err)
	}
	n, _ := NewPipeName(2)
	if err := r.Publish(2, n); err != nil {
		t.Fatal(err)
	}
	if got, err := r.Lookup(2); err != nil || got != n {
		t.Fatalf("Lookup = %q, %v", got, err)
	}
	if _, err := r.Lookup(3); !errors.Is(err, ErrNoPipe) {
		t.Fatalf("Lookup of another session = %v", err)
	}
	// The key's access is set: protected, Users read only.
	k, err := registry.OpenKey(r.Root, r.Path, registry.QUERY_VALUE|windows.READ_CONTROL)
	if err != nil {
		t.Fatal(err)
	}
	sd, err := windows.GetSecurityInfo(windows.Handle(k), windows.SE_REGISTRY_KEY, windows.DACL_SECURITY_INFORMATION)
	k.Close()
	if err != nil {
		t.Fatal(err)
	}
	if s := sd.String(); !strings.HasPrefix(s, "D:P") || !strings.Contains(s, ";;;BU)") || strings.Contains(s, "KA;;;BU") {
		t.Fatalf("key access %s", s)
	}
	// Unpublish of another name keeps it; of its name removes it.
	if err := r.Unpublish(2, "other"); err != nil {
		t.Fatal(err)
	}
	if got, _ := r.Lookup(2); got != n {
		t.Fatal("Unpublish of another name removed it")
	}
	if err := r.Unpublish(2, n); err != nil {
		t.Fatal(err)
	}
	if _, err := r.Lookup(2); !errors.Is(err, ErrNoPipe) {
		t.Fatalf("after Unpublish: %v", err)
	}
	// A value that is not a pipe name of the session is refused.
	r.Publish(2, `\\.\pipe\RemoteHelp.2`)
	if got, err := r.Lookup(2); err == nil {
		t.Fatalf("Lookup of an old-style name = %q", got)
	}
	r.Publish(2, n)
	if err := r.Clear(); err != nil {
		t.Fatal(err)
	}
	if _, err := registry.OpenKey(r.Root, r.Path, registry.QUERY_VALUE); !errors.Is(err, registry.ErrNotExist) {
		t.Fatalf("Clear left the key: %v", err)
	}
}

// squat runs a process that holds the pipe name until release.
func squat(t *testing.T, name string) (release func()) {
	t.Helper()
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
	ready := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stdout)
		for sc.Scan() {
			if strings.HasPrefix(sc.Text(), "ready") || strings.HasPrefix(sc.Text(), "error") {
				ready <- sc.Text()
			}
		}
		close(ready)
	}()
	if r := <-ready; r != "ready" {
		cmd.Process.Kill()
		t.Fatalf("squatter: %q", r)
	}
	var once sync.Once
	release = func() {
		once.Do(func() {
			stdin.Close()
			cmd.Wait()
		})
	}
	t.Cleanup(func() { cmd.Process.Kill(); release() })
	return release
}

// testSessionID is a session ID for pipe names only (the client check uses
// the real one): no RemoteHelp service on this PC can hold its names.
func testSessionID() uint32 {
	b := make([]byte, 2)
	rand.Read(b)
	return 4000000000 + uint32(b[0])<<8 | uint32(b[1])
}

// TestSessionPipeOldNameSquatted (I2): another user holding the old fixed
// name of a session (`RemoteHelp.<session ID>`), made before the session
// existed, no longer matters: the service serves the session under a new
// random name, published once its first instance is made, and the part
// reaches the service there. Each start makes up another name.
func TestSessionPipeOldNameSquatted(t *testing.T) {
	id := testSessionID()
	old := pipePrefix + valueName(id)
	squat(t, old)

	var seen []string
	for range 2 {
		d := newMemDir()
		tb := NewPipeTable(d)
		tb.fresh(id) // as the shell does before the server starts
		p := startNamedPipes(t, tb.namer(id), testSDDL(t), selfCheck(t), time.Second)
		var name string
		select {
		case name = <-d.publish:
		case <-time.After(10 * time.Second):
			t.Fatal("nothing published")
		}
		if !ValidPipeName(id, name) || name == old {
			t.Fatalf("published %q", name)
		}
		if got, _ := tb.Name(id); got != name {
			t.Fatalf("the launcher's name %q, published %q", got, name)
		}
		c, err := dial(t, name, selfPID)
		if err != nil {
			t.Fatal(err)
		}
		exchange(t, c, p.conn(t), "ours")
		// The old name still leads to the squatter, which the part refuses.
		if _, err := dial(t, old, selfPID); !errors.Is(err, ErrWrongServer) {
			t.Fatalf("dial of the old name = %v, want ErrWrongServer", err)
		}
		p.stop(t)
		if _, err := d.Lookup(id); !errors.Is(err, ErrNoPipe) {
			t.Fatal("still published after the server stopped")
		}
		seen = append(seen, name)
	}
	if seen[0] == seen[1] {
		t.Fatal("the same name twice")
	}
}

// TestSessionPipeNameTaken: if the first instance of the session's name
// can't be made (someone holds it), the service never joins it: it makes
// up a new name, publishes that, and the part reaches the service there.
func TestSessionPipeNameTaken(t *testing.T) {
	id := testSessionID()
	held, _ := NewPipeName(id)
	squat(t, held)
	d := newMemDir()
	tb := NewPipeTable(d)
	tb.mu.Lock()
	tb.names[id] = held // as if the made-up name were taken
	tb.mu.Unlock()
	p := startNamedPipes(t, tb.namer(id), testSDDL(t), selfCheck(t), 50*time.Millisecond)
	var name string
	select {
	case name = <-d.publish:
	case <-time.After(10 * time.Second):
		t.Fatal("nothing published")
	}
	if name == held || !ValidPipeName(id, name) {
		t.Fatalf("published %q (held %q)", name, held)
	}
	if got, _ := tb.Name(id); got != name {
		t.Fatalf("the launcher's name %q, published %q", got, name)
	}
	c, err := dial(t, name, selfPID)
	if err != nil {
		t.Fatal(err)
	}
	exchange(t, c, p.conn(t), "ours")
}

func (d *memDir) clearCount() int {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.clears
}
