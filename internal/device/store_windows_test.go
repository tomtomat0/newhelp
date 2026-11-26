package device

import (
	"bytes"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

func currentUserSID(t *testing.T) string {
	t.Helper()
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	return u.User.Sid.String()
}

// junction makes link a junction to the folder target.
func junction(t *testing.T, link, target string) {
	t.Helper()
	if out, err := exec.Command("cmd", "/c", "mklink", "/J", link, target).CombinedOutput(); err != nil {
		t.Skipf("mklink /J: %v: %s", err, out)
	}
}

type xorProtector struct{}

func (xorProtector) Protect(b []byte) ([]byte, error) {
	out := append([]byte("X"), b...)
	for i := 1; i < len(out); i++ {
		out[i] ^= 0xA5
	}
	return out, nil
}

func (xorProtector) Unprotect(b []byte) ([]byte, error) {
	if len(b) == 0 || b[0] != 'X' {
		return nil, errors.New("bad blob")
	}
	out := append([]byte(nil), b[1:]...)
	for i := range out {
		out[i] ^= 0xA5
	}
	return out, nil
}

// testStore is a store in a temp folder for the user running the tests.
func testStore(t *testing.T) *FileStore {
	t.Helper()
	user := currentUserSID(t)
	return &FileStore{
		Dir:     filepath.Join(t.TempDir(), "RemoteHelp"),
		Protect: xorProtector{},
		SDDL:    FileDACL + "(A;;FA;;;" + user + ")",
		DirSDDL: DataDirDACL + "(A;OICI;FA;;;" + user + ")",
		Trusted: func(sid string) bool { return sid == user || TrustedSID(sid) },
	}
}

func testState(t *testing.T) State {
	t.Helper()
	id, key, err := NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	pub, _, _ := ed25519.GenerateKey(nil)
	return State{
		DeviceID: id, Key: key, RelayURL: "wss://relay.example/ws", Lang: "de",
		Pairing:       &Pairing{SupporterName: "Tom", SupporterKey: pub, ScreenAway: true, Paired: time.Date(2026, 11, 26, 10, 0, 0, 0, time.UTC)},
		LastClientEnd: time.Date(2026, 11, 26, 11, 0, 0, 0, time.UTC),
	}
}

func TestStoreRoundTrip(t *testing.T) {
	s := testStore(t)
	want := testState(t)
	if err := s.Save(want); err != nil {
		t.Fatal(err)
	}
	got, err := s.Load()
	if err != nil {
		t.Fatal(err)
	}
	if got.DeviceID != want.DeviceID || !got.Key.Equal(want.Key) || got.RelayURL != want.RelayURL || got.Lang != want.Lang ||
		!got.LastClientEnd.Equal(want.LastClientEnd) || got.Pairing == nil ||
		got.Pairing.SupporterName != "Tom" || !got.Pairing.SupporterKey.Equal(want.Pairing.SupporterKey) ||
		!got.Pairing.ScreenAway || !got.Pairing.Paired.Equal(want.Pairing.Paired) {
		t.Fatalf("got %+v, want %+v", got, want)
	}
	raw, err := os.ReadFile(filepath.Join(s.Dir, "device.json"))
	if err != nil {
		t.Fatal(err)
	}
	seed := want.Key.Seed()
	for _, enc := range [][]byte{seed, []byte(base64.StdEncoding.EncodeToString(seed)), []byte(base64.RawStdEncoding.EncodeToString(seed)),
		[]byte(hex.EncodeToString(seed)), []byte(base64.StdEncoding.EncodeToString(want.Key))} {
		if bytes.Contains(raw, enc) {
			t.Fatalf("device.json contains the key in the clear: %s", raw)
		}
	}
	// No temp files are left.
	entries, _ := os.ReadDir(s.Dir)
	if len(entries) != 1 {
		t.Fatalf("folder has %d entries, want device.json only", len(entries))
	}
	// An unpaired state round-trips too, and Save replaces.
	want.Pairing = nil
	if err := s.Save(want); err != nil {
		t.Fatal(err)
	}
	if got, err = s.Load(); err != nil || got.Pairing != nil {
		t.Fatalf("got %+v, %v", got, err)
	}
}

func TestStoreMissingIsErrNoState(t *testing.T) {
	s := testStore(t)
	if _, err := s.Load(); !errors.Is(err, ErrNoState) {
		t.Fatalf("no folder: %v", err)
	}
	if err := s.Save(testState(t)); err != nil {
		t.Fatal(err)
	}
	if err := s.Delete(); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Load(); !errors.Is(err, ErrNoState) {
		t.Fatalf("after delete: %v", err)
	}
}

func TestStoreDelete(t *testing.T) {
	s := testStore(t)
	if err := s.Delete(); err != nil {
		t.Fatalf("delete with nothing there: %v", err)
	}
	if err := s.Save(testState(t)); err != nil {
		t.Fatal(err)
	}
	if err := s.Delete(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(s.Dir, "device.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("device.json still there: %v", err)
	}
	if err := s.Delete(); err != nil {
		t.Fatalf("second delete: %v", err)
	}
}

// TestStoreRemove: Remove deletes another file in the data folder (as
// uninstall does with summaries.json), and refuses names that are not
// plain file names.
func TestStoreRemove(t *testing.T) {
	s := testStore(t)
	if err := s.Remove("summaries.json"); err != nil {
		t.Fatalf("remove with no folder: %v", err)
	}
	if err := s.SaveJSON("summaries.json", map[string]int{"v": 1}); err != nil {
		t.Fatal(err)
	}
	if err := s.Remove("summaries.json"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(s.Dir, "summaries.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("summaries.json still there: %v", err)
	}
	if err := s.Remove("summaries.json"); err != nil {
		t.Fatalf("second remove: %v", err)
	}
	for _, name := range []string{"", "..", `..\x`, "a/b", "c:x"} {
		if err := s.Remove(name); err == nil {
			t.Errorf("Remove(%q) succeeded", name)
		}
	}
}

func TestStoreRefusesUntrustedFolder(t *testing.T) {
	s := testStore(t)
	if err := os.Mkdir(s.Dir, 0o755); err != nil { // someone else's folder
		t.Fatal(err)
	}
	s.Trusted = func(string) bool { return false }
	if err := s.Save(testState(t)); err == nil {
		t.Fatal("Save used an untrusted folder")
	}
	entries, _ := os.ReadDir(s.Dir)
	if len(entries) != 0 {
		t.Fatalf("something was written: %v", entries)
	}
	if _, err := s.Load(); err == nil || errors.Is(err, ErrNoState) {
		t.Fatalf("Load of untrusted folder: %v", err)
	}
}

func TestStoreRefusesJunction(t *testing.T) {
	s := testStore(t)
	target := t.TempDir()
	if err := os.MkdirAll(filepath.Dir(s.Dir), 0o755); err != nil {
		t.Fatal(err)
	}
	junction(t, s.Dir, target)
	if err := s.Save(testState(t)); err == nil {
		t.Fatal("Save followed a junction")
	}
	if entries, _ := os.ReadDir(target); len(entries) != 0 {
		t.Fatalf("written through the junction: %v", entries)
	}
}

func TestStoreJSON(t *testing.T) {
	s := testStore(t)
	type sums struct{ A []string }
	var got sums
	if err := s.LoadJSON("summaries.json", &got); !errors.Is(err, ErrNoState) {
		t.Fatalf("missing: %v", err)
	}
	if err := s.SaveJSON("summaries.json", sums{A: []string{"x", "y"}}); err != nil {
		t.Fatal(err)
	}
	if err := s.LoadJSON("summaries.json", &got); err != nil || len(got.A) != 2 || got.A[1] != "y" {
		t.Fatalf("got %+v, %v", got, err)
	}
	if err := s.SaveJSON(`..\x.json`, got); err == nil {
		t.Fatal("name with a path accepted")
	}
}

func TestStoreUnknownVersion(t *testing.T) {
	s := testStore(t)
	if err := s.Save(testState(t)); err != nil {
		t.Fatal(err)
	}
	if err := s.SaveJSON("device.json", map[string]any{"v": 2}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Load(); err == nil || errors.Is(err, ErrNoState) {
		t.Fatalf("unknown version: %v", err)
	}
}

// dacl returns whether the DACL of path is protected and the SIDs of its ACEs.
func dacl(t *testing.T, path string) (protected bool, sids []string) {
	t.Helper()
	sd, err := windows.GetNamedSecurityInfo(path, windows.SE_FILE_OBJECT, windows.DACL_SECURITY_INFORMATION)
	if err != nil {
		t.Fatal(err)
	}
	ctrl, _, _ := sd.Control()
	acl, _, err := sd.DACL()
	if err != nil || acl == nil {
		t.Fatalf("dacl: %v", err)
	}
	for i := uint32(0); i < uint32(acl.AceCount); i++ {
		var ace *windows.ACCESS_ALLOWED_ACE
		if err := windows.GetAce(acl, i, &ace); err != nil {
			t.Fatal(err)
		}
		sids = append(sids, (*windows.SID)(unsafe.Pointer(&ace.SidStart)).String())
	}
	return ctrl&windows.SE_DACL_PROTECTED != 0, sids
}

// TestStateFileDACL: device.json made with the production FileSDDL has a
// protected DACL with exactly SYSTEM and Administrators.
func TestStateFileDACL(t *testing.T) {
	s := testStore(t)
	s.SDDL = FileDACL // the production access (a test cannot set the owner)
	if err := s.Save(testState(t)); err != nil {
		t.Fatal(err)
	}
	prot, sids := dacl(t, filepath.Join(s.Dir, "device.json"))
	if !prot || len(sids) != 2 || sids[0] != "S-1-5-18" || sids[1] != "S-1-5-32-544" {
		t.Fatalf("protected=%v sids=%v", prot, sids)
	}
}

func TestDPAPIRoundTrip(t *testing.T) {
	p := MachineDPAPI()
	secret := []byte("seed seed seed seed seed seed 12")
	blob, err := p.Protect(secret)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(blob, secret) {
		t.Fatal("blob holds the secret in the clear")
	}
	got, err := p.Unprotect(blob)
	if err != nil || !bytes.Equal(got, secret) {
		t.Fatalf("got %q, %v", got, err)
	}
	if _, err := p.Unprotect(blob[:len(blob)-3]); err == nil {
		t.Fatal("damaged blob accepted")
	}
	// The user scope round-trips too.
	u := UserDPAPI()
	blob, err = u.Protect(secret)
	if err != nil {
		t.Fatal(err)
	}
	if got, err := u.Unprotect(blob); err != nil || !bytes.Equal(got, secret) {
		t.Fatalf("user scope: %q, %v", got, err)
	}
}
