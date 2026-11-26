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
	// fallbackRetry is how often a part showing the fallback tray tries
	// the service again; fallbackDial is how long each try waits.
	fallbackRetry = 10 * time.Second
	fallbackDial  = 2 * time.Second
)

// turnOffQuestionFlags: Yes/No with No the default.
const turnOffQuestionFlags = winui.MBYesNo | winui.MBDefButton2 | winui.MBIconWarning | winui.MBSetForeground | winui.MBTopMost

// runAgent is the `agent [--pipe NAME] [--turn-off] [--lang de|en]` role,
// in the user's session, in the Windows display language unless --lang
// says otherwise. Plain `agent` is the session part the service starts in
// every session while permanent access is on (tray, banner, questions,
// summary), with its session's pipe name in --pipe; it ends when the
// service closes the pipe (it stops, or permanent access is turned off), so
// an uninstall can delete the program. `agent --turn-off` is the Start menu
// entry: it asks, then turns permanent access off through the service,
// without administrator rights; it finds the session's pipe in the
// directory the service publishes (service.PipeRegistry).
func runAgent(args []string) int {
	var turnOff bool
	var pipe string
	lang, ok := subFlags("agent", args, func(fs *flag.FlagSet) {
		fs.BoolVar(&turnOff, "turn-off", false, "turn permanent access off")
		fs.StringVar(&pipe, "pipe", "", "the session's pipe (set by the service)")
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
	dir := service.PipeRegistry()
	if turnOff {
		return turnOffFlow(lang, turnOffDepsFor(sid, dir))
	}
	if !service.ValidPipeName(sid, pipe) {
		pipe = "" // look it up
	}
	return runPart(lang, sid, pipe, dir)
}

// dialService connects to the pipe name if its server is the RemoteHelp
// service.
func dialService(ctx context.Context, name string) (transport.MsgConn, error) {
	return service.DialPipe(ctx, name, service.ServicePID)
}

// turnOffDepsFor are the real turnOffFlow collaborators in session sid.
func turnOffDepsFor(sid uint32, dir service.PipeDirectory) turnOffDeps {
	return turnOffDeps{
		servicePID: service.ServicePID,
		lookup:     func() (string, error) { return dir.Lookup(sid) },
		dial:       dialService,
		turnOff:    agent.TurnOff,
		ask: func(text string) bool {
			return winui.MessageBox(nil, title, text, turnOffQuestionFlags) == winui.IDYes
		},
		tell: func(text string, flags uint32) {
			winui.MessageBox(nil, title, text, flags|winui.MBSetForeground)
		},
	}
}

// runPart is the session part of session sid; pipe is its pipe's name from
// the command line ("": look it up in dir).
func runPart(lang string, sid uint32, pipe string, dir service.PipeDirectory) int {
	// The tray windows belong to this thread; their Loops must run on it.
	runtime.LockOSThread()
	c := connectPart(lang, partDeps{
		pipe:       pipe,
		lookup:     func() (string, error) { return dir.Lookup(sid) },
		dial:       dialService,
		servicePID: service.ServicePID,
		fallback: func(reason string, stop <-chan struct{}) error {
			f, err := agent.NewFallbackUI(lang, reason, func() {
				runtime.LockOSThread()
				defer runtime.UnlockOSThread()
				turnOffFlow(lang, turnOffDepsFor(sid, dir))
			})
			if err != nil {
				return err
			}
			go func() {
				<-stop
				f.Close()
			}()
			f.Loop()
			return nil
		},
		firstWait: partDial,
		retry:     fallbackRetry,
		retryWait: fallbackDial,
	})
	if c == nil {
		return 1 // the service starts the part again
	}
	defer c.Close()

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

// partDeps are connectPart's collaborators.
type partDeps struct {
	pipe       string                 // the name from the command line ("": look it up)
	lookup     func() (string, error) // the published name of the session's pipe
	dial       func(ctx context.Context, name string) (transport.MsgConn, error)
	servicePID func() (uint32, error)
	// fallback shows the fallback tray, saying reason, until stop is
	// closed; an error means it could not be shown.
	fallback func(reason string, stop <-chan struct{}) error

	firstWait        time.Duration // the first try waits this long for the pipe
	retry, retryWait time.Duration // then, with the fallback: every retry, waiting retryWait
}

// connectPart connects the session part to the RemoteHelp service: the
// pipe named on the command line (else the published one), waiting up to
// firstWait. If that fails while the service is not installed, there is
// nothing to show: nil. If it is installed, permanent access may be on, so
// the client must still see it: the fallback tray says so (with what
// failed) while connectPart tries the published name (a restarted pipe has
// a new one) every retry, until a verified service answers (that
// connection is returned and the part runs as usual) or the service is
// gone (nil).
func connectPart(lang string, d partDeps) transport.MsgConn {
	try := func(name string, wait time.Duration) (transport.MsgConn, error) {
		if name == "" {
			n, err := d.lookup()
			if err != nil {
				return nil, err
			}
			name = n
		}
		ctx, cancel := context.WithTimeout(context.Background(), wait)
		defer cancel()
		return d.dial(ctx, name)
	}
	c, err := try(d.pipe, d.firstWait)
	if err == nil {
		return c
	}
	if _, perr := d.servicePID(); errors.Is(perr, service.ErrNoService) {
		return nil
	}
	stop, quit, done := make(chan struct{}), make(chan struct{}), make(chan struct{})
	var got transport.MsgConn
	go func() {
		defer close(done)
		defer close(stop)
		for {
			select {
			case <-quit:
				return
			case <-time.After(d.retry):
			}
			if _, perr := d.servicePID(); errors.Is(perr, service.ErrNoService) {
				return
			}
			if c, err := try("", d.retryWait); err == nil {
				got = c
				return
			}
		}
	}()
	if ferr := d.fallback(connReason(lang, err), stop); ferr != nil {
		close(quit)
		<-done
		if got != nil {
			got.Close()
		}
		return nil
	}
	<-done
	return got
}

// connReason says in lang why the service could not be reached.
func connReason(lang string, err error) string {
	switch {
	case errors.Is(err, service.ErrWrongServer):
		return i18n.T(lang, "conn_wrong_server")
	case errors.Is(err, service.ErrNoPipe), errors.Is(err, context.DeadlineExceeded):
		return i18n.T(lang, "conn_no_pipe")
	}
	return i18n.T(lang, "conn_failed")
}

// turnOffDeps are turnOffFlow's collaborators.
type turnOffDeps struct {
	servicePID func() (uint32, error)
	lookup     func() (string, error) // the session's published pipe
	dial       func(ctx context.Context, name string) (transport.MsgConn, error)
	turnOff    func(ctx context.Context, c transport.MsgConn, confirm func(supporter string) bool) (string, bool, error)
	ask        func(text string) bool          // a Yes/No question, No the default
	tell       func(text string, flags uint32) // a message
}

// turnOffFlow is `agent --turn-off`: no RemoteHelp service means permanent
// access is not on, and there is nothing to do; otherwise it connects to
// the service over this session's pipe (its published name), asks
// turn_off_q with the supporter's name, and turns permanent access off.
// Everything that fails is told in plain words; a service that is running
// but can't be reached (no pipe published, or another program answers)
// names the problem instead of "not responding".
func turnOffFlow(lang string, d turnOffDeps) int {
	failed := func(key string) int {
		d.tell(i18n.T(lang, key), winui.MBIconError)
		return 1
	}
	unreachable := func(err error) int {
		d.tell(i18n.Tf(lang, "turn_off_unreachable", connReason(lang, err)), winui.MBIconError)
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
	name, err := d.lookup()
	if err != nil {
		return unreachable(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), turnOffDial)
	c, err := d.dial(ctx, name)
	cancel()
	if err != nil {
		return unreachable(err)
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
