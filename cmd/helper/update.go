//go:build windows

package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/svc/eventlog"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

// releaseKey is the owner's public release key (base64), set at build time:
//
//	go build -ldflags "-X main.releaseKey=<base64>" ./cmd/helper
//
// An installed helper installs only updates whose manifest it signed.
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
		GitHub:            update.GitHub(update.Product),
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

// closeUpdateTimeout is the longest an installed helper stays around, with
// no window, to update itself after its window was closed.
const closeUpdateTimeout = 5 * time.Minute

// uninstallPoll is how often updateOnClose looks for an uninstall.
const uninstallPoll = 500 * time.Millisecond

// readyToSwap is updateOnClose's last check before m takes the installed
// program's place: no session runs on this PC (it takes the session lock,
// and keeps it if it returns nil), there is still no service, and what is
// installed now is older than m.
func readyToSwap(sys install.System, lock device.Lock, m update.Manifest) error {
	release, ok, err := lock.TryLock()
	if err != nil {
		return err
	}
	if !ok {
		return update.ErrNotNeeded // the next close tries again
	}
	if err := stillWanted(sys, m); err != nil {
		release()
		return err
	}
	return nil
}

func stillWanted(sys install.System, m update.Manifest) error {
	st, err := sys.Service()
	if err != nil {
		return err
	}
	s, err := sys.InstalledVersion()
	if err != nil {
		return err
	}
	installed, err := version.Parse(s) // "": uninstalled
	if st != install.ServiceMissing || err != nil || !update.Decide(m, installed, "") {
		return update.ErrNotNeeded
	}
	return nil
}

// updateOnClose updates an installed helper that has no service, after its
// window was closed: it is the only time such a PC runs NewHelp with
// administrator rights. It does nothing for a one-time helper (not in the
// program folder), a build with no release key, and a PC with the service,
// which updates with its watchdog. It stops if NewHelp is uninstalled
// meanwhile. log is the client's activity log.
func updateOnClose(lang string, log func(string)) {
	if releaseKey == "" || !helper.IsElevated() {
		return
	}
	sys := install.Windows()
	exe, err := os.Executable()
	if err != nil || !strings.EqualFold(filepath.Clean(exe), filepath.Clean(install.ExePath(sys))) {
		return
	}
	if st, err := sys.Service(); err != nil || st != install.ServiceMissing {
		return
	}
	pub, err := update.ParsePublicKey(releaseKey)
	if err != nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), closeUpdateTimeout)
	defer cancel()
	// An uninstall can't remove the program folder while this runs.
	go func() {
		for ctx.Err() == nil {
			if v, err := sys.InstalledVersion(); err == nil && v == "" {
				cancel()
			}
			time.Sleep(uninstallPoll)
		}
	}()
	// Held until this process ends: no session, and so no new permanent
	// access, starts between the last check and the swap.
	lock := device.NewFileLock(device.DataDir(), "")
	// Problems are not shown: the next time the helper runs, it tries again.
	v, err := update.Self{
		Ready:   func(_ context.Context, m update.Manifest) error { return readyToSwap(sys, lock, m) },
		Clients: []update.Client{update.GitHub(update.Product)},
		Pub:     pub, Product: update.Product, Current: version.Current(), Exe: exe,
	}.Run(ctx)
	if err != nil || v == "" {
		return
	}
	install.SetDisplayVersion(sys, v)
	if log != nil {
		log(fmt.Sprintf(i18n.T(lang, "act_updated"), v))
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
