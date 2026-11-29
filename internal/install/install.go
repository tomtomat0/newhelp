package install

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	ver "github.com/tomtomat0/newhelp/internal/version"
)

const (
	exeName      = "helper.exe"
	shortcutName = "RemoteHelp.lnk"
	productName  = "RemoteHelp"

	// stopTimeout is how long a stop of the service may take.
	stopTimeout = 30 * time.Second
	// forgetTimeout is how long the relay is given to forget a device.
	forgetTimeout = 10 * time.Second
	// finishWait is how long FinishUninstall waits for the uninstaller.
	finishWait = 30 * time.Second
)

// Files in the data folder that Uninstall removes besides device.json. The
// activity log stays: it is the helpee's record of what was done.
var dataFiles = []string{"summaries.json", "session.lock", "update.json"}

// TurnOffArgs are the arguments of the turn-off Start menu entry.
const TurnOffArgs = "agent --turn-off"

// ExePath is where the program is installed: ProgramDir()\helper.exe.
func ExePath(sys System) string { return filepath.Join(sys.ProgramDir(), exeName) }

// TurnOffShortcut is the Start menu entry that turns permanent access off,
// named in lang (English for anything but "de").
func TurnOffShortcut(sys System, lang string) string {
	return filepath.Join(sys.StartMenuDir(), i18n.T(lang, "turn_off_shortcut")+".lnk")
}

// turnOffShortcuts are the turn-off entries in both languages.
func turnOffShortcuts(sys System) []string {
	return []string{TurnOffShortcut(sys, "de"), TurnOffShortcut(sys, "en")}
}

// Step is one finished step of Install or Uninstall, as reported to progress.
type Step int

// The steps of Install, in order.
const (
	StepCopy     Step = 0
	StepShortcut Step = 1
	StepEntry    Step = 2
)

// The steps of Uninstall, in order.
const (
	UStepService   Step = 0
	UStepAccess    Step = 1
	UStepShortcuts Step = 2
	UStepEntry     Step = 3
)

// Install puts self in Program Files (unless the same file is there; a
// running service is stopped for the copy and started again after), makes
// the Start menu entry RemoteHelp.lnk and the Apps & features entry. It
// needs administrator rights. lang is the helpee's language; nothing
// Install makes depends on it yet. relay, if not "", is the relay the
// installing helper uses although it is not built in (its command line
// named it): the Start menu entry passes it on with --relay, so the
// installed one-time helper reaches the same relay (ShortcutRelay).
//
// A newer installed program (an automatic update brought it, as the Apps &
// features version says) is never replaced by an older self: it stays, and
// so does its version in the entry.
//
// progress (nil is allowed) is called after each step has completed (StepCopy,
// StepShortcut, StepEntry), also when a step had nothing to do. A failed step
// is not reported and ends Install.
func Install(sys System, self, version, lang, relay string, progress func(Step)) error {
	report := func(s Step) {
		if progress != nil {
			progress(s)
		}
	}
	exe := ExePath(sys)
	args, err := shortcutArgs(relay)
	if err != nil {
		return err
	}
	same, err := sys.SameFile(self, exe)
	if err != nil {
		return fmt.Errorf("install: compare %s: %w", exe, err)
	}
	if !same {
		installed, err := sys.InstalledVersion()
		if err != nil {
			return fmt.Errorf("install: installed version: %w", err)
		}
		if newer(installed, version) && exists(sys, exe) {
			version = installed // keep the newer program
		} else if err := replaceProgram(sys, self, exe); err != nil {
			return err
		}
	}
	report(StepCopy)
	e, err := entry(sys, version)
	if err != nil {
		return err
	}
	if err := sys.CreateShortcut(filepath.Join(sys.StartMenuDir(), shortcutName), exe, args, productName); err != nil {
		return fmt.Errorf("install: Start menu entry: %w", err)
	}
	report(StepShortcut)
	if err := sys.SetUninstallEntry(e); err != nil {
		return fmt.Errorf("install: Apps & features entry: %w", err)
	}
	report(StepEntry)
	return nil
}

// newer reports whether installed is a newer version than v; a version that
// does not parse is not newer (and nothing is newer than one that doesn't).
func newer(installed, v string) bool {
	a, err := ver.Parse(installed)
	if err != nil {
		return false
	}
	b, err := ver.Parse(v)
	return err == nil && b.Less(a)
}

// SetDisplayVersion writes the Apps & features entry for the installed
// program with version (after an automatic update, too).
func SetDisplayVersion(sys System, version string) error {
	e, err := entry(sys, version)
	if err != nil {
		return err
	}
	if err := sys.SetUninstallEntry(e); err != nil {
		return fmt.Errorf("install: Apps & features entry: %w", err)
	}
	return nil
}

// entry is the Apps & features entry of the installed program.
func entry(sys System, version string) (UninstallEntry, error) {
	exe := ExePath(sys)
	size, err := sys.FileSize(exe)
	if err != nil {
		return UninstallEntry{}, fmt.Errorf("install: %w", err)
	}
	return UninstallEntry{
		DisplayName:     productName,
		DisplayVersion:  version,
		Publisher:       productName,
		InstallLocation: sys.ProgramDir(),
		DisplayIcon:     exe,
		UninstallString: `"` + exe + `" uninstall`,
		EstimatedSizeKB: uint32(size / 1024),
	}, nil
}

// replaceProgram copies self over exe, stopping a running service for it
// and starting it again after (also when the copy failed: the old program
// is still there).
func replaceProgram(sys System, self, exe string) error {
	state, err := sys.Service()
	if err != nil {
		return fmt.Errorf("install: service: %w", err)
	}
	running := state == ServiceRunning
	if running {
		if err := sys.StopService(stopTimeout); err != nil {
			return fmt.Errorf("install: stop the service: %w", err)
		}
	}
	copyErr := sys.CopyFile(self, exe)
	if copyErr != nil {
		copyErr = fmt.Errorf("install: copy to %s: %w", exe, copyErr)
	}
	if running {
		if err := sys.StartService(); err != nil {
			return errors.Join(copyErr, fmt.Errorf("install: start the service: %w", err))
		}
	}
	return copyErr
}

// EnablePermanent turns permanent access on with st: it saves st first,
// makes the turn-off Start menu entry in st.Lang (removing the other
// language's), then creates the service if it is missing or stops it if it
// runs (so it loads st), and starts it.
func EnablePermanent(sys System, store device.Store, st device.State) error {
	_, _, err := enablePermanent(sys, store, st)
	return err
}

// enablePermanent is EnablePermanent; it also says whether st was saved
// and whether it created the service, so a failure can be undone.
func enablePermanent(sys System, store device.Store, st device.State) (saved, created bool, err error) {
	if err := store.Save(st); err != nil {
		return false, false, fmt.Errorf("install: save the device state: %w", err)
	}
	if err := turnOffEntry(sys, st.Lang); err != nil {
		return true, false, err
	}
	state, err := sys.Service()
	if err != nil {
		return true, false, fmt.Errorf("install: service: %w", err)
	}
	switch state {
	case ServiceMissing:
		if err := sys.CreateService(ExePath(sys)); err != nil {
			return true, false, fmt.Errorf("install: create the service: %w", err)
		}
		created = true
	case ServiceRunning:
		if err := sys.StopService(stopTimeout); err != nil {
			return true, false, fmt.Errorf("install: stop the service: %w", err)
		}
	}
	if err := sys.StartService(); err != nil {
		return true, created, fmt.Errorf("install: start the service: %w", err)
	}
	return true, created, nil
}

// turnOffEntry makes the turn-off Start menu entry in lang and removes the
// other language's.
func turnOffEntry(sys System, lang string) error {
	lnk := TurnOffShortcut(sys, lang)
	if err := sys.CreateShortcut(lnk, ExePath(sys), TurnOffArgs, i18n.T(lang, "turn_off_shortcut")); err != nil {
		return fmt.Errorf("install: turn-off entry: %w", err)
	}
	for _, other := range turnOffShortcuts(sys) {
		if !strings.EqualFold(other, lnk) {
			if err := sys.RemoveFile(other); err != nil {
				return fmt.Errorf("install: old turn-off entry: %w", err)
			}
		}
	}
	return nil
}

// undoEnable puts back what was there before a failed enablePermanent that
// saved its state: the old state (hadOld) with its turn-off entry and its
// service started again, or no state and no turn-off entry. A service the
// failed call created is deleted. Best effort: errors are ignored, the
// caller reports the original one.
func undoEnable(sys System, store device.Store, old device.State, hadOld, created bool) {
	if created {
		sys.StopService(stopTimeout)
		sys.DeleteService()
	}
	if !hadOld {
		store.Delete()
		for _, lnk := range turnOffShortcuts(sys) {
			sys.RemoveFile(lnk)
		}
		return
	}
	store.Save(old)
	turnOffEntry(sys, old.Lang)
	if !created {
		if state, err := sys.Service(); err == nil && state == ServiceStopped {
			sys.StartService()
		}
	}
}

// RemovePermanent is the service removing itself when permanent access is
// turned off or found not set up: it removes the turn-off Start menu entry
// in both languages and deletes the service (Windows removes it once it has
// stopped, so the running service may call this). The program and its
// Start menu entry stay. It goes on after a failed step and returns every
// error.
func RemovePermanent(sys System) error {
	var errs []error
	for _, lnk := range turnOffShortcuts(sys) {
		if err := sys.RemoveFile(lnk); err != nil {
			errs = append(errs, fmt.Errorf("turn off: Start menu entry: %w", err))
		}
	}
	if err := sys.DeleteService(); err != nil {
		errs = append(errs, fmt.Errorf("turn off: delete the service: %w", err))
	}
	return errors.Join(errs...)
}

// fileRemover is the data folder's Remove of device.FileStore.
type fileRemover interface {
	Remove(name string) error
}

// Uninstall removes everything but the program folder (which
// FinishUninstall removes once this process has ended) and the activity
// log: it stops and deletes the service, asks the relay to forget the
// device (best effort, with forget; nil skips it), deletes the device
// state, the Start menu entries, the Apps & features entry and the other
// files in the data folder (if store can remove them). It goes on after a
// failed step and returns every error.
//
// progress (nil is allowed) is called after each group, even a failed one:
// UStepService, UStepAccess (forget, device state, data files),
// UStepShortcuts, UStepEntry.
func Uninstall(sys System, store device.Store, forget func(context.Context, device.State) error, progress func(Step)) error {
	report := func(s Step) {
		if progress != nil {
			progress(s)
		}
	}
	var errs []error
	fail := func(what string, err error) {
		if err != nil {
			errs = append(errs, fmt.Errorf("uninstall: %s: %w", what, err))
		}
	}

	state, err := sys.Service()
	fail("service", err)
	if err == nil && state != ServiceMissing {
		if state == ServiceRunning {
			fail("stop the service", sys.StopService(stopTimeout))
		}
		fail("delete the service", sys.DeleteService())
	}
	report(UStepService)

	st, err := store.Load()
	if err == nil && forget != nil {
		ctx, cancel := context.WithTimeout(context.Background(), forgetTimeout)
		forget(ctx, st) // best effort: the supporter can still remove the device
		cancel()
	}
	fail("delete the device state", store.Delete())
	if r, ok := store.(fileRemover); ok {
		for _, name := range dataFiles {
			fail(name, r.Remove(name))
		}
	}
	report(UStepAccess)

	for _, lnk := range append([]string{filepath.Join(sys.StartMenuDir(), shortcutName)}, turnOffShortcuts(sys)...) {
		fail("Start menu entry", sys.RemoveFile(lnk))
	}
	report(UStepShortcuts)
	fail("Apps & features entry", sys.RemoveUninstallEntry())
	report(UStepEntry)
	return errors.Join(errs...)
}

// FinishUninstall is the last step of an uninstall, run from a copy of the
// program outside dir: it waits (up to 30 s) for the process waitPID, the
// uninstaller, to end, removes dir, which must be the program folder, and
// has Windows delete this program's own file at the next restart.
func FinishUninstall(sys System, dir string, waitPID uint32) error {
	if dir == "" || !samePath(dir, sys.ProgramDir()) {
		return fmt.Errorf("uninstall: %q is not the program folder %s", dir, sys.ProgramDir())
	}
	var errs []error
	if err := sys.WaitProcess(waitPID, finishWait); err != nil {
		errs = append(errs, fmt.Errorf("uninstall: wait for the uninstaller: %w", err))
	}
	if err := sys.RemoveAll(dir); err != nil {
		errs = append(errs, fmt.Errorf("uninstall: remove %s: %w", dir, err))
	}
	self, err := os.Executable()
	if err == nil {
		err = sys.DeleteAtReboot(self)
	}
	if err != nil {
		errs = append(errs, fmt.Errorf("uninstall: remove this program at the next restart: %w", err))
	}
	return errors.Join(errs...)
}

// samePath reports whether a and b name the same path, ignoring case and a
// trailing separator, as Windows does.
func samePath(a, b string) bool {
	return strings.EqualFold(filepath.Clean(a), filepath.Clean(b))
}

// exists reports whether the file path is there.
func exists(sys System, path string) bool {
	_, err := sys.FileSize(path)
	return err == nil
}

// ShortcutRelay is the relay for Install's Start menu entry: relay, the one
// the installing helper uses, unless it is builtin, the one built into the
// program (then the entry needs none).
func ShortcutRelay(relay, builtin string) string {
	if relay == builtin {
		return ""
	}
	return relay
}

// shortcutArgs are the Start menu entry's arguments for relay ("" for
// none). The address is quoted; one with a quote or a control character
// can't be.
func shortcutArgs(relay string) (string, error) {
	if relay == "" {
		return "", nil
	}
	for _, r := range relay {
		if r == '"' || r < 0x20 || r == 0x7f {
			return "", fmt.Errorf("install: relay address %q can't go in the Start menu entry", relay)
		}
	}
	return `--relay "` + relay + `"`, nil
}
