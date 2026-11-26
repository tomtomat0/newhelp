package service

import (
	"context"
	"errors"
	"slices"
	"sync"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/svc"

	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/transport"
)

const (
	// reconcileEvery is how often the shell checks the sessions against the
	// pipes it serves, for session changes whose event it missed.
	reconcileEvery = 30 * time.Second
	// stopHint is the wait hint while the service stops: a running
	// session is told it ends, parts get partGrace to exit.
	stopHint = 20 * time.Second
)

// RunService runs the service under the service control manager (the
// `service` role): New(d).Run with a pipe per interactive session, served
// with ServePart for the installed helper.exe's parts under the names in
// names (made up per session and served pipe, published through its
// directory, given to the parts by d.Launcher). If Run finds no pairing
// (ErrNotPaired), the service removes itself (d.Remove); after a turn-off
// Run has done that already. stopping, if not nil, is called once
// everything has ended, before the service reports it has stopped (to let
// the activity log write its last lines).
func RunService(d Deps, names *PipeTable, stopping func()) error {
	s := New(d)
	exe := install.ExePath(install.Windows())
	logf := d.Logf
	if logf == nil {
		logf = func(string, ...any) {}
	}
	names.logf = logf
	h := &handler{
		run:      s.Run,
		event:    s.SessionEvent,
		remove:   d.Remove,
		sessions: d.Sessions,
		closing:  stopping,
		logf:     logf,
		table:    names,
		pipes: func(ctx context.Context, id uint32, sid string) {
			err := servePipes(ctx, names.namer(id), PipeSDDL(sid), ClientCheck{Session: id, Image: exe},
				func(c transport.MsgConn) { s.ServePart(ctx, id, c) },
				pipeOpts{retry: pipeRetry, closeWait: partGrace, logf: logf})
			if err != nil && ctx.Err() == nil {
				logf("pipe of session %d: %v", id, err)
			}
		},
	}
	return svc.Run(install.ServiceName, h)
}

// handler is the svc.Handler. Session changes become Service.SessionEvent
// calls, and the shell keeps one pipe server per interactive session:
//
//	WTS_SESSION_LOGON 5                          → Logon (pipe started first)
//	WTS_SESSION_LOGOFF 6                         → Logoff (pipe stopped after)
//	WTS_SESSION_LOCK 7, UNLOCK 8                 → Lock, Unlock
//	WTS_CONSOLE/REMOTE_DISCONNECT 2, 4           → Lock (nobody sees the session)
//	WTS_CONSOLE/REMOTE_CONNECT 1, 3              → Logon for a session that has
//	                                               no pipe yet, else Unlock (presence
//	                                               and summaries checked again);
//	                                               nothing while nobody is logged on
//
// The session ID comes from the WTSSESSION_NOTIFICATION, which Windows
// only promises while its handler call lasts (svc hands it on later), so
// the shell does not rely on it alone: after a logon, connect or unlock
// and every 30 s it compares the interactive sessions with the pipes it
// serves, starting the missing ones (and restarting one whose user
// changed) and stopping those nobody is logged on to any more.
type handler struct {
	run      func(context.Context) error
	event    func(EventKind, uint32)
	remove   func() error
	sessions Sessions
	// table, if not nil, holds the session pipes' names: a new name is
	// made up for each pipe server before it starts (so the launcher has it
	// at once), and every name is withdrawn as the service starts and stops.
	table *PipeTable
	// pipes serves session id's pipe for the user sid until ctx ends.
	pipes   func(ctx context.Context, id uint32, sid string)
	closing func()
	logf    func(format string, args ...any)
	every   time.Duration // reconcile interval, 0: reconcileEvery

	served map[uint32]*servedPipe // the running pipe servers
	last   map[uint32]*servedPipe // each session's latest, maybe still ending
	wg     sync.WaitGroup
}

// servedPipe is a running pipe server.
type servedPipe struct {
	sid    string
	cancel context.CancelFunc
	done   chan struct{}
}

func (h *handler) Execute(args []string, r <-chan svc.ChangeRequest, s chan<- svc.Status) (bool, uint32) {
	s <- svc.Status{State: svc.StartPending}
	if h.logf == nil {
		h.logf = func(string, ...any) {}
	}
	h.served = map[uint32]*servedPipe{}
	h.last = map[uint32]*servedPipe{}
	if h.table != nil {
		h.table.clear() // names left by a service that did not stop cleanly
	}
	pipesCtx, stopPipes := context.WithCancel(context.Background())
	defer stopPipes()
	runCtx, stopRun := context.WithCancel(context.Background())
	defer stopRun()

	// Run starts the parts of the sessions there now; the shell only adds
	// their pipes.
	h.reconcile(pipesCtx, false)
	runDone := make(chan error, 1)
	go func() { runDone <- h.run(runCtx) }()
	s <- svc.Status{State: svc.Running, Accepts: svc.AcceptStop | svc.AcceptShutdown | svc.AcceptSessionChange}

	every := h.every
	if every <= 0 {
		every = reconcileEvery
	}
	tick := time.NewTicker(every)
	defer tick.Stop()

	stopping := false
	var err error
loop:
	for {
		select {
		case err = <-runDone:
			break loop
		case c := <-r:
			switch c.Cmd {
			case svc.Interrogate:
				s <- c.CurrentStatus
			case svc.Stop, svc.Shutdown:
				if !stopping {
					stopping = true
					s <- svc.Status{State: svc.StopPending, WaitHint: uint32(stopHint / time.Millisecond)}
					stopRun()
				}
			case svc.SessionChange:
				if !stopping {
					h.sessionChange(pipesCtx, c)
				}
			}
		case <-tick.C:
			if !stopping {
				h.reconcile(pipesCtx, true)
			}
		}
	}
	if !stopping {
		s <- svc.Status{State: svc.StopPending, WaitHint: uint32(stopHint / time.Millisecond)}
	}

	ssec, code := false, uint32(0)
	switch {
	case errors.Is(err, ErrNotPaired):
		if h.remove != nil {
			if rerr := h.remove(); rerr != nil {
				h.logf("permanent access is not set up, and the service could not remove itself: %v", rerr)
			}
		}
	case err != nil:
		h.logf("service stopped: %v", err)
		ssec, code = true, 1 // an error exit: the recovery actions restart the service
	}
	stopPipes()
	h.wg.Wait()
	if h.table != nil {
		h.table.clear()
	}
	if h.closing != nil {
		h.closing()
	}
	return ssec, code
}

// sessionChange handles a SessionChange request.
func (h *handler) sessionChange(ctx context.Context, c svc.ChangeRequest) {
	if c.EventData == 0 {
		return
	}
	// EventData is a *WTSSESSION_NOTIFICATION (read without converting the
	// uintptr back, which vet rightly distrusts).
	id := (*(**windows.WTSSESSION_NOTIFICATION)(unsafe.Pointer(&c.EventData))).SessionID
	switch c.EventType {
	case windows.WTS_SESSION_LOGON:
		h.startSession(ctx, id, true)
		h.reconcile(ctx, true)
	case windows.WTS_SESSION_LOGOFF:
		h.stopSession(id)
	case windows.WTS_SESSION_LOCK:
		h.event(Lock, id)
	case windows.WTS_SESSION_UNLOCK:
		h.event(Unlock, id)
		h.reconcile(ctx, true)
	case windows.WTS_CONSOLE_DISCONNECT, windows.WTS_REMOTE_DISCONNECT:
		h.event(Lock, id)
	case windows.WTS_CONSOLE_CONNECT, windows.WTS_REMOTE_CONNECT:
		if h.served[id] != nil && slices.Contains(h.sessions.Interactive(), id) {
			if u, err := h.sessions.User(id); err == nil && u.SID == h.served[id].sid {
				h.event(Unlock, id)
				h.reconcile(ctx, true)
				return
			}
		}
		h.startSession(ctx, id, true)
		h.reconcile(ctx, true)
	}
}

// startSession serves session id's pipe if it is interactive (and tells
// the service about the logon if notify), restarting it if another user
// is logged on there now.
func (h *handler) startSession(ctx context.Context, id uint32, notify bool) {
	if !slices.Contains(h.sessions.Interactive(), id) {
		return
	}
	u, err := h.sessions.User(id)
	if err != nil || u.SID == "" {
		h.logf("session %d: no user for its pipe: %v", id, err)
		return
	}
	if cur := h.served[id]; cur != nil {
		if cur.sid == u.SID {
			return
		}
		h.stopSession(id) // a logoff the shell missed
	}
	h.startPipes(ctx, id, u.SID)
	if notify {
		h.event(Logon, id)
	}
}

// startPipes starts the session's pipe server, once its last one (which
// may still hold the name) has ended.
func (h *handler) startPipes(ctx context.Context, id uint32, sid string) {
	if h.table != nil {
		if _, err := h.table.fresh(id); err != nil {
			h.logf("session %d: pipe name: %v", id, err) // the server makes one up later
		}
	}
	pctx, cancel := context.WithCancel(ctx)
	sp := &servedPipe{sid: sid, cancel: cancel, done: make(chan struct{})}
	prev := h.last[id]
	h.served[id], h.last[id] = sp, sp
	h.wg.Add(1)
	go func() {
		defer h.wg.Done()
		defer close(sp.done)
		if prev != nil {
			<-prev.done
		}
		h.pipes(pctx, id, sid)
	}()
}

// stopSession tells the service about the logoff and stops the session's
// pipe server.
func (h *handler) stopSession(id uint32) {
	sp := h.served[id]
	h.event(Logoff, id)
	if sp != nil {
		delete(h.served, id)
		sp.cancel()
	}
}

// reconcile stops the pipes of sessions nobody is logged on to any more
// and starts those of interactive sessions that have none (or another
// user's).
func (h *handler) reconcile(ctx context.Context, notify bool) {
	for id := range h.served {
		if _, err := h.sessions.User(id); err != nil {
			h.stopSession(id)
		}
	}
	for _, id := range h.sessions.Interactive() {
		h.startSession(ctx, id, notify)
	}
}
