package supporter

import (
	"bytes"
	"crypto/ed25519"
	"errors"
	"os"
	"strings"
	"testing"
	"time"
)

// appdata points the supporter's config folder at a fresh temp folder.
func appdata(t *testing.T) {
	t.Helper()
	t.Setenv("APPDATA", t.TempDir())
	t.Setenv("HOME", t.TempDir())
}

func TestKeyCreatedOnce(t *testing.T) {
	appdata(t)
	k1, err := LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	k2, err := LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	if len(k1) != ed25519.PrivateKeySize || !k1.Equal(k2) {
		t.Fatal("the key changed between calls")
	}
	appdata(t)
	k3, _ := LoadOrCreateKey()
	if k3.Equal(k1) {
		t.Fatal("two supporters share a key")
	}
}

func TestFingerprint(t *testing.T) {
	appdata(t)
	k, _ := LoadOrCreateKey()
	fp := Fingerprint(k.Public().(ed25519.PublicKey))
	parts := strings.Split(fp, " ")
	if len(parts) != 4 || len(fp) != 19 {
		t.Fatalf("fingerprint %q", fp)
	}
	if fp != strings.ToLower(fp) {
		t.Fatalf("fingerprint %q is not lowercase", fp)
	}
}

func testDevice(id, name string) Device {
	pub, _, _ := ed25519.GenerateKey(nil)
	return Device{ID: id, Name: name, PublicKey: pub, Paired: time.Date(2026, 11, 26, 9, 0, 0, 0, time.UTC)}
}

func TestExportImportRoundTrip(t *testing.T) {
	appdata(t)
	key, _ := LoadOrCreateKey()
	l, _ := LoadDevices()
	d1, d2 := testDevice("aa", "Mum"), testDevice("bb", "Office")
	if err := l.Put(d1); err != nil {
		t.Fatal(err)
	}
	if err := l.Put(d2); err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("correct horse battery")); err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(buf.Bytes(), key.Seed()) || strings.Contains(buf.String(), "Mum") {
		t.Fatal("export is not encrypted")
	}

	appdata(t) // a fresh machine
	if err := ImportKey(bytes.NewReader(buf.Bytes()), []byte("correct horse battery"), false); err != nil {
		t.Fatal(err)
	}
	got, err := LoadOrCreateKey()
	if err != nil || !got.Equal(key) {
		t.Fatalf("key after import: %v", err)
	}
	l, _ = LoadDevices()
	all := l.All()
	if len(all) != 2 || all[0].ID != "aa" || all[1].Name != "Office" || !all[1].PublicKey.Equal(d2.PublicKey) || !all[0].Paired.Equal(d1.Paired) {
		t.Fatalf("devices after import: %+v", all)
	}
	// Importing the same key again is fine and adds nothing twice.
	if err := ImportKey(bytes.NewReader(buf.Bytes()), []byte("correct horse battery"), false); err != nil {
		t.Fatal(err)
	}
	l, _ = LoadDevices()
	if len(l.All()) != 2 {
		t.Fatalf("devices after second import: %+v", l.All())
	}
}

func TestImportWrongPass(t *testing.T) {
	appdata(t)
	LoadOrCreateKey()
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("correct horse battery")); err != nil {
		t.Fatal(err)
	}
	appdata(t)
	err := ImportKey(bytes.NewReader(buf.Bytes()), []byte("wrong horse battery!"), false)
	if !errors.Is(err, ErrWrongPassphrase) {
		t.Fatalf("got %v", err)
	}
	if _, err := loadKey(); err == nil {
		t.Fatal("a key was written")
	}
	if err := ImportKey(strings.NewReader("{}"), []byte("correct horse battery"), false); err == nil {
		t.Fatal("garbage accepted")
	}
}

func TestImportRefusesDifferentKey(t *testing.T) {
	appdata(t)
	orig, _ := LoadOrCreateKey()
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("correct horse battery")); err != nil {
		t.Fatal(err)
	}
	appdata(t)
	other, _ := LoadOrCreateKey()
	l, _ := LoadDevices()
	l.Put(testDevice("cc", "Other"))
	err := ImportKey(bytes.NewReader(buf.Bytes()), []byte("correct horse battery"), false)
	if !errors.Is(err, ErrKeyExists) {
		t.Fatalf("got %v", err)
	}
	if k, _ := LoadOrCreateKey(); !k.Equal(other) {
		t.Fatal("the key was replaced without force")
	}
	if err := ImportKey(bytes.NewReader(buf.Bytes()), []byte("correct horse battery"), true); err != nil {
		t.Fatal(err)
	}
	if k, _ := LoadOrCreateKey(); !k.Equal(orig) {
		t.Fatal("force did not replace the key")
	}
	l, _ = LoadDevices()
	if len(l.All()) != 0 {
		t.Fatalf("force keeps the old devices: %+v", l.All())
	}
}

func TestExportShortPass(t *testing.T) {
	appdata(t)
	LoadOrCreateKey()
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("123456789")); err == nil {
		t.Fatal("9 characters accepted")
	}
	if buf.Len() != 0 {
		t.Fatal("something was written")
	}
	if err := ExportKey(&buf, []byte("1234567890")); err != nil {
		t.Fatal(err)
	}
}

func TestExportNoKey(t *testing.T) {
	appdata(t)
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("correct horse battery")); err == nil {
		t.Fatal("exported without a key")
	}
}

func TestCleanPCName(t *testing.T) {
	got, err := CleanPCName("  Müller office\x1b‮ ")
	if err != nil || got != "Müller office" {
		t.Fatalf("got %q, %v", got, err)
	}
	got, err = CleanPCName(strings.Repeat("ä", 50))
	if err != nil || len([]rune(got)) != 40 {
		t.Fatalf("got %d runes, %v", len([]rune(got)), err)
	}
	if _, err := CleanPCName("\x00"); err == nil {
		t.Fatal("empty name accepted")
	}
	if _, err := CleanPCName("   "); err == nil {
		t.Fatal("blank name accepted")
	}
}

// TestExportDeviceReadError: if the device list can't be read, the export
// fails instead of leaving the devices out.
func TestExportDeviceReadError(t *testing.T) {
	appdata(t)
	LoadOrCreateKey()
	l, _ := LoadDevices()
	l.Put(testDevice("aa", "Mum"))
	if err := os.WriteFile(DevicesPath(), []byte("{nope"), 0o600); err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	if err := ExportKey(&buf, []byte("correct horse battery")); err == nil {
		t.Fatal("export succeeded although the devices could not be read")
	}
	if buf.Len() != 0 {
		t.Fatal("something was written")
	}
}
