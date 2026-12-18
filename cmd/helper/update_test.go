//go:build windows

package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

func TestNewUpdater(t *testing.T) {
	sys := installtest.New()
	store := &device.FileStore{Dir: t.TempDir()}
	lock := device.NewFileLock(t.TempDir(), "")
	var diag []string
	logf := func(f string, a ...any) { diag = append(diag, f) }

	if u := newUpdater("", store, sys, lock, "en", nil, logf); u != nil {
		t.Fatal("updater without a release key")
	}
	if u := newUpdater("not base64!", store, sys, lock, "en", nil, logf); u != nil || len(diag) != 1 {
		t.Fatalf("bad key: updater %v, diagnostic log %q", u, diag)
	}
	pub, _, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	u := newUpdater(base64.StdEncoding.EncodeToString(pub), store, sys, lock, "de", nil, logf)
	if u == nil {
		t.Fatal("no updater with a key")
	}
	if !pub.Equal(u.Pub) || u.Current != version.Current() || u.ProgramDir != sys.Dir || u.Lang != "de" {
		t.Errorf("updater %+v", u)
	}
	if u.Files == nil || u.State == nil || u.Lock != lock || u.StartWatchdog == nil || u.SetDisplayVersion == nil {
		t.Errorf("missing parts: %+v", u)
	}
	if u.Client.BaseURL != "" {
		t.Errorf("base URL %q without device.json", u.Client.BaseURL)
	}
}

func TestReadyToSwap(t *testing.T) {
	m := update.Manifest{Version: "1.1.0"}
	entry := func(v string) func(*installtest.System) {
		return func(s *installtest.System) { s.SetUninstallEntry(install.UninstallEntry{DisplayVersion: v}) }
	}
	for _, tc := range []struct {
		name  string
		setup func(*installtest.System)
		ok    bool
	}{
		{"older one installed", entry("1.0.0"), true},
		{"same one installed meanwhile", entry("1.1.0"), false},
		{"newer one installed meanwhile", entry("1.2.0"), false},
		{"uninstalled meanwhile", func(*installtest.System) {}, false},
		{"permanent access set up meanwhile", func(s *installtest.System) { entry("1.0.0")(s); s.SetState(install.ServiceRunning) }, false},
	} {
		sys := installtest.New()
		tc.setup(sys)
		lock := &fakeLock{ok: true}
		err := readyToSwap(sys, lock, m)
		if (err == nil) != tc.ok || (!tc.ok && !errors.Is(err, update.ErrNotNeeded)) {
			t.Errorf("%s: %v", tc.name, err)
		}
		if kept := lock.released == 0; kept != tc.ok {
			t.Errorf("%s: lock kept %v", tc.name, kept)
		}
	}
	sys := installtest.New()
	entry("1.0.0")(sys)
	if err := readyToSwap(sys, &fakeLock{}, m); !errors.Is(err, update.ErrNotNeeded) {
		t.Errorf("during a session: %v", err)
	}
}

func TestServiceDepsNoKeyNoUpdater(t *testing.T) {
	if releaseKey != "" {
		t.Skip("built with a release key")
	}
	d := serviceDeps(device.NewFileStore(), service.NewPipeTable(nil), func(string) {}, func(string, ...any) {})
	if d.Updater != nil || d.OnRelayReady != nil {
		t.Fatal("updater without a release key")
	}
}

func TestRelayHTTP(t *testing.T) {
	store := &memStore{st: device.State{RelayURL: "wss://relay.example/"}}
	if got := relayHTTP(store); got != "https://relay.example" {
		t.Errorf("relayHTTP = %q", got)
	}
	if got := relayHTTP(&memStore{err: device.ErrNoState}); got != "" {
		t.Errorf("relayHTTP without state = %q", got)
	}
}

type memStore struct {
	st  device.State
	err error
}

func (m *memStore) Load() (device.State, error) { return m.st, m.err }
func (m *memStore) Save(device.State) error     { return nil }
func (m *memStore) Delete() error               { return nil }

func TestInFolder(t *testing.T) {
	dir := `C:\Program Files\NewHelp`
	for exe, want := range map[string]bool{
		`C:\Program Files\NewHelp\helper.old.exe`:     true,
		`c:\program files\newhelp\HELPER.OLD.EXE`:     true,
		`C:\Program Files\NewHelp\sub\helper.old.exe`: false,
		`C:\Users\u\Downloads\helper.exe`:             false,
		`C:\Program Files\NewHelpX\helper.old.exe`:    false,
		`C:\Program Files\NewHelp\..\Evil\helper.exe`: false,
	} {
		if got := inFolder(exe, dir); got != want {
			t.Errorf("inFolder(%s) = %v", exe, got)
		}
	}
	if inFolder(`C:\x\helper.exe`, "") {
		t.Error("empty folder matched")
	}
}

func TestUpdateWatchRefusedForUser(t *testing.T) {
	if isLocalSystem() {
		t.Skip("running as LocalSystem")
	}
	if code := runUpdateWatch(); code != 2 {
		t.Fatalf("exit code %d, want 2", code)
	}
}
