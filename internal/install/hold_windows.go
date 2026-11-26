package install

import (
	"bytes"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
)

// DataCopy puts the program copy that finishes an uninstall in the data
// folder (%ProgramData%\RemoteHelp), the one place outside Program Files
// whose path has no part a user can write or swap: it runs with
// administrator rights, so it must not come from %TEMP%, which the user's
// environment names. Zero fields are the production values (Dir =
// device.DataDir(), SDDL = device.FileSDDL, DirSDDL = device.DataDirSDDL,
// Trusted = device.TrustedSID); tests set their own to run without
// administrator rights.
type DataCopy struct {
	Dir, SDDL, DirSDDL string
	Trusted            func(sid string) bool
}

// afterWrite, if set (by tests), runs after Place has written the copy and
// before it checks it.
var afterWrite func(path string)

// Place copies self into the data folder as name (a plain file name, which
// must not exist yet) and holds it: the folder is held open so it can't be
// renamed or swapped, and the copy is opened for reading with read sharing
// only, so no one can change, rename or delete it, after checking that it
// is a plain file with self's content (SHA-256). The caller starts path
// while holding it and then calls release (more than once is harmless). On
// an error nothing is left behind.
func (c DataCopy) Place(self, name string) (path string, release func(), err error) {
	dir, sddl, dirSDDL, trusted := c.Dir, c.SDDL, c.DirSDDL, c.Trusted
	if dir == "" {
		dir = device.DataDir()
	}
	if sddl == "" {
		sddl = device.FileSDDL
	}
	if dirSDDL == "" {
		dirSDDL = device.DataDirSDDL
	}
	if trusted == nil {
		trusted = device.TrustedSID
	}
	if name == "" || filepath.Base(name) != name || strings.ContainsAny(name, `/\:`) || name == "." || name == ".." {
		return "", nil, fmt.Errorf("install: bad file name %q", name)
	}
	want, err := fileHash(self)
	if err != nil {
		return "", nil, err
	}
	sd, err := windows.SecurityDescriptorFromString(sddl)
	if err != nil {
		return "", nil, err
	}
	dh, err := device.OpenTrustedDir(dir, dirSDDL, true, trusted)
	if err != nil {
		return "", nil, err
	}
	path = filepath.Join(dir, name)
	created := false
	fail := func(err error) (string, func(), error) {
		if created {
			removeRel(dh, name)
		}
		windows.CloseHandle(dh)
		return "", nil, err
	}

	// FILE_CREATE: a name that is there (even a link) is an error.
	wh, err := device.OpenRel(dh, name, windows.FILE_WRITE_DATA|windows.FILE_READ_ATTRIBUTES, 0,
		windows.FILE_CREATE, windows.FILE_NON_DIRECTORY_FILE, sd)
	if err != nil {
		return fail(fmt.Errorf("install: create %s: %w", path, err))
	}
	created = true
	wf := os.NewFile(uintptr(wh), path) // closes wh
	if err := copyInto(wf, self); err != nil {
		wf.Close()
		return fail(fmt.Errorf("install: write %s: %w", path, err))
	}
	if err := wf.Close(); err != nil {
		return fail(err)
	}
	if afterWrite != nil {
		afterWrite(path)
	}

	rh, err := device.OpenRel(dh, name, windows.FILE_READ_DATA|windows.FILE_READ_ATTRIBUTES|windows.READ_CONTROL,
		windows.FILE_SHARE_READ, windows.FILE_OPEN, windows.FILE_NON_DIRECTORY_FILE, nil)
	if err != nil {
		return fail(fmt.Errorf("install: open %s: %w", path, err))
	}
	rf := os.NewFile(uintptr(rh), path) // closes rh
	if _, err := device.CheckPlainFile(rh, name, trusted); err != nil {
		rf.Close()
		return fail(err)
	}
	sum := sha256.New()
	if _, err := io.Copy(sum, rf); err != nil {
		rf.Close()
		return fail(err)
	}
	if !bytes.Equal(sum.Sum(nil), want) {
		rf.Close()
		return fail(errors.New("install: " + path + " is not a copy of this program"))
	}
	var once sync.Once
	return path, func() {
		once.Do(func() {
			rf.Close()
			windows.CloseHandle(dh)
		})
	}, nil
}

// copyInto writes the file src to f and flushes it.
func copyInto(f *os.File, src string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	if _, err := io.Copy(f, in); err != nil {
		return err
	}
	return f.Sync()
}

// removeRel deletes name in the held folder dir (as itself, if a link).
func removeRel(dir windows.Handle, name string) {
	h, err := device.OpenRel(dir, name, windows.DELETE,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE, windows.FILE_OPEN, 0, nil)
	if err != nil {
		return
	}
	del := byte(1) // FILE_DISPOSITION_INFORMATION.DeleteFile
	var iosb windows.IO_STATUS_BLOCK
	windows.NtSetInformationFile(h, &iosb, &del, uint32(unsafe.Sizeof(del)), windows.FileDispositionInformation)
	windows.CloseHandle(h)
}
