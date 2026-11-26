package install

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
	"golang.org/x/sys/windows/svc"
	"golang.org/x/sys/windows/svc/mgr"
)

// uninstallKey is the Apps & features entry under HKLM.
const uninstallKey = `SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\RemoteHelp`

// Service settings (Decision 23).
const (
	serviceDisplayName = "RemoteHelp"
	serviceDescription = "Dauerhafter Zugang für Ihren Helfer / Permanent access for your supporter"
	serviceArg         = "service"
	recoveryReset      = 24 * 60 * 60 // seconds: the failure count starts again after a day
)

var recoveryActions = []mgr.RecoveryAction{
	{Type: mgr.ServiceRestart, Delay: 5 * time.Second},
	{Type: mgr.ServiceRestart, Delay: 30 * time.Second},
	{Type: mgr.ServiceRestart, Delay: 60 * time.Second},
}

// shortcutTimeout is how long making a shortcut with PowerShell may take.
const shortcutTimeout = time.Minute

type winSystem struct{}

// Windows is the real System. Everything but ProgramDir, StartMenuDir,
// SameFile, FileSize, Service and WaitProcess needs administrator rights
// for the real folders, the registry and the service.
func Windows() System { return winSystem{} }

// systemVolume is the volume Windows is on ("C:"), from
// GetSystemWindowsDirectory, not from the environment.
func systemVolume() string {
	if win, err := windows.GetSystemWindowsDirectory(); err == nil && filepath.VolumeName(win) != "" {
		return filepath.VolumeName(win)
	}
	return `C:`
}

func (winSystem) ProgramDir() string {
	// FOLDERID_ProgramFiles comes from HKLM, not from the environment.
	pf, err := windows.KnownFolderPath(windows.FOLDERID_ProgramFiles, 0)
	if err != nil || pf == "" {
		pf = systemVolume() + `\Program Files`
	}
	return filepath.Join(pf, productName)
}

func (winSystem) StartMenuDir() string {
	p, err := windows.KnownFolderPath(windows.FOLDERID_CommonPrograms, 0)
	if err != nil || p == "" {
		p = systemVolume() + `\ProgramData\Microsoft\Windows\Start Menu\Programs`
	}
	return p
}

func fileHash(path string) ([]byte, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return nil, err
	}
	return h.Sum(nil), nil
}

func (winSystem) SameFile(a, b string) (bool, error) {
	ha, err := fileHash(a)
	if err != nil {
		return false, err
	}
	hb, err := fileHash(b)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	return bytes.Equal(ha, hb), nil
}

func randHex(n int) string {
	b := make([]byte, n)
	rand.Read(b)
	return hex.EncodeToString(b)
}

// CopyFile copies src to a temp file next to dst and renames it over dst.
// If dst is a running program (which can't be replaced, but can be
// renamed), it is first renamed aside and deleted at the next restart.
func (s winSystem) CopyFile(src, dst string) error {
	dir := filepath.Dir(dst)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	tmp, err := os.CreateTemp(dir, "."+filepath.Base(dst)+".*.tmp")
	if err != nil {
		return err
	}
	_, err = io.Copy(tmp, in)
	if err == nil {
		err = tmp.Sync()
	}
	if cerr := tmp.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Rename(tmp.Name(), dst)
		if err != nil {
			old := dst + "." + randHex(4) + ".old"
			if os.Rename(dst, old) == nil {
				if err = os.Rename(tmp.Name(), dst); err != nil {
					os.Rename(old, dst) // put it back
				} else if os.Remove(old) != nil {
					s.DeleteAtReboot(old) // still running: gone at the next restart
				}
			}
		}
	}
	if err != nil {
		os.Remove(tmp.Name())
	}
	return err
}

func (winSystem) FileSize(path string) (int64, error) {
	fi, err := os.Stat(path)
	if err != nil {
		return 0, err
	}
	return fi.Size(), nil
}

func (winSystem) RemoveAll(path string) error { return os.RemoveAll(path) }

func (winSystem) RemoveFile(path string) error {
	if err := os.Remove(path); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return nil
}

// shortcutScript makes a shortcut with WScript.Shell. The values travel as
// base64 of UTF-8, so no quoting can change them, and only .NET and COM are
// used, no cmdlets: PowerShell loads no module for it.
const shortcutScript = `$ErrorActionPreference='Stop';` +
	`function dec($s){[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($s))};` +
	`$sh=[Activator]::CreateInstance([Type]::GetTypeFromProgID('WScript.Shell'));` +
	`$l=$sh.CreateShortcut((dec '%s'));` +
	`$l.TargetPath=(dec '%s');$l.Arguments=(dec '%s');$l.Description=(dec '%s');$l.WorkingDirectory=(dec '%s');` +
	`$l.Save()`

func b64(s string) string { return base64.StdEncoding.EncodeToString([]byte(s)) }

func (winSystem) CreateShortcut(lnk, target, args, desc string) error {
	script := fmt.Sprintf(shortcutScript, b64(lnk), b64(target), b64(args), b64(desc), b64(filepath.Dir(target)))
	if _, err := runPowerShell(script); err != nil {
		return fmt.Errorf("shortcut %s: %w", lnk, err)
	}
	return nil
}

// runPowerShell runs script with Windows PowerShell (by its full path,
// without a window, profile or user modules) and returns its output.
func runPowerShell(script string) ([]byte, error) {
	sys, err := windows.GetSystemDirectory()
	if err != nil {
		return nil, err
	}
	ps := filepath.Join(sys, `WindowsPowerShell\v1.0\powershell.exe`)
	ctx, cancel := context.WithTimeout(context.Background(), shortcutTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, ps, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script)
	cmd.Env = withEnv(os.Environ(), "PSModulePath", filepath.Join(sys, `WindowsPowerShell\v1.0\Modules`))
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true, CreationFlags: windows.CREATE_NO_WINDOW}
	out, err := cmd.CombinedOutput()
	if err != nil {
		return out, fmt.Errorf("powershell: %w: %s", err, bytes.TrimSpace(out))
	}
	return out, nil
}

// withEnv returns environ with key (whatever its case) set to value.
func withEnv(environ []string, key, value string) []string {
	env := make([]string, 0, len(environ)+1)
	for _, e := range environ {
		if k, _, _ := strings.Cut(e, "="); strings.EqualFold(k, key) {
			continue
		}
		env = append(env, e)
	}
	return append(env, key+"="+value)
}

func (winSystem) SetUninstallEntry(e UninstallEntry) error {
	k, _, err := registry.CreateKey(registry.LOCAL_MACHINE, uninstallKey, registry.SET_VALUE|registry.WOW64_64KEY)
	if err != nil {
		return err
	}
	defer k.Close()
	for _, v := range []struct{ name, value string }{
		{"DisplayName", e.DisplayName},
		{"DisplayVersion", e.DisplayVersion},
		{"Publisher", e.Publisher},
		{"InstallLocation", e.InstallLocation},
		{"DisplayIcon", e.DisplayIcon},
		{"UninstallString", e.UninstallString},
	} {
		if err := k.SetStringValue(v.name, v.value); err != nil {
			return err
		}
	}
	for _, v := range []struct {
		name  string
		value uint32
	}{{"EstimatedSize", e.EstimatedSizeKB}, {"NoModify", 1}, {"NoRepair", 1}} {
		if err := k.SetDWordValue(v.name, v.value); err != nil {
			return err
		}
	}
	return nil
}

func (winSystem) InstalledVersion() (string, error) {
	k, err := registry.OpenKey(registry.LOCAL_MACHINE, uninstallKey, registry.QUERY_VALUE|registry.WOW64_64KEY)
	if errors.Is(err, registry.ErrNotExist) {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	defer k.Close()
	v, _, err := k.GetStringValue("DisplayVersion")
	if errors.Is(err, registry.ErrNotExist) {
		return "", nil
	}
	return v, err
}

func (winSystem) RemoveUninstallEntry() error {
	err := registry.DeleteKey(registry.LOCAL_MACHINE, uninstallKey)
	if errors.Is(err, registry.ErrNotExist) {
		return nil
	}
	return err
}

// openService opens ServiceName with access; ok is false if there is no
// such service.
func openService(access uint32) (s *mgr.Service, closeSCM func(), ok bool, err error) {
	scm, err := windows.OpenSCManager(nil, nil, windows.SC_MANAGER_CONNECT)
	if err != nil {
		return nil, nil, false, err
	}
	name, _ := windows.UTF16PtrFromString(ServiceName)
	h, err := windows.OpenService(scm, name, access)
	if errors.Is(err, windows.ERROR_SERVICE_DOES_NOT_EXIST) {
		windows.CloseServiceHandle(scm)
		return nil, nil, false, nil
	}
	if err != nil {
		windows.CloseServiceHandle(scm)
		return nil, nil, false, err
	}
	return &mgr.Service{Name: ServiceName, Handle: h}, func() {
		windows.CloseServiceHandle(h)
		windows.CloseServiceHandle(scm)
	}, true, nil
}

func (winSystem) Service() (ServiceState, error) {
	s, done, ok, err := openService(windows.SERVICE_QUERY_STATUS)
	if err != nil || !ok {
		return ServiceMissing, err
	}
	defer done()
	st, err := s.Query()
	if err != nil {
		return ServiceMissing, err
	}
	if st.State == svc.Stopped {
		return ServiceStopped, nil
	}
	return ServiceRunning, nil
}

func (winSystem) CreateService(exe string) error {
	m, err := mgr.Connect()
	if err != nil {
		return err
	}
	defer m.Disconnect()
	s, err := m.CreateService(ServiceName, exe, mgr.Config{
		DisplayName:  serviceDisplayName,
		Description:  serviceDescription,
		StartType:    mgr.StartAutomatic,
		ServiceType:  windows.SERVICE_WIN32_OWN_PROCESS,
		ErrorControl: mgr.ErrorNormal,
		// ServiceStartName "": LocalSystem.
	}, serviceArg)
	if err != nil {
		return err
	}
	defer s.Close()
	err = s.SetRecoveryActions(recoveryActions, recoveryReset)
	if err == nil {
		// A service that stops with an error exit code is restarted too.
		err = s.SetRecoveryActionsOnNonCrashFailures(true)
	}
	if err != nil {
		s.Delete()
		return fmt.Errorf("recovery actions: %w", err)
	}
	return nil
}

func (winSystem) StartService() error {
	s, done, ok, err := openService(windows.SERVICE_START)
	if err != nil {
		return err
	}
	if !ok {
		return fmt.Errorf("no service %s", ServiceName)
	}
	defer done()
	if err := s.Start(); err != nil && !errors.Is(err, windows.ERROR_SERVICE_ALREADY_RUNNING) {
		return err
	}
	return nil
}

func (winSystem) StopService(timeout time.Duration) error {
	s, done, ok, err := openService(windows.SERVICE_STOP | windows.SERVICE_QUERY_STATUS)
	if err != nil || !ok {
		return err
	}
	defer done()
	if _, err := s.Control(svc.Stop); err != nil &&
		!errors.Is(err, windows.ERROR_SERVICE_NOT_ACTIVE) &&
		!errors.Is(err, windows.ERROR_SERVICE_CANNOT_ACCEPT_CTRL) { // starting or stopping: wait below
		return err
	}
	deadline := time.Now().Add(timeout)
	for {
		st, err := s.Query()
		if err != nil {
			return err
		}
		if st.State == svc.Stopped {
			return nil
		}
		if st.State == svc.Running {
			s.Control(svc.Stop) // it was still starting when asked before
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("service %s did not stop within %v", ServiceName, timeout)
		}
		time.Sleep(200 * time.Millisecond)
	}
}

func (winSystem) DeleteService() error {
	s, done, ok, err := openService(windows.DELETE)
	if err != nil || !ok {
		return err
	}
	defer done()
	if err := s.Delete(); err != nil && !errors.Is(err, windows.ERROR_SERVICE_MARKED_FOR_DELETE) {
		return err
	}
	return nil
}

func (winSystem) WaitProcess(pid uint32, d time.Duration) error {
	h, err := windows.OpenProcess(windows.SYNCHRONIZE, false, pid)
	if errors.Is(err, windows.ERROR_INVALID_PARAMETER) {
		return nil // no such process: it has ended
	}
	if err != nil {
		return err
	}
	defer windows.CloseHandle(h)
	ev, err := windows.WaitForSingleObject(h, uint32(d.Milliseconds()))
	switch {
	case err != nil:
		return err
	case ev == uint32(windows.WAIT_TIMEOUT):
		return fmt.Errorf("process %d still runs after %v", pid, d)
	}
	return nil
}

func (winSystem) DeleteAtReboot(path string) error {
	p, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return err
	}
	return windows.MoveFileEx(p, nil, windows.MOVEFILE_DELAY_UNTIL_REBOOT)
}
