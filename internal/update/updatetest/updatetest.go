// Package updatetest has fakes for update's Files and SCM, for update's own
// tests and the end-to-end tests. Files works on real files (in a test's
// temp folder); both record their calls on a shared Recorder, and both are
// safe for concurrent use.
package updatetest

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/update"
)

// Recorder keeps calls in order. Files and paths are recorded by their base
// name ("Copy helper.exe helper.old.exe").
type Recorder struct {
	mu    sync.Mutex
	calls []string
}

// Record adds a call.
func (r *Recorder) Record(call string) {
	if r == nil {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, call)
}

// Calls returns the calls so far.
func (r *Recorder) Calls() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]string(nil), r.calls...)
}

// failures hands out configured errors per method.
type failures struct {
	mu     sync.Mutex
	queue  map[string][]error
	always map[string]error
}

func (f *failures) set(method string, errs []error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.queue == nil {
		f.queue = map[string][]error{}
	}
	f.queue[method] = append(f.queue[method], errs...)
}

func (f *failures) setAlways(method string, err error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.always == nil {
		f.always = map[string]error{}
	}
	if err == nil {
		delete(f.always, method)
		return
	}
	f.always[method] = err
}

func (f *failures) next(method string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if q := f.queue[method]; len(q) > 0 {
		f.queue[method] = q[1:]
		return q[0]
	}
	return f.always[method]
}

// Files is a fake update.Files on real files.
type Files struct {
	Rec *Recorder
	f   failures
}

// Fail makes the next calls of method fail with errs, one each (a nil
// error lets that call succeed).
func (f *Files) Fail(method string, errs ...error) { f.f.set(method, errs) }

// FailAlways makes every later call of method fail with err (nil: succeed
// again).
func (f *Files) FailAlways(method string, err error) { f.f.setAlways(method, err) }

func (f *Files) record(method string, paths ...string) error {
	parts := []string{method}
	for _, p := range paths {
		parts = append(parts, filepath.Base(p))
	}
	f.Rec.Record(strings.Join(parts, " "))
	return f.f.next(method)
}

func (f *Files) Copy(from, to string) error {
	if err := f.record("Copy", from, to); err != nil {
		return err
	}
	b, err := os.ReadFile(from)
	if err != nil {
		return err
	}
	return os.WriteFile(to, b, 0o600)
}

func (f *Files) Replace(from, to string) error {
	if err := f.record("Replace", from, to); err != nil {
		return err
	}
	return os.Rename(from, to)
}

func (f *Files) Remove(p string) error {
	if err := f.record("Remove", p); err != nil {
		return err
	}
	if err := os.Remove(p); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return nil
}

// Exists is not recorded.
func (f *Files) Exists(p string) bool {
	_, err := os.Stat(p)
	return err == nil
}

// SCM is a fake update.SCM. It starts out with the service running.
type SCM struct {
	Rec *Recorder
	// OnStart, if set, is called after each Start that succeeded (the new
	// version confirming, say).
	OnStart func()
	// OnStop, if set, is called at the start of each Stop (the service
	// doing something just before it is stopped).
	OnStop func()

	f     failures
	mu    sync.Mutex
	state install.ServiceState
	set   bool
}

// Fail makes the next calls of method ("Stop", "Start", "WaitStopped",
// "Installed") fail with errs, one each.
func (s *SCM) Fail(method string, errs ...error) { s.f.set(method, errs) }

// FailAlways makes every later call of method fail with err (nil: succeed
// again).
func (s *SCM) FailAlways(method string, err error) { s.f.setAlways(method, err) }

// SetState sets the service's state.
func (s *SCM) SetState(st install.ServiceState) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.state, s.set = st, true
}

// State is the service's state.
func (s *SCM) State() install.ServiceState {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.set {
		return install.ServiceRunning
	}
	return s.state
}

func (s *SCM) Stop(timeout time.Duration) error {
	if s.OnStop != nil {
		s.OnStop()
	}
	s.Rec.Record("Stop")
	if err := s.f.next("Stop"); err != nil {
		return err
	}
	if s.State() != install.ServiceMissing {
		s.SetState(install.ServiceStopped)
	}
	return nil
}

func (s *SCM) Start() error {
	s.Rec.Record("Start")
	if err := s.f.next("Start"); err != nil {
		return err
	}
	if s.State() == install.ServiceMissing {
		return fmt.Errorf("updatetest: no service %s", install.ServiceName)
	}
	s.SetState(install.ServiceRunning)
	if s.OnStart != nil {
		s.OnStart()
	}
	return nil
}

func (s *SCM) WaitStopped(timeout time.Duration) error {
	s.Rec.Record("WaitStopped")
	if err := s.f.next("WaitStopped"); err != nil {
		return err
	}
	if s.State() == install.ServiceRunning {
		s.SetState(install.ServiceStopped) // the old version exits
	}
	return nil
}

// Installed is not recorded.
func (s *SCM) Installed() (bool, error) {
	if err := s.f.next("Installed"); err != nil {
		return true, err
	}
	return s.State() != install.ServiceMissing, nil
}

var (
	_ update.Files = (*Files)(nil)
	_ update.SCM   = (*SCM)(nil)
)
