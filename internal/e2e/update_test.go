// Updates end to end (M3b): a real relay serving its update folder, the
// real update.Client, Updater and Watchdog, with fake files (real files in a
// temp program folder), a fake service manager, store and session lock.
// What these tests can't reach (the service control manager, MoveFileEx in
// Program Files, the detached watchdog process) is in the README's smoke
// test.
package e2e

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/update/updatetest"
	"github.com/tomtomat0/newhelp/internal/version"
)

var (
	updOld = []byte("MZ helper 1.0.0")
	updNew = []byte("MZ helper 1.1.0, a little longer")
)

// updatePC is an installed helper 1.0.0 whose updater talks to a real relay
// that serves dir as its update folder.
type updatePC struct {
	t       *testing.T
	r       *rig
	updates string // the relay's update folder
	prog    string // the program folder
	rec     *updatetest.Recorder
	files   *updatetest.Files
	store   *servicetest.Store
	lock    *servicetest.Lock
	pub     ed25519.PublicKey
	priv    ed25519.PrivateKey

	mu       sync.Mutex
	watchdog []string // StartWatchdog's arguments
	logs     []string
	shown    []string
}

func newUpdatePC(t *testing.T) *updatePC {
	t.Helper()
	p := &updatePC{t: t, updates: t.TempDir(), prog: t.TempDir(), rec: &updatetest.Recorder{},
		store: servicetest.NewStore(nil), lock: &servicetest.Lock{}}
	p.files = &updatetest.Files{Rec: p.rec}
	var err error
	if p.pub, p.priv, err = ed25519.GenerateKey(rand.Reader); err != nil {
		t.Fatal(err)
	}
	p.r = newRigWith(t, relay.Options{UpdatesDir: p.updates})
	if err := os.WriteFile(filepath.Join(p.prog, "helper.exe"), updOld, 0o600); err != nil {
		t.Fatal(err)
	}
	return p
}

// publish puts helper.exe (body) and a manifest for version v signed with
// key in the relay's update folder, as the owner does.
func (p *updatePC) publish(v string, body []byte, key ed25519.PrivateKey) {
	p.t.Helper()
	h := sha256.Sum256(body)
	m, err := update.Sign(update.Manifest{Product: update.Product, Version: v, SHA256: hex.EncodeToString(h[:]),
		Size: int64(len(body)), URL: "/v1/update/helper.exe"}, key)
	if err != nil {
		p.t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(p.updates, "helper.exe"), body, 0o600); err != nil {
		p.t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(p.updates, "manifest.json"), m, 0o600); err != nil {
		p.t.Fatal(err)
	}
}

// updater is the service's updater of version v.
func (p *updatePC) updater(v string) *update.Updater {
	cur, err := version.Parse(v)
	if err != nil {
		p.t.Fatal(err)
	}
	return &update.Updater{
		Client: update.Client{BaseURL: p.r.URL}, Pub: p.pub, Current: cur, ProgramDir: p.prog,
		Files: p.files, State: p.store, Lock: p.lock,
		StartWatchdog: func(old string) error {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.watchdog = append(p.watchdog, old)
			return nil
		},
		SetDisplayVersion: func(v string) error {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.shown = append(p.shown, v)
			return nil
		},
		Log: func(line string) {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.logs = append(p.logs, line)
		},
		Lang: "en",
	}
}

func (p *updatePC) check(u *update.Updater) (update.Outcome, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	return u.Check(ctx)
}

func (p *updatePC) file(name string) []byte {
	b, _ := os.ReadFile(filepath.Join(p.prog, name))
	return b
}

// sawExeRequest reports whether the relay got a request for helper.exe.
func (p *updatePC) sawExeRequest() bool {
	return bytes.Contains(p.r.tap.Bytes(), []byte("GET /v1/update/helper.exe"))
}

func TestE2EUpdateBadSignature(t *testing.T) {
	p := newUpdatePC(t)
	_, other, _ := ed25519.GenerateKey(rand.Reader)
	p.publish("1.1.0", updNew, other)
	out, err := p.check(p.updater("1.0.0"))
	if out != update.NoUpdate || !errors.Is(err, update.ErrBadSignature) {
		t.Fatalf("Check = %v, %v; want ErrBadSignature", out, err)
	}
	if !bytes.Contains(p.r.tap.Bytes(), []byte("GET /v1/update/manifest")) {
		t.Fatal("the manifest was not asked for")
	}
	if p.sawExeRequest() {
		t.Fatal("the relay saw a request for helper.exe")
	}
	if len(p.rec.Calls()) != 0 || p.lock.Tries() != 0 {
		t.Fatalf("acted on a bad manifest: %q", p.rec.Calls())
	}
	if !bytes.Equal(p.file("helper.exe"), updOld) || p.file("helper.new.exe") != nil {
		t.Fatal("program folder changed")
	}
}

func TestE2EUpdateApplied(t *testing.T) {
	p := newUpdatePC(t)
	p.publish("1.1.0", updNew, p.priv)
	out, err := p.check(p.updater("1.0.0"))
	if out != update.Applied || err != nil {
		t.Fatalf("Check = %v, %v", out, err)
	}
	served, _ := os.ReadFile(filepath.Join(p.updates, "helper.exe"))
	if !bytes.Equal(p.file("helper.new.exe"), served) {
		t.Fatal("helper.new.exe is not the served file")
	}
	if !bytes.Equal(p.file("helper.old.exe"), updOld) {
		t.Fatal("old version not kept")
	}
	if want := []string{filepath.Join(p.prog, "helper.old.exe")}; !slices.Equal(p.watchdog, want) {
		t.Fatalf("watchdog started with %q, want %q", p.watchdog, want)
	}
	if !p.lock.Held() {
		t.Fatal("session lock not held for the swap")
	}

	// The watchdog swaps; the new service (1.1.0) reaches the relay and
	// confirms.
	clk := servicetest.NewClock(time.Now())
	scm := &updatetest.SCM{Rec: p.rec}
	newSvc := p.updater("1.1.0")
	scm.OnStart = newSvc.Confirm
	w := &update.Watchdog{Client: update.Client{BaseURL: p.r.URL}, Files: p.files, SCM: scm, State: p.store,
		ProgramDir: p.prog, Now: clk.Now, After: clk.After}
	done := make(chan struct{})
	go func() {
		for {
			select {
			case d := <-clk.Waits():
				clk.Advance(d)
			case <-done:
				return
			}
		}
	}()
	err = w.Run(context.Background())
	close(done)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(p.file("helper.exe"), updNew) {
		t.Fatal("helper.exe is not the new version")
	}
	if !slices.Equal(p.logs, []string{"Updated RemoteHelp to 1.1.0"}) || !slices.Equal(p.shown, []string{"1.1.0"}) {
		t.Fatalf("activity log %q, Apps & features %q", p.logs, p.shown)
	}
	// Nothing newer now.
	if out, err := p.check(newSvc); out != update.NoUpdate || err != nil {
		t.Fatalf("Check after the update = %v, %v", out, err)
	}
}
