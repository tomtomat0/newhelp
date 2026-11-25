package helper

import (
	"errors"
	"path/filepath"
	"unsafe"

	"golang.org/x/sys/windows"
)

// ActivityLogDir is where the helper keeps the activity log:
// <system drive>\ProgramData\RemoteHelp. The system drive comes from
// GetSystemWindowsDirectory, not from the environment (the ProgramData and
// SystemDrive variables, which the ProgramData known folder also expands),
// since the helpee's account could point those at a folder it controls.
func ActivityLogDir() string {
	vol := `C:`
	if win, err := windows.GetSystemWindowsDirectory(); err == nil && filepath.VolumeName(win) != "" {
		vol = filepath.VolumeName(win)
	}
	return vol + `\ProgramData\RemoteHelp`
}

// prepareLogDir makes l.dir with l.sddl as its access, or finds it there,
// and opens it without following links, keeping the handle in l.dirH for
// the whole run. The handle does not share delete access, so the folder
// cannot be renamed, deleted or swapped for a junction while it is held.
// The folder must be a real folder (not a junction or link) owned by a
// trusted owner, or errUnsafeLog is returned; its access is then (re)set to
// l.sddl on the folder alone (not passed on to what is in it, which could
// be links). All checks are made on the held handle.
func prepareLogDir(l *ActivityLog) error {
	sd, err := windows.SecurityDescriptorFromString(l.sddl)
	if err != nil {
		return err
	}
	p, err := windows.UTF16PtrFromString(l.dir)
	if err != nil {
		return err
	}
	sa := &windows.SecurityAttributes{SecurityDescriptor: sd}
	sa.Length = uint32(unsafe.Sizeof(*sa))
	if err := windows.CreateDirectory(p, sa); err != nil && !errors.Is(err, windows.ERROR_ALREADY_EXISTS) {
		return err
	}
	h, err := windows.CreateFile(p,
		windows.READ_CONTROL|windows.WRITE_DAC|windows.FILE_READ_ATTRIBUTES|windows.FILE_LIST_DIRECTORY|windows.FILE_TRAVERSE|windows.SYNCHRONIZE,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE, // no FILE_SHARE_DELETE: it stays where it is
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return errUnsafeLog // can't check it: don't use it
	}
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil ||
		info.FileAttributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.FileAttributes&windows.FILE_ATTRIBUTE_DIRECTORY == 0 ||
		!trustedOwner(l, h) ||
		// SetKernelObjectSecurity, unlike SetSecurityInfo, does not pass
		// the new access on to what is in the folder.
		windows.SetKernelObjectSecurity(h, windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, sd) != nil {
		windows.CloseHandle(h)
		return errUnsafeLog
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

// trustedOwner reports whether the object h is owned by a trusted owner.
func trustedOwner(l *ActivityLog, h windows.Handle) bool {
	sd, err := windows.GetSecurityInfo(h, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION)
	if err != nil {
		return false
	}
	owner, _, err := sd.Owner()
	return err == nil && owner != nil && l.trusted(owner.String())
}

// openInLogDir opens name in the held folder, never following a reparse
// point: a junction or symbolic link is opened as itself.
func openInLogDir(l *ActivityLog, name string, access, disposition, options uint32) (windows.Handle, error) {
	us, err := windows.NewNTUnicodeString(name)
	if err != nil {
		return 0, err
	}
	oa := windows.OBJECT_ATTRIBUTES{RootDirectory: windows.Handle(l.dirH), ObjectName: us, Attributes: windows.OBJ_CASE_INSENSITIVE}
	oa.Length = uint32(unsafe.Sizeof(oa))
	var h windows.Handle
	var iosb windows.IO_STATUS_BLOCK
	err = windows.NtCreateFile(&h, access|windows.SYNCHRONIZE, &oa, &iosb, nil, windows.FILE_ATTRIBUTE_NORMAL,
		windows.FILE_SHARE_READ, disposition, options|windows.FILE_SYNCHRONOUS_IO_NONALERT|windows.FILE_OPEN_REPARSE_POINT, 0, 0)
	return h, err
}

// openLogFile opens activity.log in the held folder to append to it,
// making it if it is not there, and returns its size. It returns
// errUnsafeLog if it is a link (junction, symbolic link or a file with more
// than one name), not a plain file, or owned by an untrusted owner.
func openLogFile(l *ActivityLog) (logFile, int64, error) {
	h, err := openInLogDir(l, logName,
		windows.FILE_APPEND_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL|windows.DELETE,
		windows.FILE_OPEN_IF, windows.FILE_NON_DIRECTORY_FILE)
	if errors.Is(err, windows.STATUS_FILE_IS_A_DIRECTORY) {
		return nil, 0, errUnsafeLog // a folder or a junction
	}
	if err != nil {
		return nil, 0, err
	}
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil {
		windows.CloseHandle(h)
		return nil, 0, err
	}
	if info.FileAttributes&(windows.FILE_ATTRIBUTE_REPARSE_POINT|windows.FILE_ATTRIBUTE_DIRECTORY) != 0 ||
		info.NumberOfLinks != 1 || !trustedOwner(l, h) {
		windows.CloseHandle(h)
		return nil, 0, errUnsafeLog
	}
	return winLogFile{h, windows.Handle(l.dirH)}, int64(info.FileSizeHigh)<<32 | int64(info.FileSizeLow), nil
}

// checkNotLink returns errUnsafeLog if name in the held folder is a
// reparse point (junction or symbolic link); nil if it is not there.
func checkNotLink(l *ActivityLog, name string) error {
	h, err := openInLogDir(l, name, windows.FILE_READ_ATTRIBUTES, windows.FILE_OPEN, 0)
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

// fileRenameInfo is FILE_RENAME_INFORMATION with room for a short name.
type fileRenameInfo struct {
	ReplaceIfExists uint32 // a BOOLEAN, in a union with DWORD Flags
	RootDirectory   windows.Handle
	FileNameLength  uint32 // in bytes
	FileName        [32]uint16
}

// rename renames the open file to name in the held folder (name relative to
// its handle, so the path is not looked up again), replacing a file of that
// name; a reparse point of that name is replaced as itself, not followed.
// It calls NtSetInformationFile: kernel32's SetFileInformationByHandle
// would take a bare name as relative to the current directory.
func (f winLogFile) rename(name string) error {
	u, err := windows.UTF16FromString(name)
	if err != nil {
		return err
	}
	u = u[:len(u)-1] // no terminating NUL
	var info fileRenameInfo
	if len(u) > len(info.FileName) {
		return errors.New("name too long")
	}
	info.ReplaceIfExists = 1
	info.RootDirectory = f.dir
	info.FileNameLength = uint32(2 * len(u))
	copy(info.FileName[:], u)
	var iosb windows.IO_STATUS_BLOCK
	return windows.NtSetInformationFile(f.h, &iosb, (*byte)(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info)), windows.FileRenameInformation)
}
