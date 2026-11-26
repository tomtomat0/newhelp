package helper

import (
	"errors"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
)

// ActivityLogDir is where the helper keeps the activity log, the data
// folder it shares with the service: device.DataDir().
func ActivityLogDir() string { return device.DataDir() }

// prepareLogDir makes l.dir with l.sddl as its access, or finds it there,
// and opens it without following links, keeping the handle in l.dirH for
// the whole run (see device.OpenTrustedDir: the folder must be a real folder
// owned by a trusted owner, or errUnsafeLog is returned).
func prepareLogDir(l *ActivityLog) error {
	h, err := device.OpenTrustedDir(l.dir, l.sddl, true, l.trusted)
	if errors.Is(err, device.ErrUnsafe) {
		return errUnsafeLog
	}
	if err != nil {
		return err
	}
	l.dirH = uintptr(h)
	return nil
}

// closeLogDir lets go of the folder.
func closeLogDir(l *ActivityLog) {
	if l.dirH != 0 {
		windows.CloseHandle(windows.Handle(l.dirH))
		l.dirH = 0
	}
	l.ready = false
}

// openInLogDir opens name in the held folder, never following a reparse
// point: a junction or symbolic link is opened as itself (device.OpenRel).
// sd, if not nil, is the owner and access a new file gets.
func openInLogDir(l *ActivityLog, name string, access, disposition, options uint32, sd *windows.SECURITY_DESCRIPTOR) (windows.Handle, error) {
	return device.OpenRel(windows.Handle(l.dirH), name, access, windows.FILE_SHARE_READ, disposition, options, sd)
}

// openLogFile opens activity.log in the held folder to append to it,
// making it if it is not there, and returns its size. It returns
// errUnsafeLog if it is a link (junction, symbolic link or a file with more
// than one name), not a plain file, or owned by an untrusted owner.
func openLogFile(l *ActivityLog) (logFile, int64, error) {
	// A new activity.log is owned by Administrators (l.fileSDDL, an owner
	// only: its access is inherited from the folder), whatever the
	// "default owner" policy would give it: the check below requires that.
	var sd *windows.SECURITY_DESCRIPTOR
	if l.fileSDDL != "" {
		var err error
		if sd, err = windows.SecurityDescriptorFromString(l.fileSDDL); err != nil {
			return nil, 0, err
		}
	}
	h, err := openInLogDir(l, logName,
		windows.FILE_APPEND_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL|windows.DELETE,
		windows.FILE_OPEN_IF, windows.FILE_NON_DIRECTORY_FILE, sd)
	if errors.Is(err, windows.STATUS_FILE_IS_A_DIRECTORY) {
		return nil, 0, errUnsafeLog // a folder or a junction
	}
	if err != nil {
		return nil, 0, err
	}
	info, err := device.CheckPlainFile(h, logName, l.trusted)
	if errors.Is(err, device.ErrUnsafe) {
		windows.CloseHandle(h)
		return nil, 0, errUnsafeLog
	}
	if err != nil {
		windows.CloseHandle(h)
		return nil, 0, err
	}
	return winLogFile{h, windows.Handle(l.dirH)}, int64(info.FileSizeHigh)<<32 | int64(info.FileSizeLow), nil
}

// checkNotLink returns errUnsafeLog if name in the held folder is a
// reparse point (junction or symbolic link); nil if it is not there.
func checkNotLink(l *ActivityLog, name string) error {
	h, err := openInLogDir(l, name, windows.FILE_READ_ATTRIBUTES, windows.FILE_OPEN, 0, nil)
	if errors.Is(err, windows.STATUS_OBJECT_NAME_NOT_FOUND) {
		return nil
	}
	if err != nil {
		return err
	}
	defer windows.CloseHandle(h)
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil {
		return err
	}
	if info.FileAttributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 {
		return errUnsafeLog
	}
	return nil
}

// winLogFile is activity.log opened by openLogFile, with the held folder.
type winLogFile struct{ h, dir windows.Handle }

// Write appends b: the handle may only append.
func (f winLogFile) Write(b []byte) (int, error) {
	var n uint32
	err := windows.WriteFile(f.h, b, &n, nil)
	return int(n), err
}

func (f winLogFile) Close() error { return windows.CloseHandle(f.h) }

// rename renames the open file to name in the held folder, replacing a file
// of that name (see device.RenameInto).
func (f winLogFile) rename(name string) error { return device.RenameInto(f.h, f.dir, name) }
