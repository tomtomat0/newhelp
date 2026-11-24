package supporter

import (
	"context"
	"fmt"
	"slices"
	"strconv"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// SessionInfo describes an open session.
type SessionInfo struct {
	ID, Computer, User, Mode string
	Started                  time.Time
}

// Manager keeps the supporter's open sessions under short IDs s1, s2, ….
type Manager struct {
	c *Client

	mu       sync.Mutex
	next     int
	sessions map[string]*managed
}

type managed struct {
	s       *Session
	n       int
	started time.Time
}

// NewManager returns a Manager that connects with c.
func NewManager(c *Client) *Manager {
	return &Manager{c: c, sessions: make(map[string]*managed)}
}

// Connect connects to the helpee showing code and returns the new session's ID.
func (m *Manager) Connect(ctx context.Context, code string) (string, proto.Hello, error) {
	s, err := m.c.Connect(ctx, code)
	if err != nil {
		return "", proto.Hello{}, err
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	m.next++
	id := "s" + strconv.Itoa(m.next)
	s.id = id
	m.sessions[id] = &managed{s: s, n: m.next, started: time.Now()}
	return id, s.Hello(), nil
}

// Get returns the session with ID id, or ErrUnknownSession. A session that
// has ended is forgotten and reported with ErrSessionEnded.
func (m *Manager) Get(id string) (*Session, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	ms := m.sessions[id]
	if ms == nil {
		return nil, fmt.Errorf("%w %q", ErrUnknownSession, id)
	}
	if ms.s.ended() {
		delete(m.sessions, id)
		return nil, fmt.Errorf("session %s: %w", id, ms.s.endedErr())
	}
	return ms.s, nil
}

// List returns the open sessions in the order they were connected. Sessions
// that have ended are forgotten.
func (m *Manager) List() []SessionInfo {
	m.mu.Lock()
	var open []*managed
	for id, ms := range m.sessions {
		if ms.s.ended() {
			delete(m.sessions, id)
			continue
		}
		open = append(open, ms)
	}
	m.mu.Unlock()
	slices.SortFunc(open, func(a, b *managed) int { return a.n - b.n })

	list := make([]SessionInfo, 0, len(open))
	for _, ms := range open {
		h := ms.s.Hello()
		list = append(list, SessionInfo{ID: ms.s.id, Computer: h.Computer, User: h.User, Mode: string(h.Mode), Started: ms.started})
	}
	return list
}

// End ends the session with ID id and forgets it. It returns
// ErrUnknownSession if there is no such session, and ErrSessionEnded (with
// the reason) if the session had already ended.
func (m *Manager) End(ctx context.Context, id string) error {
	m.mu.Lock()
	ms := m.sessions[id]
	delete(m.sessions, id)
	m.mu.Unlock()
	if ms == nil {
		return fmt.Errorf("%w %q", ErrUnknownSession, id)
	}
	if ms.s.ended() {
		ms.s.End(ctx) // waits for the reader to stop
		return fmt.Errorf("session %s: %w", id, ms.s.endedErr())
	}
	return ms.s.End(ctx)
}
