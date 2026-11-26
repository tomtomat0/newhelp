// Package service is the RemoteHelp service (LocalSystem) of a PC with
// permanent access: it keeps the device connection to the relay, runs
// permanent sessions with the paired supporter through helper.Serve, and
// talks to the session part (the tray, banner and prompts in each logged-on
// user's session) over a link.Conn per session. It is portable: the Windows
// service shell, WTS and the named pipes (Task 9) plug in behind Sessions,
// Launcher and ServePart.
package service

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// ErrNotPaired is returned by Run when the PC has no pairing (device.json
// is gone or was never written): the service shell then removes itself.
var ErrNotPaired = errors.New("service: permanent access is not set up")

// Relay is the PC's side of the relay for one device state.
type Relay interface {
	// Connect opens the device connection (relay.ErrUnknownDevice if the
	// relay does not know the device).
	Connect(ctx context.Context) (Incoming, error)
	// Session opens the device's end of a session for a token from Next.
	Session(ctx context.Context, token string) (transport.MsgConn, error)
	// Forget asks the relay to drop the device.
	Forget(ctx context.Context) error
}

// Incoming is an open device connection.
type Incoming interface {
	// Next waits for a supporter and returns the session token.
	Next(ctx context.Context) (string, error)
	Close() error
}

// Sessions are the PC's Windows sessions (WTS). Its methods are called from
// any goroutine, also while a screenshot is taken, so they must be safe for
// concurrent use and quick.
type Sessions interface {
	// Interactive lists the sessions with a logged-on user.
	Interactive() []uint32
	// Console is the active console session, if a user is logged on there.
	Console() (id uint32, ok bool)
	// User is the user logged on in session id.
	User(id uint32) (proto.ConsoleUser, error)
	// Locked reports whether session id's screen is locked.
	Locked(id uint32) bool
}

// Launcher starts the session part in a session.
type Launcher interface {
	Launch(sessionID uint32) (Proc, error)
}

// Proc is a running session part. Kill may be called while Wait waits.
type Proc interface {
	Wait() error
	Kill() error
}

// EventKind is a session change the service shell reports.
type EventKind int

const (
	Logon EventKind = iota
	Logoff
	Lock
	Unlock
)

// Deps are the service's collaborators.
type Deps struct {
	Store device.Store
	Lock  device.Lock
	// Summaries keeps summaries.json: {"v":1,"pending":[link.Summary…]}.
	Summaries device.JSONStore

	NewRelay func(device.State) Relay
	Sessions Sessions
	Launcher Launcher

	Exec       helper.Executor
	Classify   helper.Classifier
	SystemInfo func(context.Context) (json.RawMessage, error)
	// Info describes the PC for hello in lang (computer, OS, user
	// "NT AUTHORITY\SYSTEM"); the service adds the permanent-session fields.
	Info func(lang string) proto.Hello

	// Log gets each line of the client's activity log (must not block).
	Log func(line string)
	// Logf, if not nil, gets the service's own problems (a file that could
	// not be read or written), for a diagnostic log; never the client's.
	Logf func(format string, args ...any)
	// Remove removes the turn-off shortcut and deletes the service.
	Remove func() error

	// OnRelayReady, if not nil, is called each time the relay answers the
	// device connection (ready, or it refuses the device: unknown device or
	// bad key), and once when Run finds the PC not paired: the new version
	// after an update confirms with it that it works (update.Updater.Confirm).
	// It is called from the device loop, so it must be quick.
	OnRelayReady func()
	// Updater, if not nil, runs (Loop) while Run does; calling exit ends Run
	// with nil, as a turn-off does, so the service stops with exit code 0
	// and is not restarted. Loop returning by itself ends nothing. Run waits
	// for Loop to return before it returns. Leave it nil rather than set it
	// to a nil pointer.
	Updater interface {
		Loop(ctx context.Context, exit func())
	}

	// Now and After are the clock (nil: time.Now and time.After).
	Now   func() time.Time
	After func(time.Duration) <-chan time.Time
}

// Timing.
const (
	connectMin   = time.Second      // device connection backoff, doubling…
	connectMax   = time.Minute      // …to this
	unknownMin   = 15 * time.Second // the relay does not know the device: backoff, doubling…
	unknownMax   = 10 * time.Minute // …to this
	recentPair   = 10 * time.Minute // a pairing this recent may not be registered yet: unknownMin
	storeRetry   = time.Minute      // device.json could not be read
	stableAfter  = time.Minute      // a connection up this long resets the backoff
	relaunchMin  = 2 * time.Second  // session part restart backoff, doubling…
	relaunchMax  = 5 * time.Minute  // …to this
	relaunchOK   = 10 * time.Minute // a part up this long resets it
	partGrace    = 5 * time.Second  // parts get this long to exit before they are killed
	dialTimeout  = 30 * time.Second // relay session and pinned handshake
	allowTimeout = 120 * time.Second
	allowWindow  = 60 * time.Minute // a client End needs their Allow for this long
	captureWait  = 30 * time.Second
	forgetWait   = 10 * time.Second
	endWait      = 15 * time.Second // turn-off waits this long for the session to end
)

// Service is the permanent-access service. Make it with New.
type Service struct {
	d Deps

	storeMu sync.Mutex // serializes writes of device.json and summaries.json
	// Summary changes not in summaries.json yet (storeMu): a write failed,
	// or the file could not be read and is kept as it is.
	unsaved []link.Summary
	removed map[string]bool

	offMu   sync.Mutex // one turn-off at a time
	offDone chan struct{}

	exitOnce sync.Once
	exitDone chan struct{} // closed by the updater's exit

	mu        sync.Mutex
	st        device.State // the last state loaded
	hasState  bool
	lastEnd   time.Time // the client's last End
	endDirty  bool      // lastEnd is not in device.json yet
	running   bool      // Run has started
	closed    bool      // Run is shutting down or done
	off       bool      // turned off (device.json deleted)
	runCtx    context.Context
	stopLoop  context.CancelFunc
	cur       *psess               // the session holding the lock
	parts     map[*part]bool       // connected session parts (kind part)
	conns     map[*part]bool       // every connection, turn_off ones too
	launchers map[uint32]*launcher // by session, while it should be relaunched
	live      map[*launcher]bool   // every launcher still running
	showing   bool                 // a summary is on screen

	sessWG   sync.WaitGroup
	launchWG sync.WaitGroup
}

// New returns the service.
func New(d Deps) *Service {
	if d.Now == nil {
		d.Now = time.Now
	}
	if d.After == nil {
		d.After = time.After
	}
	return &Service{
		d:         d,
		offDone:   make(chan struct{}),
		exitDone:  make(chan struct{}),
		parts:     map[*part]bool{},
		conns:     map[*part]bool{},
		launchers: map[uint32]*launcher{},
		live:      map[*launcher]bool{},
		removed:   map[string]bool{},
	}
}

// Run runs the service until ctx ends or permanent access is turned off
// (nil). It returns ErrNotPaired at once, or later if device.json
// disappears, when there is no pairing. Session parts are started in every
// interactive session and get closed (and killed if they do not exit) when
// Run returns.
func (s *Service) Run(ctx context.Context) error {
	st, err := s.d.Store.Load()
	switch {
	case errors.Is(err, device.ErrNoState), err == nil && st.Pairing == nil:
		s.relayAnswered()
		return ErrNotPaired
	case err == nil:
		s.setState(st)
	}
	runCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	loopCtx, stopLoop := context.WithCancel(runCtx)
	defer stopLoop()

	s.mu.Lock()
	if s.running {
		s.mu.Unlock()
		return errors.New("service: Run called twice")
	}
	s.running, s.runCtx, s.stopLoop = true, runCtx, stopLoop
	s.mu.Unlock()

	for _, id := range s.d.Sessions.Interactive() {
		s.startLauncher(id)
	}
	loopErr := make(chan error, 1)
	go func() { loopErr <- s.deviceLoop(loopCtx, runCtx) }()
	updDone := make(chan struct{})
	if s.d.Updater != nil {
		go func() {
			defer close(updDone)
			s.d.Updater.Loop(runCtx, s.exit)
		}()
	} else {
		close(updDone)
	}

	loopDone := false
	select {
	case <-ctx.Done():
		err = nil
	case err = <-loopErr:
		loopDone = true
	case <-s.offDone:
		err = nil
	case <-s.exitDone:
		err = nil
	}
	if s.isOff() {
		// A turn-off is under way: let it finish (it removes the service).
		select {
		case <-s.offDone:
		case <-ctx.Done():
		}
		err = nil
	}
	cancel()
	if !loopDone {
		<-loopErr
	}
	<-updDone
	s.shutdown()
	return err
}

func (s *Service) setState(st device.State) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.st, s.hasState = st, true
	if st.LastClientEnd.After(s.lastEnd) {
		s.lastEnd = st.LastClientEnd
	}
}

func (s *Service) state() (device.State, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.st, s.hasState
}

func (s *Service) isOff() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.off
}

func (s *Service) logf(format string, args ...any) {
	if s.d.Logf != nil {
		s.d.Logf(format, args...)
	}
}

// retryDirty writes what an earlier write failed to keep: the client's End
// and pending summaries. It runs on every change (session event, part
// connect, session end, reconnect).
func (s *Service) retryDirty() {
	s.mu.Lock()
	dirty, t := s.endDirty, s.lastEnd
	s.mu.Unlock()
	if dirty {
		s.saveLastEnd(t)
	}
	s.flushSummaries()
}

func (s *Service) log(line string) {
	if s.d.Log != nil && line != "" {
		s.d.Log(line)
	}
}

// wait waits for d, false if ctx ends first.
func (s *Service) wait(ctx context.Context, d time.Duration) bool {
	select {
	case <-ctx.Done():
		return false
	case <-s.d.After(d):
		return true
	}
}

// shutdown ends what Run started: sessions (their ctx is cancelled), the
// part connections and the parts themselves.
func (s *Service) shutdown() {
	s.mu.Lock()
	s.closed = true
	var ls []*launcher
	for id, l := range s.launchers {
		ls = append(ls, l)
		delete(s.launchers, id)
	}
	s.mu.Unlock()
	for _, l := range ls {
		l.stopRelaunch()
	}
	s.sessWG.Wait()

	s.mu.Lock()
	var conns []*part
	for p := range s.conns {
		conns = append(conns, p)
	}
	s.mu.Unlock()
	for _, p := range conns {
		p.closeAfterFlush()
	}
	for _, p := range conns {
		<-p.flushed
	}

	exited := make(chan struct{})
	go func() {
		s.launchWG.Wait()
		close(exited)
	}()
	select {
	case <-exited:
		return
	case <-s.d.After(partGrace):
	}
	s.mu.Lock()
	ls = ls[:0]
	for l := range s.live {
		ls = append(ls, l)
	}
	s.mu.Unlock()
	for _, l := range ls {
		l.kill()
	}
	<-exited
}

// exit is the updater's way to end Run (with nil): it is about to replace
// the program.
func (s *Service) exit() { s.exitOnce.Do(func() { close(s.exitDone) }) }

// relayAnswered calls Deps.OnRelayReady.
func (s *Service) relayAnswered() {
	if s.d.OnRelayReady != nil {
		s.d.OnRelayReady()
	}
}
