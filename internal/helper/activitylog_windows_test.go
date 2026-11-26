package helper

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// currentUserSID is the SID of the user running the tests.
func currentUserSID(t *testing.T) string {
	t.Helper()
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	return u.User.Sid.String()
}

// testActivityLog returns a log in base\RemoteHelp whose clock is fixed.
// The tests run without administrator rights, so the user running them is
// a trusted owner and, if userFull, also gets full control of the folder
// (the folder's real access gives Users read only). The folder's access is
// opened up again at cleanup so it can be removed.
func testActivityLog(t *testing.T, base string, userFull bool) *ActivityLog {
	t.Helper()
	user := currentUserSID(t)
	l := NewActivityLog(filepath.Join(base, "RemoteHelp"), "de")
	l.now = func() time.Time { return time.Date(2026, 11, 25, 9, 30, 5, 0, time.Local) }
	if userFull {
		l.sddl = device.DataDirDACL + "(A;OICI;FA;;;" + user + ")"
	}
	l.fileSDDL = "" // a test run may not make Administrators the owner
	l.trusted = func(sid string) bool { return sid == user || device.TrustedSID(sid) }
	t.Cleanup(func() {
		sd, err := windows.SecurityDescriptorFromString("D:P(A;OICI;FA;;;" + user + ")")
		if err != nil {
			return
		}
		dacl, _, _ := sd.DACL()
		windows.SetNamedSecurityInfo(l.dir, windows.SE_FILE_OBJECT,
			windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, nil, nil, dacl, nil)
	})
	t.Cleanup(func() { l.Close(5 * time.Second) }) // runs first: lets go of the folder
	return l
}

// logLines adds lines to l and waits until the writer has handled them.
func logLines(l *ActivityLog, lines ...string) {
	for _, line := range lines {
		l.Add(line)
	}
	l.flush()
}

// junction makes link a junction to the folder target.
func junction(t *testing.T, link, target string) {
	t.Helper()
	if out, err := exec.Command("cmd", "/c", "mklink", "/J", link, target).CombinedOutput(); err != nil {
		t.Skipf("mklink /J: %v: %s", err, out)
	}
}

// emptyDir fails the test if dir has anything in it.
func emptyDir(t *testing.T, dir string) {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("%s has %d entries, want none (written through a link)", dir, len(entries))
	}
}

// fileDeleteChild is FILE_DELETE_CHILD.
const fileDeleteChild = 0x40

// writeAccess is every right that lets someone change a folder or what is in it.
const writeAccess = windows.FILE_WRITE_DATA | windows.FILE_APPEND_DATA | windows.FILE_WRITE_EA |
	fileDeleteChild | windows.FILE_WRITE_ATTRIBUTES | windows.DELETE | windows.WRITE_DAC |
	windows.WRITE_OWNER | windows.GENERIC_WRITE | windows.GENERIC_ALL

// checkProtectedDACL fails the test unless dir's DACL is protected (nothing
// inherited from %ProgramData%) and gives write access to no one but
// SYSTEM, Administrators and, if allowed is not "", that SID.
func checkProtectedDACL(t *testing.T, dir, allowed string) {
	t.Helper()
	sd, err := windows.GetNamedSecurityInfo(dir, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	control, _, err := sd.Control()
	if err != nil {
		t.Fatal(err)
	}
	if control&windows.SE_DACL_PROTECTED == 0 {
		t.Errorf("%s: DACL not protected: %s", dir, sd)
	}
	dacl, _, err := sd.DACL()
	if err != nil || dacl == nil {
		t.Fatalf("%s: no DACL: %v", dir, err)
	}
	sawUsers := false
	for i := range uint32(dacl.AceCount) {
		var ace *windows.ACCESS_ALLOWED_ACE
		if err := windows.GetAce(dacl, i, &ace); err != nil {
			t.Fatal(err)
		}
		sid := (*windows.SID)(unsafe.Pointer(&ace.SidStart)).String()
		if sid == "S-1-5-32-545" {
			sawUsers = true
		}
		if sid == device.SIDSystem || sid == device.SIDAdministrators || sid == allowed {
			continue
		}
		if ace.Header.AceType == windows.ACCESS_ALLOWED_ACE_TYPE && ace.Mask&writeAccess != 0 {
			t.Errorf("%s: %s may write (mask %#x): %s", dir, sid, ace.Mask, sd)
		}
	}
	if !sawUsers {
		t.Errorf("%s: Users cannot read: %s", dir, sd)
	}
}

// TestActivityLogFile: each line is appended with the date and time, the
// folder is made with protected access (Users read only), and the file is
// moved to activity.log.1 once it would grow past its cap.
func TestActivityLogFile(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	logLines(l, "Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).")
	logLines(l, "Geprüft: Drucker")
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil {
		t.Fatal(err)
	}
	want := "2026-11-25 09:30:05  Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).\r\n" +
		"2026-11-25 09:30:05  Geprüft: Drucker\r\n"
	if string(b) != want {
		t.Fatalf("log = %q, want %q", b, want)
	}
	checkProtectedDACL(t, l.dir, currentUserSID(t))

	// Rotation: the old file becomes activity.log.1 (replacing an older one).
	l.max = int64(len(want)) + 10
	logLines(l, "Datei gelesen: C:\\x")
	old, err := os.ReadFile(filepath.Join(l.dir, "activity.log.1"))
	if err != nil || string(old) != want {
		t.Fatalf("activity.log.1 = %q, %v; want the first two lines", old, err)
	}
	b, _ = os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if string(b) != "2026-11-25 09:30:05  Datei gelesen: C:\\x\r\n" {
		t.Fatalf("log after rotation = %q", b)
	}
	if _, err := os.Stat("activity.log.1"); err == nil { // the test's current folder
		os.Remove("activity.log.1")
		t.Fatal("rotation renamed the log into the current folder")
	}
	l.max = 50
	logLines(l, strings.Repeat("x", 20))
	if old, _ := os.ReadFile(filepath.Join(l.dir, "activity.log.1")); !strings.Contains(string(old), "Datei gelesen") || strings.Contains(string(old), "Drucker") {
		t.Fatalf("second rotation: activity.log.1 = %q, want only the line after the first rotation", old)
	}
}

// TestActivityLogFileOwner: the production log makes its folder with
// device.DataDirSDDL and a new activity.log with device.OwnerSDDL
// (Administrators as owner, whatever the "default owner" policy says), and
// fileSDDL is what a new activity.log gets: here the test user names
// itself, which a standard user may do.
func TestActivityLogFileOwner(t *testing.T) {
	if p := NewActivityLog(t.TempDir(), "en"); p.sddl != device.DataDirSDDL || p.fileSDDL != device.OwnerSDDL {
		t.Fatalf("production sddl %q, fileSDDL %q", p.sddl, p.fileSDDL)
	}
	user := currentUserSID(t)
	l := testActivityLog(t, t.TempDir(), true)
	l.fileSDDL = "O:" + user
	l.trusted = func(sid string) bool { return sid == user } // only the owner fileSDDL names
	logLines(l, "line")
	if l.off.Load() {
		t.Fatal("the log is off")
	}
	sd, err := windows.GetNamedSecurityInfo(filepath.Join(l.dir, "activity.log"), windows.SE_FILE_OBJECT,
		windows.OWNER_SECURITY_INFORMATION|windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	if owner, _, err := sd.Owner(); err != nil || owner.String() != user {
		t.Fatalf("owner = %v, %v; want %s", owner, err, user)
	}
	// The access is still the folder's, inherited (only an owner was given).
	if !strings.Contains(sd.String(), "BU)") {
		t.Fatalf("activity.log does not inherit the folder's Users read access: %s", sd)
	}

	// fileSDDL is really applied to a new file (a DACL in it shows).
	l2 := testActivityLog(t, t.TempDir(), true)
	l2.fileSDDL = "O:" + user + "D:P(A;;FA;;;" + user + ")"
	logLines(l2, "line")
	sd, err = windows.GetNamedSecurityInfo(filepath.Join(l2.dir, "activity.log"), windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	if s := sd.String(); !strings.HasSuffix(s, "D:P(A;;FA;;;"+user+")") {
		t.Fatalf("activity.log access = %s, want only the test user (fileSDDL)", s)
	}
}

// TestActivityLogJunctionFolder: a RemoteHelp folder that is a junction
// (made by a user before the helper ran) is not written through: nothing is
// logged for the run.
func TestActivityLogJunctionFolder(t *testing.T) {
	base, target := t.TempDir(), t.TempDir()
	junction(t, filepath.Join(base, "RemoteHelp"), target)
	l := testActivityLog(t, base, true)
	logLines(l, "line")
	logLines(l, "line")
	emptyDir(t, target)
	if !l.off.Load() {
		t.Fatal("the log is still on after finding a junction")
	}
}

// TestActivityLogExistingFolder: an existing folder owned by a trusted owner
// gets the protected access (Users read only); one owned by anyone else is
// not used.
func TestActivityLogExistingFolder(t *testing.T) {
	base := t.TempDir()
	if err := os.Mkdir(filepath.Join(base, "RemoteHelp"), 0o755); err != nil {
		t.Fatal(err)
	}
	l := testActivityLog(t, base, false)
	logLines(l, "line") // the file may not be writable now: only the folder matters here
	if l.off.Load() {
		t.Fatal("the log is off for a trusted folder")
	}
	checkProtectedDACL(t, l.dir, "")

	if windows.GetCurrentProcessToken().IsElevated() {
		t.Skip("elevated: folders are owned by Administrators")
	}
	base = t.TempDir()
	if err := os.Mkdir(filepath.Join(base, "RemoteHelp"), 0o755); err != nil {
		t.Fatal(err)
	}
	l = testActivityLog(t, base, true)
	l.trusted = func(sid string) bool { return device.TrustedSID(sid) } // as in the helper
	logLines(l, "line")
	if !l.off.Load() {
		t.Fatal("the log is on for a folder owned by a user")
	}
	emptyDir(t, l.dir)
}

// TestActivityLogLinkedFiles: activity.log or activity.log.1 being a
// junction, or activity.log a hard link to another file, is not followed:
// the other file and folder stay as they are and the log goes off.
func TestActivityLogLinkedFiles(t *testing.T) {
	t.Run("log junction", func(t *testing.T) {
		l := testActivityLog(t, t.TempDir(), true)
		logLines(l, "first") // makes the folder
		target := t.TempDir()
		os.Remove(filepath.Join(l.dir, "activity.log"))
		junction(t, filepath.Join(l.dir, "activity.log"), target)
		logLines(l, "line")
		emptyDir(t, target)
		if !l.off.Load() {
			t.Fatal("the log is still on")
		}
	})
	t.Run("old log junction", func(t *testing.T) {
		l := testActivityLog(t, t.TempDir(), true)
		logLines(l, "first")
		target := t.TempDir()
		junction(t, filepath.Join(l.dir, "activity.log.1"), target)
		l.max = 10 // the next line rotates
		logLines(l, "line")
		emptyDir(t, target)
		if !l.off.Load() {
			t.Fatal("the log is still on")
		}
		if b, _ := os.ReadFile(filepath.Join(l.dir, "activity.log")); !strings.Contains(string(b), "first") {
			t.Fatalf("activity.log = %q, want it left in place", b)
		}
	})
	t.Run("hard link", func(t *testing.T) {
		l := testActivityLog(t, t.TempDir(), true)
		logLines(l, "first")
		other := filepath.Join(t.TempDir(), "system.ini")
		if err := os.WriteFile(other, []byte("keep"), 0o644); err != nil {
			t.Fatal(err)
		}
		os.Remove(filepath.Join(l.dir, "activity.log"))
		if err := os.Link(other, filepath.Join(l.dir, "activity.log")); err != nil {
			t.Skipf("hard link: %v", err)
		}
		logLines(l, "line")
		if b, _ := os.ReadFile(other); string(b) != "keep" {
			t.Fatalf("the linked file = %q, want it unchanged", b)
		}
		if !l.off.Load() {
			t.Fatal("the log is still on")
		}
	})
}

// TestActivityLogRotateFails: when activity.log cannot be moved, lines are
// still added until the file reaches its limit, then no more.
func TestActivityLogRotateFails(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	logLines(l, "first")
	if err := os.Mkdir(filepath.Join(l.dir, "activity.log.1"), 0o755); err != nil { // a folder can't be replaced
		t.Fatal(err)
	}
	l.max, l.limit = 10, 120
	for range 10 {
		logLines(l, "0123456789")
	}
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil {
		t.Fatal(err)
	}
	if n := int64(len(b)); n > l.limit || n < l.limit-40 {
		t.Fatalf("activity.log has %d bytes, want close to the limit %d and not past it", n, l.limit)
	}
	if l.off.Load() {
		t.Fatal("a failed move turned the log off")
	}
}

// TestActivityLogDirNotFromEnvironment: the log folder is ProgramData on
// the drive Windows is installed on, whatever the ProgramData and
// SystemDrive variables (which the helpee's account can change) say.
func TestActivityLogDirNotFromEnvironment(t *testing.T) {
	win, err := windows.GetSystemWindowsDirectory()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("ProgramData", t.TempDir())
	t.Setenv("SystemDrive", "Q:")
	if got, want := ActivityLogDir(), filepath.VolumeName(win)+`\ProgramData\RemoteHelp`; got != want {
		t.Fatalf("ActivityLogDir = %q, want %q", got, want)
	}
}

// TestActivityLogFolderHeld: once the log has checked its folder it holds
// it open, so it cannot be renamed away (and replaced by a junction) or
// deleted while the helper runs; lines go on reaching the same folder.
func TestActivityLogFolderHeld(t *testing.T) {
	base := t.TempDir()
	l := testActivityLog(t, base, true)
	logLines(l, "first")
	moved := filepath.Join(base, "moved")
	if err := os.Rename(l.dir, moved); err == nil {
		t.Fatal("the held log folder could be renamed")
	}
	if err := os.Remove(l.dir); err == nil {
		t.Fatal("the held log folder could be deleted")
	}
	logLines(l, "second")
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil || !strings.Contains(string(b), "first") || !strings.Contains(string(b), "second") {
		t.Fatalf("activity.log = %q, %v", b, err)
	}
}

// TestActivityLogAddDoesNotBlock: a writer stuck on the file (an oplock
// another user holds, say) never holds up Add: lines beyond the queue are
// dropped and counted.
func TestActivityLogAddDoesNotBlock(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) }) // before shutdown, which waits for the writer
	l.hook = func() { <-release }
	done := make(chan struct{})
	go func() {
		defer close(done)
		for range 2 * logQueue {
			l.Add("line")
		}
	}()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("Add blocked behind a stuck writer")
	}
	if n := l.dropped.Load(); n < logQueue-1 {
		t.Fatalf("dropped %d lines, want about %d", n, logQueue)
	}
}

// TestServeNotBlockedByActivityLog: a session whose activity log is stuck
// still answers its requests.
func TestServeNotBlockedByActivityLog(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	l.hook = func() { <-release }
	for range logQueue + 1 { // fill the queue
		l.Add("line")
	}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Log = l.Add })
	for i := range 5 {
		id := fmt.Sprint("r", i)
		h.run(id, "Get-Date", 0, "")
		h.recvType(proto.TResult, id, nil)
	}
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatal(err)
	}
}

// TestActivityLogClose: Close writes the lines queued just before it, then
// lets go of the folder; Add and Close after Close do nothing, and Close of
// a log never written to returns at once.
func TestActivityLogClose(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	for i := range 20 {
		l.Add(fmt.Sprint("line ", i))
	}
	l.Close(2 * time.Second)
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil || strings.Count(string(b), "\r\n") != 20 || !strings.Contains(string(b), "line 19") {
		t.Fatalf("activity.log after Close = %q, %v; want all 20 lines", b, err)
	}
	if err := os.Rename(l.dir, l.dir+"-moved"); err != nil {
		t.Fatalf("the folder is still held after Close: %v", err)
	}
	os.Rename(l.dir+"-moved", l.dir)
	l.Add("after close")
	l.Close(2 * time.Second)
	if b2, _ := os.ReadFile(filepath.Join(l.dir, "activity.log")); string(b2) != string(b) {
		t.Fatalf("a line was written after Close: %q", b2)
	}

	never := NewActivityLog(filepath.Join(t.TempDir(), "RemoteHelp"), "en")
	start := time.Now()
	never.Close(2 * time.Second)
	never.Close(2 * time.Second)
	never.Add("x")
	if d := time.Since(start); d > 500*time.Millisecond {
		t.Fatalf("Close of an unused log took %v", d)
	}
	var nilLog *ActivityLog
	nilLog.Close(time.Second)
}

// TestActivityLogCloseStuckWriter: with the writer stuck, Close returns
// within its bound.
func TestActivityLogCloseStuckWriter(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	release := make(chan struct{})
	t.Cleanup(func() { // the writer is left running by Close: stop it so the folder can go
		close(release)
		close(l.stop)
		<-l.done
	})
	l.hook = func() { <-release }
	l.Add("line")
	start := time.Now()
	l.Close(200 * time.Millisecond)
	if d := time.Since(start); d > time.Second {
		t.Fatalf("Close with a stuck writer took %v", d)
	}
}

// TestActivityLogDroppedNoted: once the queue drains, the writer writes a
// line, in the helpee's language, saying how many lines were dropped.
func TestActivityLogDroppedNoted(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	release := make(chan struct{})
	l.hook = func() { <-release }
	for range logQueue + 50 {
		l.Add("line")
	}
	n := l.dropped.Load()
	if n == 0 {
		t.Fatal("nothing dropped")
	}
	close(release)
	l.flush()
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil {
		t.Fatal(err)
	}
	note := fmt.Sprintf("(%d Zeilen wurden nicht aufgezeichnet)", n)
	if strings.Count(string(b), note) != 1 || !strings.HasSuffix(string(b), note+"\r\n") {
		t.Fatalf("activity.log does not end with %q once:\n%s", note, b)
	}
	if l.dropped.Load() != 0 {
		t.Fatalf("dropped = %d after the note", l.dropped.Load())
	}
}
