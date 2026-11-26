package device

import (
	"os"
	"path/filepath"
	"testing"
)

func testLock(t *testing.T, sddl string) *FileLock {
	t.Helper()
	user := currentUserSID(t)
	return &FileLock{
		Dir:     filepath.Join(t.TempDir(), "RemoteHelp"),
		SDDL:    sddl,
		DirSDDL: DataDirDACL + "(A;OICI;FA;;;" + user + ")",
		Trusted: func(sid string) bool { return sid == user || TrustedSID(sid) },
	}
}

func TestLockExclusive(t *testing.T) {
	// The test user may open the file again (production access would give
	// it Access Denied, which is the point of it).
	l := testLock(t, FileDACL+"(A;;FA;;;"+currentUserSID(t)+")")
	rel1, ok, err := l.TryLock()
	if err != nil || !ok {
		t.Fatalf("first TryLock: ok=%v err=%v", ok, err)
	}
	if _, ok, err := l.TryLock(); err != nil || ok {
		t.Fatalf("second TryLock while held: ok=%v err=%v", ok, err)
	}
	rel1()
	rel1() // releasing twice is harmless
	rel2, ok, err := l.TryLock()
	if err != nil || !ok {
		t.Fatalf("TryLock after release: ok=%v err=%v", ok, err)
	}
	rel2()
}

func TestLockFileDACL(t *testing.T) {
	// Production file access on a fresh file: SYSTEM and Administrators only.
	l := testLock(t, FileDACL) // the production access (a test cannot set the owner)
	rel, ok, err := l.TryLock()
	if err != nil || !ok {
		t.Fatal(ok, err)
	}
	prot, sids := dacl(t, filepath.Join(l.Dir, "session.lock"))
	rel()
	if !prot || len(sids) != 2 || sids[0] != "S-1-5-18" || sids[1] != "S-1-5-32-544" {
		t.Fatalf("protected=%v sids=%v", prot, sids)
	}
	// The test variant adds the test user.
	l = testLock(t, FileDACL+"(A;;FA;;;"+currentUserSID(t)+")")
	rel, ok, err = l.TryLock()
	if err != nil || !ok {
		t.Fatal(ok, err)
	}
	defer rel()
	prot, sids = dacl(t, filepath.Join(l.Dir, "session.lock"))
	if !prot || len(sids) != 3 || sids[2] != currentUserSID(t) {
		t.Fatalf("protected=%v sids=%v", prot, sids)
	}
}

func TestLockRefusesUntrustedFolder(t *testing.T) {
	l := testLock(t, "")
	if err := os.Mkdir(l.Dir, 0o755); err != nil {
		t.Fatal(err)
	}
	l.Trusted = func(string) bool { return false }
	if _, ok, err := l.TryLock(); err == nil || ok {
		t.Fatalf("lock in an untrusted folder: ok=%v err=%v", ok, err)
	}
}
