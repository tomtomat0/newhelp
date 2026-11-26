package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/supporter"
)

// isolate gives the test its own supporter files.
func isolate(t *testing.T) {
	t.Helper()
	t.Setenv("APPDATA", t.TempDir())
	t.Setenv("HOME", t.TempDir())
}

type fakeDevices struct {
	infos   []supporter.DeviceInfo
	err     error
	removed []string
}

func (f *fakeDevices) Devices(context.Context) ([]supporter.DeviceInfo, error) { return f.infos, f.err }
func (f *fakeDevices) RemoveDevice(_ context.Context, target string) error {
	f.removed = append(f.removed, target)
	return nil
}

func TestDevicesListCmd(t *testing.T) {
	seen := time.Date(2026, 11, 26, 14, 2, 0, 0, time.Local)
	f := &fakeDevices{infos: []supporter.DeviceInfo{
		{ID: "id1", Name: "Müller office", Online: true, Registered: true},
		{ID: "id2", Name: "Oma", LastSeen: seen, Registered: true},
		{ID: "id3", Name: "Old PC", Online: false, Registered: true, RelayOnly: true},
	}}
	var out bytes.Buffer
	if err := devicesList(context.Background(), &out, f); err != nil {
		t.Fatal(err)
	}
	want := "Müller office  online  id1\n" +
		"Oma  offline (last seen 2026-11-26 14:02)  id2\n" +
		"Old PC  relay only (no key on this PC; remove with supporter devices remove id3)  id3\n"
	if out.String() != want {
		t.Fatalf("output:\n%s\nwant:\n%s", out.String(), want)
	}

	out.Reset()
	if err := devicesList(context.Background(), &out, &fakeDevices{infos: []supporter.DeviceInfo{}}); err != nil || out.String() != "No PCs with permanent access.\n" {
		t.Fatalf("empty: %q, %v", out.String(), err)
	}

	// The relay can't be asked: the PCs are listed without state, and the error comes back.
	out.Reset()
	relayErr := errors.New("relay down")
	err := devicesList(context.Background(), &out, &fakeDevices{infos: []supporter.DeviceInfo{{ID: "id1", Name: "A"}}, err: relayErr})
	if !errors.Is(err, relayErr) || out.String() != "A  state unknown  id1\n" {
		t.Fatalf("relay down: %q, %v", out.String(), err)
	}
}

func TestDevicesRemoveConfirm(t *testing.T) {
	infos := []supporter.DeviceInfo{{ID: "id1", Name: "Müller office", Registered: true}}
	prompt := `Remove permanent access to "Müller office"? The PC keeps RemoteHelp installed but you can no longer connect. [y/N] `

	for _, answer := range []string{"n\n", "\n", "no\n", ""} {
		f := &fakeDevices{infos: infos}
		var out bytes.Buffer
		if err := devicesRemove(context.Background(), strings.NewReader(answer), &out, f, "müller office"); err != nil {
			t.Fatal(err)
		}
		if len(f.removed) != 0 || !strings.HasPrefix(out.String(), prompt) {
			t.Errorf("answer %q: removed %v, output %q", answer, f.removed, out.String())
		}
	}

	f := &fakeDevices{infos: infos}
	var out bytes.Buffer
	if err := devicesRemove(context.Background(), strings.NewReader("y\n"), &out, f, "id1"); err != nil {
		t.Fatal(err)
	}
	if len(f.removed) != 1 || f.removed[0] != "id1" || !strings.HasPrefix(out.String(), prompt) {
		t.Errorf("yes: removed %v, output %q", f.removed, out.String())
	}

	// A target nobody has is an error, without a question.
	f = &fakeDevices{infos: infos}
	out.Reset()
	if err := devicesRemove(context.Background(), strings.NewReader("y\n"), &out, f, "nobody"); err == nil || len(f.removed) != 0 || out.Len() != 0 {
		t.Errorf("unknown target: err %v, removed %v, output %q", err, f.removed, out.String())
	}
}

func TestKeyExportImportCmd(t *testing.T) {
	isolate(t)
	key, err := supporter.LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(t.TempDir(), "key.export")

	// A second passphrase that differs: an error, nothing written.
	var out bytes.Buffer
	err = keyCmd([]string{"export", file}, strings.NewReader("correct horse\nwrong horse!\n"), &out)
	if err == nil || !strings.Contains(err.Error(), "differ") {
		t.Fatalf("mismatch: err = %v", err)
	}
	if _, err := os.Stat(file); err == nil {
		t.Fatal("a file was written")
	}
	// Too short.
	if err := keyCmd([]string{"export", file}, strings.NewReader("short\nshort\n"), &out); err == nil {
		t.Fatal("short passphrase accepted")
	}
	if _, err := os.Stat(file); err == nil {
		t.Fatal("a file was written")
	}

	if err := keyCmd([]string{"export", file}, strings.NewReader("correct horse\ncorrect horse\n"), &out); err != nil {
		t.Fatalf("export: %v", err)
	}
	// It does not overwrite.
	before, _ := os.ReadFile(file)
	if err := keyCmd([]string{"export", file}, strings.NewReader("correct horse\ncorrect horse\n"), &out); err == nil {
		t.Fatal("export overwrote FILE")
	}
	if after, _ := os.ReadFile(file); !bytes.Equal(before, after) {
		t.Fatal("FILE changed")
	}

	// Import on another PC: the same key.
	isolate(t)
	out.Reset()
	if err := keyCmd([]string{"import", file}, strings.NewReader("wrong passphrase\n"), &out); err == nil {
		t.Fatal("wrong passphrase accepted")
	}
	if err := keyCmd([]string{"import", file}, strings.NewReader("correct horse\n"), &out); err != nil {
		t.Fatalf("import: %v", err)
	}
	got, err := supporter.LoadOrCreateKey()
	if err != nil || !got.Equal(key) {
		t.Fatalf("imported key differs (err %v)", err)
	}
	if want := "Supporter key fingerprint: " + supporter.Fingerprint(key.Public().(ed25519.PublicKey)); !strings.Contains(out.String(), want) {
		t.Errorf("output %q lacks %q", out.String(), want)
	}

	// A different key is here: refused without --force, replaced with it.
	isolate(t)
	other, err := supporter.LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	err = keyCmd([]string{"import", file}, strings.NewReader("correct horse\n"), &out)
	if err == nil || !strings.Contains(err.Error(), "--force") {
		t.Fatalf("import over another key: %v", err)
	}
	if now, _ := supporter.LoadOrCreateKey(); !now.Equal(other) {
		t.Fatal("the key was replaced without --force")
	}
	if err := keyCmd([]string{"import", file, "--force"}, strings.NewReader("correct horse\n"), &out); err != nil {
		t.Fatalf("import --force: %v", err)
	}
	if now, _ := supporter.LoadOrCreateKey(); !now.Equal(key) {
		t.Fatal("--force did not replace the key")
	}
}

func TestKeyCmdUsage(t *testing.T) {
	for _, args := range [][]string{nil, {"export"}, {"bogus", "f"}, {"export", "f", "--force"}, {"import", "a", "b"}} {
		if err := keyCmd(args, strings.NewReader(""), &bytes.Buffer{}); err == nil || !strings.Contains(err.Error(), "usage") {
			t.Errorf("keyCmd(%v) = %v, want a usage error", args, err)
		}
	}
}

func TestReadPassphraseReadsOneLine(t *testing.T) {
	in := strings.NewReader("first one\r\nsecond\n")
	var out bytes.Buffer
	a, err := readPassphrase("A: ", in, &out)
	if err != nil || string(a) != "first one" {
		t.Fatalf("first = %q, %v", a, err)
	}
	b, err := readPassphrase("B: ", in, &out)
	if err != nil || string(b) != "second" || out.String() != "A: B: " {
		t.Fatalf("second = %q, %v, output %q", b, err, out.String())
	}
}

func TestInitPrintsFingerprint(t *testing.T) {
	isolate(t)
	var out bytes.Buffer
	if err := initCmd([]string{"--relay", "https://relay.example", "--token", "t0k"}, &out); err != nil {
		t.Fatal(err)
	}
	key, err := supporter.LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	want := "Supporter key fingerprint: " + supporter.Fingerprint(key.Public().(ed25519.PublicKey))
	if !strings.Contains(out.String(), want) {
		t.Fatalf("output %q lacks %q", out.String(), want)
	}
	// Again: the same key.
	out.Reset()
	if err := initCmd([]string{"--relay", "https://relay.example", "--token", "t0k"}, &out); err != nil || !strings.Contains(out.String(), want) {
		t.Fatalf("second init: %q, %v", out.String(), err)
	}
}
