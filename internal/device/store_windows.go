package device

import (
	"errors"
	"fmt"
	"io/fs"
	"math/rand/v2"
	"unsafe"

	"golang.org/x/sys/windows"
)

const maxFileSize = 8 << 20

// OpenTrustedDir makes dir with sddl as its access if create is set and it
// is not there, and opens it without following links, returning the handle
// to hold for as long as the folder is used. The handle does not share
// delete access, so the folder cannot be renamed, deleted or swapped for a
// junction while it is held. The folder must be a real folder (not a
// junction or link) owned by a trusted owner, or ErrUnsafe is returned; with
// create its access is then (re)set to sddl on the folder alone (not passed
// on to what is in it, which could be links). All checks are made on the held
// handle. Without create a missing folder is an error matching fs.ErrNotExist.
func OpenTrustedDir(dir, sddl string, create bool, trusted func(sid string) bool) (windows.Handle, error) {
	p, err := windows.UTF16PtrFromString(dir)
	if err != nil {
		return 0, err
	}
	var sd *windows.SECURITY_DESCRIPTOR
	access := uint32(windows.READ_CONTROL | windows.FILE_READ_ATTRIBUTES | windows.FILE_LIST_DIRECTORY | windows.FILE_TRAVERSE | windows.SYNCHRONIZE)
	if create {
		if sd, err = windows.SecurityDescriptorFromString(sddl); err != nil {
			return 0, err
		}
		sa := &windows.SecurityAttributes{SecurityDescriptor: sd}
		sa.Length = uint32(unsafe.Sizeof(*sa))
		if err := windows.CreateDirectory(p, sa); err != nil && !errors.Is(err, windows.ERROR_ALREADY_EXISTS) {
			return 0, err
		}
		access |= windows.WRITE_DAC
	}
	h, err := windows.CreateFile(p, access,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE, // no FILE_SHARE_DELETE: it stays where it is
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		if errors.Is(err, windows.ERROR_FILE_NOT_FOUND) || errors.Is(err, windows.ERROR_PATH_NOT_FOUND) {
			return 0, fmt.Errorf("device: %s: %w", dir, fs.ErrNotExist)
		}
		return 0, fmt.Errorf("device: open %s: %w: %v", dir, ErrUnsafe, err) // can't check it: don't use it
	}
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil ||
		info.FileAttributes&windows.FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.FileAttributes&windows.FILE_ATTRIBUTE_DIRECTORY == 0 ||
		!OwnerTrusted(h, trusted) {
		windows.CloseHandle(h)
		return 0, fmt.Errorf("device: %s: %w", dir, ErrUnsafe)
	}
	if create {
		// SetKernelObjectSecurity, unlike SetSecurityInfo, does not pass
		// the new access on to what is in the folder.
		if err := windows.SetKernelObjectSecurity(h, windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, sd); err != nil {
			windows.CloseHandle(h)
			return 0, fmt.Errorf("device: set access of %s: %w", dir, err)
		}
	}
	return h, nil
}

// OwnerTrusted reports whether the object h is owned by an owner trusted
// accepts.
func OwnerTrusted(h windows.Handle, trusted func(sid string) bool) bool {
	sd, err := windows.GetSecurityInfo(h, windows.SE_FILE_OBJECT, windows.OWNER_SECURITY_INFORMATION)
	if err != nil {
		return false
	}
	owner, _, err := sd.Owner()
	return err == nil && owner != nil && trusted(owner.String())
}

// OpenRel opens name in the folder dir (a held handle), never following a
// reparse point: a junction or symbolic link is opened as itself. sd, if
// not nil, is the access a new file gets.
func OpenRel(dir windows.Handle, name string, access, share, disposition, options uint32, sd *windows.SECURITY_DESCRIPTOR) (windows.Handle, error) {
	us, err := windows.NewNTUnicodeString(name)
	if err != nil {
		return 0, err
	}
	oa := windows.OBJECT_ATTRIBUTES{RootDirectory: dir, ObjectName: us, Attributes: windows.OBJ_CASE_INSENSITIVE, SecurityDescriptor: sd}
	oa.Length = uint32(unsafe.Sizeof(oa))
	var h windows.Handle
	var iosb windows.IO_STATUS_BLOCK
	err = windows.NtCreateFile(&h, access|windows.SYNCHRONIZE, &oa, &iosb, nil, windows.FILE_ATTRIBUTE_NORMAL,
		share, disposition, options|windows.FILE_SYNCHRONOUS_IO_NONALERT|windows.FILE_OPEN_REPARSE_POINT, 0, 0)
	return h, err
}

// CheckPlainFile returns ErrUnsafe unless the open file h is a plain file
// with one name and a trusted owner.
func CheckPlainFile(h windows.Handle, name string, trusted func(sid string) bool) (windows.ByHandleFileInformation, error) {
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil {
		return info, err
	}
	if info.FileAttributes&(windows.FILE_ATTRIBUTE_REPARSE_POINT|windows.FILE_ATTRIBUTE_DIRECTORY) != 0 ||
		info.NumberOfLinks != 1 || !OwnerTrusted(h, trusted) {
		return info, fmt.Errorf("device: %s: %w", name, ErrUnsafe)
	}
	return info, nil
}

// winDir is the data folder held open.
type winDir struct{ h windows.Handle }

func openStoreDir(dir, sddl string, create bool, trusted func(string) bool) (storeDir, error) {
	h, err := OpenTrustedDir(dir, sddl, create, trusted)
	if err != nil {
		return nil, err
	}
	return &winDir{h}, nil
}

func (d *winDir) Close() { windows.CloseHandle(d.h) }

func (d *winDir) ReadFile(name string, trusted func(string) bool) ([]byte, error) {
	h, err := OpenRel(d.h, name, windows.FILE_READ_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, windows.FILE_OPEN, windows.FILE_NON_DIRECTORY_FILE, nil)
	if errors.Is(err, windows.STATUS_OBJECT_NAME_NOT_FOUND) {
		return nil, fmt.Errorf("device: %s: %w", name, fs.ErrNotExist)
	}
	if errors.Is(err, windows.STATUS_FILE_IS_A_DIRECTORY) {
		return nil, fmt.Errorf("device: %s: %w", name, ErrUnsafe)
	}
	if err != nil {
		return nil, err
	}
	defer windows.CloseHandle(h)
	info, err := CheckPlainFile(h, name, trusted)
	if err != nil {
		return nil, err
	}
	size := int64(info.FileSizeHigh)<<32 | int64(info.FileSizeLow)
	if size > maxFileSize {
		return nil, fmt.Errorf("device: %s is too large", name)
	}
	buf := make([]byte, size)
	for off := 0; off < len(buf); {
		var n uint32
		if err := windows.ReadFile(h, buf[off:], &n, nil); err != nil {
			return nil, err
		}
		if n == 0 {
			return nil, errors.New("device: short read")
		}
		off += int(n)
	}
	return buf, nil
}

// fileRenameInfo is FILE_RENAME_INFORMATION with room for a file name.
type fileRenameInfo struct {
	ReplaceIfExists uint32 // a BOOLEAN, in a union with DWORD Flags
	RootDirectory   windows.Handle
	FileNameLength  uint32 // in bytes
	FileName        [64]uint16
}

// RenameInto renames the open file f (opened with DELETE access) to name in
// the folder dir (relative to its handle, so the path is not looked up
// again), replacing a file of that name; a reparse point of that name is
// replaced as itself, not followed. It calls NtSetInformationFile:
// kernel32's SetFileInformationByHandle would take a bare name as relative
// to the current directory.
func RenameInto(f, dir windows.Handle, name string) error {
	u, err := windows.UTF16FromString(name)
	if err != nil {
		return err
	}
	u = u[:len(u)-1] // no terminating NUL
	var info fileRenameInfo
	if len(u) > len(info.FileName) {
		return errors.New("device: name too long")
	}
	info.ReplaceIfExists = 1
	info.RootDirectory = dir
	info.FileNameLength = uint32(2 * len(u))
	copy(info.FileName[:], u)
	var iosb windows.IO_STATUS_BLOCK
	return windows.NtSetInformationFile(f, &iosb, (*byte)(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info)), windows.FileRenameInformation)
}

// markDelete deletes the open file h (opened with DELETE access) when it is
// closed.
func markDelete(h windows.Handle) error {
	del := byte(1) // FILE_DISPOSITION_INFORMATION.DeleteFile
	var iosb windows.IO_STATUS_BLOCK
	return windows.NtSetInformationFile(h, &iosb, &del, 1, windows.FileDispositionInformation)
}

func (d *winDir) WriteFile(name string, data []byte, sddl string) error {
	sd, err := windows.SecurityDescriptorFromString(sddl)
	if err != nil {
		return err
	}
	tmp := fmt.Sprintf("%s.%016x.tmp", name, rand.Uint64())
	h, err := OpenRel(d.h, tmp, windows.FILE_WRITE_DATA|windows.FILE_READ_ATTRIBUTES|windows.DELETE, 0,
		windows.FILE_CREATE, windows.FILE_NON_DIRECTORY_FILE, sd)
	if err != nil {
		return err
	}
	defer windows.CloseHandle(h)
	for b := data; len(b) > 0; {
		var n uint32
		if err := windows.WriteFile(h, b, &n, nil); err != nil {
			markDelete(h)
			return err
		}
		b = b[n:]
	}
	if err := windows.FlushFileBuffers(h); err != nil {
		markDelete(h)
		return err
	}
	if err := RenameInto(h, d.h, name); err != nil {
		markDelete(h)
		return err
	}
	return nil
}

func (d *winDir) Remove(name string) error {
	h, err := OpenRel(d.h, name, windows.DELETE|windows.FILE_READ_ATTRIBUTES,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, windows.FILE_OPEN, 0, nil)
	if errors.Is(err, windows.STATUS_OBJECT_NAME_NOT_FOUND) {
		return nil
	}
	if err != nil {
		return err
	}
	defer windows.CloseHandle(h)
	return markDelete(h) // a link is deleted as itself
}
