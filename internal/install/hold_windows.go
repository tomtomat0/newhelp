package install

import (
	"bytes"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"sync"

	"golang.org/x/sys/windows"
)

// HoldSame opens copy so that no one can write, rename, replace or delete
// it while it is held (read sharing only), and checks that it is a plain
// file (not a link) with the same content (SHA-256) as orig. The
// uninstaller's copy of itself sits in %TEMP%, which other processes of
// the user may write: it starts the copy with administrator rights while
// holding it, then calls release (more than once is harmless).
func HoldSame(orig, copy string) (release func(), err error) {
	want, err := fileHash(orig)
	if err != nil {
		return nil, err
	}
	p, err := windows.UTF16PtrFromString(copy)
	if err != nil {
		return nil, err
	}
	h, err := windows.CreateFile(p, windows.GENERIC_READ, windows.FILE_SHARE_READ, nil, windows.OPEN_EXISTING,
		windows.FILE_ATTRIBUTE_NORMAL|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return nil, fmt.Errorf("open %s: %w", copy, err)
	}
	f := os.NewFile(uintptr(h), copy) // closes h
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &info); err != nil {
		f.Close()
		return nil, err
	}
	if info.FileAttributes&(windows.FILE_ATTRIBUTE_REPARSE_POINT|windows.FILE_ATTRIBUTE_DIRECTORY) != 0 {
		f.Close()
		return nil, fmt.Errorf("%s is not a plain file", copy)
	}
	sum := sha256.New()
	if _, err := io.Copy(sum, f); err != nil {
		f.Close()
		return nil, err
	}
	if !bytes.Equal(sum.Sum(nil), want) {
		f.Close()
		return nil, errors.New(copy + " is not a copy of this program")
	}
	var once sync.Once
	return func() { once.Do(func() { f.Close() }) }, nil
}
