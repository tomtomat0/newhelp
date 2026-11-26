package service

import (
	"errors"
	"fmt"
	"path/filepath"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

// partArgs are the session part's arguments, before the pipe's name.
const partArgs = "agent --pipe "

// userLauncher starts exe's session part as the user of a session.
type userLauncher struct {
	exe   string
	names func(sessionID uint32) (string, bool)
}

// UserLauncher returns the Launcher that starts `"exe" agent --pipe NAME`,
// NAME being the session's pipe from names (no name yet: Launch fails and
// the service tries again), in a session as its logged-on user (not elevated: WTSQueryUserToken gives the
// filtered token of an administrator) on the interactive desktop, with the
// user's own environment, in exe's folder. exe is the installed helper.exe
// in the program folder, which only administrators can change. It needs
// SYSTEM.
func UserLauncher(exe string, names func(sessionID uint32) (string, bool)) Launcher {
	return userLauncher{exe, names}
}

// partCommandLine is the part's command line. A pipe name has no spaces or
// quotes (ValidPipeName), so it needs no quoting.
func partCommandLine(exe, pipe string) string { return `"` + exe + `" ` + partArgs + pipe }

func (l userLauncher) Launch(sessionID uint32) (Proc, error) {
	pipe, ok := l.names(sessionID)
	if !ok || !ValidPipeName(sessionID, pipe) {
		return nil, fmt.Errorf("service: no pipe for session %d yet", sessionID)
	}
	var user windows.Token
	if err := windows.WTSQueryUserToken(sessionID, &user); err != nil {
		return nil, fmt.Errorf("service: user token of session %d: %w", sessionID, err)
	}
	defer user.Close()
	var tok windows.Token
	if err := windows.DuplicateTokenEx(user, windows.MAXIMUM_ALLOWED, nil, windows.SecurityImpersonation, windows.TokenPrimary, &tok); err != nil {
		return nil, fmt.Errorf("service: duplicate the token of session %d: %w", sessionID, err)
	}
	defer tok.Close()
	var env *uint16
	if err := windows.CreateEnvironmentBlock(&env, tok, false); err != nil {
		return nil, fmt.Errorf("service: environment of session %d: %w", sessionID, err)
	}
	defer windows.DestroyEnvironmentBlock(env)

	app, err := windows.UTF16PtrFromString(l.exe)
	if err != nil {
		return nil, err
	}
	cmd, err := windows.UTF16PtrFromString(partCommandLine(l.exe, pipe))
	if err != nil {
		return nil, err
	}
	dir, err := windows.UTF16PtrFromString(filepath.Dir(l.exe))
	if err != nil {
		return nil, err
	}
	desktop, _ := windows.UTF16PtrFromString(`winsta0\default`)
	si := windows.StartupInfo{Desktop: desktop}
	si.Cb = uint32(unsafe.Sizeof(si))
	var pi windows.ProcessInformation
	// No handles are inherited; the program is named, not looked up.
	if err := windows.CreateProcessAsUser(tok, app, cmd, nil, nil, false,
		windows.CREATE_UNICODE_ENVIRONMENT|windows.CREATE_DEFAULT_ERROR_MODE, env, dir, &si, &pi); err != nil {
		return nil, fmt.Errorf("service: start the session part in session %d: %w", sessionID, err)
	}
	windows.CloseHandle(pi.Thread)
	return &userProc{h: pi.Process}, nil
}

// userProc is a started session part.
type userProc struct {
	h windows.Handle

	mu     sync.Mutex
	closed bool // h is closed: Wait has returned
}

// Wait waits for the process to end, then lets go of its handle.
func (p *userProc) Wait() error {
	_, err := windows.WaitForSingleObject(p.h, windows.INFINITE)
	p.mu.Lock()
	defer p.mu.Unlock()
	if !p.closed {
		p.closed = true
		windows.CloseHandle(p.h)
	}
	return err
}

// Kill ends the process; once Wait has returned it does nothing.
func (p *userProc) Kill() error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closed {
		return nil
	}
	err := windows.TerminateProcess(p.h, 1)
	if errors.Is(err, windows.ERROR_ACCESS_DENIED) {
		return nil // it is ending already
	}
	return err
}
