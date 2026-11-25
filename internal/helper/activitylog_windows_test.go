package helper

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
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
	l := NewActivityLog(filepath.Join(base, "RemoteHelp"))
	l.now = func() time.Time { return time.Date(2026, 11, 25, 9, 30, 5, 0, time.Local) }
	if userFull {
		l.sddl = logDirSDDL + "(A;OICI;FA;;;" + user + ")"
	}
	l.trusted = func(sid string) bool { return sid == user || sid == sidAdministrators || sid == sidSystem }
	t.Cleanup(func() {
		sd, err := windows.SecurityDescriptorFromString("D:P(A;OICI;FA;;;" + user + ")")
		if err != nil {
			return
		}
		dacl, _, _ := sd.DACL()
		windows.SetNamedSecurityInfo(l.dir, windows.SE_FILE_OBJECT,
			windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, nil, nil, dacl, nil)
	})
	return l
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
		if sid == sidSystem || sid == sidAdministrators || sid == allowed {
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
	l.Add("Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).")
	l.Add("Geprüft: Drucker")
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
	l.Add("Datei gelesen: C:\\x")
	old, err := os.ReadFile(filepath.Join(l.dir, "activity.log.1"))
	if err != nil || string(old) != want {
		t.Fatalf("activity.log.1 = %q, %v; want the first two lines", old, err)
	}
	b, _ = os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if string(b) != "2026-11-25 09:30:05  Datei gelesen: C:\\x\r\n" {
		t.Fatalf("log after rotation = %q", b)
	}
	l.max = 50
	l.Add(strings.Repeat("x", 20))
	if old, _ := os.ReadFile(filepath.Join(l.dir, "activity.log.1")); !strings.Contains(string(old), "Datei gelesen") || strings.Contains(string(old), "Drucker") {
		t.Fatalf("second rotation: activity.log.1 = %q, want only the line after the first rotation", old)
	}
}

// TestActivityLogJunctionFolder: a RemoteHelp folder that is a junction
// (made by a user before the helper ran) is not written through: nothing is
// logged for the run.
func TestActivityLogJunctionFolder(t *testing.T) {
	base, target := t.TempDir(), t.TempDir()
	junction(t, filepath.Join(base, "RemoteHelp"), target)
	l := testActivityLog(t, base, true)
	l.Add("line")
	l.Add("line")
	emptyDir(t, target)
	if !l.off {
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
	l.Add("line") // the file may not be writable now: only the folder matters here
	if l.off {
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
	l.trusted = func(sid string) bool { return sid == sidAdministrators || sid == sidSystem } // as in the helper
	l.Add("line")
	if !l.off {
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
		l.Add("first") // makes the folder
		target := t.TempDir()
		os.Remove(filepath.Join(l.dir, "activity.log"))
		junction(t, filepath.Join(l.dir, "activity.log"), target)
		l.Add("line")
		emptyDir(t, target)
		if !l.off {
			t.Fatal("the log is still on")
		}
	})
	t.Run("old log junction", func(t *testing.T) {
		l := testActivityLog(t, t.TempDir(), true)
		l.Add("first")
		target := t.TempDir()
		junction(t, filepath.Join(l.dir, "activity.log.1"), target)
		l.max = 10 // the next line rotates
		l.Add("line")
		emptyDir(t, target)
		if !l.off {
			t.Fatal("the log is still on")
		}
		if b, _ := os.ReadFile(filepath.Join(l.dir, "activity.log")); !strings.Contains(string(b), "first") {
			t.Fatalf("activity.log = %q, want it left in place", b)
		}
	})
	t.Run("hard link", func(t *testing.T) {
		l := testActivityLog(t, t.TempDir(), true)
		l.Add("first")
		other := filepath.Join(t.TempDir(), "system.ini")
		if err := os.WriteFile(other, []byte("keep"), 0o644); err != nil {
			t.Fatal(err)
		}
		os.Remove(filepath.Join(l.dir, "activity.log"))
		if err := os.Link(other, filepath.Join(l.dir, "activity.log")); err != nil {
			t.Skipf("hard link: %v", err)
		}
		l.Add("line")
		if b, _ := os.ReadFile(other); string(b) != "keep" {
			t.Fatalf("the linked file = %q, want it unchanged", b)
		}
		if !l.off {
			t.Fatal("the log is still on")
		}
	})
}

// TestActivityLogRotateFails: when activity.log cannot be moved, lines are
// still added until the file reaches its limit, then no more.
func TestActivityLogRotateFails(t *testing.T) {
	l := testActivityLog(t, t.TempDir(), true)
	l.Add("first")
	if err := os.Mkdir(filepath.Join(l.dir, "activity.log.1"), 0o755); err != nil { // a folder can't be replaced
		t.Fatal(err)
	}
	l.max, l.limit = 10, 120
	for range 10 {
		l.Add("0123456789")
	}
	b, err := os.ReadFile(filepath.Join(l.dir, "activity.log"))
	if err != nil {
		t.Fatal(err)
	}
	if n := int64(len(b)); n > l.limit || n < l.limit-40 {
		t.Fatalf("activity.log has %d bytes, want close to the limit %d and not past it", n, l.limit)
	}
	if l.off {
		t.Fatal("a failed move turned the log off")
	}
}
