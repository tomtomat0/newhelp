// Package installtest is an in-process install.System for tests (of
// install itself and of the end-to-end tests): it touches nothing on the
// PC and records every call in order.
package installtest

import (
	"fmt"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/install"
)

// Shortcut is a shortcut the fake made.
type Shortcut struct{ Target, Args, Desc string }

// System is a fake install.System. Set the exported fields before use; the
// methods are safe for concurrent use.
//
// Each call is recorded as its method name followed by its arguments, space
// separated ("CopyFile C:\a C:\b", "StopService", "CreateService C:\x"),
// and fails with Fail[method name] if set. State follows the service calls
// (Create → stopped, Start → running, Stop → stopped, Delete → missing).
type System struct {
	Dir, StartMenu string // ProgramDir() and StartMenuDir()
	Same           bool   // SameFile's answer
	Size           int64  // FileSize's answer

	mu        sync.Mutex
	calls     []string
	state     install.ServiceState
	entry     *install.UninstallEntry
	shortcuts map[string]Shortcut
	fail      map[string]error
}

// New returns a fake with ProgramDir `C:\Program Files\RemoteHelp`, Start
// menu `C:\ProgramData\Microsoft\Windows\Start Menu\Programs` and no
// service.
func New() *System {
	return &System{
		Dir:       `C:\Program Files\RemoteHelp`,
		StartMenu: `C:\ProgramData\Microsoft\Windows\Start Menu\Programs`,
		Size:      8 << 20,
		shortcuts: map[string]Shortcut{},
		fail:      map[string]error{},
	}
}

// Fail makes every later call of method return err (nil: succeed again).
func (s *System) Fail(method string, err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err == nil {
		delete(s.fail, method)
		return
	}
	s.fail[method] = err
}

// SetState sets the service's state.
func (s *System) SetState(st install.ServiceState) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.state = st
}

// State is the service's state now.
func (s *System) State() install.ServiceState {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.state
}

// Record adds a call to the log, so a test's other fakes (a Store) can show
// where their calls fall among the System's.
func (s *System) Record(call string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.calls = append(s.calls, call)
}

// Calls returns the calls so far.
func (s *System) Calls() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string(nil), s.calls...)
}

// Reset forgets the calls so far.
func (s *System) Reset() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.calls = nil
}

// Entry is the uninstall entry, nil if there is none.
func (s *System) Entry() *install.UninstallEntry {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.entry == nil {
		return nil
	}
	e := *s.entry
	return &e
}

// Shortcuts returns the shortcuts there are, by path.
func (s *System) Shortcuts() map[string]Shortcut {
	s.mu.Lock()
	defer s.mu.Unlock()
	m := make(map[string]Shortcut, len(s.shortcuts))
	for k, v := range s.shortcuts {
		m[k] = v
	}
	return m
}

// call records method with args and returns its configured error.
func (s *System) call(method string, args ...any) error {
	parts := []string{method}
	for _, a := range args {
		parts = append(parts, fmt.Sprint(a))
	}
	s.calls = append(s.calls, strings.Join(parts, " "))
	return s.fail[method]
}

func (s *System) ProgramDir() string   { return s.Dir }
func (s *System) StartMenuDir() string { return s.StartMenu }

func (s *System) SameFile(a, b string) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("SameFile", a, b); err != nil {
		return false, err
	}
	return s.Same, nil
}

func (s *System) CopyFile(src, dst string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.call("CopyFile", src, dst)
}

func (s *System) FileSize(path string) (int64, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("FileSize", path); err != nil {
		return 0, err
	}
	return s.Size, nil
}

func (s *System) RemoveAll(path string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("RemoveAll", path); err != nil {
		return err
	}
	for k := range s.shortcuts {
		if strings.HasPrefix(strings.ToLower(k), strings.ToLower(path)+`\`) {
			delete(s.shortcuts, k)
		}
	}
	return nil
}

func (s *System) RemoveFile(path string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("RemoveFile", path); err != nil {
		return err
	}
	delete(s.shortcuts, path)
	return nil
}

func (s *System) CreateShortcut(lnk, target, args, desc string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("CreateShortcut", lnk, target, args, desc); err != nil {
		return err
	}
	s.shortcuts[lnk] = Shortcut{target, args, desc}
	return nil
}

func (s *System) SetUninstallEntry(e install.UninstallEntry) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("SetUninstallEntry"); err != nil {
		return err
	}
	s.entry = &e
	return nil
}

// InstalledVersion is the DisplayVersion of the entry SetUninstallEntry
// wrote, "" if there is none.
func (s *System) InstalledVersion() (string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("InstalledVersion"); err != nil {
		return "", err
	}
	if s.entry == nil {
		return "", nil
	}
	return s.entry.DisplayVersion, nil
}

func (s *System) RemoveUninstallEntry() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("RemoveUninstallEntry"); err != nil {
		return err
	}
	s.entry = nil
	return nil
}

func (s *System) Service() (install.ServiceState, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("Service"); err != nil {
		return 0, err
	}
	return s.state, nil
}

func (s *System) CreateService(exe string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("CreateService", exe); err != nil {
		return err
	}
	if s.state != install.ServiceMissing {
		return fmt.Errorf("installtest: service %s exists", install.ServiceName)
	}
	s.state = install.ServiceStopped
	return nil
}

func (s *System) StartService() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("StartService"); err != nil {
		return err
	}
	if s.state == install.ServiceMissing {
		return fmt.Errorf("installtest: no service %s", install.ServiceName)
	}
	s.state = install.ServiceRunning
	return nil
}

func (s *System) StopService(timeout time.Duration) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("StopService"); err != nil {
		return err
	}
	if s.state == install.ServiceRunning {
		s.state = install.ServiceStopped
	}
	return nil
}

func (s *System) DeleteService() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.call("DeleteService"); err != nil {
		return err
	}
	s.state = install.ServiceMissing
	return nil
}

func (s *System) WaitProcess(pid uint32, d time.Duration) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.call("WaitProcess", pid, d)
}

func (s *System) DeleteAtReboot(path string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.call("DeleteAtReboot", path)
}

var _ install.System = (*System)(nil)
