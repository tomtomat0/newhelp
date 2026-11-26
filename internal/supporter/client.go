// Package supporter is the supporter side of RemoteHelp: it connects to a
// helpee's PC with the code they read out, runs PowerShell there, reads and
// writes files, and takes screenshots. The decisions an AI agent must not
// make on its own — the session mode and approving changes — are put to the
// human supporter through an Approver.
package supporter

import (
	"context"
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
)

var (
	// ErrDenied means the helpee did not allow the session.
	ErrDenied = errors.New("the helpee did not allow the session")
	// ErrSessionEnded means the session is over (ended by either side, or
	// the connection was lost).
	ErrSessionEnded = errors.New("session ended")
	// ErrApprovalDeclined means the supporter did not approve a change.
	ErrApprovalDeclined = errors.New("the supporter did not approve this change")
	// ErrNoAnswer means the helpee did not answer the Allow prompt in time.
	ErrNoAnswer = errors.New("helpee did not answer")
	// ErrScreenViewOff means a screenshot was asked for while the helpee has
	// screen view off.
	ErrScreenViewOff = errors.New(proto.ErrScreenViewOff)
	// ErrUnknownSession means the Manager has no session with that ID.
	ErrUnknownSession = errors.New("unknown session")
	// ErrStopped means the supporter stopped the request with StopCurrent.
	ErrStopped = errors.New(proto.ErrStopped)
	// ErrHelperTooOld means the helper does not list a capability the call
	// needs; nothing was sent. The error is a *TooOldError naming it.
	ErrHelperTooOld = errors.New("this helper is too old for this")
)

// TooOldError is ErrHelperTooOld for capability Cap (a proto.Cap
// constant). For permanent_setup it is ErrNotSupported too.
type TooOldError struct{ Cap string }

// features are the capabilities in words, for TooOldError.Feature.
var features = map[string]string{
	proto.CapCancel:         "stopping a command",
	proto.CapSetMode:        "switching to Supervised",
	proto.CapFiles:          "file access",
	proto.CapScreenshot:     "screenshots",
	proto.CapSystemInfo:     "system info",
	proto.CapPermanentSetup: "permanent access",
	proto.CapPermanent:      "permanent sessions",
}

// Feature is the capability in words, such as "file access".
func (e *TooOldError) Feature() string {
	if f, ok := features[e.Cap]; ok {
		return f
	}
	return e.Cap
}

func (e *TooOldError) Error() string {
	return fmt.Sprintf("this helper is too old for %s (it does not list %q)", e.Feature(), e.Cap)
}

// Is makes errors.Is(err, ErrHelperTooOld) true, and errors.Is(err,
// ErrNotSupported) for permanent_setup.
func (e *TooOldError) Is(target error) bool {
	return target == ErrHelperTooOld || (target == ErrNotSupported && e.Cap == proto.CapPermanentSetup)
}

// need returns nil if the helper lists capability c (see proto.Hello.Has),
// else a *TooOldError for c. Every call that needs a capability checks it
// here before sending anything.
func (s *Session) need(c string) error {
	if s.Hello().Has(c) {
		return nil
	}
	return &TooOldError{Cap: c}
}

// SessionEndedError is ErrSessionEnded with the reason the session ended,
// such as "idle", "time limit", "helper closed" or "connection lost".
type SessionEndedError struct{ Reason string }

func (e *SessionEndedError) Error() string { return ErrSessionEnded.Error() + ": " + e.Reason }

// Is makes errors.Is(err, ErrSessionEnded) true.
func (e *SessionEndedError) Is(target error) bool { return target == ErrSessionEnded }

const (
	handshakeTimeout = time.Minute
	sendTimeout      = 30 * time.Second
	endTimeout       = 5 * time.Second
)

// helloTimeout bounds the wait for the helpee to allow the session;
// deviceHelloTimeout the same for a PC with permanent access, whose Allow
// prompt (when it asks at all) waits 120 s.
var (
	helloTimeout       = 2 * time.Minute
	deviceHelloTimeout = 150 * time.Second
)

// Approver puts decisions to the human supporter. ChooseMode is asked after
// the handshake and before the session is requested; Approve when the helper
// says a script or a file write needs approval; ConfirmPermanent before the
// helpee is asked to set up permanent access. An error counts as the safe
// answer: supervised mode, change declined, permanent access not set up.
type Approver interface {
	ChooseMode(ctx context.Context) (proto.Mode, error)
	Approve(ctx context.Context, a Approval) (bool, error)
	ConfirmPermanent(ctx context.Context, r PermanentRequest) (bool, error)
}

// Client connects to helpees through a relay.
type Client struct {
	RelayURL, Token string
	// Approver asks the human supporter; nil means supervised mode and every
	// change declined.
	Approver Approver
	// Audit receives one JSON line per request; nil means no audit log.
	Audit io.Writer
	// Key is the supporter's long-term key for permanent access. nil (as
	// in production) loads it with LoadOrCreateKey for each connect and
	// pairing, so a key imported meanwhile by another process is used.
	Key ed25519.PrivateKey
	// Devices is the list of paired PCs; nil means the default file
	// (LoadDevices). Every operation on it reads the file again.
	Devices *DeviceList
	// rest makes the relay's REST calls; nil is http.DefaultClient (tests
	// replace it).
	rest *http.Client

	auditMu sync.Mutex
	// feed gets the live feed's events; NewManager sets it, before any
	// session connects. nil means no feed.
	feed *Feed
}

// Session is a connected session with one helpee.
type Session struct {
	c     *Client
	ch    *secure.Channel
	hello proto.Hello
	id    string // set by Manager before the session is shared; used in approvals and the audit log

	busy     chan struct{} // holds a token while a request is in flight
	stopRead context.CancelFunc
	// readerDone is closed when the reader goroutine has exited.
	readerDone chan struct{}

	mu      sync.Mutex
	nextID  int
	waiters map[string]chan proto.Envelope
	current string        // the ID of the request in flight, "" if none
	ending  bool          // End has been called
	reason  string        // why the session ended
	done    chan struct{} // closed when the session has ended
}

const (
	reasonEndedBySupporter = "ended by supporter"
	reasonConnectionLost   = "connection lost"
)

// Connect pairs with the helper showing code, asks the supporter for the
// session mode and requests the session. It returns ErrDenied if the helpee
// refuses.
func (c *Client) Connect(ctx context.Context, code string) (*Session, error) {
	channel, secret, err := proto.ParseCode(code)
	if err != nil {
		return nil, err
	}
	conn, err := relay.DialSupporter(ctx, c.RelayURL, c.Token, channel)
	if err != nil {
		if strings.HasPrefix(err.Error(), "relay: ") {
			return nil, err // the relay's own errors already say where they come from
		}
		return nil, fmt.Errorf("connect to relay: %w", err)
	}
	hctx, cancel := context.WithTimeout(ctx, handshakeTimeout)
	ch, err := secure.Handshake(hctx, conn, secure.RoleSupporter, secret)
	cancel()
	if err != nil {
		conn.Close()
		return nil, fmt.Errorf("pairing: %w", err)
	}

	// The session's reader starts now: it answers the relay's keepalive pings
	// while the supporter chooses the mode.
	return c.start(ctx, c.newSession(ch), helloTimeout, false)
}

// start asks the supporter for the session mode, requests the session on s
// (whose reader runs) and waits up to wait for the helper's hello. device
// says s is a session with a PC with permanent access: one that closes the
// connection before hello refused it (ErrPCRefused).
func (c *Client) start(ctx context.Context, s *Session, wait time.Duration, device bool) (*Session, error) {
	// The start message has no ID, so the hello/denied answer comes to "".
	reply := s.wait("")

	mode := proto.ModeSupervised
	if c.Approver != nil {
		if m, err := c.Approver.ChooseMode(ctx); err == nil && m == proto.ModeAuto {
			mode = proto.ModeAuto
		}
	}
	if s.ended() {
		return nil, s.startEndedErr(device)
	}
	if err := ctx.Err(); err != nil {
		// Cancelled while the supporter chose: no session is requested.
		s.shutdown(reasonEndedBySupporter)
		<-s.readerDone
		return nil, err
	}
	if err := s.send(proto.TStart, "", proto.Start{Mode: mode}); err != nil {
		s.shutdown(reasonConnectionLost)
		return nil, s.startEndedErr(device)
	}

	timer := time.NewTimer(wait)
	defer timer.Stop()
	var env proto.Envelope
	select {
	case env = <-reply:
	case <-s.done:
		return nil, s.startEndedErr(device)
	case <-timer.C:
		s.abort()
		return nil, ErrNoAnswer
	case <-ctx.Done():
		s.abort()
		return nil, ctx.Err()
	}

	switch {
	case env.Type == proto.THello:
		// Not shared yet: the hello is written without s.mu.
		if err := json.Unmarshal(env.Body, &s.hello); err != nil {
			s.abort()
			return nil, fmt.Errorf("invalid hello: %w", err)
		}
		if s.hello.Mode != mode {
			s.abort()
			return nil, fmt.Errorf("helper started the session in %q mode, not %q", s.hello.Mode, mode)
		}
		return s, nil
	case env.Type == proto.TDenied:
		s.shutdown("denied")
		<-s.readerDone
		return nil, ErrDenied
	case env.Type == proto.TError && errorMessage(env) == proto.ErrPCBusy:
		s.shutdown("busy")
		<-s.readerDone
		return nil, ErrPCBusy
	case env.Type == proto.TError && errorMessage(env) == proto.ErrDataFolderUnsafe:
		s.shutdown("refused")
		<-s.readerDone
		return nil, ErrPCDataFolder
	case env.Type == proto.TError && errorMessage(env) == proto.ErrSessionLock:
		s.shutdown("refused")
		<-s.readerDone
		return nil, ErrPCSessionLock
	default:
		s.abort()
		return nil, fmt.Errorf("unexpected %q answer to start: %s", env.Type, errorMessage(env))
	}
}

// startEndedErr is the error for a session that ended before hello: for a
// device session whose connection closed, ErrPCRefused.
func (s *Session) startEndedErr(device bool) error {
	if device && s.endReason() == reasonConnectionLost {
		return ErrPCRefused
	}
	return s.endedErr()
}

func (c *Client) newSession(ch *secure.Channel) *Session {
	readCtx, stop := context.WithCancel(context.Background())
	s := &Session{
		c:          c,
		ch:         ch,
		busy:       make(chan struct{}, 1),
		stopRead:   stop,
		readerDone: make(chan struct{}),
		waiters:    make(map[string]chan proto.Envelope),
		done:       make(chan struct{}),
	}
	// One long-lived reader for the whole session: cancelling a Recv kills
	// the channel, so replies are dispatched to waiters by message ID.
	go s.read(readCtx)
	return s
}

func (s *Session) read(ctx context.Context) {
	defer close(s.readerDone)
	for {
		b, err := s.ch.Recv(ctx)
		if err != nil {
			s.shutdown(reasonConnectionLost)
			return
		}
		env, err := proto.Decode(b)
		if err != nil {
			continue
		}
		if env.Type == proto.TEnd {
			var e proto.End
			json.Unmarshal(env.Body, &e)
			reason := e.Reason
			if reason == "" {
				reason = "ended by the helper"
			}
			s.shutdown(reason)
			return
		}
		s.mu.Lock()
		w := s.waiters[env.ID]
		delete(s.waiters, env.ID)
		s.mu.Unlock()
		if w != nil {
			w <- env // buffered; each waiter gets at most one message
		}
	}
}

// wait registers for the reply with message ID id.
func (s *Session) wait(id string) <-chan proto.Envelope {
	w := make(chan proto.Envelope, 1)
	s.mu.Lock()
	s.waiters[id] = w
	s.mu.Unlock()
	return w
}

func (s *Session) send(typ, id string, body any) error {
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		return err
	}
	// Not the caller's context: a cancelled Send kills the channel.
	ctx, cancel := context.WithTimeout(context.Background(), sendTimeout)
	defer cancel()
	return s.ch.Send(ctx, b)
}

// shutdown marks the session ended with reason and closes the channel. Only
// the first call has an effect.
func (s *Session) shutdown(reason string) {
	s.mu.Lock()
	select {
	case <-s.done:
		s.mu.Unlock()
		return
	default:
	}
	s.reason = reason
	if s.ending {
		s.reason = reasonEndedBySupporter
	}
	close(s.done)
	s.mu.Unlock()
	s.stopRead()
	go s.ch.Close() // may wait for the peer's close frame; nobody needs to wait for it
}

func (s *Session) endedErr() error {
	return &SessionEndedError{Reason: s.endReason()}
}

// endReason is why the session ended; "" while it has not.
func (s *Session) endReason() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.reason
}

func (s *Session) ended() bool {
	select {
	case <-s.done:
		return true
	default:
		return false
	}
}

// Hello describes the helpee's PC and the session mode, which SetSupervised
// may have changed since the session started.
func (s *Session) Hello() proto.Hello {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.hello
}

// StopCurrent stops the request in flight, if any: the helper cancels it
// and answers it with an error, so its call returns ErrStopped. That
// includes a request whose call was given up (its ctx ended) but which the
// helper still works on. With nothing in flight it does nothing else. Each
// press is recorded in the audit log and the feed ("stop sent" with the
// request's ID, or "nothing to stop"). Only the human supporter stops
// requests; the agent has no tool for it. A helper without the cancel
// capability can't stop a request: ErrHelperTooOld, and nothing is sent.
func (s *Session) StopCurrent(ctx context.Context) error {
	if s.ended() {
		return s.endedErr()
	}
	mode := s.Hello().Mode
	if err := s.need(proto.CapCancel); err != nil {
		s.control(opStop, "", "", mode, err)
		return err
	}
	s.mu.Lock()
	id := s.current
	s.mu.Unlock()
	if id == "" {
		s.control(opStop, "", outcomeNothingToStop, mode, nil)
		return nil
	}
	if err := ctx.Err(); err != nil {
		s.control(opStop, id, "", mode, err)
		return err
	}
	// The helper ignores a cancel for a request that has finished meanwhile.
	if err := s.send(proto.TCancel, id, nil); err != nil {
		s.shutdown(reasonConnectionLost)
		err = s.endedErr()
		s.control(opStop, id, "", mode, err)
		return err
	}
	s.control(opStop, id, outcomeStopSent, mode, nil)
	return nil
}

// SetSupervised switches an Auto session to Supervised: every change after
// it needs the supporter's approval (a request already in flight keeps its
// mode). A Supervised session stays as it is ("already supervised"); there is
// no way back to Auto, which only the helpee can allow, when the session
// starts. Each call is recorded in the audit log, and the feed shows it
// unless it failed. Only the human supporter changes the mode; the agent has
// no tool for it. An Auto session with a helper that can't switch (no
// set_mode capability) fails closed: it is ended, and the error, an
// ErrHelperTooOld, says so.
func (s *Session) SetSupervised(ctx context.Context) error {
	if s.ended() {
		return s.endedErr()
	}
	mode := s.Hello().Mode
	if mode == proto.ModeSupervised {
		s.control(opSetMode, "", outcomeAlreadySupervised, mode, nil)
		return nil
	}
	if err := s.need(proto.CapSetMode); err != nil {
		// The supporter asked for stricter: rather no session than one
		// that goes on in Auto. The end is sent even if ctx has ended.
		s.End(context.WithoutCancel(ctx))
		err = fmt.Errorf("%w; the session was ended so that nothing more runs without approval", err)
		s.control(opSetMode, "", "", mode, err)
		return err
	}
	err := s.setSupervised(ctx)
	if err != nil {
		s.control(opSetMode, "", "", mode, err)
		return err
	}
	s.mu.Lock()
	changed := s.hello.Mode != proto.ModeSupervised
	s.hello.Mode = proto.ModeSupervised
	s.mu.Unlock()
	outcome := outcomeSupervised
	if !changed {
		outcome = outcomeAlreadySupervised // another call got there first
	}
	s.control(opSetMode, "", outcome, proto.ModeSupervised, nil)
	return nil
}

// setSupervised asks the helper to switch to Supervised and waits for its
// answer.
func (s *Session) setSupervised(ctx context.Context) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	id := s.newID()
	reply := s.wait(id)
	if err := s.send(proto.TSetMode, id, proto.SetMode{Mode: proto.ModeSupervised}); err != nil {
		s.shutdown(reasonConnectionLost)
		return s.endedErr()
	}
	var env proto.Envelope
	select {
	case env = <-reply:
	case <-s.done:
		return s.endedErr()
	case <-ctx.Done():
		s.mu.Lock()
		delete(s.waiters, id)
		s.mu.Unlock()
		return ctx.Err()
	}
	switch env.Type {
	case proto.TModeSet:
		var ms proto.ModeSet
		if err := json.Unmarshal(env.Body, &ms); err != nil || ms.Mode != proto.ModeSupervised {
			return fmt.Errorf("unexpected mode_set answer: %s", env.Body)
		}
		return nil
	case proto.TError:
		return fmt.Errorf("helper: %s", errorMessage(env))
	default:
		return fmt.Errorf("unexpected %q answer to set_mode", env.Type)
	}
}

// newID returns a new message ID, "r1", "r2", ….
func (s *Session) newID() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.nextID++
	return "r" + strconv.Itoa(s.nextID)
}

// End ends the session, telling the helper, and waits (up to 5 s) for the
// helper to close the connection. Ending an ended session does nothing.
func (s *Session) End(ctx context.Context) error {
	if s.ended() {
		<-s.readerDone
		return nil
	}
	s.mu.Lock()
	s.ending = true
	s.mu.Unlock()
	ctx, cancel := context.WithTimeout(ctx, endTimeout)
	defer cancel()
	b, err := proto.Encode(proto.TEnd, "", proto.End{Reason: reasonEndedBySupporter})
	if err == nil {
		err = s.ch.Send(ctx, b)
	}
	if err == nil {
		// Closing at once could drop the end frame on its way through the relay.
		select {
		case <-s.done:
		case <-ctx.Done():
		}
	}
	s.shutdown(reasonEndedBySupporter)
	<-s.readerDone
	return err
}

// abort gives up on a session that never got going: it tells the helper,
// without waiting for the helper to close (it may still be asking the helpee).
func (s *Session) abort() {
	s.send(proto.TEnd, "", proto.End{Reason: reasonEndedBySupporter})
	s.shutdown(reasonEndedBySupporter)
	<-s.readerDone
}

func timeoutSec(d time.Duration) int {
	if d <= 0 {
		return 0
	}
	return int((d + time.Second - 1) / time.Second)
}

func errorMessage(env proto.Envelope) string {
	var e proto.Error
	json.Unmarshal(env.Body, &e)
	return e.Message
}

// Approval values in the audit log.
const (
	approvalNotNeeded = "not_needed"
	approvalGiven     = "given"
	approvalDeclined  = "declined"
)

// auditRecord is one line of the audit log: one request and its outcome.
type auditRecord struct {
	Time     string `json:"time"`
	Session  string `json:"session"`
	Computer string `json:"computer"`
	Mode     string `json:"mode"` // the mode the request started in
	Op       string `json:"op"`   // "run", "read_file", "list_dir", "write_file", "screenshot", "system_info", "ask_screen_view" or "pair"
	Path     string `json:"path,omitempty"`
	PCName   string `json:"pc_name,omitempty"` // the name a pairing gives the PC
	Bytes    *int64 `json:"bytes,omitempty"`   // bytes read, written (or asked to be written), or received
	Approval string `json:"approval"`
	run      *runAudit
	Error    string `json:"error,omitempty"`
}

// runAudit holds the fields a run's audit line always has.
type runAudit struct {
	Script   string `json:"script"`
	ExitCode *int   `json:"exit_code"` // null when the script did not run to a result
	TimedOut bool   `json:"timed_out"`
}

// auditJSON is how an auditRecord is written: a run's fields are there
// only for a run.
type auditJSON struct {
	auditRecord
	*runAudit
}

// audit records a request's outcome: it writes rec, with err as its error if
// not nil, to the audit log, and the same outcome to the feed, so the two
// always agree. Both carry the mode the request started in (rec.Mode, set by
// exchange), not the session's mode when it ended.
func (s *Session) audit(rec auditRecord, err error) {
	mode := proto.Mode(rec.Mode)
	if mode == "" { // it never got going
		mode = s.Hello().Mode
	}
	s.publish(mode, rec.Op, feedDetail(rec), feedOutcome(rec, err), false)
	if err != nil {
		rec.Error = err.Error()
	}
	rec.Time = time.Now().Format(time.RFC3339)
	rec.Session, rec.Computer, rec.Mode = s.id, s.Hello().Computer, string(mode)
	s.writeAudit(auditJSON{rec, rec.run})
}

// controlRecord is the audit line of something done to a session outside a
// request: the human supporter switching it to Supervised (op "set_mode") or
// pressing Stop (op "stop"), or a cancel sent for a call the agent gave up on
// (op "cancel").
type controlRecord struct {
	Time     string `json:"time"`
	Session  string `json:"session"`
	Computer string `json:"computer"`
	Mode     string `json:"mode"`              // after a successful switch, "supervised"
	Op       string `json:"op"`                // "set_mode", "stop", "cancel" or "unregister_old"
	Request  string `json:"request,omitempty"` // the ID of the request Stop or cancel was sent for
	Device   string `json:"device,omitempty"`  // the device ID unregister_old removed at the relay
	Outcome  string `json:"outcome,omitempty"` // as in the feed; none if it failed
	Error    string `json:"error,omitempty"`
}

// control records something the human supporter did to the session in the
// audit log and, unless it failed, the feed.
func (s *Session) control(op, request, outcome string, mode proto.Mode, err error) {
	rec := controlRecord{
		Time: time.Now().Format(time.RFC3339), Session: s.id, Computer: s.Hello().Computer,
		Mode: string(mode), Op: op, Request: request, Outcome: outcome,
	}
	if err != nil {
		rec.Error = err.Error()
	} else {
		s.publish(mode, op, "", outcome, false)
	}
	s.writeAudit(rec)
}

// writeAudit writes v as one line of the audit log, if there is one.
func (s *Session) writeAudit(v any) {
	if s.c.Audit == nil {
		return
	}
	b, err := json.Marshal(v)
	if err != nil {
		return
	}
	s.c.auditMu.Lock()
	defer s.c.auditMu.Unlock()
	s.c.Audit.Write(append(b, '\n'))
}
