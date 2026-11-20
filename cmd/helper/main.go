//go:build windows

// Command helper is helper.exe, the program the helpee runs: it asks once for
// administrator rights, shows a code to read to the supporter, asks whether
// to allow them, and then serves the session until the window is closed.
//
//	helper.exe [--relay wss://relay.example] [--lang de|en]
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"syscall"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
)

// defaultRelay is set at build time:
//
//	go build -ldflags "-X main.defaultRelay=wss://relay.example" ./cmd/helper
var defaultRelay string

// maxOutput caps each of a command's stdout and stderr.
const maxOutput = 1 << 20

const noRelay = `This helper.exe has no relay address built in. Start it with --relay URL.
Diese helper.exe enthält keine Relay-Adresse. Starten Sie sie mit --relay URL.`

func main() {
	os.Exit(run())
}

func run() int {
	restore := helper.SetupConsole()
	defer restore()

	fs := flag.NewFlagSet("helper", flag.ContinueOnError)
	relayURL := fs.String("relay", defaultRelay, "relay URL (wss://, ws://, https:// or http://)")
	lang := fs.String("lang", "", "language: de or en (default: the Windows display language)")
	if err := fs.Parse(os.Args[1:]); err != nil {
		return 2
	}
	switch *lang {
	case "":
		*lang = i18n.Detect()
	case "de", "en":
	default:
		fmt.Fprintf(os.Stderr, "--lang must be de or en, not %q\n", *lang)
		return 2
	}
	ui := helper.NewConsoleUI(*lang)

	if *relayURL == "" {
		fmt.Println(noRelay)
		ui.WaitEnter()
		return 2
	}

	if !helper.IsElevated() {
		ui.Say("admin_needed")
		err := helper.RelaunchElevated(os.Args[1:])
		if err == nil {
			return 0 // the elevated copy takes over in its own window
		}
		if !errors.Is(err, windows.ERROR_CANCELLED) {
			ui.Say("error", err)
		}
		ui.WaitEnter()
		return 1
	}

	// Closing the window (CTRL_CLOSE_EVENT, delivered as SIGTERM) or Ctrl+C
	// cancels ctx, so Serve tells the supporter the session has ended.
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	d := helper.Deps{
		Exec:     helper.NewPowerShellExecutor(maxOutput),
		Classify: helper.NewPowerShellClassifier(),
		UI:       ui,
		Info:     helper.HostInfo(*lang),
		// After several failed handshakes, show no new code until the helpee
		// presses Enter.
		WaitRetry: ui.WaitRetry,
	}
	ui.Say("connecting")
	err := helper.RunClient(ctx, *relayURL, d, ui.ShowCode)
	if ctx.Err() != nil {
		return 0 // the helpee closed the window
	}
	stop() // let Ctrl+C and closing the window end the process again

	code := 0
	switch {
	case errors.Is(err, helper.ErrDenied):
		ui.Say("denied")
	case err != nil:
		if !ui.HasEnded() {
			ui.Say("error", err)
		}
		code = 1
	}
	ui.WaitEnter()
	return code
}
