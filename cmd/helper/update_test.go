//go:build windows

package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"testing"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
	"github.com/tomtomat0/newhelp/internal/service"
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
	dir := `C:\Program Files\RemoteHelp`
	for exe, want := range map[string]bool{
		`C:\Program Files\RemoteHelp\helper.old.exe`:     true,
		`c:\program files\remotehelp\HELPER.OLD.EXE`:     true,
		`C:\Program Files\RemoteHelp\sub\helper.old.exe`: false,
		`C:\Users\u\Downloads\helper.exe`:                false,
		`C:\Program Files\RemoteHelpX\helper.old.exe`:    false,
		`C:\Program Files\RemoteHelp\..\Evil\helper.exe`: false,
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
