package service

import (
	"errors"
	"fmt"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/install"
)

// ErrNoService means the RemoteHelp service is not installed (permanent
// access is not on).
var ErrNoService = errors.New("service: the RemoteHelp service is not installed")

// ServicePID is the process ID of the running RemoteHelp service, for
// DialPipe. Any user may ask. It returns ErrNoService if there is no such
// service, and an error if it is not running.
func ServicePID() (uint32, error) { return servicePID(install.ServiceName) }

func servicePID(name string) (uint32, error) {
	scm, err := windows.OpenSCManager(nil, nil, windows.SC_MANAGER_CONNECT)
	if err != nil {
		return 0, fmt.Errorf("service: open the service manager: %w", err)
	}
	defer windows.CloseServiceHandle(scm)
	n, err := windows.UTF16PtrFromString(name)
	if err != nil {
		return 0, err
	}
	h, err := windows.OpenService(scm, n, windows.SERVICE_QUERY_STATUS)
	if errors.Is(err, windows.ERROR_SERVICE_DOES_NOT_EXIST) {
		return 0, ErrNoService
	}
	if err != nil {
		return 0, fmt.Errorf("service: open %s: %w", name, err)
	}
	defer windows.CloseServiceHandle(h)
	var st windows.SERVICE_STATUS_PROCESS
	var need uint32
	if err := windows.QueryServiceStatusEx(h, windows.SC_STATUS_PROCESS_INFO, (*byte)(unsafe.Pointer(&st)), uint32(unsafe.Sizeof(st)), &need); err != nil {
		return 0, fmt.Errorf("service: status of %s: %w", name, err)
	}
	if st.ProcessId == 0 {
		return 0, fmt.Errorf("service: %s is not running", name)
	}
	return st.ProcessId, nil
}
