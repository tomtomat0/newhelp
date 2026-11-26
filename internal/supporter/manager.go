package supporter

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
)

// SessionInfo describes an open session.
type SessionInfo struct {
	ID, Computer, User, Mode string
	Started                  time.Time
}

// Manager keeps the supporter's open sessions under short IDs s1, s2, …,
// and their live feed.
type Manager struct {
	c    *Client
	feed *Feed

	mu       sync.Mutex
	next     int
	sessions map[string]*managed
}

type managed struct {
	s       *Session
	n       int
	started time.Time
}

// NewManager returns a Manager that connects with c, which it then owns:
// its sessions' events go to the Manager's feed.
func NewManager(c *Client) *Manager {
	c.feed = NewFeed()
	return &Manager{c: c, feed: c.feed, sessions: make(map[string]*managed)}
}

// Feed returns the live feed of every session's requests and their
// outcomes, connects, mode changes and ends, for the supporter to watch.
func (m *Manager) Feed() *Feed { return m.feed }

// Connect connects to target and returns the new session's ID: an 8-digit
// code the helpee read out (Client.Connect), or else the ID or the name
// (case-insensitively) of a paired PC (Client.ConnectDevice). Anything else
// is an *UnknownDeviceError naming the paired PCs, or for a target of only
// digits the code's error.
func (m *Manager) Connect(ctx context.Context, target string) (string, proto.Hello, error) {
	s, err := m.connect(ctx, target)
	if err != nil {
		return "", proto.Hello{}, err
	}
	m.mu.Lock()
	m.next++
	id := "s" + strconv.Itoa(m.next)
	s.id = id
	m.sessions[id] = &managed{s: s, n: m.next, started: time.Now()}
	m.mu.Unlock()
	hello := s.Hello()
	s.event(opConnect, "", "connected ("+string(hello.Mode)+")", false)
	go func() {
		<-s.done
		s.event(opEnd, "", "ended ("+s.endReason()+")", true)
	}()
	return id, hello, nil
}

func (m *Manager) connect(ctx context.Context, target string) (*Session, error) {
	_, _, codeErr := proto.ParseCode(target)
	if codeErr == nil {
		return m.c.Connect(ctx, target)
	}
	d, err := m.find(target)
	if err != nil {
		if errors.Is(err, ErrNoSuchDevice) && codeLike(target) {
			return nil, codeErr
		}
		return nil, err
	}
	return m.c.ConnectDevice(ctx, d)
}

// codeLike says s has only digits, spaces and dashes, with a digit: a
// mistyped code rather than a PC's name.
func codeLike(s string) bool {
	digit := false
	for _, r := range s {
		switch {
		case r >= '0' && r <= '9':
			digit = true
		case r != ' ' && r != '-':
			return false
		}
	}
	return digit
}

// find returns the paired PC whose ID or name is target, or an
// *UnknownDeviceError.
func (m *Manager) find(target string) (Device, error) {
	list, err := m.c.devices()
	if err != nil {
		return Device{}, err
	}
	d, err := list.Find(target)
	if !errors.Is(err, ErrNoSuchDevice) {
		return d, err
	}
	devs, err := list.List()
	if err != nil {
		return Device{}, fmt.Errorf("device list: %w", err)
	}
	ue := &UnknownDeviceError{Target: strings.TrimSpace(target)}
	for _, d := range devs {
		ue.Known = append(ue.Known, d.Name)
	}
	return Device{}, ue
}

// RequestPermanent asks to set up permanent access to session id's PC (see
// Session.RequestPermanent).
func (m *Manager) RequestPermanent(ctx context.Context, id, pcName, note string) (Device, proto.PairResult, error) {
	s, err := m.Get(id)
	if err != nil {
		return Device{}, proto.PairResult{}, err
	}
	return s.RequestPermanent(ctx, pcName, note)
}

// DeviceInfo is a paired PC with its state at the relay: Online, and when
// the relay last saw it connected; Registered is false for a PC the relay
// does not list (or when the relay could not be asked). RelayOnly marks a
// device the relay lists for this account that is not in the device list
// (such as a replaced PC's old registration): it can't be connected to, only
// removed by its ID.
type DeviceInfo struct {
	ID, Name   string
	Online     bool
	LastSeen   time.Time
	Registered bool
	RelayOnly  bool
}

// Line is the one-line text of the PC in a list, for the CLI and the AI
// agent alike: "<name>  <state>  <id>". relayDown says the relay could not
// be asked, so the state is unknown.
func (d DeviceInfo) Line(relayDown bool) string {
	state := "online"
	switch {
	case d.RelayOnly:
		return fmt.Sprintf("%s  relay only (no key on this PC; remove with supporter devices remove %s)  %s", d.Name, d.ID, d.ID)
	case relayDown:
		state = "state unknown"
	case !d.Registered:
		state = "not registered at the relay (set permanent access up again in a live session)"
	case !d.Online && d.LastSeen.IsZero():
		state = "offline"
	case !d.Online:
		state = "offline (last seen " + d.LastSeen.Local().Format("2006-01-02 15:04") + ")"
	}
	return fmt.Sprintf("%s  %s  %s", d.Name, state, d.ID)
}

// Devices returns the paired PCs in the device list with their state at the
// relay, then the devices only the relay lists (RelayOnly). If the relay
// can't be asked, it returns the device list without that state, and the
// error.
func (m *Manager) Devices(ctx context.Context) ([]DeviceInfo, error) {
	list, err := m.c.devices()
	if err != nil {
		return nil, err
	}
	devs, err := list.List()
	if err != nil {
		return nil, fmt.Errorf("device list: %w", err)
	}
	infos := make([]DeviceInfo, 0, len(devs))
	for _, d := range devs {
		infos = append(infos, DeviceInfo{ID: d.ID, Name: d.Name})
	}
	status, err := m.c.api().ListDevices(ctx)
	if err != nil {
		return infos, fmt.Errorf("could not get the PCs' state from the relay: %w", err)
	}
	local := make(map[string]int, len(infos))
	for i := range infos {
		local[infos[i].ID] = i
	}
	for _, st := range status {
		i, ok := local[st.ID]
		if !ok {
			infos = append(infos, DeviceInfo{ID: st.ID, Name: st.Name, RelayOnly: true})
			i = len(infos) - 1
		}
		infos[i].Online, infos[i].LastSeen, infos[i].Registered = st.Online, st.LastSeen, true
	}
	return infos, nil
}

// RemoveDevice removes the paired PC whose ID or name is target: first at
// the relay (one it does not know is fine), which ends a session with it and
// closes its connection, then from the device list. If the relay can't be
// asked, nothing is removed. A target that is not in the device list but is
// a device ID is removed at the relay only (a RelayOnly device; one the
// relay does not know either is ErrNoSuchDevice). Only the human supporter
// removes PCs (the CLI); the agent has no tool for it.
func (m *Manager) RemoveDevice(ctx context.Context, target string) error {
	d, err := m.find(target)
	var unknown *UnknownDeviceError
	if errors.As(err, &unknown) {
		if _, idErr := deviceID(unknown.Target); idErr == nil {
			return m.removeRelayOnly(ctx, unknown)
		}
	}
	if err != nil {
		return err
	}
	if err := m.c.api().RemoveDevice(ctx, d.ID); err != nil && !errors.Is(err, relay.ErrNoSuchDevice) {
		return fmt.Errorf("the relay did not remove %q (nothing was removed; try again): %w", d.Name, err)
	}
	list, err := m.c.devices()
	if err != nil {
		return err
	}
	if err := list.Remove(d.ID); err != nil && !errors.Is(err, ErrNoSuchDevice) {
		return err
	}
	return nil
}

// removeRelayOnly removes the device whose ID is unknown.Target at the
// relay; unknown is the error if the relay does not know it either.
func (m *Manager) removeRelayOnly(ctx context.Context, unknown *UnknownDeviceError) error {
	switch err := m.c.api().RemoveDevice(ctx, unknown.Target); {
	case errors.Is(err, relay.ErrNoSuchDevice):
		return unknown
	case err != nil:
		return fmt.Errorf("the relay did not remove %s (try again): %w", unknown.Target, err)
	}
	return nil
}

// StopCurrent stops the request in flight on session id (see
// Session.StopCurrent).
func (m *Manager) StopCurrent(ctx context.Context, id string) error {
	s, err := m.Get(id)
	if err != nil {
		return err
	}
	return s.StopCurrent(ctx)
}

// SetSupervised switches session id to Supervised (see
// Session.SetSupervised).
func (m *Manager) SetSupervised(ctx context.Context, id string) error {
	s, err := m.Get(id)
	if err != nil {
		return err
	}
	return s.SetSupervised(ctx)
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
