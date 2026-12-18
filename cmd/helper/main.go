//go:build windows

// Command helper is helper.exe, the program the helpee runs: it asks once for
// administrator rights, shows a window with a code to read to the supporter,
// asks whether to allow them, and then serves the session until the window
// is closed. Only one session runs on a PC at a time: one that finds another
// connected (a permanent session) is refused, and the run ends. The window
// is preceded by a start screen (get help now, or install the program) that
// asks for administrator rights only once the helpee has chosen (not at all
// if the program already runs with them); when the
// supporter asks, the window sets up permanent access (not with --no-admin;
// the console flow only keeps to one session per PC).
//
//	helper.exe [--relay wss://relay.example] [--lang de|en] [--console] [--no-admin]
//	helper.exe install [--lang de|en]
//	helper.exe uninstall [--lang de|en]
//	helper.exe service
//	helper.exe agent [--turn-off] [--lang de|en]
//
// --console uses the console instead of the window (no screen view) and
// --no-admin skips asking for administrator rights, for testing; neither
// shows the start screen. The hidden flags --started (skip the start screen)
// and --at X,Y (window position in pixels) carry the start screen's choice to
// the elevated copy; install and uninstall take --at and --wizard too.
//
// install puts the program in Program Files with a Start menu entry and an
// Apps & features entry; uninstall removes it and permanent access (the
// activity log stays). Both ask for administrator rights. uninstall ends
// with the hidden step `finish-uninstall --dir D --wait PID`, run from a
// copy in the protected data folder (%ProgramData%\NewHelp), which
// removes the program folder once the uninstaller has exited.
//
// service is the NewHelp service when permanent access is on, started
// by Windows as LocalSystem (`"…\helper.exe" service`); it starts the
// session part (`helper.exe agent`) in each user's session, which shows the
// tray icon while permanent access is on, the banner while someone is
// connected, the questions and the summaries; `agent --turn-off` (the Start
// menu entry) turns permanent access off without administrator rights.
//
// The service also keeps the program up to date (only with a release key
// built in, see releaseKey): it checks the relay for a newer version signed
// with that key and hands the swap to the hidden `update-watch` role, run
// as LocalSystem from helper.old.exe, which puts the old version back if the
// new one does not come up.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"runtime"
	"strings"
	"syscall"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/screen"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// defaultRelay is set at build time:
//
//	go build -ldflags "-X main.defaultRelay=wss://relay.example" ./cmd/helper
var defaultRelay string

// maxOutput caps each of a command's stdout and stderr.
const maxOutput = 1 << 20

// maxShot is the largest JPEG a screenshot may be. It is sent base64-encoded
// (4/3 as long) in one message, with 64 KiB left for the rest of it.
const maxShot = (secure.MaxPlaintext - 64*1024) * 3 / 4

// closeWait is how long closing the window waits for the session to tell
// the supporter it has ended.
const closeWait = 5 * time.Second

// logCloseWait is how long the helper waits, before it exits, for the
// activity log to write its last lines.
const logCloseWait = 2 * time.Second

const title = "NewHelp"

const noRelay = `This helper.exe has no relay address built in. Start it with --relay URL.
Diese helper.exe enthält keine Relay-Adresse. Starten Sie sie mit --relay URL.`

func main() {
	os.Exit(run())
}

func run() int {
	if len(os.Args) == 2 && os.Args[1] == "service" {
		return runService() // session 0: no windows, no DPI setup
	}
	if len(os.Args) == 2 && os.Args[1] == "update-watch" {
		return runUpdateWatch() // started by the service: session 0 too
	}
	if len(os.Args) == 2 && os.Args[1] == update.VersionArg {
		return 0 // an update tries the new program before it uses it
	}
	winui.InitDPI()

	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "install":
			return runInstall(os.Args[2:])
		case "uninstall":
			return runUninstall(os.Args[2:])
		case "finish-uninstall":
			return runFinishUninstall(os.Args[2:])
		case "agent":
			return runAgent(os.Args[2:])
		}
	}

	fs := flag.NewFlagSet("helper", flag.ContinueOnError)
	var usage strings.Builder
	fs.SetOutput(&usage) // a GUI program has no stderr to print to
	relayURL := fs.String("relay", defaultRelay, "relay URL (wss://, ws://, https:// or http://)")
	lang := fs.String("lang", "", "language: de or en (default: the Windows display language)")
	console := fs.Bool("console", false, "use the console instead of the window (no screen view)")
	noAdmin := fs.Bool("no-admin", false, "do not ask for administrator rights (for testing)")
	var opts windowOpts // hidden: the start screen's hand-over to the elevated copy
	fs.BoolVar(&opts.started, "started", false, "the start screen is done (internal)")
	fs.Var(&opts.at, "at", "window position X,Y in pixels (internal)")
	if err := fs.Parse(os.Args[1:]); err != nil {
		winui.MessageBox(nil, title, usage.String(), winui.MBIconError)
		return 2
	}
	switch *lang {
	case "":
		*lang = i18n.Detect()
	case "de", "en":
	default:
		winui.MessageBox(nil, title, fmt.Sprintf("--lang must be de or en, not %q", *lang), winui.MBIconError)
		return 2
	}
	winui.SetLanguage(*lang)
	if *console {
		return runConsole(*relayURL, *lang, *noAdmin)
	}
	return runWindow(*relayURL, *lang, *noAdmin, opts)
}

// activityLog is the helpee's own record of what was done, in
// <system drive>\ProgramData\NewHelp\activity.log. It is kept only with
// administrator rights: the folder and its files must be owned by
// Administrators, so a user cannot redirect the elevated helper's writes
// (--no-admin runs keep none, and get nil). The caller must Close it
// before exiting, or the last lines may be lost.
func activityLog(lang string) *helper.ActivityLog {
	if !helper.IsElevated() {
		return nil
	}
	return helper.NewActivityLog(helper.ActivityLogDir(), lang)
}

// deps are the session's collaborators for ui; log may be nil.
func deps(ui helper.UI, lang string, waitRetry func(context.Context) error, alog *helper.ActivityLog) helper.Deps {
	exec := helper.NewPowerShellExecutor(maxOutput)
	var log func(string)
	if alog != nil {
		log = alog.Add
	}
	return helper.Deps{
		Exec:       exec,
		Classify:   helper.NewPowerShellClassifier(),
		UI:         ui,
		Info:       helper.HostInfo(lang),
		Capture:    func(ctx context.Context) (proto.Image, error) { return screen.Shot(maxShot) },
		SystemInfo: helper.NewSystemInfo(exec),
		Log:        log,
		// After several failed handshakes, show no new code until the
		// helpee asks for one.
		WaitRetry: waitRetry,
	}
}

// runWindow is the normal flow: the helpee's window.
func runWindow(relayURL, lang string, noAdmin bool, opts windowOpts) int {
	if relayURL == "" {
		winui.MessageBox(nil, title, noRelay, winui.MBIconError)
		return 2
	}
	if !noAdmin && !opts.started {
		// The start screen comes first. Without administrator rights "Get help
		// now" asks for them and starts the elevated copy with --started; with
		// them (UAC off, or Run as administrator) it opens the code window here.
		return runStart(relayURL, lang, opts)
	}
	if !noAdmin && !helper.IsElevated() {
		return elevate(lang, os.Args[1:]) // --started without rights: ask as before
	}

	// The window belongs to this thread; Loop must run on it.
	runtime.LockOSThread()
	ui, err := helper.NewWindowUI(lang, noAdmin)
	if err != nil {
		winui.MessageBox(nil, title, i18n.T(lang, "error_generic"), winui.MBIconError)
		return 1
	}
	if opts.at.set {
		ui.MoveTo(opts.at.x, opts.at.y) // where the start screen was
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	alog := activityLog(lang)
	defer alog.Close(logCloseWait) // after Loop: the session's last lines

	d := deps(ui, lang, ui.WaitRetry, alog)
	if !noAdmin {
		// One session per PC; permanent access can be set up only with
		// administrator rights.
		d.Lock = sessionLock(device.NewFileLock(device.DataDir(), ""), device.NewFileStore().Load)
		d.Pair = pairer(relayURL, lang, ui.AskPermanent)
	}
	clientDone := make(chan struct{})
	go func() {
		defer close(clientDone)
		// A session refused because the PC is busy ends the run too
		// (Finished says who is connected): no new code.
		err := helper.RunClient(ctx, relayURL, d, ui.ShowCode)
		if ctx.Err() == nil {
			ui.Finished(err) // the window stays until the helpee closes it
		}
	}()
	// End session, Close or closing the window ends the session: the
	// supporter is told (if RunClient returns in time), then the window goes.
	go func() {
		<-ui.Done()
		cancel()
		select {
		case <-clientDone:
		case <-time.After(closeWait):
		}
		ui.Destroy()
	}()
	ui.Status("connecting")
	ui.Loop()
	if !noAdmin {
		updateOnClose(lang, d.Log)
	}
	return 0
}

// runConsole is the M1 console flow, behind --console.
func runConsole(relayURL, lang string, noAdmin bool) int {
	openConsole()
	restore := helper.SetupConsole()
	defer restore()
	ui := helper.NewConsoleUI(lang)

	if relayURL == "" {
		fmt.Println(noRelay)
		ui.WaitEnter()
		return 2
	}

	if !noAdmin && !helper.IsElevated() {
		ui.Say("admin_needed")
		err := helper.RelaunchElevated(os.Args[1:])
		if err == nil {
			return 0 // the elevated copy takes over in its own console
		}
		if !errors.Is(err, windows.ERROR_CANCELLED) {
			ui.Say("error", err)
		}
		ui.WaitEnter()
		return 1
	}

	// Closing the console (CTRL_CLOSE_EVENT, delivered as SIGTERM) or Ctrl+C
	// cancels ctx, so Serve tells the supporter the session has ended.
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	alog := activityLog(lang)
	defer alog.Close(logCloseWait) // on every return below, Ctrl+C and closing the console too

	d := deps(ui, lang, ui.WaitRetry, alog)
	if !noAdmin {
		d.Lock = sessionLock(device.NewFileLock(device.DataDir(), ""), device.NewFileStore().Load)
	}
	ui.Say("connecting")
	err := helper.RunClient(ctx, relayURL, d, ui.ShowCode)
	if ctx.Err() != nil {
		return 0 // the helpee closed the console
	}
	stop() // let Ctrl+C and closing the console end the process again
	// Closing the console from now on kills the process without running
	// deferred calls: write the log's last lines first.
	alog.Close(logCloseWait)

	code := 0
	switch {
	case errors.Is(err, helper.ErrDenied):
		ui.Say("denied")
	case errors.Is(err, helper.ErrPCBusy):
		ui.Say("busy_permanent", helper.BusyName(lang, err))
		code = 1
	case err != nil:
		if !ui.HasEnded() {
			ui.Say("error", err)
		}
		code = 1
	}
	ui.WaitEnter()
	return code
}

var (
	kernel32          = windows.NewLazySystemDLL("kernel32.dll")
	procAttachConsole = kernel32.NewProc("AttachConsole")
	procAllocConsole  = kernel32.NewProc("AllocConsole")
)

// attachParentProcess is ATTACH_PARENT_PROCESS, (DWORD)-1.
const attachParentProcess = ^uintptr(0) & 0xFFFFFFFF

// openConsole gives this GUI program a console: the console of the program
// that started it if it has one, else a new one. Standard input and output
// are then reopened on it, since a GUI program starts without them.
func openConsole() {
	if r, _, _ := procAttachConsole.Call(attachParentProcess); r == 0 {
		procAllocConsole.Call()
	}
	if in, err := os.OpenFile("CONIN$", os.O_RDWR, 0); err == nil {
		os.Stdin = in
		windows.SetStdHandle(windows.STD_INPUT_HANDLE, windows.Handle(in.Fd()))
	}
	if out, err := os.OpenFile("CONOUT$", os.O_RDWR, 0); err == nil {
		os.Stdout, os.Stderr = out, out
		windows.SetStdHandle(windows.STD_OUTPUT_HANDLE, windows.Handle(out.Fd()))
		windows.SetStdHandle(windows.STD_ERROR_HANDLE, windows.Handle(out.Fd()))
	}
}
