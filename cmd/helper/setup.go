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
	"github.com/tomtomat0/newhelp/internal/winui"
)

// version is the program's version for the Apps & features entry, until
// M3b adds internal/version.
const version = "0.0.0"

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
		return i18n.Detect(), true
	case "de", "en":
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

// runInstall is `helper.exe install`: Program Files, Start menu, Apps &
// features.
func runInstall(args []string) int {
	lang, ok := subFlags("install", args, nil)
	if !ok {
		return 2
	}
	if !helper.IsElevated() {
		return elevate(lang, append([]string{"install"}, args...))
	}
	self, err := os.Executable()
	if err == nil {
		err = install.Install(install.Windows(), self, version, lang)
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
// to a copy of itself in %TEMP% that removes the program folder once this
// process has exited (a running program can't delete its own file).
func runUninstall(args []string) int {
	lang, ok := subFlags("uninstall", args, nil)
	if !ok {
		return 2
	}
	if !helper.IsElevated() {
		return elevate(lang, append([]string{"uninstall"}, args...))
	}
	sys := install.Windows()
	err := install.Uninstall(sys, device.NewFileStore(), forgetDevice)
	if err == nil {
		err = startFinish(sys, lang)
	}
	if err != nil {
		winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "error"), err), winui.MBIconError)
		return 1
	}
	return 0
}

// startFinish copies this program to %TEMP%\RemoteHelp-uninstall-<8 hex>.exe
// and starts it with finish-uninstall, holding the copy (install.HoldSame)
// until it has started.
func startFinish(sys install.System, lang string) error {
	self, err := os.Executable()
	if err != nil {
		return err
	}
	var b [4]byte
	if _, err := rand.Read(b[:]); err != nil {
		return err
	}
	tmp := filepath.Join(os.TempDir(), "RemoteHelp-uninstall-"+hex.EncodeToString(b[:])+".exe")
	if err := sys.CopyFile(self, tmp); err != nil {
		return err
	}
	// %TEMP% is the user's: until the copy has started (with administrator
	// rights), hold it so no other process can swap it, and check it is
	// this program.
	release, err := install.HoldSame(self, tmp)
	if err != nil {
		os.Remove(tmp)
		return err
	}
	cmd := exec.Command(tmp, "finish-uninstall", "--dir", sys.ProgramDir(),
		"--wait", strconv.Itoa(os.Getpid()), "--lang", lang)
	cmd.Dir = os.TempDir() // not the program folder, which it deletes
	err = cmd.Start()
	release()
	if err != nil {
		os.Remove(tmp)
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
