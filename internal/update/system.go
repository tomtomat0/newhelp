package update

import (
	"errors"
	"fmt"
	"time"

	"github.com/tomtomat0/newhelp/internal/install"
)

// System is Files and SCM on top of install.System (the same SCM and file
// calls install uses); only Replace is its own (ReplaceFile on Windows).
type System struct {
	Sys install.System
	// ReplaceFile moves from over to in one step.
	ReplaceFile func(from, to string) error
	// Poll is WaitStopped's interval (0: 250 ms).
	Poll time.Duration
}

func (s System) Copy(from, to string) error { return s.Sys.CopyFile(from, to) }

func (s System) Replace(from, to string) error {
	if s.ReplaceFile == nil {
		return errors.New("update: no ReplaceFile")
	}
	return s.ReplaceFile(from, to)
}

func (s System) Remove(p string) error { return s.Sys.RemoveFile(p) }

func (s System) Exists(p string) bool {
	_, err := s.Sys.FileSize(p)
	return err == nil
}

func (s System) Stop(timeout time.Duration) error { return s.Sys.StopService(timeout) }

func (s System) Start() error { return s.Sys.StartService() }

// WaitStopped polls the service's state until it is stopped or missing.
func (s System) WaitStopped(timeout time.Duration) error {
	poll := s.Poll
	if poll <= 0 {
		poll = 250 * time.Millisecond
	}
	end := time.Now().Add(timeout)
	for {
		st, err := s.Sys.Service()
		if err == nil && st != install.ServiceRunning {
			return nil
		}
		if time.Now().After(end) {
			if err != nil {
				return err
			}
			return fmt.Errorf("update: the service still runs after %v", timeout)
		}
		time.Sleep(poll)
	}
}

func (s System) Installed() (bool, error) {
	st, err := s.Sys.Service()
	if err != nil {
		return true, err
	}
	return st != install.ServiceMissing, nil
}

var (
	_ Files = System{}
	_ SCM   = System{}
)
