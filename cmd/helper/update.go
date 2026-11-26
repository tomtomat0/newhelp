//go:build windows

package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/svc/eventlog"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

// releaseKey is the owner's public release key (base64), set at build time:
//
//	go build -ldflags "-X main.releaseKey=<base64>" ./cmd/helper
//
// The installed service installs only updates whose manifest it signed.
// Empty (developer builds): no updates are looked for.
var releaseKey string

// relayHTTP is the relay's http(s) URL from device.json, "" if it can't be
// read (then every request fails, harmlessly).
func relayHTTP(store device.Store) string {
	st, err := store.Load()
	if err != nil || st.RelayURL == "" {
		return ""
	}
	return relay.HTTPURL(st.RelayURL)
}

// newUpdater is the service's updater, nil without a usable release key.
// log is the client's activity log (in lang), logf the diagnostic log.
func newUpdater(key string, store *device.FileStore, sys install.System, lock device.Lock, lang string,
	log func(string), logf func(string, ...any)) *update.Updater {
	if key == "" {
		return nil
	}
	pub, err := update.ParsePublicKey(key)
	if err != nil {
		logf("the built-in release key is not valid, so there are no updates: %v", err)
		return nil
	}
	return &update.Updater{
		Client:            update.Client{BaseURL: relayHTTP(store)},
		Pub:               pub,
		Current:           version.Current(),
		ProgramDir:        sys.ProgramDir(),
		Files:             update.System{Sys: sys, ReplaceFile: update.ReplaceFile},
		State:             store,
		Lock:              lock,
		StartWatchdog:     update.StartWatchdog,
		SetDisplayVersion: func(v string) error { return install.SetDisplayVersion(sys, v) },
		Log:               log,
		Logf:              logf,
		Lang:              lang,
	}
}

// runUpdateWatch is the hidden `update-watch` role: the watchdog of an
// update (update.Watchdog), started by the service from helper.old.exe. It
// runs only as LocalSystem from the program folder (exit code 2 otherwise);
// what it does goes to the Application event log.
func runUpdateWatch() int {
	sys := install.Windows()
	exe, err := os.Executable()
	if err != nil || !isLocalSystem() || !inFolder(exe, sys.ProgramDir()) {
		return 2
	}
	logf := func(string, ...any) {}
	if el, err := eventlog.Open(install.ServiceName); err == nil {
		defer el.Close()
		logf = func(format string, args ...any) { el.Warning(diagEventID, fmt.Sprintf(format, args...)) }
	}
	store := device.NewFileStore()
	files := update.System{Sys: sys, ReplaceFile: update.ReplaceFile}
	w := &update.Watchdog{
		Client:     update.Client{BaseURL: relayHTTP(store)},
		Files:      files,
		SCM:        files,
		State:      store,
		ProgramDir: sys.ProgramDir(),
		Logf:       logf,
	}
	if err := w.Run(context.Background()); err != nil {
		if !errors.Is(err, update.ErrNoSwap) {
			logf("update watchdog: %v", err)
		}
		return 1
	}
	return 0
}

// isLocalSystem reports whether this process runs as LocalSystem.
func isLocalSystem() bool {
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	return err == nil && u.User.Sid.IsWellKnown(windows.WinLocalSystemSid)
}

// inFolder reports whether the file exe is directly in dir (ignoring case,
// as Windows does).
func inFolder(exe, dir string) bool {
	return dir != "" && strings.EqualFold(filepath.Dir(filepath.Clean(exe)), filepath.Clean(dir))
}
