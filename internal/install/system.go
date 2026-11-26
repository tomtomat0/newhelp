// Package install puts helper.exe on the PC like a normal app (Program
// Files, Start menu, an Apps & features entry), sets up permanent access
// when the helpee allows a supporter's pair_request (device state, the
// turn-off Start menu entry, the service) and removes all of it again.
//
// Everything that needs administrator rights or touches the real system
// (SCM, Program Files, HKLM, shortcuts) goes through System, so the logic
// here is tested with the fake in internal/install/installtest.
package install

import "time"

// ServiceName is the name of the RemoteHelp service.
const ServiceName = "RemoteHelp"

// ServiceState is whether the service exists and runs.
type ServiceState int

const (
	ServiceMissing ServiceState = iota
	ServiceStopped
	ServiceRunning // running, or starting, stopping or paused
)

func (s ServiceState) String() string {
	switch s {
	case ServiceMissing:
		return "missing"
	case ServiceStopped:
		return "stopped"
	case ServiceRunning:
		return "running"
	}
	return "unknown"
}

// UninstallEntry is the Apps & features entry
// (HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\RemoteHelp).
// SetUninstallEntry also writes NoModify=1 and NoRepair=1.
type UninstallEntry struct {
	DisplayName     string
	DisplayVersion  string
	Publisher       string
	InstallLocation string
	DisplayIcon     string
	UninstallString string
	EstimatedSizeKB uint32
}

// System is what install needs from Windows. Windows() is the real one; the
// tests use installtest.System.
type System interface {
	// ProgramDir is FOLDERID_ProgramFiles\RemoteHelp.
	ProgramDir() string
	// StartMenuDir is FOLDERID_CommonPrograms, the Start menu of all users.
	StartMenuDir() string
	// SameFile reports whether a and b have the same content (SHA-256); a
	// missing b is false, not an error.
	SameFile(a, b string) (bool, error)
	// CopyFile copies src to dst through a temp file in dst's folder (made
	// if missing) that is renamed over dst.
	CopyFile(src, dst string) error
	// FileSize is the size of path in bytes.
	FileSize(path string) (int64, error)
	// RemoveAll removes path and everything in it; missing is not an error.
	RemoveAll(path string) error
	// RemoveFile removes the file path; missing is not an error.
	RemoveFile(path string) error
	// CreateShortcut makes the shortcut lnk to target with the arguments
	// args and the description desc, replacing one that is there.
	CreateShortcut(lnk, target, args, desc string) error
	// SetUninstallEntry writes the Apps & features entry.
	SetUninstallEntry(e UninstallEntry) error
	// InstalledVersion is the entry's DisplayVersion, "" if there is no
	// entry.
	InstalledVersion() (string, error)
	// RemoveUninstallEntry removes it; missing is not an error.
	RemoveUninstallEntry() error
	// Service says whether the service ServiceName exists and runs.
	Service() (ServiceState, error)
	// CreateService creates the service: `"exe" service`, LocalSystem,
	// automatic start, restarted after failures (Decision 23).
	CreateService(exe string) error
	// StartService starts the service; already running is not an error.
	StartService() error
	// StopService stops the service and waits up to timeout until it has
	// stopped; not running is not an error.
	StopService(timeout time.Duration) error
	// DeleteService removes the service (once it has stopped); missing is
	// not an error.
	DeleteService() error
	// WaitProcess waits up to d for the process pid to end; a process that
	// is not there has ended. It returns an error if it still runs after d.
	WaitProcess(pid uint32, d time.Duration) error
	// DeleteAtReboot has Windows delete path at the next restart.
	DeleteAtReboot(path string) error
}
