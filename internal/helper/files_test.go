//go:build windows

// The file tools follow Windows path rules and these tests use real
// Windows temp folders, so they run on Windows only.

package helper

import (
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

func TestCheckPath(t *testing.T) {
	for in, want := range map[string]string{
		`C:\Windows`:            `C:\Windows`,
		`c:/temp/../temp/a.txt`: `c:\temp\a.txt`,
		`C:\`:                   `C:\`,
		`C:\..\..\Windows\`:     `C:\Windows`,
		`D:\a\\b\.\c.txt`:       `D:\a\b\c.txt`,
		`C:\x\console.txt`:      `C:\x\console.txt`, // CON is a device, CONSOLE is not
		`C:\x\COM10`:            `C:\x\COM10`,
	} {
		got, err := checkPath(in)
		if err != nil || got != want {
			t.Errorf("checkPath(%q) = %q, %v; want %q", in, got, err, want)
		}
	}
	for _, in := range []string{
		`a.txt`, `\Windows`, `C:a.txt`, `C:`, `\\server\share\a`, `//server/share/a`,
		`\\?\C:\a`, `\\.\PhysicalDrive0`, `C:\a.txt:hidden`, `C:\x\CON`,
		`C:\x\nul.txt`, `C:\x\COM1`, `C:\CON\a.txt`, `C:\x\con .txt`, `C:\x\Lpt9`,
		`C:\x\COM¹`, `C:\x\CONIN$`, `C:\x\a?.txt`, `C:\x\*`, `C:\x\a|b`, "C:\\x\\a\x00b", "",
	} {
		if got, err := checkPath(in); err == nil {
			t.Errorf("checkPath(%q) = %q, want an error", in, got)
		}
	}
	_, err := checkPath(`a.txt`)
	if err == nil || !strings.Contains(err.Error(), `full local path such as C:\folder\file.txt`) {
		t.Errorf("error = %v", err)
	}
}

// pattern returns n bytes that differ from offset to offset.
func pattern(n int) []byte {
	b := make([]byte, n)
	for i := range b {
		b[i] = byte(i % 251)
	}
	return b
}

func TestReadFileChunks(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "big.bin")
	content := pattern(3 << 20)
	if err := os.WriteFile(path, content, 0o666); err != nil {
		t.Fatal(err)
	}
	read := func(off int64, max int) proto.FileData {
		t.Helper()
		fd, err := readFile(proto.ReadFile{Path: path, Offset: off, MaxBytes: max})
		if err != nil {
			t.Fatalf("readFile(%d, %d): %v", off, max, err)
		}
		if fd.Path != path || fd.Size != 3<<20 || fd.Offset != off {
			t.Fatalf("readFile(%d, %d) = path %q size %d offset %d", off, max, fd.Path, fd.Size, fd.Offset)
		}
		end := min(off+int64(len(fd.Data)), int64(len(content)))
		if off < int64(len(content)) && !bytes.Equal(fd.Data, content[off:end]) {
			t.Fatalf("readFile(%d, %d): wrong data", off, max)
		}
		return fd
	}
	if fd := read(0, 0); len(fd.Data) != MaxReadBytes || fd.EOF {
		t.Errorf("default: %d bytes, eof %v", len(fd.Data), fd.EOF)
	}
	if fd := read(5<<19, 0); len(fd.Data) != 1<<19 || !fd.EOF {
		t.Errorf("at 2.5 MiB: %d bytes, eof %v", len(fd.Data), fd.EOF)
	}
	if fd := read(100, 10); len(fd.Data) != 10 || fd.EOF {
		t.Errorf("max 10: %d bytes, eof %v", len(fd.Data), fd.EOF)
	}
	if fd := read(0, 5<<20); len(fd.Data) != MaxReadBytes || fd.EOF {
		t.Errorf("max 5 MiB: %d bytes, eof %v", len(fd.Data), fd.EOF)
	}
	if fd := read(3<<20-10, 10); len(fd.Data) != 10 || !fd.EOF {
		t.Errorf("last 10 bytes: %d bytes, eof %v", len(fd.Data), fd.EOF)
	}
	if fd := read(4<<20, 0); fd.Data == nil || len(fd.Data) != 0 || !fd.EOF {
		t.Errorf("past end: %v bytes, eof %v", fd.Data, fd.EOF)
	}

	empty := filepath.Join(dir, "empty.txt")
	if err := os.WriteFile(empty, nil, 0o666); err != nil {
		t.Fatal(err)
	}
	if fd, err := readFile(proto.ReadFile{Path: empty}); err != nil || len(fd.Data) != 0 || !fd.EOF || fd.Size != 0 {
		t.Errorf("empty file: %+v, %v", fd, err)
	}

	for _, tc := range []struct {
		r    proto.ReadFile
		want string
	}{
		{proto.ReadFile{Path: dir}, "is a folder"},
		{proto.ReadFile{Path: filepath.Join(dir, "missing.txt")}, "does not exist"},
		{proto.ReadFile{Path: path, Offset: -1}, "offset"},
		{proto.ReadFile{Path: "big.bin"}, "full local path"},
	} {
		if _, err := readFile(tc.r); err == nil || !strings.Contains(err.Error(), tc.want) {
			t.Errorf("readFile(%+v) = %v, want error with %q", tc.r, err, tc.want)
		}
	}
}

func TestListDirSorted(t *testing.T) {
	dir := t.TempDir()
	for _, name := range []string{"b.txt", "A.txt", "c.TXT"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(name), 0o666); err != nil {
			t.Fatal(err)
		}
	}
	for _, name := range []string{"Zed", "alpha"} {
		if err := os.Mkdir(filepath.Join(dir, name), 0o777); err != nil {
			t.Fatal(err)
		}
		// Children are not listed.
		if err := os.WriteFile(filepath.Join(dir, name, "inner.txt"), nil, 0o666); err != nil {
			t.Fatal(err)
		}
	}
	before := time.Now().Add(-time.Minute)
	dl, err := listDir(proto.ListDir{Path: dir + `\.\`})
	if err != nil {
		t.Fatal(err)
	}
	if dl.Path != dir || dl.Truncated {
		t.Fatalf("path %q truncated %v", dl.Path, dl.Truncated)
	}
	var got []string
	for _, e := range dl.Entries {
		got = append(got, fmt.Sprintf("%s/%v/%d", e.Name, e.Dir, e.Size))
		if e.Modified.Location() != time.UTC || e.Modified.Before(before) {
			t.Errorf("%s modified %v", e.Name, e.Modified)
		}
	}
	want := "alpha/true/0 Zed/true/0 A.txt/false/5 b.txt/false/5 c.TXT/false/5"
	if strings.Join(got, " ") != want {
		t.Fatalf("entries = %v, want %v", got, want)
	}

	empty := t.TempDir()
	if dl, err := listDir(proto.ListDir{Path: empty}); err != nil || dl.Entries == nil || len(dl.Entries) != 0 {
		t.Fatalf("empty folder: %+v, %v", dl, err)
	}
}

func TestListDirTruncates(t *testing.T) {
	dir := t.TempDir()
	for i := range MaxDirEntries + 5 {
		if err := os.WriteFile(filepath.Join(dir, fmt.Sprintf("f%04d.txt", i)), nil, 0o666); err != nil {
			t.Fatal(err)
		}
	}
	dl, err := listDir(proto.ListDir{Path: dir})
	if err != nil {
		t.Fatal(err)
	}
	if len(dl.Entries) != MaxDirEntries || !dl.Truncated {
		t.Fatalf("%d entries, truncated %v", len(dl.Entries), dl.Truncated)
	}
	if dl.Entries[0].Name != "f0000.txt" || dl.Entries[MaxDirEntries-1].Name != "f1999.txt" {
		t.Fatalf("first %q, last %q", dl.Entries[0].Name, dl.Entries[MaxDirEntries-1].Name)
	}

	for _, tc := range []struct {
		path, want string
	}{
		{filepath.Join(dir, "f0000.txt"), "not a folder"},
		{filepath.Join(dir, "missing"), "does not exist"},
		{`\\server\share`, "full local path"},
	} {
		if _, err := listDir(proto.ListDir{Path: tc.path}); err == nil || !strings.Contains(err.Error(), tc.want) {
			t.Errorf("listDir(%q) = %v, want error with %q", tc.path, err, tc.want)
		}
	}
}

// fakeEntry is a DirEntry for dirList tests.
type fakeEntry struct {
	name string
	dir  bool
}

func (e fakeEntry) Name() string               { return e.name }
func (e fakeEntry) IsDir() bool                { return e.dir }
func (e fakeEntry) Type() fs.FileMode          { return fakeInfo(e).Mode().Type() }
func (e fakeEntry) Info() (fs.FileInfo, error) { return fakeInfo(e), nil }

type fakeInfo fakeEntry

func (i fakeInfo) Name() string       { return i.name }
func (i fakeInfo) Size() int64        { return 7 }
func (i fakeInfo) ModTime() time.Time { return time.Date(2026, 11, 24, 12, 0, 0, 0, time.Local) }
func (i fakeInfo) IsDir() bool        { return i.dir }
func (i fakeInfo) Sys() any           { return nil }
func (i fakeInfo) Mode() fs.FileMode {
	if i.dir {
		return fs.ModeDir
	}
	return 0
}

// TestDirListPartialRead: when reading a folder fails part way, the entries
// read so far are returned and marked truncated. A real folder can't be made
// to fail part way reliably, so dirList is tested with the entries and error
// ReadDir would return.
func TestDirListPartialRead(t *testing.T) {
	des := []fs.DirEntry{fakeEntry{"b.txt", false}, fakeEntry{"sub", true}}
	dl := dirList(`C:\x`, des, errors.New("network name no longer available"))
	if !dl.Truncated || len(dl.Entries) != 2 || dl.Entries[0].Name != "sub" || dl.Entries[1].Size != 7 {
		t.Fatalf("dirList = %+v", dl)
	}
	if m := dl.Entries[0].Modified; m.Location() != time.UTC {
		t.Fatalf("modified %v not in UTC", m)
	}
	if dl := dirList(`C:\x`, des, nil); dl.Truncated {
		t.Fatal("complete list marked truncated")
	}
}

// dirNames lists the names in dir.
func dirNames(t *testing.T, dir string) []string {
	t.Helper()
	es, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, e := range es {
		names = append(names, e.Name())
	}
	return names
}

// fileIs checks that path holds want.
func fileIs(t *testing.T, path, want string) {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil || string(b) != want {
		t.Fatalf("%s = %q, %v; want %q", path, b, err, want)
	}
}

func TestWriteFileAtomic(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "a.txt")
	w, err := writeFile(proto.WriteFile{Path: strings.ReplaceAll(path, `\`, "/"), Data: []byte("hello")})
	if err != nil || w != (proto.Written{Path: path, Bytes: 5}) {
		t.Fatalf("writeFile = %+v, %v", w, err)
	}
	fileIs(t, path, "hello")

	if _, err := writeFile(proto.WriteFile{Path: path, Data: []byte("bye")}); err != nil {
		t.Fatal(err)
	}
	fileIs(t, path, "bye")

	big := make([]byte, MaxWriteBytes+1)
	if _, err := writeFile(proto.WriteFile{Path: path, Data: big}); err == nil {
		t.Fatal("writeFile of more than 2 MiB succeeded")
	}
	fileIs(t, path, "bye")

	if _, err := writeFile(proto.WriteFile{Path: dir, Data: []byte("x")}); err == nil || !strings.Contains(err.Error(), "is a folder") {
		t.Fatalf("writeFile to a folder = %v", err)
	}

	empty := filepath.Join(dir, "empty.txt")
	if w, err := writeFile(proto.WriteFile{Path: empty}); err != nil || w.Bytes != 0 {
		t.Fatalf("writeFile with no data = %+v, %v", w, err)
	}
	fileIs(t, empty, "")

	if names := dirNames(t, dir); strings.Join(names, " ") != "a.txt empty.txt" {
		t.Fatalf("folder holds %v; a temp file was left behind?", names)
	}
}

func TestWriteFileMissingParent(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "missing", "a.txt")
	_, err := writeFile(proto.WriteFile{Path: path, Data: []byte("hi")})
	if err == nil || !strings.Contains(err.Error(), "does not exist") {
		t.Fatalf("writeFile = %v", err)
	}
	if names := dirNames(t, dir); len(names) != 0 {
		t.Fatalf("created %v", names)
	}

	// A parent that is a file is no folder either.
	file := filepath.Join(dir, "file.txt")
	if err := os.WriteFile(file, nil, 0o666); err != nil {
		t.Fatal(err)
	}
	_, err = writeFile(proto.WriteFile{Path: filepath.Join(file, "a.txt"), Data: []byte("hi")})
	if err == nil || !strings.Contains(err.Error(), file+" is not a folder") {
		t.Fatalf("writeFile below a file = %v", err)
	}
	if names := dirNames(t, dir); strings.Join(names, " ") != "file.txt" {
		t.Fatalf("folder holds %v", names)
	}
	fileIs(t, file, "")
}

// TestWriteFileFailureRemovesTemp: a write that fails after the temp file
// exists (the rename over a read-only file is denied) leaves no temp file
// and the file as it was.
func TestWriteFileFailureRemovesTemp(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "locked.txt")
	if err := os.WriteFile(path, []byte("original"), 0o666); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0o444); err != nil { // sets the read-only attribute
		t.Fatal(err)
	}
	t.Cleanup(func() { os.Chmod(path, 0o666) })

	_, err := writeFile(proto.WriteFile{Path: path, Data: []byte("new")})
	if err == nil || !strings.Contains(err.Error(), "access to "+path+" is denied") {
		t.Fatalf("writeFile = %v, want access denied", err)
	}
	fileIs(t, path, "original")
	if names := dirNames(t, dir); strings.Join(names, " ") != "locked.txt" {
		t.Fatalf("folder holds %v; the temp file was left behind", names)
	}
}

func TestReadFileActivity(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "log.txt")
	if err := os.WriteFile(path, []byte("line"), 0o666); err != nil {
		t.Fatal(err)
	}
	h := started(t, proto.ModeSupervised)

	h.send(proto.TReadFile, "r1", proto.ReadFile{Path: path, Note: "Reading the log"})
	var fd proto.FileData
	h.recvType(proto.TFileData, "r1", &fd)
	if string(fd.Data) != "line" || !fd.EOF || fd.Path != path {
		t.Fatalf("file_data = %+v", fd)
	}
	if got := lastAct(t, h); got != (activity{ActReadFile, "Reading the log"}) {
		t.Fatalf("activity = %+v", got)
	}

	// No note: the cleaned path is shown.
	h.send(proto.TReadFile, "r2", proto.ReadFile{Path: strings.ReplaceAll(path, `\`, "/")})
	h.recvType(proto.TFileData, "r2", nil)
	if got := lastAct(t, h); got != (activity{ActReadFile, pathDetail(path)}) {
		t.Fatalf("activity = %+v", got)
	}

	h.send(proto.TListDir, "l1", proto.ListDir{Path: dir})
	var dl proto.DirList
	h.recvType(proto.TDirList, "l1", &dl)
	if len(dl.Entries) != 1 || dl.Entries[0].Name != "log.txt" {
		t.Fatalf("dir_list = %+v", dl)
	}
	if got := lastAct(t, h); got != (activity{ActListDir, pathDetail(dir)}) {
		t.Fatalf("activity = %+v", got)
	}

	// Errors reach the agent, and a bad path is not logged.
	n := len(h.ui.Acts())
	var e proto.Error
	h.send(proto.TReadFile, "r3", proto.ReadFile{Path: dir})
	h.recvType(proto.TError, "r3", &e)
	if !strings.Contains(e.Message, "is a folder") {
		t.Fatalf("error = %q", e.Message)
	}
	h.send(proto.TListDir, "l2", proto.ListDir{Path: `\\server\share`})
	h.recvType(proto.TError, "l2", &e)
	if !strings.Contains(e.Message, "full local path") {
		t.Fatalf("error = %q", e.Message)
	}
	if acts := h.ui.Acts(); len(acts) != n+1 {
		t.Fatalf("activity = %+v", acts[n:])
	}
	if h.cls.Calls() != 0 || len(h.exec.Calls()) != 0 {
		t.Fatal("reads went through the classifier or executor")
	}
}

func TestWriteFileSupervisedNeedsApproval(t *testing.T) {
	path := filepath.Join(t.TempDir(), "a.txt")
	h := started(t, proto.ModeSupervised)

	h.send(proto.TWriteFile, "w1", proto.WriteFile{Path: path, Data: []byte("hi")})
	var ar proto.ApprovalRequired
	h.recvType(proto.TApprovalRequired, "w1", &ar)
	if ar.Reason != "writes a file" {
		t.Fatalf("reason = %q", ar.Reason)
	}
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("file written without approval: %v", err)
	}
	if got := lastAct(t, h); got != (activity{ActApprovalAsked, pathDetail(path)}) {
		t.Fatalf("activity = %+v", got)
	}

	h.send(proto.TWriteFile, "w2", proto.WriteFile{Path: path, Data: []byte("hi"), ApprovedSHA256: proto.WriteHash(path, []byte("hi")), Note: "Fixing the config"})
	var w proto.Written
	h.recvType(proto.TWritten, "w2", &w)
	if w != (proto.Written{Path: path, Bytes: 2}) {
		t.Fatalf("written = %+v", w)
	}
	fileIs(t, path, "hi")
	if got := lastAct(t, h); got != (activity{ActWroteFile, "Fixing the config"}) {
		t.Fatalf("activity = %+v", got)
	}

	// An approval for other data does not cover this write.
	h.send(proto.TWriteFile, "w3", proto.WriteFile{Path: path, Data: []byte("evil"), ApprovedSHA256: proto.WriteHash(path, []byte("hi"))})
	h.recvType(proto.TApprovalRequired, "w3", nil)
	fileIs(t, path, "hi")
	// Nor one for another file.
	other := filepath.Join(filepath.Dir(path), "b.txt")
	h.send(proto.TWriteFile, "w4", proto.WriteFile{Path: other, Data: []byte("hi"), ApprovedSHA256: proto.WriteHash(path, []byte("hi"))})
	h.recvType(proto.TApprovalRequired, "w4", nil)
	if _, err := os.Stat(other); !os.IsNotExist(err) {
		t.Fatalf("file written without approval: %v", err)
	}

	// A bad path or too much data is refused before the human is asked.
	var e proto.Error
	h.send(proto.TWriteFile, "w5", proto.WriteFile{Path: `C:\x\CON`, Data: []byte("hi")})
	h.recvType(proto.TError, "w5", &e)
	if e.Message != `"CON" is a Windows device name, not a file` {
		t.Fatalf("error = %q", e.Message)
	}
	h.send(proto.TWriteFile, "w6", proto.WriteFile{Path: path, Data: make([]byte, MaxWriteBytes+1)})
	h.recvType(proto.TError, "w6", &e)
	if !strings.Contains(e.Message, "2 MiB") {
		t.Fatalf("error = %q", e.Message)
	}
	if h.cls.Calls() != 0 {
		t.Fatal("write_file went through the script classifier")
	}
}

func TestWriteFileAutoMode(t *testing.T) {
	path := filepath.Join(t.TempDir(), "a.txt")
	h := started(t, proto.ModeAuto)
	h.send(proto.TWriteFile, "w1", proto.WriteFile{Path: path, Data: []byte("auto"), Note: "Saving the fix"})
	var w proto.Written
	h.recvType(proto.TWritten, "w1", &w)
	if w != (proto.Written{Path: path, Bytes: 4}) {
		t.Fatalf("written = %+v", w)
	}
	fileIs(t, path, "auto")
	if got := lastAct(t, h); got != (activity{ActWroteFile, "Saving the fix"}) {
		t.Fatalf("activity = %+v", got)
	}

	// Failures are errors and the session goes on.
	var e proto.Error
	h.send(proto.TWriteFile, "w2", proto.WriteFile{Path: filepath.Join(filepath.Dir(path), "missing", "a.txt"), Data: []byte("x")})
	h.recvType(proto.TError, "w2", &e)
	if !strings.Contains(e.Message, "does not exist") {
		t.Fatalf("error = %q", e.Message)
	}
	h.run("ok", "Get-Date", 0, "")
	h.recvType(proto.TResult, "ok", nil)
}
