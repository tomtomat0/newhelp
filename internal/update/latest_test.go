package update_test

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/update/updatetest"
	"github.com/tomtomat0/newhelp/internal/version"
)

// ghServer stands in for GitHub: an https server with a manifest whose url
// is absolute.
type ghServer struct {
	srv      *httptest.Server
	manifest []byte // nil: 404
	file     []byte // nil: 404
}

func newGitHub(t *testing.T) *ghServer {
	g := &ghServer{}
	g.srv = httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch b := map[string][]byte{"/latest/m.json": g.manifest, "/v/file.exe": g.file}[r.URL.Path]; {
		case b != nil:
			w.Write(b)
		case r.URL.Path == "/latest/moved.json":
			http.Redirect(w, r, "/latest/m.json", http.StatusFound) // as GitHub does
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(g.srv.Close)
	return g
}

func (g *ghServer) client() update.Client {
	return update.Client{ManifestURL: g.srv.URL + "/latest/moved.json", HTTP: g.srv.Client()}
}

func (g *ghServer) manifestFor(product, v string, body []byte) update.Manifest {
	return update.Manifest{Product: product, Version: v, SHA256: sum(body), Size: int64(len(body)), URL: g.srv.URL + "/v/file.exe"}
}

func TestGitHubClient(t *testing.T) {
	for product, want := range map[string]string{
		update.Product:   "https://github.com/tomtomat0/newhelp/releases/latest/download/helper-manifest.json",
		update.Supporter: "https://github.com/tomtomat0/newhelp/releases/latest/download/supporter-manifest.json",
	} {
		if got := update.GitHub(product).ManifestURL; got != want {
			t.Errorf("%s: %s", product, got)
		}
	}
}

// A manifest for one program never updates the other.
func TestVerifyProduct(t *testing.T) {
	pub, priv := newKey(t)
	m := manifestFor("1.4.0", newBody)
	helper := sign(t, m, priv)
	m.Product = update.Supporter
	supporter := sign(t, m, priv)
	if _, err := update.Verify(supporter, pub); err == nil {
		t.Error("the helper accepts the supporter program")
	}
	if _, err := update.VerifyProduct(helper, pub, update.Supporter); err == nil {
		t.Error("the supporter accepts the helper")
	}
	if _, err := update.VerifyProduct(supporter, pub, update.Supporter); err != nil {
		t.Error(err)
	}
	m.Product = "other"
	if _, err := update.Sign(m, priv); err == nil {
		t.Error("signed an unknown product")
	}
}

func TestReachable(t *testing.T) {
	for status, up := range map[int]bool{200: true, 404: true, 403: false, 407: false, 502: false, 503: false} {
		rec := &updatetest.Recorder{}
		s := newServer(t, rec)
		s.failManifest(status)
		if err := s.client().Reachable(context.Background()); (err == nil) != up {
			t.Errorf("%d: %v", status, err)
		}
	}
	if err := (update.Client{BaseURL: "http://127.0.0.1:1"}).Reachable(context.Background()); err == nil {
		t.Error("nothing there, but reachable")
	}
}

// The updater takes the newest valid version of GitHub and the relay, and
// one of them failing does not matter.
func TestCheckGitHubAndRelay(t *testing.T) {
	gh2, relay3 := []byte("MZ github"), []byte("MZ relay")
	for _, tc := range []struct {
		name          string
		github, relay string // versions; "": no manifest, "bad": wrong key
		want          []byte // nil: no update
		logged, err   bool
	}{
		{name: "only github", github: "2.0.0", want: gh2},
		{name: "only relay", relay: "2.0.0", want: relay3},
		{name: "github newer", github: "3.0.0", relay: "2.0.0", want: gh2},
		{name: "relay newer", github: "2.0.0", relay: "3.0.0", want: relay3},
		{name: "same version", github: "2.0.0", relay: "2.0.0", want: gh2},
		{name: "github not signed by us", github: "bad", relay: "2.0.0", want: relay3, logged: true},
		{name: "older", github: "0.9.0", relay: "1.0.0"},
		{name: "none", err: true},
		{name: "only a bad one", github: "bad", logged: true, err: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := newURig(t, "1.0.0")
			g := newGitHub(t)
			g.file = gh2
			r.u.GitHub = g.client()
			_, other := newKey(t)
			switch tc.github {
			case "":
			case "bad":
				g.manifest = sign(t, g.manifestFor(update.Product, "9.0.0", gh2), other)
			default:
				g.manifest = sign(t, g.manifestFor(update.Product, tc.github, gh2), r.priv)
			}
			if tc.relay != "" {
				r.publish(tc.relay, relay3)
			}
			out, err := r.check()
			if (err != nil) != tc.err {
				t.Fatalf("error %v", err)
			}
			if (out == update.Applied) != (tc.want != nil) {
				t.Fatalf("outcome %v", out)
			}
			if tc.want != nil && !bytes.Equal(content(t, r.path("helper.new.exe")), tc.want) {
				t.Error("the other source's file")
			}
			if logged := len(r.Logfs()) > 0; logged != tc.logged {
				t.Errorf("diagnostic log %q", r.Logfs())
			}
		})
	}
}

// If GitHub's download fails, the relay's file of the same version is
// taken, but never an older version.
func TestDownloadFallback(t *testing.T) {
	for relay, ok := range map[string]bool{"3.0.0": true, "2.0.0": false} {
		r := newURig(t, "1.0.0")
		g := newGitHub(t) // the file is missing
		g.manifest = sign(t, g.manifestFor(update.Product, "3.0.0", newBody), r.priv)
		r.u.GitHub = g.client()
		r.publish(relay, newBody)
		out, err := r.check()
		if (err == nil) != ok || (out == update.Applied) != ok {
			t.Errorf("relay has %s: %v, %v", relay, out, err)
		}
		if _, err := os.Stat(r.path("helper.new.exe")); (err == nil) != ok {
			t.Errorf("relay has %s: helper.new.exe: %v", relay, err)
		}
	}
}

func TestSelf(t *testing.T) {
	type rig struct {
		update.Self
		g    *ghServer
		logs []string
	}
	setup := func(t *testing.T, v string) *rig {
		pub, priv := newKey(t)
		g := newGitHub(t)
		g.file = newBody
		g.manifest = sign(t, g.manifestFor(update.Supporter, v, newBody), priv)
		exe := filepath.Join(t.TempDir(), "supporter.exe")
		writeFile(t, exe, oldBody)
		cur, _ := version.Parse("1.0.0")
		r := &rig{g: g}
		r.Self = update.Self{Clients: []update.Client{g.client()}, Pub: pub, Product: update.Supporter, Current: cur, Exe: exe,
			Try:  func(ctx context.Context, p string) error { return nil },
			Logf: func(f string, a ...any) { r.logs = append(r.logs, fmt.Sprintf(f, a...)) }}
		return r
	}
	// files fails unless the folder has exactly these files.
	files := func(t *testing.T, r *rig, want ...string) {
		t.Helper()
		var got []string
		es, _ := os.ReadDir(filepath.Dir(r.Exe))
		for _, e := range es {
			got = append(got, e.Name())
		}
		if strings.Join(got, " ") != strings.Join(want, " ") {
			t.Errorf("files %q, want %q", got, want)
		}
	}
	run := func(r *rig) (string, error) { return r.Run(context.Background()) }

	t.Run("newer", func(t *testing.T) {
		r := setup(t, "1.1.0")
		writeFile(t, strings.Replace(r.Exe, ".exe", ".new.exe", 1), []byte("half a down"))
		r.Try = func(ctx context.Context, p string) error {
			if !bytes.Equal(content(t, p), newBody) || !bytes.Equal(content(t, r.Exe), oldBody) {
				t.Error("tried the wrong file, or too late")
			}
			return nil
		}
		if v, err := run(r); v != "1.1.0" || err != nil {
			t.Fatalf("%q, %v", v, err)
		}
		if !bytes.Equal(content(t, r.Exe), newBody) {
			t.Error("not replaced")
		}
		files(t, r, "supporter.exe", "supporter.old.exe")
		// The same (old) process, or another one, checks again: done already.
		if v, err := run(r); v != "" || err != nil {
			t.Fatalf("again: %q, %v", v, err)
		}
		files(t, r, "supporter.exe") // the old one goes when it is not running
	})
	t.Run("not newer", func(t *testing.T) {
		r := setup(t, "1.0.0")
		if v, err := run(r); v != "" || err != nil {
			t.Fatalf("%q, %v", v, err)
		}
		files(t, r, "supporter.exe")
	})
	t.Run("not needed any more", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.Ready = func(_ context.Context, m update.Manifest) error {
			if m.Version != "1.1.0" {
				t.Errorf("asked about %s", m.Version)
			}
			return update.ErrNotNeeded
		}
		if v, err := run(r); v != "" || err != nil {
			t.Fatalf("%q, %v", v, err)
		}
		files(t, r, "supporter.exe")
		if !bytes.Equal(content(t, r.Exe), oldBody) {
			t.Error("replaced")
		}
	})
	t.Run("cancelled while asked", func(t *testing.T) {
		r := setup(t, "1.1.0")
		ctx, cancel := context.WithCancel(context.Background())
		r.Ready = func(context.Context, update.Manifest) error { cancel(); return nil }
		if v, err := r.Run(ctx); v != "" || err == nil {
			t.Fatalf("%q, %v", v, err)
		}
		files(t, r, "supporter.exe")
	})
	t.Run("several at once", func(t *testing.T) {
		r := setup(t, "1.1.0")
		var wg sync.WaitGroup
		for range 8 {
			wg.Add(1)
			go func() { defer wg.Done(); run(r) }() // losers may fail
		}
		wg.Wait()
		if !bytes.Equal(content(t, r.Exe), newBody) {
			t.Error("not replaced, or damaged")
		}
	})
	t.Run("does not start", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.Try = func(context.Context, string) error { return errors.New("boom") }
		if v, err := run(r); v != "" || err == nil {
			t.Fatalf("%q, %v", v, err)
		}
		files(t, r, "supporter.exe")
		if !bytes.Equal(content(t, r.Exe), oldBody) {
			t.Error("replaced")
		}
	})
	t.Run("not a program", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.Try = nil // really run it: newBody is no program
		if _, err := run(r); err == nil {
			t.Fatal("installed")
		}
		files(t, r, "supporter.exe")
	})
	t.Run("changed file", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.g.file = bytes.Repeat([]byte("x"), len(newBody))
		if _, err := run(r); err == nil {
			t.Fatal("installed")
		}
		files(t, r, "supporter.exe")
	})
	t.Run("other key", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.Pub, _ = newKey(t)
		if _, err := run(r); !errors.Is(err, update.ErrBadSignature) {
			t.Fatal(err)
		}
		files(t, r, "supporter.exe")
	})
	t.Run("no key", func(t *testing.T) {
		r := setup(t, "1.1.0")
		r.Pub = nil
		if v, err := run(r); v != "" || err != nil {
			t.Fatalf("%q, %v", v, err)
		}
	})
}
