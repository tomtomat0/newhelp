//go:build !windows

package helper

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"

	"github.com/tomtomat0/newhelp/internal/device"
)

// ActivityLogDir is where the helper would keep the activity log. (The
// helper runs on Windows; this keeps the package building elsewhere.)
func ActivityLogDir() string { return device.DataDir() }

// prepareLogDir makes l.dir, readable by everyone and writable by its owner;
// an existing one must be a real folder, not a link.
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

func closeLogDir(l *ActivityLog) { l.ready = false }

// openLogFile opens activity.log to append to it, making it if it is not
// there, and returns its size; errUnsafeLog if it is a link or not a plain
// file.
func openLogFile(l *ActivityLog) (logFile, int64, error) {
	path := filepath.Join(l.dir, logName)
	if err := checkNotLink(l, logName); err != nil {
		return nil, 0, err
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
	return pathLogFile{f, l.dir}, fi.Size(), nil
}

// checkNotLink returns errUnsafeLog if name in l.dir is a symbolic link;
// nil if it is not there.
func checkNotLink(l *ActivityLog, name string) error {
	fi, err := os.Lstat(filepath.Join(l.dir, name))
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if fi.Mode()&fs.ModeSymlink != 0 {
		return errUnsafeLog
	}
	return nil
}

// pathLogFile is activity.log opened by path.
type pathLogFile struct {
	*os.File
	dir string
}

func (f pathLogFile) rename(name string) error {
	return os.Rename(filepath.Join(f.dir, logName), filepath.Join(f.dir, name))
}
