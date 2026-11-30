//go:build windows

package main

import (
	"errors"
	"fmt"
	"os"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/version"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// The hidden flags the start screen and the wizards hand to the elevated copy:
//
//	--started   the one-time helper: skip the start screen
//	--at X,Y    the window's top-left corner in pixels
//	--wizard    install and uninstall: show the progress pages

// parseAt parses --at's "X,Y" (negative coordinates are fine on a monitor left
// of or above the primary one).
func parseAt(s string) (x, y int, err error) {
	bad := fmt.Errorf("--at wants X,Y, not %q", s)
	xs, ys, ok := strings.Cut(s, ",")
	if !ok {
		return 0, 0, bad
	}
	if x, err = strconv.Atoi(strings.TrimSpace(xs)); err != nil {
		return 0, 0, bad
	}
	if y, err = strconv.Atoi(strings.TrimSpace(ys)); err != nil {
		return 0, 0, bad
	}
	return x, y, nil
}

func atArg(x, y int) string { return strconv.Itoa(x) + "," + strconv.Itoa(y) }

// startedArgs are orig without any earlier --started and --at, plus
// --started --at X,Y: the arguments of the one-time helper that "Get help
// now" starts elevated.
func startedArgs(orig []string, x, y int) []string {
	out := make([]string, 0, len(orig)+3)
	for i := 0; i < len(orig); i++ {
		a := orig[i]
		name := strings.TrimPrefix(strings.TrimPrefix(a, "-"), "-")
		switch {
		case !strings.HasPrefix(a, "-"):
			out = append(out, a)
		case name == "started" || strings.HasPrefix(name, "started="):
		case name == "at":
			i++ // and its value
		case strings.HasPrefix(name, "at="):
		default:
			out = append(out, a)
		}
	}
	return append(out, "--started", "--at", atArg(x, y))
}

// installWizardArgs are the arguments of the elevated install wizard; --relay
// only when relay is not the built-in one.
func installWizardArgs(relay, builtin, lang string, x, y int) []string {
	args := []string{"install", "--wizard", "--lang", lang, "--at", atArg(x, y)}
	if relay != builtin {
		args = append(args, "--relay", relay)
	}
	return args
}

// uninstallWizardArgs are the arguments of the elevated uninstall wizard.
func uninstallWizardArgs(lang string, x, y int) []string {
	return []string{"uninstall", "--wizard", "--lang", lang, "--at", atArg(x, y)}
}

// relauncher starts this program again elevated with args (one UAC prompt):
// helper.RelaunchElevated. A test fakes windows.ERROR_CANCELLED with it.
type relauncher func(args []string) error

// elevator relaunches elevated from a setup window's callbacks: the UAC
// prompt waits on a goroutine, so the window stays alive.
type elevator struct {
	sw       *helper.SetupWindow
	lang     string
	relaunch relauncher
	busy     atomic.Bool // a prompt is open
}

// do relaunches with the arguments args(x, y) for the window's position. On
// success the window goes (the elevated copy takes over); if the prompt was
// cancelled or failed, the window stays with a notice, and the next click
// asks again. Call it on the UI thread.
func (e *elevator) do(args func(x, y int) []string) {
	if !e.busy.CompareAndSwap(false, true) {
		return
	}
	x, y := e.sw.Position()
	a := args(x, y)
	go func() {
		err := e.relaunch(a)
		e.busy.Store(false)
		switch {
		case err == nil:
			e.sw.Destroy()
		case errors.Is(err, windows.ERROR_CANCELLED):
			e.sw.ShowNotice(i18n.T(e.lang, "admin_needed"))
		default:
			e.sw.ShowNotice(i18n.T(e.lang, "error_generic"))
		}
	}()
}

// startFlow is the start screen: "Get help now" and "Install on this PC".
type startFlow struct {
	elevator
	args          []string // os.Args[1:]
	relay         string
	builtin       string // the built-in relay
	programDir    string
	installedCopy func() bool // this is the installed copy: no install choice

	// elevated: this process already has administrator rights (UAC "never
	// notify", or Run as administrator), so nothing is relaunched. Help closes
	// the window and leaves the code window to the caller (helped, helpAt);
	// Install runs installHere, the wizard pages in this same window.
	elevated    bool
	installHere func()
	helpAt      at
	helped      atomic.Bool
}

// run shows the start screen.
func (f *startFlow) run() { f.showStart() }

func (f *startFlow) showStart() {
	f.sw.ShowStart(!f.installedCopy(), f.onHelp,
		func() { f.sw.ShowInstallConfirm(f.programDir, f.onInstall, f.showStart) })
}

// onHelp is "Get help now" (UI thread).
func (f *startFlow) onHelp() {
	if f.elevated {
		x, y := f.sw.Position()
		f.helpAt = at{x: x, y: y, set: true}
		f.helped.Store(true)
		f.sw.Destroy()
		return
	}
	f.do(func(x, y int) []string { return startedArgs(f.args, x, y) })
}

// onInstall is the install confirm page's Install button (UI thread).
func (f *startFlow) onInstall() {
	if f.elevated {
		f.installHere()
		return
	}
	f.do(func(x, y int) []string { return installWizardArgs(f.relay, f.builtin, f.lang, x, y) })
}

// installedCopy reports whether this program is the one in Program Files.
func installedCopy() bool {
	sys := install.Windows()
	self, err := os.Executable()
	if err != nil {
		return false
	}
	same, err := sys.SameFile(self, install.ExePath(sys))
	return err == nil && same
}

// uninstallConfirm is the unelevated uninstall: confirm, then the elevated
// wizard. Cancel closes the window.
func uninstallConfirm(e *elevator) {
	e.sw.ShowUninstallConfirm(
		func() { e.do(func(x, y int) []string { return uninstallWizardArgs(e.lang, x, y) }) },
		e.sw.Destroy)
}

// wizard is a progress page that runs work and ends in a done or failed page.
type wizard struct {
	sw        *helper.SetupWindow
	runTitle  string
	steps     []string
	work      func(progress func(step int)) error // progress(i): step i is done
	doneTitle string
	doneText  string
	primary   string // the done page's extra button, "" none
	onPrimary func() // runs on the UI thread
	failTitle string
	failText  func(err error) string
	ok        atomic.Bool // the last run succeeded
}

// start runs the work with a progress page; "Try again" runs it again.
func (wz *wizard) start() {
	wz.ok.Store(false)
	wz.sw.ShowProgress(wz.runTitle, wz.steps)
	wz.sw.SetStep(0, winui.StepRunning)
	go func() {
		running := 0 // the step being worked on
		err := wz.work(func(done int) {
			wz.sw.SetStep(done, winui.StepDone)
			running = done + 1
			if running < len(wz.steps) {
				wz.sw.SetStep(running, winui.StepRunning)
			}
		})
		if err != nil {
			if running < len(wz.steps) {
				wz.sw.SetStep(running, winui.StepFailed)
			}
			wz.sw.ShowFailed(wz.failTitle, wz.failText(err), wz.start, nil)
			return
		}
		wz.ok.Store(true)
		wz.sw.ShowDone(wz.doneTitle, wz.doneText, wz.primary, wz.onPrimary, nil)
	}()
}

// installWizard is the elevated install's progress, done and failed pages.
// run is install.Install with progress; startApp starts the installed
// program at exe as the signed-in user (helper.StartAsShellUser).
func installWizard(sw *helper.SetupWindow, lang string, run func(progress func(install.Step)) error,
	startApp func(exe string, args []string) error, exe string, appArgs []string) *wizard {
	var once sync.Once // a double click on Open starts the program once
	return &wizard{
		sw:       sw,
		runTitle: i18n.T(lang, "inst_running"),
		steps:    []string{i18n.T(lang, "inst_step_copy"), i18n.T(lang, "inst_step_shortcut"), i18n.T(lang, "inst_step_entry")},
		work: func(progress func(int)) error {
			return run(func(s install.Step) { progress(int(s)) })
		},
		doneTitle: i18n.T(lang, "inst_done_title"),
		doneText:  i18n.T(lang, "installed"),
		primary:   i18n.T(lang, "open_app"),
		// Starting the program takes a moment: not on the UI thread. If it
		// fails the window just closes (the done page says where to find it);
		// the helper has no log for this elevated, one-time process.
		onPrimary: func() {
			once.Do(func() {
				go func() {
					_ = startApp(exe, appArgs)
					sw.Destroy()
				}()
			})
		},
		failTitle: i18n.T(lang, "inst_failed_title"),
		failText:  func(err error) string { return fmt.Sprintf(i18n.T(lang, "install_failed"), err) },
	}
}

// uninstallWizard is the elevated uninstall's pages. run does the whole
// removal; the hand-over to finish-uninstall follows once the window has closed.
func uninstallWizard(sw *helper.SetupWindow, lang string, run func(progress func(install.Step)) error, dataDir string) *wizard {
	return &wizard{
		sw:       sw,
		runTitle: i18n.T(lang, "uninst_running"),
		steps: []string{i18n.T(lang, "uninst_step_service"), i18n.T(lang, "uninst_step_access"),
			i18n.T(lang, "uninst_step_shortcuts"), i18n.T(lang, "uninst_step_entry")},
		work: func(progress func(int)) error {
			return run(func(s install.Step) { progress(int(s)) })
		},
		doneTitle: i18n.T(lang, "uninst_done_title"),
		doneText:  fmt.Sprintf(i18n.T(lang, "uninstalled"), dataDir),
		failTitle: i18n.T(lang, "uninst_failed_title"),
		failText:  func(err error) string { return fmt.Sprintf(i18n.T(lang, "error"), err) },
	}
}

// at is a window position from --at.
type at struct {
	x, y int
	set  bool
}

// Set is flag.Value's setter for --at.
func (a *at) Set(s string) (err error) {
	a.x, a.y, err = parseAt(s)
	a.set = err == nil
	return err
}

func (a *at) String() string {
	if a == nil || !a.set {
		return ""
	}
	return atArg(a.x, a.y)
}

// windowOpts are the one-time helper's hidden flags.
type windowOpts struct {
	started bool
	at      at
}

// setupWindow creates a SetupWindow on this (locked) thread, or shows the
// generic error and returns nil.
func setupWindow(lang, caption string, p at) *helper.SetupWindow {
	runtime.LockOSThread()
	sw, err := helper.NewSetupWindow(helper.SetupOptions{Lang: lang, Version: version.Version, X: p.x, Y: p.y, Caption: caption})
	if err != nil {
		winui.MessageBox(nil, title, i18n.T(lang, "error_generic"), winui.MBIconError)
		return nil
	}
	return sw
}

// runStart is the start screen of the one-time helper. Not elevated, "Get help
// now" and "Install" ask for administrator rights and hand over to an
// elevated copy. Already elevated, nothing is relaunched: Help opens the code
// window here at the same position, Install runs the install pages in this
// window.
func runStart(relayURL, lang string, o windowOpts) int {
	sw := setupWindow(lang, "", o.at)
	if sw == nil {
		return 1
	}
	var wz *wizard // the in-process install, if chosen (UI thread, then after Loop)
	f := &startFlow{
		elevator:      elevator{sw: sw, lang: lang, relaunch: helper.RelaunchElevated},
		args:          os.Args[1:],
		relay:         relayURL,
		builtin:       defaultRelay,
		programDir:    install.Windows().ProgramDir(),
		installedCopy: installedCopy,
		elevated:      helper.IsElevated(),
	}
	f.installHere = func() {
		wz = newInstallWizard(sw, relayURL, lang)
		wz.start()
	}
	f.run()
	sw.Loop()
	if f.helped.Load() {
		return runWindow(relayURL, lang, false, windowOpts{started: true, at: f.helpAt})
	}
	if wz != nil && !wz.ok.Load() {
		return 1
	}
	return 0
}

// newInstallWizard is the install wizard of this (elevated) process in sw,
// not yet started.
func newInstallWizard(sw *helper.SetupWindow, relay, lang string) *wizard {
	sys := install.Windows()
	var appArgs []string // the Start menu entry's
	if r := install.ShortcutRelay(relay, defaultRelay); r != "" {
		appArgs = []string{"--relay", r}
	}
	return installWizard(sw, lang, func(progress func(install.Step)) error {
		self, err := os.Executable()
		if err != nil {
			return err
		}
		installing.Lock()
		defer installing.Unlock()
		return install.Install(sys, self, version.Version, lang, install.ShortcutRelay(relay, defaultRelay), progress)
	}, helper.StartAsShellUser, install.ExePath(sys), appArgs)
}

// runInstallWizard is the elevated `install --wizard`.
func runInstallWizard(relay, lang string, p at) int {
	sw := setupWindow(lang, i18n.T(lang, "inst_title"), p)
	if sw == nil {
		return 1
	}
	wz := newInstallWizard(sw, relay, lang)
	wz.start()
	sw.Loop()
	if wz.ok.Load() {
		return 0
	}
	return 1
}

// runUninstallConfirm is the unelevated `uninstall`: confirm, then the
// elevated wizard.
func runUninstallConfirm(lang string, p at) int {
	sw := setupWindow(lang, "", p)
	if sw == nil {
		return 1
	}
	uninstallConfirm(&elevator{sw: sw, lang: lang, relaunch: helper.RelaunchElevated})
	sw.Loop()
	return 0
}

// finishAfterClose runs loop, the wizard window's message loop. Only once it
// has returned (the window is closed), and only if the removal succeeded, it
// calls finish, which hands the program folder's removal to the copy in the
// data folder: that waits for this process to exit, so it must not start
// while the done page is still open. A failing finish is reported with fail.
// The result is the exit code.
func finishAfterClose(wz *wizard, loop func(), finish func() error, fail func(error)) int {
	loop()
	if !wz.ok.Load() {
		return 1
	}
	if err := finish(); err != nil {
		fail(err)
		return 1
	}
	return 0
}

// runUninstallWizard is the elevated `uninstall --wizard`.
func runUninstallWizard(lang string, p at) int {
	sw := setupWindow(lang, i18n.T(lang, "uninst_title"), p)
	if sw == nil {
		return 1
	}
	sys := install.Windows()
	wz := uninstallWizard(sw, lang, func(progress func(install.Step)) error {
		return install.Uninstall(sys, device.NewFileStore(), forgetDevice, progress)
	}, device.DataDir())
	wz.start()
	return finishAfterClose(wz, sw.Loop,
		func() error { return startFinish(sys, lang, true) },
		func(err error) {
			winui.MessageBox(nil, title, fmt.Sprintf(i18n.T(lang, "error"), err), winui.MBIconError)
		})
}
