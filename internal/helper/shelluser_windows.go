package helper

import (
	"errors"
	"fmt"
	"path/filepath"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
)

var (
	shUser32   = windows.NewLazySystemDLL("user32.dll")
	shAdvapi32 = windows.NewLazySystemDLL("advapi32.dll")

	procGetShellWindow         = shUser32.NewProc("GetShellWindow")
	procCreateProcessWithToken = shAdvapi32.NewProc("CreateProcessWithTokenW")
)

const createUnicodeEnvironment = 0x00000400

// shellCommandLine quotes exe and args into one command line.
func shellCommandLine(exe string, args []string) string {
	return windows.ComposeCommandLine(append([]string{exe}, args...))
}

// StartAsShellUser starts exe with args as the user who is signed in at the
// desktop, not as the (possibly different, elevated) account this process
// runs as: it takes the token of the process that owns the shell window
// (Explorer), duplicates it as a primary token and starts the program with
// it. The caller needs the privilege to do that, which an administrator's
// elevated process has. It does not wait for the program. It returns an error
// if there is no shell window or any step fails.
func StartAsShellUser(exe string, args []string) error {
	hwnd, _, _ := procGetShellWindow.Call()
	if hwnd == 0 {
		return errors.New("there is no shell window")
	}
	var pid uint32
	if _, err := windows.GetWindowThreadProcessId(windows.HWND(hwnd), &pid); err != nil {
		return fmt.Errorf("find the shell process: %w", err)
	}
	if pid == 0 {
		return errors.New("find the shell process: no process id")
	}
	proc, err := windows.OpenProcess(windows.PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
	if err != nil {
		return fmt.Errorf("open the shell process: %w", err)
	}
	defer windows.CloseHandle(proc)
	var tok windows.Token
	if err := windows.OpenProcessToken(proc, windows.TOKEN_DUPLICATE|windows.TOKEN_QUERY|windows.TOKEN_ASSIGN_PRIMARY, &tok); err != nil {
		return fmt.Errorf("open the shell token: %w", err)
	}
	defer tok.Close()
	var primary windows.Token
	if err := windows.DuplicateTokenEx(tok, windows.MAXIMUM_ALLOWED, nil, windows.SecurityImpersonation, windows.TokenPrimary, &primary); err != nil {
		return fmt.Errorf("duplicate the shell token: %w", err)
	}
	defer primary.Close()

	// The user's own environment, not the administrator's.
	var env *uint16
	flags := uint32(0)
	if err := windows.CreateEnvironmentBlock(&env, primary, false); err == nil {
		defer windows.DestroyEnvironmentBlock(env)
		flags |= createUnicodeEnvironment
	} else {
		env = nil
	}

	exeP, err := windows.UTF16PtrFromString(exe)
	if err != nil {
		return err
	}
	cmdP, err := windows.UTF16FromString(shellCommandLine(exe, args)) // writable: the call may change it
	if err != nil {
		return err
	}
	dirP, err := windows.UTF16PtrFromString(filepath.Dir(exe))
	if err != nil {
		return err
	}
	si := windows.StartupInfo{}
	si.Cb = uint32(unsafe.Sizeof(si))
	var pi windows.ProcessInformation
	// LOGON_WITH_PROFILE = 0: the profile is already loaded for the signed-in user.
	r, _, callErr := procCreateProcessWithToken.Call(uintptr(primary), 0,
		uintptr(unsafe.Pointer(exeP)), uintptr(unsafe.Pointer(&cmdP[0])), uintptr(flags),
		uintptr(unsafe.Pointer(env)), uintptr(unsafe.Pointer(dirP)),
		uintptr(unsafe.Pointer(&si)), uintptr(unsafe.Pointer(&pi)))
	if r == 0 {
		if en, ok := callErr.(syscall.Errno); !ok || en == 0 {
			callErr = errors.New("CreateProcessWithTokenW failed")
		}
		return fmt.Errorf("start %s as the signed-in user: %w", exe, callErr)
	}
	windows.CloseHandle(pi.Thread)
	windows.CloseHandle(pi.Process)
	return nil
}
