package helper

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/proto"
)

const (
	// MaxReadBytes is the most a read_file returns in one reply; the agent
	// reads on with Offset.
	MaxReadBytes = 1 << 20
	// MaxWriteBytes is the most a write_file may write.
	MaxWriteBytes = 2 << 20
	// MaxDirEntries is the most entries a list_dir returns.
	MaxDirEntries = 2000
)

// errPathForm is the error for any path that is not a plain local one.
var errPathForm = errors.New(`path must be a full local path such as C:\folder\file.txt (no network, device or relative paths; use run_powershell for those)`)

// reservedNames are the Windows device names. A file name is one of them if
// the part before its first dot, less trailing spaces, is (case-insensitive).
var reservedNames = map[string]bool{
	"CON": true, "PRN": true, "AUX": true, "NUL": true, "CONIN$": true, "CONOUT$": true,
	"COM0": true, "COM1": true, "COM2": true, "COM3": true, "COM4": true,
	"COM5": true, "COM6": true, "COM7": true, "COM8": true, "COM9": true,
	"COM¹": true, "COM²": true, "COM³": true,
	"LPT0": true, "LPT1": true, "LPT2": true, "LPT3": true, "LPT4": true,
	"LPT5": true, "LPT6": true, "LPT7": true, "LPT8": true, "LPT9": true,
	"LPT¹": true, "LPT²": true, "LPT³": true,
}

// checkPath returns p cleaned (backslashes, no "." or ".." parts) if it is a
// full path on a local drive, such as C:\folder\file.txt. It refuses
// relative and drive-relative paths, UNC and device paths (anything starting
// with two slashes), alternate data streams, reserved device names and
// characters Windows does not allow in names. It follows Windows rules on
// every OS, since the helper runs only on Windows. The error's text is meant
// for the agent.
func checkPath(p string) (string, error) {
	p = strings.ReplaceAll(p, `\`, "/")
	if len(p) < 3 || !isDriveLetter(p[0]) || p[1] != ':' || p[2] != '/' {
		return "", errPathForm
	}
	// "/.." at the root stays at the root, as Windows does.
	rest := path.Clean(p[2:])
	if strings.ContainsAny(rest, `:*?"<>|`) {
		return "", errors.New(`path must not contain any of : * ? " < > | after the drive (alternate data streams and wildcards are not supported)`)
	}
	for _, part := range strings.Split(rest, "/") {
		if strings.IndexFunc(part, func(r rune) bool { return r < 0x20 }) >= 0 {
			return "", errors.New("path must not contain control characters")
		}
		base, _, _ := strings.Cut(part, ".")
		if reservedNames[strings.ToUpper(strings.TrimRight(base, " "))] {
			return "", fmt.Errorf("%q is a Windows device name, not a file", part)
		}
	}
	return p[:2] + strings.ReplaceAll(rest, "/", `\`), nil
}

func isDriveLetter(c byte) bool { return 'a' <= c && c <= 'z' || 'A' <= c && c <= 'Z' }

// fileError turns an error from the file system into plain words for the
// agent.
func fileError(p string, err error) error {
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return fmt.Errorf("%s does not exist", p)
	case errors.Is(err, fs.ErrPermission):
		return fmt.Errorf("access to %s is denied", p)
	}
	return err
}

// readFile returns up to r.MaxBytes (at most MaxReadBytes; 0 means that
// much) of the file at r.Path, starting at r.Offset. An offset at or past
// the end gives no data and EOF.
func readFile(r proto.ReadFile) (proto.FileData, error) {
	p, err := checkPath(r.Path)
	if err != nil {
		return proto.FileData{}, err
	}
	if r.Offset < 0 {
		return proto.FileData{}, errors.New("offset must not be negative")
	}
	n := r.MaxBytes
	if n <= 0 || n > MaxReadBytes {
		n = MaxReadBytes
	}
	f, err := os.Open(p)
	if err != nil {
		return proto.FileData{}, fileError(p, err)
	}
	defer f.Close()
	fi, err := f.Stat()
	if err != nil {
		return proto.FileData{}, fileError(p, err)
	}
	if fi.IsDir() {
		return proto.FileData{}, fmt.Errorf("%s is a folder; use list_dir", p)
	}
	fd := proto.FileData{Path: p, Size: fi.Size(), Offset: r.Offset, Data: []byte{}}
	if left := fd.Size - r.Offset; left < int64(n) {
		n = int(max(left, 0))
	}
	if n > 0 {
		buf := make([]byte, n)
		got, err := f.ReadAt(buf, r.Offset)
		if err != nil && err != io.EOF {
			return proto.FileData{}, fileError(p, err)
		}
		fd.Data = buf[:got]
	}
	fd.EOF = r.Offset+int64(len(fd.Data)) >= fd.Size
	return fd, nil
}

// listDir lists the direct children of the folder at l.Path: folders first,
// then by name ignoring case, at most MaxDirEntries of them. Links are listed
// as they are and not followed.
func listDir(l proto.ListDir) (proto.DirList, error) {
	p, err := checkPath(l.Path)
	if err != nil {
		return proto.DirList{}, err
	}
	f, err := os.Open(p)
	if err != nil {
		return proto.DirList{}, fileError(p, err)
	}
	defer f.Close()
	fi, err := f.Stat()
	if err != nil {
		return proto.DirList{}, fileError(p, err)
	}
	if !fi.IsDir() {
		return proto.DirList{}, fmt.Errorf("%s is not a folder; use read_file", p)
	}
	des, err := f.ReadDir(-1)
	if err != nil && len(des) == 0 {
		return proto.DirList{}, fileError(p, err)
	}
	entries := make([]proto.DirEntry, 0, min(len(des), MaxDirEntries))
	for _, de := range des {
		info, err := de.Info()
		if err != nil {
			continue // gone since the folder was read
		}
		e := proto.DirEntry{Name: de.Name(), Dir: de.IsDir(), Modified: info.ModTime().UTC()}
		if !e.Dir {
			e.Size = info.Size()
		}
		entries = append(entries, e)
	}
	slices.SortFunc(entries, func(a, b proto.DirEntry) int {
		if a.Dir != b.Dir {
			if a.Dir {
				return -1
			}
			return 1
		}
		if c := strings.Compare(strings.ToLower(a.Name), strings.ToLower(b.Name)); c != 0 {
			return c
		}
		return strings.Compare(a.Name, b.Name)
	})
	dl := proto.DirList{Path: p, Entries: entries}
	if len(entries) > MaxDirEntries {
		dl.Entries, dl.Truncated = entries[:MaxDirEntries], true
	}
	return dl, nil
}

// checkWrite checks a write_file request before anything is written or the
// human is asked, and returns the cleaned path.
func checkWrite(w proto.WriteFile) (string, error) {
	p, err := checkPath(w.Path)
	if err != nil {
		return "", err
	}
	if len(w.Data) > MaxWriteBytes {
		return "", fmt.Errorf("data is %d bytes; write_file writes at most 2 MiB (%d bytes)", len(w.Data), MaxWriteBytes)
	}
	return p, nil
}

// writeFile replaces the file at w.Path with w.Data, or creates it; its
// folder must exist. The data goes to a temp file in the same folder first,
// which is then renamed over the file, so the file is never half written.
func writeFile(w proto.WriteFile) (proto.Written, error) {
	p, err := checkWrite(w)
	if err != nil {
		return proto.Written{}, err
	}
	i := strings.LastIndexByte(p, '\\')
	dir, name := p[:i], p[i+1:]
	if name == "" {
		return proto.Written{}, fmt.Errorf("%s is a folder", p)
	}
	if fi, err := os.Stat(p); err == nil && fi.IsDir() {
		return proto.Written{}, fmt.Errorf("%s is a folder", p)
	}
	if !strings.Contains(dir, `\`) {
		dir += `\` // the drive's root: "C:" alone is the drive's current folder
	}
	switch fi, err := os.Stat(dir); {
	case errors.Is(err, fs.ErrNotExist):
		return proto.Written{}, fmt.Errorf("folder %s does not exist; write_file does not create folders", dir)
	case err != nil:
		return proto.Written{}, fileError(dir, err)
	case !fi.IsDir():
		return proto.Written{}, fmt.Errorf("%s is not a folder", dir)
	}

	var rnd [8]byte
	rand.Read(rnd[:])
	tmp := strings.TrimSuffix(dir, `\`) + `\.` + name + ".rh-" + hex.EncodeToString(rnd[:]) + ".tmp"
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o666)
	if err != nil {
		return proto.Written{}, fileError(dir, err)
	}
	_, err = f.Write(w.Data)
	if err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Rename(tmp, p)
	}
	if err != nil {
		os.Remove(tmp)
		return proto.Written{}, fileError(p, err)
	}
	return proto.Written{Path: p, Bytes: int64(len(w.Data))}, nil
}

// pathDetail makes a path fit the helpee's activity list: printable, and
// cut to maxNote characters keeping its end (the file name), marked with "…".
func pathDetail(p string) string {
	p = printable(p)
	if utf8.RuneCountInString(p) <= maxNote {
		return p
	}
	r := []rune(p)
	return "…" + string(r[len(r)-(maxNote-1):])
}
