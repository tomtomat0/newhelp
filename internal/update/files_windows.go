package update

import (
	"os/exec"
	"syscall"

	"golang.org/x/sys/windows"
)

// ReplaceFile moves from over to in one step (MoveFileEx with
// MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH): after a power loss to
// is the whole old or the whole new file. It fails if to is a running
// program.
func ReplaceFile(from, to string) error {
	f, err := windows.UTF16PtrFromString(from)
	if err != nil {
		return err
	}
	t, err := windows.UTF16PtrFromString(to)
	if err != nil {
		return err
	}
	return windows.MoveFileEx(f, t, windows.MOVEFILE_REPLACE_EXISTING|windows.MOVEFILE_WRITE_THROUGH)
}

// StartWatchdog starts `exe update-watch` on its own: no console, its own
// process group and, if the service runs in a job that allows it, outside
// that job, so it outlives the service.
func StartWatchdog(exe string) error {
	const flags = windows.DETACHED_PROCESS | windows.CREATE_NEW_PROCESS_GROUP
	err := startDetached(exe, flags|windows.CREATE_BREAKAWAY_FROM_JOB)
	if err != nil {
		// A job that does not allow breakaway refuses the flag.
		err = startDetached(exe, flags)
	}
	return err
}

func startDetached(exe string, flags uint32) error {
	cmd := exec.Command(exe, "update-watch")
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: flags, HideWindow: true}
	if err := cmd.Start(); err != nil {
		return err
	}
	return cmd.Process.Release()
}
