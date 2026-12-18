package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/tomtomat0/newhelp/internal/update"
)

func runOK(t *testing.T, args ...string) string {
	t.Helper()
	var out, errb bytes.Buffer
	if code := run(args, &out, &errb); code != 0 {
		t.Fatalf("nhsign %v = %d: %s", args, code, errb.String())
	}
	return out.String()
}

func runFail(t *testing.T, args ...string) string {
	t.Helper()
	var out, errb bytes.Buffer
	if code := run(args, &out, &errb); code == 0 {
		t.Fatalf("nhsign %v succeeded, want failure: %s", args, out.String())
	}
	return errb.String()
}

func TestKeygenRefusesOverwrite(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "keys")
	out := runOK(t, "keygen", "--out", dir)
	keyPath := filepath.Join(dir, "release.key")
	before, err := os.ReadFile(keyPath)
	if err != nil || !strings.HasSuffix(string(before), "\n") {
		t.Fatalf("release.key = %q, %v", before, err)
	}
	pub, err := os.ReadFile(filepath.Join(dir, "release.pub"))
	if err != nil || !strings.Contains(out, strings.TrimSpace(string(pub))) {
		t.Fatalf("keygen output does not show the public key: %q", out)
	}
	if strings.Contains(out, strings.TrimSpace(string(before))) {
		t.Fatal("keygen printed the private key")
	}
	runFail(t, "keygen", "--out", dir)
	after, _ := os.ReadFile(keyPath)
	if !bytes.Equal(before, after) {
		t.Error("release.key was changed")
	}
	runFail(t, "keygen")
}

func TestSignAndVerifyCommands(t *testing.T) {
	dir := t.TempDir()
	keys := filepath.Join(dir, "keys")
	runOK(t, "keygen", "--out", keys)
	pubB, _ := os.ReadFile(filepath.Join(keys, "release.pub"))
	pub := strings.TrimSpace(string(pubB))
	exe := filepath.Join(dir, "helper.exe")
	if err := os.WriteFile(exe, []byte("pretend helper"), 0o644); err != nil {
		t.Fatal(err)
	}
	mf := filepath.Join(dir, "manifest.json")
	runOK(t, "sign", "--key", filepath.Join(keys, "release.key"), "--exe", exe, "--version", "1.4.0", "--out", mf)

	b, _ := os.ReadFile(mf)
	pk, _ := update.ParsePublicKey(pub)
	m, err := update.Verify(b, pk)
	if err != nil || m.Version != "1.4.0" || m.Size != int64(len("pretend helper")) || m.URL != "/v1/update/helper.exe" {
		t.Fatalf("manifest = %+v, %v", m, err)
	}
	runOK(t, "verify", "--pub", pub, "--manifest", mf)
	runOK(t, "verify", "--pub", pub, "--manifest", mf, "--exe", exe)

	// A changed exe of the same size, then one of another size.
	os.WriteFile(exe, []byte("pretend HELPER"), 0o644)
	runFail(t, "verify", "--pub", pub, "--manifest", mf, "--exe", exe)
	os.WriteFile(exe, []byte("longer pretend helper"), 0o644)
	runFail(t, "verify", "--pub", pub, "--manifest", mf, "--exe", exe)

	// Another key, a bad version and a custom URL.
	other := filepath.Join(dir, "other")
	runOK(t, "keygen", "--out", other)
	otherPub, _ := os.ReadFile(filepath.Join(other, "release.pub"))
	runFail(t, "verify", "--pub", strings.TrimSpace(string(otherPub)), "--manifest", mf)
	runFail(t, "sign", "--key", filepath.Join(keys, "release.key"), "--exe", exe, "--version", "1.4", "--out", mf+"2")
	runFail(t, "sign", "--key", filepath.Join(keys, "release.key"), "--exe", exe, "--version", "1.4.0", "--url", "http://x/y", "--out", mf+"2")
	runOK(t, "sign", "--key", filepath.Join(keys, "release.key"), "--exe", exe, "--version", "1.4.1", "--url", "/v1/update/helper-1.4.1.exe", "--out", mf+"3")
	runOK(t, "verify", "--pub", pub, "--manifest", mf+"3", "--exe", exe)
	// A key file with CRLF endings (edited on Windows) still works.
	kb, _ := os.ReadFile(filepath.Join(keys, "release.key"))
	crlf := filepath.Join(dir, "crlf.key")
	os.WriteFile(crlf, []byte(strings.TrimSpace(string(kb))+"\r\n"), 0o600)
	runOK(t, "sign", "--key", crlf, "--exe", exe, "--version", "1.4.2", "--out", mf+"4")
	// A key file's content is never echoed in an error.
	bad := filepath.Join(dir, "bad.key")
	os.WriteFile(bad, []byte("secret-looking-text\n"), 0o600)
	if msg := runFail(t, "sign", "--key", bad, "--exe", exe, "--version", "1.4.0", "--out", mf+"5"); strings.Contains(msg, "secret-looking") {
		t.Errorf("error echoes the key file: %s", msg)
	}
}

// The release workflow's way: the secret key only ever goes through stdout
// and an environment variable.
func TestKeyFromEnv(t *testing.T) {
	dir := t.TempDir()
	pubFile, exe, man := filepath.Join(dir, "release.pub"), filepath.Join(dir, "x.exe"), filepath.Join(dir, "m.json")
	seed := runOK(t, "keygen", "--pub", pubFile)
	if files, _ := os.ReadDir(dir); len(files) != 1 {
		t.Fatalf("keygen wrote %v", files)
	}
	b, err := os.ReadFile(pubFile)
	if err != nil {
		t.Fatal(err)
	}
	pub := strings.TrimSpace(string(b))
	if err := os.WriteFile(exe, []byte("MZ program"), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("TEST_SEED", seed)
	args := []string{"sign", "--key-env", "TEST_SEED", "--product", "supporter", "--exe", exe, "--version", "1.2.3", "--url", "https://example.com/x.exe", "--out", man}
	if out := runOK(t, args...); strings.Contains(out, strings.TrimSpace(seed)) {
		t.Error("sign prints the key")
	}
	runOK(t, "verify", "--pub", pub, "--product", "supporter", "--manifest", man, "--exe", exe)
	runFail(t, "verify", "--pub", pub, "--product", "helper", "--manifest", man)
	t.Setenv("TEST_SEED", "not a secret key")
	if msg := runFail(t, args...); strings.Contains(msg, "not a secret key") {
		t.Errorf("the error shows the value: %s", msg)
	}
	runFail(t, "keygen")
	runFail(t, "keygen", "--pub", pubFile, "--out", dir)
}

func TestUsage(t *testing.T) {
	runFail(t)
	runFail(t, "frobnicate")
}
