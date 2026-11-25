package device

import (
	"errors"
	"sync"

	"golang.org/x/sys/windows"
)

// TryLock opens session.lock exclusively (no sharing), making the folder
// and the file as FileStore.Save does. A second TryLock, from this process
// or another, finds the file in use and returns ok=false; the lock is also
// let go when the process dies. The file's access is SYSTEM and
// Administrators only, so no one else can take it: they get an error.
func (l *FileLock) TryLock() (release func(), ok bool, err error) {
	sd, err := windows.SecurityDescriptorFromString(l.sddl())
	if err != nil {
		return nil, false, err
	}
	dir, err := OpenTrustedDir(l.dir(), l.dirSDDL(), true, l.trusted())
	if err != nil {
		return nil, false, err
	}
	h, err := openRel(dir, lockName, windows.FILE_WRITE_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL, 0,
		windows.FILE_OPEN_IF, windows.FILE_NON_DIRECTORY_FILE, sd)
	if errors.Is(err, windows.STATUS_SHARING_VIOLATION) {
		windows.CloseHandle(dir)
		return nil, false, nil
	}
	if err == nil {
		_, err = checkPlainFile(h, lockName, l.trusted())
		if err != nil {
			windows.CloseHandle(h)
		}
	}
	if err != nil {
		windows.CloseHandle(dir)
		return nil, false, err
	}
	var once sync.Once
	return func() {
		once.Do(func() {
			windows.CloseHandle(h)
			windows.CloseHandle(dir)
		})
	}, true, nil
}
