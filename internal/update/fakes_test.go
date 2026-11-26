package update_test

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/service/servicetest"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/update/updatetest"
	"github.com/tomtomat0/newhelp/internal/version"
)

const waitLong = 5 * time.Second

var t0 = time.Date(2026, 11, 26, 9, 0, 0, 0, time.UTC)

var (
	oldBody = []byte("MZ old helper 1.0.0")
	newBody = []byte("MZ new helper 1.1.0 with some more bytes")
)

// server is a relay's update folder: manifest and helper.exe. Each request
// is recorded ("GET manifest", "GET helper.exe").
type server struct {
	rec *updatetest.Recorder
	srv *httptest.Server

	mu       sync.Mutex
	manifest []byte
	exe      []byte
	status   int // manifest status if not 0
	// onManifest, if set, is called on each manifest request before it is
	// answered.
	onManifest func()
	// manifestStatus, if set, decides each manifest request's status (0:
	// served), instead of status.
	manifestStatus func() int
}

func newServer(t *testing.T, rec *updatetest.Recorder) *server {
	s := &server{rec: rec}
	s.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		m, exe, status, hook, decide := s.manifest, s.exe, s.status, s.onManifest, s.manifestStatus
		s.mu.Unlock()
		switch r.URL.Path {
		case "/v1/update/manifest":
			s.rec.Record("GET manifest")
			if hook != nil {
				hook()
			}
			if decide != nil {
				status = decide()
			}
			if status != 0 {
				w.WriteHeader(status)
				return
			}
			if m == nil {
				http.NotFound(w, r)
				return
			}
			w.Write(m)
		case "/v1/update/helper.exe":
			s.rec.Record("GET helper.exe")
			w.Write(exe)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(s.srv.Close)
	return s
}

func (s *server) client() update.Client {
	return update.Client{BaseURL: s.srv.URL, HTTP: s.srv.Client()}
}

// set serves manifest and exe as they are.
func (s *server) set(manifest, exe []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.manifest, s.exe = manifest, exe
}

// failManifest makes the manifest answer status (0: serve it again).
func (s *server) failManifest(status int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.status = status
}

func sum(b []byte) string {
	h := sha256.Sum256(b)
	return hex.EncodeToString(h[:])
}

func manifestFor(v string, body []byte) update.Manifest {
	return update.Manifest{Product: update.Product, Version: v, SHA256: sum(body), Size: int64(len(body)), URL: "/v1/update/helper.exe"}
}

func sign(t *testing.T, m update.Manifest, priv ed25519.PrivateKey) []byte {
	t.Helper()
	b, err := update.Sign(m, priv)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func newKey(t *testing.T) (ed25519.PublicKey, ed25519.PrivateKey) {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return pub, priv
}

func writeFile(t *testing.T, p string, b []byte) {
	t.Helper()
	if err := os.WriteFile(p, b, 0o600); err != nil {
		t.Fatal(err)
	}
}

// content is the file's content, nil if it is missing.
func content(t *testing.T, p string) []byte {
	t.Helper()
	b, err := os.ReadFile(p)
	if err != nil {
		return nil
	}
	return b
}

// recLock is a session lock whose TryLock calls are recorded.
type recLock struct {
	*servicetest.Lock
	rec *updatetest.Recorder
}

func (l recLock) TryLock() (func(), bool, error) {
	l.rec.Record("TryLock")
	return l.Lock.TryLock()
}

// urig is an Updater on fakes, with helper.exe of version 1.0.0 in a temp
// program folder.
type urig struct {
	t      *testing.T
	dir    string
	pub    ed25519.PublicKey
	priv   ed25519.PrivateKey
	rec    *updatetest.Recorder
	srv    *server
	files  *updatetest.Files
	store  *servicetest.Store
	lock   *servicetest.Lock
	clk    *servicetest.Clock
	u      *update.Updater
	wdErr  error // StartWatchdog's answer
	logsMu sync.Mutex
	logs   []string
	logfs  []string
	shown  []string // SetDisplayVersion calls
}

func newURig(t *testing.T, current string) *urig {
	t.Helper()
	r := &urig{t: t, dir: t.TempDir(), rec: &updatetest.Recorder{}, lock: &servicetest.Lock{}, clk: servicetest.NewClock(t0)}
	r.pub, r.priv = newKey(t)
	r.srv = newServer(t, r.rec)
	r.files = &updatetest.Files{Rec: r.rec}
	r.store = servicetest.NewStore(nil)
	r.store.OnCall = func(c string) {
		if strings.HasPrefix(c, "SaveJSON") {
			r.rec.Record(c)
		}
	}
	writeFile(t, filepath.Join(r.dir, "helper.exe"), oldBody)
	cur, err := version.Parse(current)
	if err != nil {
		t.Fatal(err)
	}
	r.u = &update.Updater{
		Client: r.srv.client(), Pub: r.pub, Current: cur, ProgramDir: r.dir,
		Files: r.files, State: r.store, Lock: recLock{r.lock, r.rec},
		StartWatchdog: func(old string) error {
			r.rec.Record("StartWatchdog " + filepath.Base(old))
			return r.wdErr
		},
		SetDisplayVersion: func(v string) error {
			r.logsMu.Lock()
			defer r.logsMu.Unlock()
			r.shown = append(r.shown, v)
			return nil
		},
		Log: func(line string) {
			r.logsMu.Lock()
			defer r.logsMu.Unlock()
			r.logs = append(r.logs, line)
		},
		Logf: func(format string, args ...any) {
			r.logsMu.Lock()
			defer r.logsMu.Unlock()
			r.logfs = append(r.logfs, fmt.Sprintf(format, args...))
		},
		Lang: "en", Now: r.clk.Now, After: r.clk.After,
	}
	return r
}

// publish serves version v with body, signed with the release key.
func (r *urig) publish(v string, body []byte) {
	r.srv.set(sign(r.t, manifestFor(v, body), r.priv), body)
}

func (r *urig) path(name string) string { return filepath.Join(r.dir, name) }

func (r *urig) Logs() []string {
	r.logsMu.Lock()
	defer r.logsMu.Unlock()
	return slices.Clone(r.logs)
}

func (r *urig) Logfs() []string {
	r.logsMu.Lock()
	defer r.logsMu.Unlock()
	return slices.Clone(r.logfs)
}

func (r *urig) Shown() []string {
	r.logsMu.Lock()
	defer r.logsMu.Unlock()
	return slices.Clone(r.shown)
}

func (r *urig) pending() update.Pending {
	r.t.Helper()
	var p update.Pending
	if err := r.store.LoadJSON(update.StateFile, &p); err != nil {
		r.t.Fatalf("update.json: %v", err)
	}
	return p
}

func (r *urig) setPending(p update.Pending) {
	r.t.Helper()
	if err := r.store.SaveJSON(update.StateFile, p); err != nil {
		r.t.Fatal(err)
	}
}

func (r *urig) check() (update.Outcome, error) {
	ctx, cancel := context.WithTimeout(context.Background(), waitLong)
	defer cancel()
	return r.u.Check(ctx)
}

// count is the number of calls equal to c.
func count(calls []string, c string) int {
	n := 0
	for _, x := range calls {
		if x == c {
			n++
		}
	}
	return n
}

// drive advances clk by each wait asked for until done is closed; at, if
// set, is called with the time since t0 the clock is about to reach.
func drive(clk *servicetest.Clock, done <-chan struct{}, at func(elapsed time.Duration)) {
	go func() {
		for {
			select {
			case d := <-clk.Waits():
				if at != nil {
					at(clk.Now().Add(d).Sub(t0))
				}
				clk.Advance(d)
			case <-done:
				return
			}
		}
	}()
}

// onManifestRequest sets the hook called on each manifest request.
func (s *server) onManifestRequest(f func()) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onManifest = f
}

// decideManifest sets the function that decides each manifest request's
// status (0: served).
func (s *server) decideManifest(f func() int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.manifestStatus = f
}
