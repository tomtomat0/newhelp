package helper

import (
	"errors"
	"os"
	"unsafe"

	"golang.org/x/sys/windows"
)

// prepareLogDir makes l.dir with l.sddl as its access. If it is already
// there, it must be a real folder (not a junction or link) owned by a
// trusted owner; its access is then reset to l.sddl, on the folder alone
// (not passed on to what is in it, which could be links). Otherwise it
// returns errUnsafeLog. Everything is done on a handle that does not follow
// links, so the folder cannot be swapped between the checks.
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
	err = windows.CreateDirectory(p, sa)
	if err == nil {
		return nil
	}
	if !errors.Is(err, windows.ERROR_ALREADY_EXISTS) {
		return err
	}
	h, err := windows.CreateFile(p, windows.READ_CONTROL|windows.WRITE_DAC|windows.FILE_READ_ATTRIBUTES,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, nil, windows.OPEN_EXISTING,
		windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return errUnsafeLog // can't check it: don't use it
	}
	defer windows.CloseHandle(h)
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil {
		return errUnsafeLog
	}
	if info.FileAttributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.FileAttributes&windows.FILE_ATTRIBUTE_DIRECTORY == 0 {
		return errUnsafeLog
	}
	if !trustedOwner(l, h) {
		return errUnsafeLog
	}
	// SetKernelObjectSecurity, unlike SetSecurityInfo, does not pass the
	// new access on to what is in the folder.
	if err := windows.SetKernelObjectSecurity(h, windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, sd); err != nil {
		return errUnsafeLog
	}
	return nil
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

// openLogFile opens path to append to it, making it if it is not there,
// and returns its size. It returns errUnsafeLog if path is a link
// (junction, symbolic link or a file with more than one name), not a plain
// file, or owned by an untrusted owner.
func openLogFile(l *ActivityLog, path string) (*os.File, int64, error) {
	if link, err := isLink(path); err != nil || link {
		return nil, 0, errUnsafeLog
	}
	p, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return nil, 0, err
	}
	h, err := windows.CreateFile(p, windows.FILE_APPEND_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL,
		windows.FILE_SHARE_READ, nil, windows.OPEN_ALWAYS,
		windows.FILE_ATTRIBUTE_NORMAL|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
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
	size := int64(info.FileSizeHigh)<<32 | int64(info.FileSizeLow)
	return os.NewFile(uintptr(h), path), size, nil
}

// isLink reports whether path is a reparse point (junction or symbolic
// link) itself; false if it is not there.
func isLink(path string) (bool, error) {
	p, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return false, err
	}
	attrs, err := windows.GetFileAttributes(p)
	if err != nil {
		if errors.Is(err, windows.ERROR_FILE_NOT_FOUND) || errors.Is(err, windows.ERROR_PATH_NOT_FOUND) {
			return false, nil
		}
		return false, err
	}
	return attrs&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0, nil
}
