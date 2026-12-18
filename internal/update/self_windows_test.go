package update_test

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

// TestMain also makes this test program act as a program that updates
// itself (TestSelfRunning).
func TestMain(m *testing.M) {
	if len(os.Args) == 2 && os.Args[1] == update.VersionArg {
		os.Exit(0)
	}
	if len(os.Args) == 2 && os.Args[1] == "wait" {
		io.Copy(io.Discard, os.Stdin) // until the test closes it
		os.Exit(0)
	}
	os.Exit(m.Run())
}

// TestSelfRunning replaces a program that is running, with the real check
// that the new one starts.
func TestSelfRunning(t *testing.T) {
	if os.Getenv("NEWHELP_SELF_CHILD") != "" {
		exe, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		body, err := os.ReadFile(exe)
		if err != nil {
			t.Fatal(err)
		}
		pub, priv := newKey(t)
		g := newGitHub(t)
		g.file = append(body, "the new one"...) // Windows ignores bytes after a program's end
		g.manifest = sign(t, g.manifestFor(update.Supporter, "1.1.0", g.file), priv)
		cur, _ := version.Parse("1.0.0")
		v, err := update.Self{Clients: []update.Client{g.client()}, Pub: pub, Product: update.Supporter, Current: cur, Exe: exe}.Run(context.Background())
		fmt.Printf("updated to %q, %v\n", v, err)
		return
	}
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	body, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	exe := filepath.Join(t.TempDir(), "supporter.exe")
	writeFile(t, exe, body)
	cmd := exec.Command(exe, "-test.run=^TestSelfRunning$", "-test.v")
	cmd.Env = append(os.Environ(), "NEWHELP_SELF_CHILD=1")
	out, err := cmd.CombinedOutput()
	if err != nil || !strings.Contains(string(out), `updated to "1.1.0", <nil>`) {
		t.Fatalf("%v\n%s", err, out)
	}
	if !bytes.HasSuffix(content(t, exe), []byte("the new one")) {
		t.Error("the program was not replaced")
	}
	if !bytes.Equal(content(t, filepath.Join(filepath.Dir(exe), "supporter.old.exe")), body) {
		t.Error("the old program was not kept")
	}
	if err := exec.Command(exe, update.VersionArg).Run(); err != nil {
		t.Errorf("the new program does not start: %v", err)
	}
	// Again, while the previous program still runs.
	writeFile(t, exe, body)
	old := exec.Command(filepath.Join(filepath.Dir(exe), "supporter.old.exe"), "wait")
	in, err := old.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := old.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { in.Close(); old.Wait() }()
	cmd = exec.Command(exe, "-test.run=^TestSelfRunning$", "-test.v")
	cmd.Env = append(os.Environ(), "NEWHELP_SELF_CHILD=1")
	out, err = cmd.CombinedOutput()
	if err != nil || !strings.Contains(string(out), `updated to "1.1.0", <nil>`) {
		t.Fatalf("with the old one running: %v\n%s", err, out)
	}
}
