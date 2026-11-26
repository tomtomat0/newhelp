// Package servicetest has in-process fakes for the service's collaborators
// (sessions, launcher, store, lock, relay and a clock), for the service's
// own tests and the end-to-end tests. They touch nothing on the PC and are
// safe for concurrent use.
package servicetest

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"strconv"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// Clock is a fake clock: After's channels fire when Advance passes their
// time.
type Clock struct {
	mu     sync.Mutex
	now    time.Time
	timers []*timer
	waits  chan time.Duration
}

type timer struct {
	at time.Time
	d  time.Duration
	c  chan time.Time
}

// NewClock returns a clock at t.
func NewClock(t time.Time) *Clock {
	return &Clock{now: t, waits: make(chan time.Duration, 4096)}
}

// Now is the clock's time.
func (c *Clock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

// After returns a channel that gets the time once the clock has advanced
// by d. Every call's d is also sent on Waits (dropped if nobody reads).
func (c *Clock) After(d time.Duration) <-chan time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	t := &timer{at: c.now.Add(d), d: d, c: make(chan time.Time, 1)}
	if d <= 0 {
		t.c <- c.now
	} else {
		c.timers = append(c.timers, t)
	}
	select {
	case c.waits <- d:
	default:
	}
	return t.c
}

// Waits gets the duration of every After call, in order.
func (c *Clock) Waits() <-chan time.Duration { return c.waits }

// Advance moves the clock on by d, firing the timers that are due.
func (c *Clock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
	kept := c.timers[:0]
	for _, t := range c.timers {
		if !t.at.After(c.now) {
			t.c <- c.now
			continue
		}
		kept = append(kept, t)
	}
	c.timers = kept
}

// Pending is the number of timers of duration d that have not fired.
func (c *Clock) Pending(d time.Duration) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	n := 0
	for _, t := range c.timers {
		if t.d == d {
			n++
		}
	}
	return n
}

// WaitPending waits (real time, up to timeout) until at least n timers of
// duration d are pending.
func (c *Clock) WaitPending(d time.Duration, n int, timeout time.Duration) bool {
	end := time.Now().Add(timeout)
	for time.Now().Before(end) {
		if c.Pending(d) >= n {
			return true
		}
		time.Sleep(time.Millisecond)
	}
	return false
}

// Sessions is a fake service.Sessions.
type Sessions struct {
	mu      sync.Mutex
	users   map[uint32]proto.ConsoleUser
	locked  map[uint32]bool
	console uint32
	hasCons bool
}

// NewSessions returns sessions with nobody logged on.
func NewSessions() *Sessions {
	return &Sessions{users: map[uint32]proto.ConsoleUser{}, locked: map[uint32]bool{}}
}

// Logon logs u on in session id; console makes it the console session.
func (s *Sessions) Logon(id uint32, u proto.ConsoleUser, console bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.users[id] = u
	s.locked[id] = false
	if console {
		s.console, s.hasCons = id, true
	}
}

// Logoff logs session id off.
func (s *Sessions) Logoff(id uint32) {
	s.mu.Lock()
	defer s.mu.Unlock()
	delete(s.users, id)
	delete(s.locked, id)
}

// SetLocked locks or unlocks session id's screen.
func (s *Sessions) SetLocked(id uint32, locked bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.locked[id] = locked
}

func (s *Sessions) Interactive() []uint32 {
	s.mu.Lock()
	defer s.mu.Unlock()
	var ids []uint32
	for id := range s.users {
		ids = append(ids, id)
	}
	slices.Sort(ids)
	return ids
}

func (s *Sessions) Console() (uint32, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.users[s.console]; !ok || !s.hasCons {
		return 0, false
	}
	return s.console, true
}

func (s *Sessions) User(id uint32) (proto.ConsoleUser, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	u, ok := s.users[id]
	if !ok {
		return proto.ConsoleUser{}, fmt.Errorf("servicetest: nobody in session %d", id)
	}
	return u, nil
}

func (s *Sessions) Locked(id uint32) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.locked[id]
}

// Launcher is a fake service.Launcher; every Launch is sent on Launched.
type Launcher struct {
	mu       sync.Mutex
	err      error
	procs    []*Proc
	launched chan *Proc
}

// NewLauncher returns a launcher whose launches succeed.
func NewLauncher() *Launcher { return &Launcher{launched: make(chan *Proc, 256)} }

// Fail makes later launches fail with err (nil: succeed).
func (l *Launcher) Fail(err error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.err = err
}

func (l *Launcher) Launch(id uint32) (service.Proc, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.err != nil {
		return nil, l.err
	}
	p := &Proc{Session: id, done: make(chan struct{})}
	l.procs = append(l.procs, p)
	l.launched <- p
	return p, nil
}

// Launched gets each started Proc.
func (l *Launcher) Launched() <-chan *Proc { return l.launched }

// Procs are all the Procs started so far.
func (l *Launcher) Procs() []*Proc {
	l.mu.Lock()
	defer l.mu.Unlock()
	return slices.Clone(l.procs)
}

// Proc is a fake session part: it runs until Exit or Kill.
type Proc struct {
	Session uint32
	done    chan struct{}
	once    sync.Once
	mu      sync.Mutex
	killed  bool
}

func (p *Proc) Wait() error {
	<-p.done
	return nil
}

func (p *Proc) Kill() error {
	p.mu.Lock()
	p.killed = true
	p.mu.Unlock()
	p.Exit()
	return nil
}

// Exit ends the process.
func (p *Proc) Exit() { p.once.Do(func() { close(p.done) }) }

// Killed reports whether Kill was called.
func (p *Proc) Killed() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.killed
}

// Exited reports whether the process has ended.
func (p *Proc) Exited() bool {
	select {
	case <-p.done:
		return true
	default:
		return false
	}
}

// Store is an in-memory device.Store and device.JSONStore. OnCall, if set,
// is called with each call's name ("Load", "Save", "Delete", "SaveJSON
// <name>", "LoadJSON <name>") before it is carried out.
type Store struct {
	OnCall func(call string)

	mu      sync.Mutex
	st      *device.State
	files   map[string][]byte
	loadErr error
	delErr  error
	saveErr error
	jsonErr map[string]error // "LoadJSON" / "SaveJSON"
}

// NewStore returns a store holding st (nil: none).
func NewStore(st *device.State) *Store {
	s := &Store{files: map[string][]byte{}, jsonErr: map[string]error{}}
	if st != nil {
		c := *st
		s.st = &c
	}
	return s
}

func (s *Store) call(name string) {
	if s.OnCall != nil {
		s.OnCall(name)
	}
}

// FailLoad makes Load fail with err (nil: work again).
func (s *Store) FailLoad(err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.loadErr = err
}

// FailSave makes Save fail with err (nil: work again).
func (s *Store) FailSave(err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.saveErr = err
}

// FailLoadJSON and FailSaveJSON make LoadJSON or SaveJSON fail with err
// (nil: work again).
func (s *Store) FailLoadJSON(err error) { s.failJSON("LoadJSON", err) }
func (s *Store) FailSaveJSON(err error) { s.failJSON("SaveJSON", err) }

func (s *Store) failJSON(method string, err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.jsonErr[method] = err
}

// File is the raw content of the JSON file name, nil if there is none.
func (s *Store) File(name string) []byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]byte(nil), s.files[name]...)
}

// SetFile replaces the JSON file name with raw bytes.
func (s *Store) SetFile(name string, b []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.files[name] = append([]byte(nil), b...)
}

// FailDelete makes Delete fail with err (nil: work again).
func (s *Store) FailDelete(err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.delErr = err
}

func (s *Store) Load() (device.State, error) {
	s.call("Load")
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.loadErr != nil {
		return device.State{}, s.loadErr
	}
	if s.st == nil {
		return device.State{}, device.ErrNoState
	}
	return *s.st, nil
}

func (s *Store) Save(st device.State) error {
	s.call("Save")
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.saveErr != nil {
		return s.saveErr
	}
	s.st = &st
	return nil
}

func (s *Store) Delete() error {
	s.call("Delete")
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.delErr != nil {
		return s.delErr
	}
	s.st = nil
	return nil
}

// State is the stored state, ok false if none.
func (s *Store) State() (device.State, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.st == nil {
		return device.State{}, false
	}
	return *s.st, true
}

func (s *Store) SaveJSON(name string, v any) error {
	s.call("SaveJSON " + name)
	b, err := json.Marshal(v)
	if err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.jsonErr["SaveJSON"]; err != nil {
		return err
	}
	s.files[name] = b
	return nil
}

func (s *Store) LoadJSON(name string, v any) error {
	s.call("LoadJSON " + name)
	s.mu.Lock()
	b, ok := s.files[name]
	err := s.jsonErr["LoadJSON"]
	s.mu.Unlock()
	if err != nil {
		return err
	}
	if !ok {
		return device.ErrNoState
	}
	return json.Unmarshal(b, v)
}

// Lock is a fake device.Lock. Hold makes it taken by someone else.
type Lock struct {
	mu    sync.Mutex
	held  bool
	other bool
	err   error
	tries int
}

// Fail makes TryLock fail with err (nil: works again).
func (l *Lock) Fail(err error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.err = err
}

// Hold makes the lock busy (another session holds it) or free again.
func (l *Lock) Hold(other bool) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.other = other
}

func (l *Lock) TryLock() (func(), bool, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.tries++
	if l.err != nil {
		return nil, false, l.err
	}
	if l.held || l.other {
		return nil, false, nil
	}
	l.held = true
	var once sync.Once
	return func() {
		once.Do(func() {
			l.mu.Lock()
			l.held = false
			l.mu.Unlock()
		})
	}, true, nil
}

// Held reports whether the service holds the lock.
func (l *Lock) Held() bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.held
}

// Tries is the number of TryLock calls.
func (l *Lock) Tries() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.tries
}

// Relay is a fake service.Relay: Call plays the supporter.
type Relay struct {
	// OnForget, if set, is called by Forget before it returns.
	OnForget func()

	mu          sync.Mutex
	connectErrs []error
	unknown     bool
	forgetErr   error
	connects    int
	forgets     int
	tokens      chan string
	conns       map[string]transport.MsgConn
	next        int
	open        *incoming
}

// NewRelay returns a relay that accepts the device.
func NewRelay() *Relay {
	return &Relay{tokens: make(chan string, 64), conns: map[string]transport.MsgConn{}}
}

// New is for Deps.NewRelay.
func (r *Relay) New(device.State) service.Relay { return r }

// FailConnect makes the next Connects fail with errs, one each, in order.
func (r *Relay) FailConnect(errs ...error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.connectErrs = append(r.connectErrs, errs...)
}

// SetUnknown makes the relay not know the device (Connect fails with
// relay.ErrUnknownDevice) until it is called with false: the supporter has
// not registered it yet.
func (r *Relay) SetUnknown(unknown bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.unknown = unknown
}

// FailForget makes Forget fail with err.
func (r *Relay) FailForget(err error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.forgetErr = err
}

// Connects and Forgets count the calls.
func (r *Relay) Connects() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.connects
}

func (r *Relay) Forgets() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.forgets
}

// Online reports whether the device connection is open.
func (r *Relay) Online() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.open != nil
}

// Drop closes the device connection as the relay would (Next fails with
// err).
func (r *Relay) Drop(err error) {
	r.mu.Lock()
	in := r.open
	r.mu.Unlock()
	if in != nil {
		in.fail(err)
	}
}

func (r *Relay) Connect(ctx context.Context) (service.Incoming, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.connects++
	if len(r.connectErrs) > 0 {
		err := r.connectErrs[0]
		r.connectErrs = r.connectErrs[1:]
		if err != nil {
			return nil, err
		}
	}
	if r.unknown {
		return nil, relay.ErrUnknownDevice
	}
	in := &incoming{r: r, done: make(chan struct{})}
	r.open = in
	return in, nil
}

func (r *Relay) Session(ctx context.Context, token string) (transport.MsgConn, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	c, ok := r.conns[token]
	if !ok {
		return nil, errors.New("servicetest: unknown token")
	}
	delete(r.conns, token)
	return c, nil
}

func (r *Relay) Forget(ctx context.Context) error {
	r.mu.Lock()
	r.forgets++
	err := r.forgetErr
	r.mu.Unlock()
	if r.OnForget != nil {
		r.OnForget()
	}
	return err
}

// Call joins a supporter to the device: it returns the supporter's end of
// the session, which the service gets with the next token.
func (r *Relay) Call() transport.MsgConn {
	dev, sup := transport.Pipe()
	r.mu.Lock()
	r.next++
	tok := "t" + strconv.Itoa(r.next)
	r.conns[tok] = dev
	r.mu.Unlock()
	r.tokens <- tok
	return sup
}

type incoming struct {
	r    *Relay
	done chan struct{}
	once sync.Once
	err  error
}

func (in *incoming) fail(err error) {
	in.once.Do(func() {
		in.err = err
		close(in.done)
		in.r.mu.Lock()
		if in.r.open == in {
			in.r.open = nil
		}
		in.r.mu.Unlock()
	})
}

func (in *incoming) Next(ctx context.Context) (string, error) {
	select {
	case tok := <-in.r.tokens:
		return tok, nil
	case <-in.done:
		return "", in.err
	case <-ctx.Done():
		return "", ctx.Err()
	}
}

func (in *incoming) Close() error {
	in.fail(io.EOF)
	return nil
}
