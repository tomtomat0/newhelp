package service

import (
	"context"
	"encoding/json"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/textsafe"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// queueSize is how many notifications may wait for a slow part before it
// is dropped.
const queueSize = 256

// part is one connection from a session part.
type part struct {
	session uint32
	lc      *link.Conn
	out     chan outMsg   // notifications, written in order by writer
	flushed chan struct{} // closed when writer is done

	mu      sync.Mutex
	kind    string // "" until part_hello
	idle    int64  // last idle report, -1 none
	idleAt  time.Time
	outShut bool
}

type outMsg struct {
	typ     string
	body    any
	barrier chan struct{} // instead of a message: closed once the ones before it are sent
}

// writer sends the queued notifications, then closes the connection.
func (p *part) writer() {
	defer close(p.flushed)
	defer p.lc.Close()
	for m := range p.out {
		if m.barrier != nil {
			close(m.barrier)
			continue
		}
		if p.lc.Notify(m.typ, m.body) != nil {
			// Drain so senders never block.
			for range p.out {
			}
			return
		}
	}
}

// notify queues a notification; a part that can't keep up is closed.
func (p *part) notify(typ string, body any) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.outShut {
		return
	}
	select {
	case p.out <- outMsg{typ: typ, body: body}:
	default:
		p.outShut = true
		close(p.out)
		p.lc.Close()
	}
}

// request sends a request to the part after the notifications queued
// before it, so the part sees them in order.
func (p *part) request(ctx context.Context, typ string, body any) (proto.Envelope, error) {
	b := make(chan struct{})
	p.mu.Lock()
	queued := false
	if !p.outShut {
		select {
		case p.out <- outMsg{barrier: b}:
			queued = true
		default:
		}
	}
	p.mu.Unlock()
	if !queued {
		return proto.Envelope{}, link.ErrClosed
	}
	select {
	case <-b:
	case <-p.lc.Done():
		return proto.Envelope{}, link.ErrClosed
	case <-ctx.Done():
		return proto.Envelope{}, ctx.Err()
	}
	return p.lc.Request(ctx, typ, body)
}

// closeAfterFlush closes the connection once the queued notifications are
// sent.
func (p *part) closeAfterFlush() {
	p.mu.Lock()
	defer p.mu.Unlock()
	if !p.outShut {
		p.outShut = true
		close(p.out)
	}
}

func (p *part) getKind() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.kind
}

// idleSec is the client's idle time now, -1 if the part has not said.
func (p *part) idleSec(now time.Time) int64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.idle < 0 {
		return -1
	}
	return p.idle + int64(now.Sub(p.idleAt)/time.Second)
}

// ServePart serves one session part connection (already verified to come
// from the installed helper.exe in session sessionID) until it closes, ctx
// ends or the service stops. The first message must be part_hello; a
// turn_off connection may then only send turn_off.
func (s *Service) ServePart(ctx context.Context, sessionID uint32, c transport.MsgConn) {
	p := &part{session: sessionID, out: make(chan outMsg, queueSize), flushed: make(chan struct{}), idle: -1}
	p.lc = link.NewConn(c, func(ctx context.Context, env proto.Envelope) (string, any) {
		return s.handlePart(ctx, p, env)
	})
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		c.Close()
		return
	}
	s.conns[p] = true
	s.mu.Unlock()
	go p.writer()

	p.lc.Run(ctx)
	p.closeAfterFlush()

	s.mu.Lock()
	delete(s.conns, p)
	wasPart := s.parts[p]
	delete(s.parts, p)
	s.mu.Unlock()
	if wasPart {
		s.presenceChanged()
	}
}

// handlePart handles one message from a part (on its reader goroutine).
func (s *Service) handlePart(ctx context.Context, p *part, env proto.Envelope) (string, any) {
	switch kind := p.getKind(); {
	case kind == "":
		var h link.PartHello
		if env.Type != link.TPartHello || json.Unmarshal(env.Body, &h) != nil ||
			(h.Kind != link.KindPart && h.Kind != link.KindTurnOff) {
			p.lc.Close()
			return "", nil
		}
		p.mu.Lock()
		p.kind = h.Kind
		p.mu.Unlock()
		if h.Kind == link.KindPart {
			// Checked and registered at once: a turn-off either finds it
			// among the parts (and tells it off) or has happened already.
			s.mu.Lock()
			off := s.off
			if !off {
				s.parts[p] = true
			}
			s.mu.Unlock()
			if off {
				// Permanent access is off already (the service is going): a
				// part started now must not show "Tom can connect".
				p.notify(link.TOff, nil)
				return "", nil
			}
			s.presenceChanged()
		}
		p.notify(link.TStatus, s.status())
		if h.Kind == link.KindPart {
			s.retryDirty()
			s.offerSummary()
		}
		return "", nil
	case kind == link.KindTurnOff && env.Type != link.TTurnOff:
		p.lc.Close()
		return "", nil
	}

	switch env.Type {
	case link.TTurnOff:
		s.turnOffFrom(p, env.ID)
		return "", nil
	case link.TEndSession:
		var e link.EndSession
		json.Unmarshal(env.Body, &e)
		s.endAtPC()
		if e.TurnOff {
			// Acked once device.json is gone, or answered with an error.
			s.turnOffFrom(p, env.ID)
			return "", nil
		}
		return link.TAck, nil
	case link.TScreenToggle:
		var t link.ScreenToggle
		json.Unmarshal(env.Body, &t)
		s.screenToggle(p, t.On)
		return link.TAck, nil
	case link.TIdle:
		var i link.Idle
		if json.Unmarshal(env.Body, &i) == nil && i.Sec >= 0 {
			p.mu.Lock()
			p.idle, p.idleAt = i.Sec, s.d.Now()
			p.mu.Unlock()
		}
		return "", nil
	}
	return link.TError, proto.Error{Message: "unknown message type"}
}

// status is the status every part is told.
func (s *Service) status() link.Status {
	st, _ := s.state()
	out := link.Status{Lang: st.Lang}
	if st.Pairing != nil {
		out.Supporter = textsafe.Cut(st.Pairing.SupporterName, maxName)
		out.ScreenOn = st.Pairing.ScreenAway
	}
	if ps := s.current(); ps != nil {
		ps.status(&out)
	}
	return out
}

func (s *Service) broadcastStatus() { s.broadcast(link.TStatus, s.status()) }

// broadcast queues a notification for every part.
func (s *Service) broadcast(typ string, body any) {
	s.mu.Lock()
	ps := make([]*part, 0, len(s.parts))
	for p := range s.parts {
		ps = append(ps, p)
	}
	s.mu.Unlock()
	for _, p := range ps {
		p.notify(typ, body)
	}
}

// consolePart is the part connected in session id, nil if none.
func (s *Service) consolePart(id uint32) *part {
	s.mu.Lock()
	defer s.mu.Unlock()
	for p := range s.parts {
		if p.session == id {
			return p
		}
	}
	return nil
}

// unlockedConsolePart is the console session's part if its screen is
// unlocked: the client is at the PC.
func (s *Service) unlockedConsolePart() *part {
	id, ok := s.d.Sessions.Console()
	if !ok || s.d.Sessions.Locked(id) {
		return nil
	}
	return s.consolePart(id)
}

func (s *Service) clientPresent() bool { return s.unlockedConsolePart() != nil }

// presenceChanged measures the running session's presence anew.
func (s *Service) presenceChanged() {
	present := s.clientPresent()
	if ps := s.current(); ps != nil {
		ps.mark(present, s.d.Now())
	}
}

// SessionEvent reports a session change from Windows.
func (s *Service) SessionEvent(kind EventKind, sessionID uint32) {
	s.retryDirty()
	switch kind {
	case Logon:
		s.startLauncher(sessionID)
	case Logoff:
		s.stopLauncher(sessionID)
	}
	s.presenceChanged()
	if kind == Unlock || kind == Logon {
		s.offerSummary()
	}
}

// launcher keeps the session part running in one session.
type launcher struct {
	id   uint32
	stop chan struct{}
	once sync.Once

	mu     sync.Mutex
	proc   Proc
	killed bool
}

func (l *launcher) stopRelaunch() { l.once.Do(func() { close(l.stop) }) }

func (l *launcher) stopped() bool {
	select {
	case <-l.stop:
		return true
	default:
		return false
	}
}

// kill kills the running part, and any started after.
func (l *launcher) kill() {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.killed = true
	if l.proc != nil {
		l.proc.Kill()
	}
}

func (l *launcher) setProc(p Proc) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.proc = p
	if p != nil && l.killed {
		p.Kill()
	}
}

func (s *Service) startLauncher(id uint32) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.running || s.closed || s.off || s.launchers[id] != nil {
		return
	}
	l := &launcher{id: id, stop: make(chan struct{})}
	s.launchers[id] = l
	s.live[l] = true
	s.launchWG.Add(1)
	go s.runLauncher(l)
}

func (s *Service) stopLauncher(id uint32) {
	s.mu.Lock()
	l := s.launchers[id]
	delete(s.launchers, id)
	s.mu.Unlock()
	if l != nil {
		l.stopRelaunch()
	}
}

// runLauncher starts the part and restarts it when it exits: after 2 s,
// doubling to 5 minutes, back to 2 s once a part ran 10 minutes.
func (s *Service) runLauncher(l *launcher) {
	defer s.launchWG.Done()
	defer func() {
		s.mu.Lock()
		delete(s.live, l)
		s.mu.Unlock()
	}()
	backoff := relaunchMin
	for !l.stopped() {
		if p, err := s.d.Launcher.Launch(l.id); err == nil {
			started := s.d.Now()
			l.setProc(p)
			p.Wait()
			l.setProc(nil)
			if s.d.Now().Sub(started) >= relaunchOK {
				backoff = relaunchMin
			}
		}
		if l.stopped() {
			return
		}
		select {
		case <-l.stop:
			return
		case <-s.d.After(backoff):
		}
		backoff = min(backoff*2, relaunchMax)
	}
}
