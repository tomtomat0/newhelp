package service

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/textsafe"
)

// maxName is the most characters of the supporter's name the client sees.
const maxName = 80

// errNoPart is the capture error when nobody's session part runs.
var errNoPart = errors.New("the session part is not running")

// psess is one permanent session: the helper.UI that Serve talks to.
type psess struct {
	s         *Service
	supporter string // printable, cut
	lang      string
	cancel    context.CancelCauseFunc
	screenOn  atomic.Bool
	done      chan struct{} // closed once the session is over and its summary kept

	mu        sync.Mutex
	mode      proto.Mode
	connected bool // hello was sent
	ended     bool
	start     time.Time
	end       time.Time
	lines     []string // the newest maxLines
	dropped   int      // lines that made way
	// The client is "present" while an unlocked console part is connected.
	presentSince time.Time // zero while not present
	presentFor   time.Duration
	presentAtEnd bool
}

// serveSession runs one permanent session on ch, which has passed the
// pinned handshake.
func (s *Service) serveSession(ctx context.Context, ch helper.Chan, st device.State) {
	ps := &psess{
		s:         s,
		supporter: textsafe.Cut(st.Pairing.SupporterName, maxName),
		lang:      st.Lang,
		done:      make(chan struct{}),
	}
	ps.screenOn.Store(st.Pairing.ScreenAway)
	sctx, cancel := context.WithCancelCause(ctx)
	ps.cancel = cancel
	defer cancel(nil)

	deps := helper.Deps{
		Exec:       s.d.Exec,
		Classify:   s.d.Classify,
		UI:         ps,
		Info:       s.hello(st),
		Capture:    ps.capture,
		SystemInfo: s.d.SystemInfo,
		Now:        s.d.Now,
		After:      s.d.After,
		Log:        s.d.Log,
		Presence:   s.presence,
		Lock:       s.lockFor(ps),
	}
	helper.Serve(sctx, ch, st.Pairing.SupporterName, deps)
	s.sessionOver(ps)
	close(ps.done)
}

// lockFor is Deps.Lock for ps: the PC's session lock, and ps becomes the
// current session while it holds it. Only a taken lock is a
// *helper.BusyError ("someone else is connected"); a lock that fails (an
// unsafe data folder, for example) refuses the session with an error of its
// own (see helper.Serve).
func (s *Service) lockFor(ps *psess) func() (func(), error) {
	return func() (func(), error) {
		release, ok, err := s.d.Lock.TryLock()
		switch {
		case err != nil:
			return nil, fmt.Errorf("service: session lock: %w", err)
		case !ok:
			return nil, &helper.BusyError{} // only the supporter is told: no name needed
		}
		s.mu.Lock()
		if s.off || s.closed {
			s.mu.Unlock()
			release()
			// Refused as busy, as before: the connection goes with the
			// turn-off moments later.
			return nil, &helper.BusyError{}
		}
		s.cur = ps
		s.mu.Unlock()
		return func() {
			s.mu.Lock()
			if s.cur == ps {
				s.cur = nil
			}
			s.mu.Unlock()
			release()
		}, nil
	}
}

func (s *Service) current() *psess {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.cur
}

// hello is the hello for a permanent session now.
func (s *Service) hello(st device.State) proto.Hello {
	var h proto.Hello
	if s.d.Info != nil {
		h = s.d.Info(st.Lang)
	}
	h.Permanent = true
	h.ScreenAway = st.Pairing.ScreenAway
	h.IdleSec = -1
	if id, ok := s.d.Sessions.Console(); ok {
		if u, err := s.d.Sessions.User(id); err == nil {
			h.ConsoleUser = &u
		}
		h.Locked = s.d.Sessions.Locked(id)
		if p := s.consolePart(id); p != nil {
			h.IdleSec = p.idleSec(s.d.Now())
		}
	}
	return h
}

// presence is Deps.Presence: called on the session's worker, so only quick
// Sessions calls.
func (s *Service) presence() helper.Presence {
	id, ok := s.d.Sessions.Console()
	switch {
	case !ok:
		return helper.PresenceNobody
	case s.d.Sessions.Locked(id):
		return helper.PresenceLocked
	}
	return helper.PresenceUser
}

// loggedIn reports whether anyone is logged on at the PC.
func (s *Service) loggedIn() bool {
	if _, ok := s.d.Sessions.Console(); ok {
		return true
	}
	return len(s.d.Sessions.Interactive()) > 0
}

// requestPart sends a request to p, giving up after d.
func (s *Service) requestPart(ctx context.Context, p *part, d time.Duration, typ string, body any) (proto.Envelope, error) {
	rctx, cancel := context.WithCancel(ctx)
	defer cancel()
	timeout := s.d.After(d)
	go func() {
		select {
		case <-timeout:
			cancel()
		case <-rctx.Done():
		}
	}()
	return p.request(rctx, typ, body)
}

// AskAllow lets the session in without asking, unless the client ended a
// session less than an hour ago and someone is logged on: then the unlocked
// console's part asks them (no answer in 2 minutes is no), and with the
// screen locked or no part there it is no at once.
func (ps *psess) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	s := ps.s
	ps.mu.Lock()
	ps.mode = mode
	ps.mu.Unlock()
	s.mu.Lock()
	last := s.lastEnd
	s.mu.Unlock()
	if last.IsZero() || s.d.Now().Sub(last) >= allowWindow || !s.loggedIn() {
		return true
	}
	p := s.unlockedConsolePart()
	if p == nil {
		return false
	}
	env, err := s.requestPart(ctx, p, allowTimeout, link.TAskAllow, link.AskAllow{Supporter: ps.supporter, Mode: mode})
	if err != nil || env.Type != link.TAnswer {
		return false
	}
	var a link.Answer
	return json.Unmarshal(env.Body, &a) == nil && a.Yes
}

// Activity sends the line to every part and keeps it for the summary.
func (ps *psess) Activity(kind helper.ActivityKind, detail string) {
	s := ps.s
	now := s.d.Now()
	ps.mu.Lock()
	mode := ps.mode
	ps.mu.Unlock()
	if kind == helper.ActConnected {
		ps.mu.Lock()
		ps.connected, ps.start = true, now
		ps.mu.Unlock()
		s.presenceChanged()
		s.broadcastStatus()
	}
	line := helper.ActivityLine(ps.lang, mode, ps.supporter, kind, detail)
	if line == "" {
		return
	}
	line = now.Format("15:04") + "  " + line
	ps.mu.Lock()
	ps.lines = append(ps.lines, line)
	if len(ps.lines) > maxLines {
		ps.dropped += len(ps.lines) - maxLines
		ps.lines = append([]string(nil), ps.lines[len(ps.lines)-maxLines:]...)
	}
	ps.mu.Unlock()
	s.broadcast(link.TActivity, link.Activity{Line: line})
}

// Ended marks the session's end for the summary rule.
func (ps *psess) Ended(reason string) {
	present := ps.s.clientPresent()
	ps.mu.Lock()
	defer ps.mu.Unlock()
	ps.markLocked(present, ps.s.d.Now())
	ps.ended, ps.end, ps.presentAtEnd = true, ps.s.d.Now(), present
}

func (ps *psess) ScreenViewOn() bool { return ps.screenOn.Load() }

// AskScreenView asks the console's part.
func (ps *psess) AskScreenView(ctx context.Context, supporter, note string) bool {
	s := ps.s
	p := s.unlockedConsolePart()
	if p == nil {
		return false
	}
	env, err := p.request(ctx, link.TAskScreen, link.AskScreen{Supporter: ps.supporter, Note: textsafe.Cut(note, maxName)})
	if err != nil || env.Type != link.TAnswer {
		return false
	}
	var a link.Answer
	if json.Unmarshal(env.Body, &a) != nil || !a.Yes {
		return false
	}
	ps.screenOn.Store(true)
	s.broadcastStatus()
	return true
}

func (ps *psess) ModeChanged(mode proto.Mode) {
	ps.mu.Lock()
	ps.mode = mode
	ps.mu.Unlock()
	ps.s.broadcastStatus()
}

// capture is Deps.Capture: the console part takes the picture.
func (ps *psess) capture(ctx context.Context) (proto.Image, error) {
	s := ps.s
	p := s.unlockedConsolePart()
	if p == nil {
		return proto.Image{}, errNoPart
	}
	env, err := s.requestPart(ctx, p, captureWait, link.TCapture, nil)
	if err != nil {
		if errors.Is(err, context.Canceled) && ctx.Err() == nil {
			return proto.Image{}, errors.New("the session part did not answer")
		}
		return proto.Image{}, err
	}
	var img proto.Image
	if env.Type != link.TImage || json.Unmarshal(env.Body, &img) != nil {
		return proto.Image{}, fmt.Errorf("the session part sent %s", env.Type)
	}
	return img, nil
}

// markLocked notes whether the client is present from now on (ps.mu held).
func (ps *psess) markLocked(present bool, now time.Time) {
	if !ps.connected || ps.ended {
		return
	}
	if !ps.presentSince.IsZero() {
		ps.presentFor += now.Sub(ps.presentSince)
		ps.presentSince = time.Time{}
	}
	if present {
		ps.presentSince = now
	}
}

func (ps *psess) mark(present bool, now time.Time) {
	ps.mu.Lock()
	defer ps.mu.Unlock()
	ps.markLocked(present, now)
}

// status is the session's part of a status (connected, mode, screen view).
func (ps *psess) status(st *link.Status) {
	ps.mu.Lock()
	defer ps.mu.Unlock()
	if ps.connected && !ps.ended {
		st.Connected, st.Mode = true, ps.mode
		st.ScreenOn = ps.screenOn.Load()
	}
}

// endAtPC ends the session because the client asked.
func (s *Service) endAtPC() {
	ps := s.current()
	if ps == nil {
		return
	}
	now := s.d.Now()
	s.mu.Lock()
	s.lastEnd = now
	s.mu.Unlock()
	ps.cancel(helper.EndReason(proto.ReasonEndedAtPC))
	s.saveLastEnd(now)
}

// saveLastEnd writes the client's End to device.json, unless turned off.
// If that fails, the End stays marked dirty and retryDirty writes it on the
// next change; until then the service keeps it in memory, so the Allow rule
// holds as long as the service runs.
func (s *Service) saveLastEnd(t time.Time) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	if s.isOff() {
		s.setEndDirty(t, false)
		return
	}
	st, err := s.d.Store.Load()
	switch {
	case errors.Is(err, device.ErrNoState):
		s.setEndDirty(t, false) // nothing to keep it for
		return
	case err == nil:
		if st.LastClientEnd.After(t) {
			t = st.LastClientEnd
		}
		st.LastClientEnd = t
		err = s.d.Store.Save(st)
	}
	if err != nil {
		s.logf("service: keeping the client's End (%s): %v", t.Format(time.RFC3339), err)
		s.setEndDirty(t, true)
		return
	}
	s.setEndDirty(t, false)
}

// setEndDirty notes whether the End at t still needs writing (a later End
// in memory stays dirty).
func (s *Service) setEndDirty(t time.Time, dirty bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if dirty || !s.lastEnd.After(t) {
		s.endDirty = dirty
	}
}

// screenToggle switches screen view for the session; only the unlocked
// console's part may switch it on.
func (s *Service) screenToggle(p *part, on bool) {
	ps := s.current()
	if ps == nil {
		return
	}
	if on && s.unlockedConsolePart() != p {
		return
	}
	ps.screenOn.Store(on)
	s.broadcastStatus()
}
