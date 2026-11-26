//go:build windows

package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"runtime"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/agent"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/screen"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/transport"
	"github.com/tomtomat0/newhelp/internal/winui"
)

const (
	// partDial is how long the session part waits for its session's pipe
	// (the service makes it as it starts the part).
	partDial = 30 * time.Second
	// turnOffDial is how long `agent --turn-off` waits for the pipe.
	turnOffDial = 5 * time.Second
)

// turnOffQuestionFlags: Yes/No with No the default.
const turnOffQuestionFlags = winui.MBYesNo | winui.MBDefButton2 | winui.MBIconWarning | winui.MBSetForeground | winui.MBTopMost

// runAgent is the `agent [--turn-off] [--lang de|en]` role, in the user's
// session, in the Windows display language unless --lang says otherwise.
// Plain `agent` is the session part the service starts in every session
// while permanent access is on (tray, banner, questions, summary); it ends
// when the service closes the pipe (it stops, or permanent access is
// turned off), so an uninstall can delete the program. `agent --turn-off`
// is the Start menu entry: it asks, then turns permanent access off through
// the service, without administrator rights.
func runAgent(args []string) int {
	var turnOff bool
	lang, ok := subFlags("agent", args, func(fs *flag.FlagSet) {
		fs.BoolVar(&turnOff, "turn-off", false, "turn permanent access off")
	})
	if !ok {
		return 2
	}
	var sid uint32
	if err := windows.ProcessIdToSessionId(windows.GetCurrentProcessId(), &sid); err != nil {
		if turnOff {
			winui.MessageBox(nil, title, i18n.T(lang, "turn_off_failed"), winui.MBIconError)
		}
		return 1
	}
	if turnOff {
		return turnOffFlow(lang, turnOffDeps{
			servicePID: service.ServicePID,
			dial: func(ctx context.Context) (transport.MsgConn, error) {
				return service.DialPipe(ctx, service.PipeName(sid), service.ServicePID)
			},
			turnOff: agent.TurnOff,
			ask: func(text string) bool {
				return winui.MessageBox(nil, title, text, turnOffQuestionFlags) == winui.IDYes
			},
			tell: func(text string, flags uint32) {
				winui.MessageBox(nil, title, text, flags|winui.MBSetForeground)
			},
		})
	}
	return runPart(lang, sid)
}

// runPart is the session part of session sid.
func runPart(lang string, sid uint32) int {
	ctx, cancel := context.WithTimeout(context.Background(), partDial)
	c, err := service.DialPipe(ctx, service.PipeName(sid), service.ServicePID)
	cancel()
	if err != nil {
		return 1 // the service starts the part again
	}
	defer c.Close()

	// The tray window belongs to this thread; Loop must run on it.
	runtime.LockOSThread()
	l := agent.NewLink(c)
	ui, err := agent.NewPartUI(lang, l)
	if err != nil {
		return 1
	}
	capture := func(context.Context) (proto.Image, error) { return screen.Shot(maxShot) }
	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		l.Run(context.Background(), ui, capture, agent.Idle, nil)
		ui.Off() // the link is closed: close everything and exit
	}()
	ui.Loop()
	c.Close() // ends Run if the windows went first
	// Run has made its last TurnedOff or RequestFailed call once it returns:
	// only then can Wait see every message it showed.
	<-runDone
	ui.Wait() // the client reads how turning off went
	return 0
}

// turnOffDeps are turnOffFlow's collaborators.
type turnOffDeps struct {
	servicePID func() (uint32, error)
	dial       func(ctx context.Context) (transport.MsgConn, error)
	turnOff    func(ctx context.Context, c transport.MsgConn, confirm func(supporter string) bool) (string, bool, error)
	ask        func(text string) bool          // a Yes/No question, No the default
	tell       func(text string, flags uint32) // a message
}

// turnOffFlow is `agent --turn-off`: no RemoteHelp service means permanent
// access is not on, and there is nothing to do; otherwise it connects to
// the service over this session's pipe, asks turn_off_q with the
// supporter's name, and turns permanent access off. Everything that fails
// is told in plain words.
func turnOffFlow(lang string, d turnOffDeps) int {
	failed := func(key string) int {
		d.tell(i18n.T(lang, key), winui.MBIconError)
		return 1
	}
	if _, err := d.servicePID(); err != nil {
		if errors.Is(err, service.ErrNoService) {
			d.tell(i18n.T(lang, "turn_off_none"), winui.MBIconInformation)
			return 0
		}
		// Installed but not running: it starts again, so it is not off.
		return failed("turn_off_failed")
	}
	ctx, cancel := context.WithTimeout(context.Background(), turnOffDial)
	c, err := d.dial(ctx)
	cancel()
	if err != nil {
		return failed("turn_off_failed")
	}
	_, done, err := d.turnOff(context.Background(), c, func(supporter string) bool {
		name := agent.DisplayName(lang, supporter)
		return d.ask(fmt.Sprintf(i18n.T(lang, "turn_off_q"), name, name))
	})
	var re *link.RemoteError
	switch {
	case errors.As(err, &re):
		return failed("turn_off_error")
	case err != nil:
		return failed("turn_off_failed")
	case !done:
		return 0 // the user said No
	}
	d.tell(i18n.T(lang, "turn_off_done"), winui.MBIconInformation)
	return 0
}
