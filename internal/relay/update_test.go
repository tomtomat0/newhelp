package relay

import (
	"io"
	"net/http"
	"os"
	"path/filepath"
	"testing"
)

func getURL(t *testing.T, url string) (*http.Response, []byte) {
	t.Helper()
	resp, err := http.Get(url)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(resp.Body)
	return resp, b
}

func TestUpdateFilesServed(t *testing.T) {
	dir := t.TempDir()
	os.WriteFile(filepath.Join(dir, "manifest.json"), []byte(`{"a":1}`), 0o600)
	os.WriteFile(filepath.Join(dir, "helper.exe"), []byte("MZ-one"), 0o600)
	tr := newTestRelay(t, Options{UpdatesDir: dir})
	base := HTTPURL(tr.url)

	resp, b := getURL(t, base+"/v1/update/manifest")
	if resp.StatusCode != 200 || string(b) != `{"a":1}` {
		t.Fatalf("manifest: %d %q", resp.StatusCode, b)
	}
	if ct := resp.Header.Get("Content-Type"); ct != "application/json" {
		t.Errorf("manifest Content-Type = %q", ct)
	}
	if cc := resp.Header.Get("Cache-Control"); cc != "no-cache" {
		t.Errorf("manifest Cache-Control = %q", cc)
	}
	resp, b = getURL(t, base+"/v1/update/helper.exe")
	if resp.StatusCode != 200 || string(b) != "MZ-one" {
		t.Fatalf("helper: %d %q", resp.StatusCode, b)
	}
	if ct := resp.Header.Get("Content-Type"); ct != "application/octet-stream" {
		t.Errorf("helper Content-Type = %q", ct)
	}

	// Files are opened per request: replacing them needs no restart.
	os.WriteFile(filepath.Join(dir, "helper.exe"), []byte("MZ-two!"), 0o600)
	if _, b = getURL(t, base+"/v1/update/helper.exe"); string(b) != "MZ-two!" {
		t.Errorf("after replace: %q", b)
	}
}

func TestUpdateMissing404(t *testing.T) {
	dir := t.TempDir()
	os.Mkdir(filepath.Join(dir, "helper.exe"), 0o700) // a folder is not a file
	tr := newTestRelay(t, Options{UpdatesDir: dir})
	for _, p := range []string{"/v1/update/manifest", "/v1/update/helper.exe"} {
		if resp, _ := getURL(t, HTTPURL(tr.url)+p); resp.StatusCode != 404 {
			t.Errorf("%s: status %d, want 404", p, resp.StatusCode)
		}
	}
}

func TestUpdateOtherNames404(t *testing.T) {
	dir := t.TempDir()
	os.WriteFile(filepath.Join(dir, "accounts.json"), []byte("secret"), 0o600)
	os.WriteFile(filepath.Join(dir, "manifest.json"), []byte("{}"), 0o600)
	tr := newTestRelay(t, Options{UpdatesDir: dir})
	for _, p := range []string{
		"/v1/update/accounts.json", "/v1/update/..%2fdevices.json", "/v1/update/",
		"/v1/update", "/v1/update/manifest.json", "/v1/update/manifest/", "/v1/update/helper.exe/x",
	} {
		if resp, b := getURL(t, HTTPURL(tr.url)+p); resp.StatusCode == 200 {
			t.Errorf("%s served: %q", p, b)
		}
	}
}

func TestUpdatesDirUnset404(t *testing.T) {
	tr := newTestRelay(t, Options{})
	for _, p := range []string{"/v1/update/manifest", "/v1/update/helper.exe"} {
		if resp, _ := getURL(t, HTTPURL(tr.url)+p); resp.StatusCode != 404 {
			t.Errorf("%s: status %d, want 404", p, resp.StatusCode)
		}
	}
}

func TestHTTPURL(t *testing.T) {
	for in, want := range map[string]string{
		"ws://h:1": "http://h:1", "wss://h/": "https://h", "http://h": "http://h", "https://h": "https://h",
	} {
		if got := HTTPURL(in); got != want {
			t.Errorf("HTTPURL(%q) = %q, want %q", in, got, want)
		}
	}
}
