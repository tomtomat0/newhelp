//go:build !windows

package helper

import (
	"errors"
	"io/fs"
	"os"
)

// prepareLogDir makes l.dir, readable by everyone and writable by its owner;
// an existing one must be a real folder, not a link. (The helper runs on
// Windows; this keeps the package building elsewhere.)
func prepareLogDir(l *ActivityLog) error {
	if err := os.Mkdir(l.dir, 0o755); err == nil || !errors.Is(err, fs.ErrExist) {
		return err
	}
	fi, err := os.Lstat(l.dir)
	if err != nil || !fi.IsDir() {
		return errUnsafeLog
	}
	return nil
}

// openLogFile opens path to append to it, making it if it is not there,
// and returns its size; errUnsafeLog if it is a link or not a plain file.
func openLogFile(l *ActivityLog, path string) (*os.File, int64, error) {
	if link, err := isLink(path); err != nil || link {
		return nil, 0, errUnsafeLog
	}
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0o644)
	if err != nil {
		return nil, 0, err
	}
	fi, err := f.Stat()
	if err != nil || !fi.Mode().IsRegular() {
		f.Close()
		return nil, 0, errUnsafeLog
	}
	return f, fi.Size(), nil
}

// isLink reports whether path is a symbolic link itself; false if it is not
// there.
func isLink(path string) (bool, error) {
	fi, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	return fi.Mode()&fs.ModeSymlink != 0, nil
}
