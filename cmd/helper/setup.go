//go:build windows

package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/version"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// forgetDevice asks st's relay to drop the device, signed with its key
// (install.PairDeps.Forget and Uninstall's forget).
func forgetDevice(ctx context.Context, st device.State) error {
	return relay.ForgetDevice(ctx, st.RelayURL, st.DeviceID, st.Key)
}

// subFlags parses a subcommand's flags: --lang and those add sets up. On
// an error it shows a message and returns ok=false.
func subFlags(name string, args []string, add func(fs *flag.FlagSet)) (lang string, ok bool) {
	fs := flag.NewFlagSet("helper "+name, flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	l := fs.String("lang", "", "language: de or en (default: the Windows display language)")
	if add != nil {
		add(fs)
	}
	if err := fs.Parse(args); err != nil || fs.NArg() > 0 {
		winui.MessageBox(nil, title, fmt.Sprintf("helper.exe %s: bad arguments %q", name, args), winui.MBIconError)
		return "", false
	}
	switch *l {
	case "":
		l := i18n.Detect()
		winui.SetLanguage(l)
		return l, true
	case "de", "en":
		winui.SetLanguage(*l)
		return *l, true
	}
	winui.MessageBox(nil, title, fmt.Sprintf("--lang must be de or en, not %q", *l), winui.MBIconError)
	return "", false
}

// elevate starts this program again with administrator rights and args
// (one UAC prompt) and returns the exit code for this copy.
func elevate(lang string, args []string) int {
	err := helper.RelaunchElevated(args)
	switch {
	case err == nil:
		return 0 // the elevated copy takes over
	case errors.Is(err, windows.ERROR_CANCELLED):
		winui.MessageBox(nil, title, i18n.T(lang, "admin_needed")+"\n\n"+i18n.T(lang, "admin_retry"), winui.MBIconWarning)
	default:
		winui.MessageBox(nil, title, i18n.T(lang, "error_generic"), winui.MBIconError)
	}
	return 1
}

// runInstall is `helper.exe install [--relay URL]`: Program Files, Start
// menu, Apps & features. A --relay that is not the built-in relay goes into
// the Start menu entry.
func runInstall(args []string) int {
	relay := defaultRelay
	lang, ok := subFlags("install", args, func(fs *flag.FlagSet) {
		fs.StringVar(&relay, "relay", defaultRelay, "relay URL for the Start menu entry")
	})
	if !ok {
		return 2
	}
	if !helper.IsElevated() {
		return elevate(lang, append([]string{"install"}, args...))
	}
	self, err := os.Executable()
	if err == nil {
		err = install.Install(install.Windows(), self, version.Version, lang, install.ShortcutRelay(relay, defaultRelay), nil)
	}
	if err != nil {
		winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "install_failed"), err), winui.MBIconError)
		return 1
	}
	winui.MessageBox(nil, title, i18n.T(lang, "installed"), winui.MBIconInformation)
	return 0
}

// runUninstall is `helper.exe uninstall` (also from Apps & features): it
// removes the service, permanent access and the entries, then hands over
// to a copy of itself in the data folder that removes the program folder
// once this process has exited (a running program can't delete its own
// file).
func runUninstall(args []string) int {
	lang, ok := subFlags("uninstall", args, nil)
	if !ok {
		return 2
	}
	if !helper.IsElevated() {
		return elevate(lang, append([]string{"uninstall"}, args...))
	}
	sys := install.Windows()
	err := install.Uninstall(sys, device.NewFileStore(), forgetDevice, nil)
	if err == nil {
		err = startFinish(sys, lang)
	}
	if err != nil {
		winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "error"), err), winui.MBIconError)
		return 1
	}
	return 0
}

// startFinish copies this program into the data folder as
// uninstall-<8 hex>.exe and starts it with finish-uninstall. It runs with
// administrator rights, so its path must have no part a user can write or
// swap (not %TEMP%, which the user's environment names): install.DataCopy
// writes it in the held, protected data folder and holds it, checked, until
// it has started. finish-uninstall has it deleted at the next restart.
func startFinish(sys install.System, lang string) error {
	self, err := os.Executable()
	if err != nil {
		return err
	}
	var b [4]byte
	if _, err := rand.Read(b[:]); err != nil {
		return err
	}
	path, release, err := install.DataCopy{}.Place(self, "uninstall-"+hex.EncodeToString(b[:])+".exe")
	if err != nil {
		return err
	}
	cmd := exec.Command(path, "finish-uninstall", "--dir", sys.ProgramDir(),
		"--wait", strconv.Itoa(os.Getpid()), "--lang", lang)
	cmd.Dir = filepath.Dir(path) // not the program folder, which it deletes
	err = cmd.Start()
	release()
	if err != nil {
		os.Remove(path)
		return err
	}
	cmd.Process.Release()
	return nil
}

// runFinishUninstall is the hidden last step of uninstall.
func runFinishUninstall(args []string) int {
	var dir string
	var pid uint64
	lang, ok := subFlags("finish-uninstall", args, func(fs *flag.FlagSet) {
		fs.StringVar(&dir, "dir", "", "the program folder to remove")
		fs.Func("wait", "the uninstaller's process ID", func(s string) (err error) {
			pid, err = strconv.ParseUint(s, 10, 32)
			return err
		})
	})
	if !ok {
		return 2
	}
	if err := install.FinishUninstall(install.Windows(), dir, uint32(pid)); err != nil {
		winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "error"), err), winui.MBIconError)
		return 1
	}
	winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "uninstalled"), device.DataDir()), winui.MBIconInformation)
	return 0
}
