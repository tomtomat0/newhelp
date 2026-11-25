//go:build !windows

package device

// TryLock is the session lock, on Windows only.
func (l *FileLock) TryLock() (release func(), ok bool, err error) {
	return nil, false, errWindowsOnly
}
