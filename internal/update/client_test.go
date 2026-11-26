package update

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/tomtomat0/newhelp/internal/version"
)

func manifestFor(body []byte) Manifest {
	h := sha256.Sum256(body)
	return Manifest{Product: Product, Version: "1.4.0", SHA256: hex.EncodeToString(h[:]), Size: int64(len(body)), URL: "/v1/update/helper.exe"}
}

func serve(t *testing.T, h http.HandlerFunc) Client {
	t.Helper()
	s := httptest.NewServer(h)
	t.Cleanup(s.Close)
	return Client{BaseURL: s.URL, HTTP: s.Client()}
}

func gone(t *testing.T, path string) {
	t.Helper()
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("%s still there: %v", path, err)
	}
}

func TestManifestOK(t *testing.T) {
	c := serve(t, func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/update/manifest" {
			http.NotFound(w, r)
			return
		}
		w.Write([]byte("hello"))
	})
	b, err := c.Manifest(context.Background())
	if err != nil || string(b) != "hello" {
		t.Fatalf("got %q, %v", b, err)
	}
}

func TestManifestStatus(t *testing.T) {
	c := serve(t, func(w http.ResponseWriter, r *http.Request) { http.NotFound(w, r) })
	if _, err := c.Manifest(context.Background()); err == nil {
		t.Fatal("404 accepted")
	}
}

func TestManifestTooLarge(t *testing.T) {
	c := serve(t, func(w http.ResponseWriter, r *http.Request) {
		w.Write(bytes.Repeat([]byte("x"), MaxManifest+1))
	})
	if _, err := c.Manifest(context.Background()); err == nil {
		t.Fatal("oversized manifest accepted")
	}
	c = serve(t, func(w http.ResponseWriter, r *http.Request) {
		w.Write(bytes.Repeat([]byte("x"), MaxManifest))
	})
	if _, err := c.Manifest(context.Background()); err != nil {
		t.Fatalf("exactly MaxManifest refused: %v", err)
	}
}

func TestDownloadOK(t *testing.T) {
	body := []byte("MZ" + strings.Repeat("z", 5000))
	c := serve(t, func(w http.ResponseWriter, r *http.Request) { w.Write(body) })
	dst := filepath.Join(t.TempDir(), "helper.new.exe")
	if err := c.Download(context.Background(), manifestFor(body), dst); err != nil {
		t.Fatal(err)
	}
	got, _ := os.ReadFile(dst)
	if !bytes.Equal(got, body) {
		t.Fatal("content differs")
	}
}

func TestDownloadChecksHash(t *testing.T) {
	m := manifestFor([]byte("the real file"))
	c := serve(t, func(w http.ResponseWriter, r *http.Request) { w.Write([]byte("the fake file")) }) // same size
	dst := filepath.Join(t.TempDir(), "helper.new.exe")
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("wrong content accepted")
	}
	gone(t, dst)
}

func TestDownloadTooLarge(t *testing.T) {
	m := manifestFor([]byte("0123456789"))
	c := serve(t, func(w http.ResponseWriter, r *http.Request) {
		chunk := bytes.Repeat([]byte("a"), 1<<16)
		for i := 0; i < 100; i++ {
			if _, err := w.Write(chunk); err != nil {
				return
			}
		}
	})
	dst := filepath.Join(t.TempDir(), "helper.new.exe")
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("too much data accepted")
	}
	gone(t, dst)
}

func TestDownloadShort(t *testing.T) {
	body := bytes.Repeat([]byte("s"), 4096)
	m := manifestFor(body)
	// A server that promises the whole file and closes early.
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			buf := make([]byte, 4096)
			conn.Read(buf)
			conn.Write([]byte("HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n" + strings.Repeat("s", 100)))
			conn.Close()
		}
	}()
	c := Client{BaseURL: "http://" + ln.Addr().String()}
	dst := filepath.Join(t.TempDir(), "helper.new.exe")
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("short download accepted")
	}
	gone(t, dst)
	// A clean end after fewer bytes.
	c = serve(t, func(w http.ResponseWriter, r *http.Request) { w.Write(body[:100]) })
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("short body accepted")
	}
	gone(t, dst)
}

func TestDownloadAbsoluteHTTPRefused(t *testing.T) {
	var hits atomic.Int32
	c := serve(t, func(w http.ResponseWriter, r *http.Request) { hits.Add(1) })
	m := manifestFor([]byte("x"))
	m.URL = "http://example.invalid/helper.exe"
	dst := filepath.Join(t.TempDir(), "helper.new.exe")
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("absolute http url accepted")
	}
	gone(t, dst)
	if hits.Load() != 0 {
		t.Fatal("a request was made")
	}
}

func TestDownloadAbsoluteHTTPS(t *testing.T) {
	body := []byte("from a cdn")
	s := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.Write(body) }))
	defer s.Close()
	m := manifestFor(body)
	m.URL = s.URL + "/helper.exe"
	c := Client{BaseURL: "http://unused.invalid", HTTP: s.Client()}
	if err := c.Download(context.Background(), m, filepath.Join(t.TempDir(), "helper.new.exe")); err != nil {
		t.Fatal(err)
	}
}

func TestDownloadRefusesRedirectToHTTP(t *testing.T) {
	body := []byte("redirected")
	plain := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.Write(body) }))
	defer plain.Close()
	s := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, plain.URL, http.StatusFound)
	}))
	defer s.Close()
	m := manifestFor(body)
	m.URL = s.URL + "/helper.exe"
	c := Client{HTTP: s.Client()}
	dst := filepath.Join(t.TempDir(), "x")
	if err := c.Download(context.Background(), m, dst); err == nil {
		t.Fatal("https to http redirect followed")
	}
	gone(t, dst)
}

func TestDownloadStatusAndExisting(t *testing.T) {
	body := []byte("abc")
	c := serve(t, func(w http.ResponseWriter, r *http.Request) { http.NotFound(w, r) })
	dst := filepath.Join(t.TempDir(), "x")
	if err := c.Download(context.Background(), manifestFor(body), dst); err == nil {
		t.Fatal("404 accepted")
	}
	gone(t, dst)
	// An existing dst is never opened or overwritten, nor removed.
	c = serve(t, func(w http.ResponseWriter, r *http.Request) { w.Write(body) })
	os.WriteFile(dst, []byte("old"), 0o600)
	if err := c.Download(context.Background(), manifestFor(body), dst); err == nil {
		t.Fatal("existing dst overwritten")
	}
	if b, _ := os.ReadFile(dst); string(b) != "old" {
		t.Fatalf("existing dst changed or removed: %q", b)
	}
}

func TestDecide(t *testing.T) {
	cur := version.V{Major: 1, Minor: 2, Patch: 0}
	for _, tc := range []struct {
		name, ver, skip string
		want            bool
	}{
		{"older", "1.1.9", "", false},
		{"equal", "1.2.0", "", false},
		{"newer", "1.2.1", "", true},
		{"newer, older skip", "1.3.0", "1.2.5", true},
		{"skipped", "1.3.0", "1.3.0", false},
		{"skipped, other spelling", "1.3.0", "1.03.0", false},
		{"newer than skipped", "1.4.0", "1.3.0", true},
		{"newer than current, older than skip", "1.3.0", "1.4.0", false},
		{"invalid skip is no skip", "1.3.0", "junk", true},
		{"bad manifest version", "x", "", false},
	} {
		if got := Decide(Manifest{Version: tc.ver}, cur, tc.skip); got != tc.want {
			t.Errorf("%s: Decide(%s, skip %q) = %v, want %v", tc.name, tc.ver, tc.skip, got, tc.want)
		}
	}
}
