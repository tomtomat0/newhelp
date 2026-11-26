// Package helper implements the helpee side of a RemoteHelp session: it asks
// the helpee to allow the supporter, then executes run requests while
// enforcing the session mode and time limits.
package helper

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/version"
)

const (
	// DefaultTimeout applies to a run that does not ask for a timeout.
	DefaultTimeout = 120 * time.Second
	// MaxTimeout is the longest timeout a run may ask for.
	MaxTimeout = time.Hour
	// MaxSession is the longest a session may last.
	MaxSession = 8 * time.Hour
	// IdleTimeout ends a session when no run has been received for this long.
	IdleTimeout = 30 * time.Minute
	// AskScreenViewTimeout closes a screen view question the helpee has not
	// answered, which then counts as no: the supporter's session must not
	// wait for an answer for hours.
	AskScreenViewTimeout = 2 * time.Minute
)

// sendTimeout bounds every message the helper sends.
const sendTimeout = 30 * time.Second

// maxReply is the largest encoded reply the helper sends: the channel's limit
// less some headroom.
const maxReply = secure.MaxPlaintext - 4096

// ErrDenied is returned by Serve when the helpee does not allow the session.
var ErrDenied = errors.New("helper: session denied by the helpee")

// ErrPCBusy is returned by Serve when Deps.Lock refused the session because
// another one holds the PC; the supporter was told proto.ErrPCBusy.
var ErrPCBusy = errors.New("helper: " + proto.ErrPCBusy)

// ErrSessionLock is returned by Serve when Deps.Lock failed with anything
// but a *BusyError: nobody else holds the PC, but its session lock could not
// be taken (the data folder is not safe to use, for example), so the session
// is refused all the same. The supporter was told proto.ErrDataFolderUnsafe
// (for device.ErrUnsafe) or proto.ErrSessionLock; the helpee sees the
// general error text.
var ErrSessionLock = errors.New("helper: the session lock could not be taken")

// BusyError is the error a Deps.Lock returns when another session holds
// the PC; any other error is a failed lock (ErrSessionLock), not "busy". Supporter names the supporter it most likely is (the one the PC is
// paired with; "" if not known), for the helpee's message. Serve's error
// wraps Lock's error, so errors.As finds it.
type BusyError struct{ Supporter string }

func (e *BusyError) Error() string { return "another session holds this PC" }

// EndReason, as the cause of Serve's ctx (context.WithCancelCause), is the
// reason the helper sends with end when the session ends because ctx did,
// instead of "helper closed": the service ends a permanent session with
// EndReason(proto.ReasonEndedAtPC) or EndReason(proto.ReasonTurnedOff).
type EndReason string

func (r EndReason) Error() string { return string(r) }

// Presence says whether someone is at the PC's screen.
type Presence int

const (
	PresenceUser   Presence = iota // someone is logged in and the screen is unlocked
	PresenceLocked                 // someone is logged in, but the screen is locked
	PresenceNobody                 // nobody is logged in
)

// Chan is the encrypted channel to the supporter (a *secure.Channel).
type Chan interface {
	Send(ctx context.Context, b []byte) error
	Recv(ctx context.Context) ([]byte, error)
}

// ExecResult is the outcome of running a script.
type ExecResult struct {
	Stdout, Stderr      string
	ExitCode            int
	Truncated, TimedOut bool
	Duration            time.Duration
}

// Executor runs PowerShell scripts. A non-zero exit code is not an error.
type Executor interface {
	Run(ctx context.Context, script string, timeout time.Duration) (ExecResult, error)
}

// Classifier decides whether a script only reads. When ok is false, reason
// explains why it may change the computer.
type Classifier interface {
	ReadOnly(ctx context.Context, script string) (ok bool, reason string, err error)
}

// ActivityKind says what happened, for the helpee's activity log.
type ActivityKind int

const (
	ActConnected       ActivityKind = iota // detail: supporter name
	ActRanReadOnly                         // detail: note, or first line of the script
	ActRanChange                           // detail: note, or first line of the script
	ActApprovalAsked                       // detail: note, or first line of the script
	ActEnded                               // detail: reason
	ActReadFile                            // detail: note, or the path
	ActListDir                             // detail: note, or the path
	ActWroteFile                           // detail: note, or the path
	ActScreenshot                          // detail: note, if any
	ActSystemInfo                          // detail: note, if any
	ActScreenViewAsked                     // detail: note, if any
	ActStopped                             // the supporter stopped the running request; no detail
	ActModeSupervised                      // the supporter switched to Supervised; no detail
	ActPermanentOn                         // detail: supporter name, then "\n" and the note if there is one
)

// UI is the helpee-facing user interface. Serve never calls Activity, Ended
// and ModeChanged concurrently with each other, but Activity and ModeChanged
// may be called while AskScreenView waits; ScreenViewOn may be called at any
// time.
type UI interface {
	// AskAllow asks the helpee whether supporter may connect in mode. It
	// returns false, closing the question, when ctx ends.
	AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool
	Activity(kind ActivityKind, detail string)
	Ended(reason string)
	// ScreenViewOn reports whether the helpee has switched screen view on.
	// It is safe to call from any goroutine.
	ScreenViewOn() bool
	// AskScreenView asks the helpee to switch screen view on for supporter,
	// showing note (the supporter's reason, already made printable and cut;
	// "" if none), and returns whether it is on afterwards; false when ctx
	// ends.
	AskScreenView(ctx context.Context, supporter, note string) bool
	// ModeChanged tells the helpee the session's mode is now mode (only
	// ever Auto → Supervised).
	ModeChanged(mode proto.Mode)
}

// lockedUI makes sure Activity, Ended and ModeChanged are never called
// concurrently: the session loop calls them for set_mode while a request's
// worker may call Activity. It also writes each activity to Deps.Log, so
// every UI (window or console) gets the helpee's activity log.
type lockedUI struct {
	UI
	log       func(line string) // Deps.Log; nil for none
	lang      string            // the helpee's language, for the log
	supporter string

	mu   sync.Mutex
	mode proto.Mode // the session's mode, for the log
}

func (u *lockedUI) Activity(kind ActivityKind, detail string) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.UI.Activity(kind, detail)
	u.logActivity(kind, detail)
}

// logActivity writes the activity's line to the log (u.mu held).
func (u *lockedUI) logActivity(kind ActivityKind, detail string) {
	if u.log == nil {
		return
	}
	if line := ActivityLine(u.lang, u.mode, u.supporter, kind, detail); line != "" {
		u.log(line)
	}
}

// ActivityLine is the helpee's activity log line for kind and detail (as
// UI.Activity gets them), without the time, in lang, for a session with
// supporter in mode: the text the window shows, except that the session's
// start and end are "Session started with <supporter> (<mode>)." and
// "Session with <supporter> ended.". It is "" for a kind without a line.
func ActivityLine(lang string, mode proto.Mode, supporter string, kind ActivityKind, detail string) string {
	switch kind {
	case ActConnected:
		return fmt.Sprintf(i18n.T(lang, "log_started"), supporterName(detail), ModeText(lang, mode))
	case ActEnded:
		return fmt.Sprintf(i18n.T(lang, "log_ended"), supporterName(supporter))
	}
	line, _ := activityText(lang, mode, kind, detail)
	return line
}

func (u *lockedUI) Ended(reason string) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.UI.Ended(reason)
}

func (u *lockedUI) ModeChanged(mode proto.Mode) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.mode = mode
	u.UI.ModeChanged(mode)
}

// setMode notes the session's mode for the log.
func (u *lockedUI) setMode(mode proto.Mode) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.mode = mode
}

// Deps are Serve's collaborators.
type Deps struct {
	Exec     Executor
	Classify Classifier
	UI       UI
	// Info describes this PC; Serve fills in Mode, Version (version.Version)
	// and Caps before sending it as hello.
	Info proto.Hello
	// Capture takes a picture of the helpee's screen for a screenshot
	// request; SystemInfo describes this PC for a system_info request.
	Capture    func(ctx context.Context) (proto.Image, error)
	SystemInfo func(ctx context.Context) (json.RawMessage, error)
	// Now and After replace the real clock in tests; nil means time.Now and time.After.
	Now   func() time.Time
	After func(time.Duration) <-chan time.Time
	// Log, if not nil, gets each line of the helpee's activity log: the
	// session's start and end with the supporter's name and every activity,
	// in the helpee's language (Info.Lang) as the window shows them, without
	// the time. It must not block; ActivityLog.Add is one.
	Log func(line string)
	// WaitRetry is called by RunClient after maxHandshakeFailures failed
	// handshakes in a row, so a relay or supporter can't keep guessing
	// codes: it asks the helpee and returns once they want a new code, or
	// returns an error to give up. nil gives up.
	WaitRetry func(ctx context.Context) error

	// Pair sets up permanent access for a pair_request from supporter: it
	// asks the helpee and, if they allow it, sets the PC up. ctx ends when
	// the supporter stops the request or the session ends. nil: this helper
	// can't set up permanent access, and pair_request is refused.
	Pair func(ctx context.Context, supporter string, r proto.PairRequest) (proto.PairResult, error)
	// Presence says whether someone is at the PC's screen, for screenshot
	// and ask_screen_view. nil: always PresenceUser.
	Presence func() Presence
	// Lock (optional) is called by Serve after start and before AskAllow; a
	// non-nil error refuses the session. A *BusyError gets proto error
	// "someone else is connected to this PC" (Serve returns ErrPCBusy); any
	// other error proto.ErrDataFolderUnsafe (device.ErrUnsafe) or
	// proto.ErrSessionLock (Serve returns ErrSessionLock). release is called
	// once when the session ends (any reason).
	Lock func() (release func(), err error)
}

// End reasons sent by the helper.
const (
	reasonClosed    = "helper closed"
	reasonIdle      = "idle"
	reasonTimeLimit = "time limit"
)

// Serve runs one session over ch with the supporter named supporter. The
// first message must be start; the helpee is asked to allow it. Serve returns
// ErrDenied if they refuse, nil when the session ends normally (end from the
// supporter, ctx cancelled, idle or time limit), ctx.Err() if ctx ends before
// the helpee has allowed the session, and an error if the channel fails or
// the supporter breaks the protocol. When Serve returns, its reads have been
// cancelled, so a *secure.Channel is no longer usable.
func Serve(ctx context.Context, ch Chan, supporter string, d Deps) error {
	if d.Now == nil {
		d.Now = time.Now
	}
	if d.After == nil {
		d.After = time.After
	}
	ui := &lockedUI{UI: d.UI, log: d.Log, lang: d.Info.Lang, supporter: supporter}
	d.UI = ui
	s := &session{ch: ch, d: d, supporter: supporter, sendCtx: context.WithoutCancel(ctx)}

	// One long-lived reader: cancelling a Recv kills a secure channel, so it
	// is only cancelled when Serve is done with the channel.
	readCtx, stopRead := context.WithCancel(context.WithoutCancel(ctx))
	msgs := make(chan inbound)
	readerDone := make(chan struct{})
	go func() {
		defer close(readerDone)
		for {
			b, err := ch.Recv(readCtx)
			select {
			case msgs <- inbound{b, err}:
			case <-readCtx.Done():
				return
			}
			if err != nil {
				return
			}
		}
	}()
	defer func() {
		stopRead()
		<-readerDone
	}()

	mode, startID, err := s.awaitStart(ctx, msgs)
	if err != nil {
		return err
	}
	// The PC's session lock is taken once a supporter has asked for a
	// session, and held until Serve returns.
	if d.Lock != nil {
		release, lockErr := d.Lock()
		if lockErr != nil {
			// Refused either way (fail closed), but only a taken lock is
			// "someone else is connected".
			sentinel, msg := ErrSessionLock, proto.ErrSessionLock
			var busy *BusyError
			switch {
			case errors.As(lockErr, &busy):
				sentinel, msg = ErrPCBusy, proto.ErrPCBusy
			case errors.Is(lockErr, device.ErrUnsafe):
				msg = proto.ErrDataFolderUnsafe
			}
			if err := s.send(proto.TError, startID, proto.Error{Message: msg}); err != nil {
				return fmt.Errorf("%w (%w): %w", sentinel, lockErr, err)
			}
			return fmt.Errorf("%w (%w)", sentinel, lockErr)
		}
		if release != nil {
			defer release()
		}
	}
	allowed, err := s.askAllow(ctx, msgs, supporter, mode)
	switch {
	case errors.Is(err, errEndedEarly):
		return nil
	case err != nil:
		return err
	case !allowed:
		if err := s.send(proto.TDenied, "", proto.Denied{}); err != nil {
			return err
		}
		return ErrDenied
	}
	// Deadlines are fixed before hello so the peer can't observe the session
	// before its clock starts.
	start := d.Now()
	sessionEnd, idleEnd := start.Add(MaxSession), start.Add(IdleTimeout)
	hello := d.Info
	hello.Mode = mode
	hello.Version, hello.Caps = version.Version, caps(d)
	if err := s.send(proto.THello, "", hello); err != nil {
		return err
	}
	ui.setMode(mode)
	d.UI.Activity(ActConnected, supporter)
	return s.loop(ctx, msgs, mode, sessionEnd, idleEnd)
}

// caps are the capabilities Serve's hello lists: the M2 set, plus
// permanent_setup when it can set up permanent access and permanent in a
// permanent session.
func caps(d Deps) []string {
	c := append([]string(nil), proto.LegacyCaps...)
	if d.Pair != nil {
		c = append(c, proto.CapPermanentSetup)
	}
	if d.Info.Permanent {
		c = append(c, proto.CapPermanent)
	}
	return c
}

type inbound struct {
	b   []byte
	err error
}

// outcome is a worker's reply to one run.
type outcome struct {
	typ, id string
	body    any
}

type session struct {
	ch        Chan
	d         Deps
	supporter string
	sendCtx   context.Context // not cancelled with Serve's ctx, so end can still be sent
}

func (s *session) send(typ, id string, body any) error {
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(s.sendCtx, sendTimeout)
	defer cancel()
	if err := s.ch.Send(ctx, b); err != nil {
		return fmt.Errorf("helper: send %s: %w", typ, err)
	}
	return nil
}

// reply answers the message with ID id. A reply too large for the channel is
// not a broken connection: it is replaced by an error saying so (without the
// ID if even that is too large), and the session goes on.
func (s *session) reply(typ, id string, body any) error {
	err := s.send(typ, id, body)
	if !errors.Is(err, secure.ErrTooLarge) {
		return err
	}
	tooLarge := proto.Error{Message: "result too large"}
	if err = s.send(proto.TError, id, tooLarge); errors.Is(err, secure.ErrTooLarge) {
		err = s.send(proto.TError, "", tooLarge)
	}
	return err
}

// closedReason is the reason end gives when the session ends because ctx
// did: the EndReason ctx was cancelled with, or "helper closed".
func closedReason(ctx context.Context) string {
	var r EndReason
	if errors.As(context.Cause(ctx), &r) {
		return string(r)
	}
	return reasonClosed
}

// awaitStart waits for the first message, which must be a valid start, and
// returns its mode and ID.
func (s *session) awaitStart(ctx context.Context, msgs <-chan inbound) (proto.Mode, string, error) {
	var in inbound
	select {
	case in = <-msgs:
	case <-ctx.Done():
		s.send(proto.TEnd, "", proto.End{Reason: closedReason(ctx)})
		return "", "", ctx.Err()
	}
	if in.err != nil {
		return "", "", fmt.Errorf("helper: waiting for start: %w", in.err)
	}
	env, err := proto.Decode(in.b)
	if err != nil || env.Type != proto.TStart {
		s.send(proto.TError, env.ID, proto.Error{Message: "expected start"})
		return "", "", errors.New("helper: first message was not start")
	}
	var st proto.Start
	if err := json.Unmarshal(env.Body, &st); err != nil {
		s.send(proto.TError, env.ID, proto.Error{Message: "invalid start"})
		return "", "", fmt.Errorf("helper: invalid start: %w", err)
	}
	switch st.Mode {
	case proto.ModeSupervised, proto.ModeAuto:
		return st.Mode, env.ID, nil
	case "":
		return proto.ModeSupervised, env.ID, nil
	default:
		s.send(proto.TError, env.ID, proto.Error{Message: "invalid mode"})
		return "", "", fmt.Errorf("helper: invalid mode %q", st.Mode)
	}
}

// errEndedEarly reports that the supporter ended the session while the
// helpee was still being asked to allow it.
var errEndedEarly = errors.New("helper: ended by the supporter before the helpee answered")

// askAllow asks the helpee to allow the session on its own goroutine while
// it keeps reading from the supporter. If the supporter sends end, the
// question is closed and errEndedEarly returned; if the channel fails, it is
// closed and the error returned; if ctx ends, the supporter is told the helper
// closed (or ctx's EndReason) and ctx.Err() is returned. Any other message is
// refused with "not allowed yet". askAllow returns only once AskAllow has, so
// Serve never calls the UI concurrently.
func (s *session) askAllow(ctx context.Context, msgs <-chan inbound, supporter string, mode proto.Mode) (bool, error) {
	askCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	answer := make(chan bool, 1)
	go func() { answer <- s.d.UI.AskAllow(askCtx, supporter, mode) }()
	// stop closes the question and waits for AskAllow to return.
	stop := func() {
		cancel()
		<-answer
	}
	for {
		select {
		case allowed := <-answer:
			if ctx.Err() != nil {
				// AskAllow's ctx is a child of ctx, so it may have returned
				// false because the helper is closing: that is no refusal.
				s.send(proto.TEnd, "", proto.End{Reason: closedReason(ctx)})
				return false, ctx.Err()
			}
			return allowed, nil

		case <-ctx.Done():
			// Close the question first, so a slow send can't keep it open.
			cancel()
			s.send(proto.TEnd, "", proto.End{Reason: closedReason(ctx)})
			<-answer
			return false, ctx.Err()

		case in := <-msgs:
			if in.err != nil {
				stop()
				return false, fmt.Errorf("helper: waiting for the helpee: %w", in.err)
			}
			env, err := proto.Decode(in.b)
			if err == nil && env.Type == proto.TEnd {
				stop()
				return false, errEndedEarly
			}
			if err := s.reply(proto.TError, env.ID, proto.Error{Message: "not allowed yet"}); err != nil {
				stop()
				return false, err
			}
		}
	}
}

// loop handles requests, cancel, set_mode and end until the session ends.
// Requests are handled one at a time on a worker goroutine; one that arrives
// while another runs is answered "busy". cancel and set_mode are handled at
// once, even while a request runs: cancel with the running request's ID
// stops it, and set_mode switches the mode for the requests after it (each
// request keeps the mode it was started in).
func (s *session) loop(ctx context.Context, msgs <-chan inbound, mode proto.Mode, sessionEnd, idleEnd time.Time) error {
	var (
		busy       bool
		cancelWork context.CancelFunc = func() {}
		workDone                      = make(chan outcome, 1)
		workID     string             // the running request's ID
		stopped    bool               // the supporter stopped the running request
	)
	// finish stops any running command, then tells the peer (if sendEnd) and the helpee.
	finish := func(reason string, sendEnd bool) error {
		cancelWork()
		var err error
		if sendEnd {
			err = s.send(proto.TEnd, "", proto.End{Reason: reason})
		}
		if busy {
			<-workDone
		}
		s.d.UI.Activity(ActEnded, reason)
		s.d.UI.Ended(reason)
		return err
	}

	// done answers the worker's outcome o, or "stopped by the supporter" if
	// the supporter stopped it and that cut the work short.
	done := func(o outcome) error {
		busy, workID = false, ""
		cancelWork()
		idleEnd = s.d.Now().Add(IdleTimeout)
		if stopped && interrupted(o) {
			s.d.UI.Activity(ActStopped, "")
			o = errorOutcome(o.id, proto.ErrStopped)
		}
		stopped = false
		return s.reply(o.typ, o.id, o.body)
	}

	for {
		// While a command runs, only the session limit applies.
		deadline := sessionEnd
		if !busy && idleEnd.Before(deadline) {
			deadline = idleEnd
		}
		timer := s.d.After(deadline.Sub(s.d.Now()))

		select {
		case <-ctx.Done():
			finish(closedReason(ctx), true)
			return nil

		case <-timer:
			now := s.d.Now()
			switch {
			case !now.Before(sessionEnd):
				return finish(reasonTimeLimit, true)
			case !busy && !now.Before(idleEnd):
				return finish(reasonIdle, true)
			}

		case o := <-workDone:
			if err := done(o); err != nil {
				return s.lost(finish, err)
			}

		case in := <-msgs:
			if in.err != nil {
				return s.lost(finish, in.err)
			}
			env, err := proto.Decode(in.b)
			if err != nil {
				env = proto.Envelope{Type: "malformed"}
			}
			var reply error
			switch {
			case env.Type == proto.TCancel:
				if !busy || env.ID == "" || env.ID != workID {
					break // not the running request: ignored
				}
				// A request that has just finished is answered as it is: it
				// was not stopped.
				select {
				case o := <-workDone:
					reply = done(o)
				default:
					stopped = true
					cancelWork()
				}
			case env.Type == proto.TSetMode:
				idleEnd = s.d.Now().Add(IdleTimeout)
				var m proto.SetMode
				if json.Unmarshal(env.Body, &m) != nil {
					reply = s.reply(proto.TError, env.ID, proto.Error{Message: "invalid set_mode"})
					break
				}
				if m.Mode != proto.ModeSupervised {
					reply = s.reply(proto.TError, env.ID, proto.Error{Message: proto.ErrOnlySupervised})
					break
				}
				if mode != proto.ModeSupervised {
					mode = proto.ModeSupervised
					s.d.UI.Activity(ActModeSupervised, "")
					s.d.UI.ModeChanged(mode)
				}
				reply = s.reply(proto.TModeSet, env.ID, proto.ModeSet{Mode: mode})
			case env.Type == proto.TEnd:
				var e proto.End
				json.Unmarshal(env.Body, &e)
				reason := e.Reason
				if reason == "" {
					reason = "ended by supporter"
				}
				finish(reason, false)
				return nil
			case requestHandlers[env.Type] != nil:
				idleEnd = s.d.Now().Add(IdleTimeout)
				if busy {
					reply = s.reply(proto.TError, env.ID, proto.Error{Message: "busy"})
					break
				}
				workCtx, cancel := context.WithCancel(ctx)
				cancelWork = cancel
				busy, workID, stopped = true, env.ID, false
				// The worker gets the mode as it is now; a later set_mode
				// does not change it.
				go func(env proto.Envelope, mode proto.Mode) { workDone <- s.handle(workCtx, mode, env) }(env, mode)
			default:
				reply = s.reply(proto.TError, env.ID, proto.Error{Message: "unknown message type"})
			}
			if reply != nil {
				return s.lost(finish, reply)
			}
		}
	}
}

// interrupted reports whether o, the outcome of work whose ctx was
// cancelled, is the work cut short rather than a real answer: an error (such
// as the command's ctx error), or a screen view or permanent access question
// closed unanswered. Work that finished all the same, with a result, a
// written file or a yes from the helpee, is answered as it is.
func interrupted(o outcome) bool {
	switch b := o.body.(type) {
	case proto.Error:
		return true
	case proto.ScreenView:
		return !b.On
	case proto.PairResult:
		return !b.Allowed
	}
	return false
}

// lost ends the session after the channel failed.
func (s *session) lost(finish func(string, bool) error, err error) error {
	finish("connection lost", false)
	return fmt.Errorf("helper: connection lost: %w", err)
}

// requestHandler decodes a request's body and handles it.
type requestHandler func(s *session, ctx context.Context, mode proto.Mode, env proto.Envelope) outcome

// requestHandlers has the handler for every request type; the session loop
// takes a message as a request if its type is here.
var requestHandlers = map[string]requestHandler{
	proto.TRun:           decoded((*session).handleRun),
	proto.TReadFile:      decoded((*session).handleReadFile),
	proto.TListDir:       decoded((*session).handleListDir),
	proto.TWriteFile:     decoded((*session).handleWriteFile),
	proto.TScreenshot:    decoded((*session).handleScreenshot),
	proto.TSystemInfo:    decoded((*session).handleSystemInfo),
	proto.TAskScreenView: decoded((*session).handleAskScreenView),
	proto.TPairRequest:   decoded((*session).handlePairRequest),
}

// decoded makes a requestHandler from a handler for requests of type T. A
// body that is not a T is answered "invalid <type>".
func decoded[T any](h func(s *session, ctx context.Context, mode proto.Mode, id string, r T) outcome) requestHandler {
	return func(s *session, ctx context.Context, mode proto.Mode, env proto.Envelope) outcome {
		r, ok := decodeBody[T](env)
		if !ok {
			return errorOutcome(env.ID, "invalid "+env.Type)
		}
		return h(s, ctx, mode, env.ID, r)
	}
}

// handle passes one request to the handler for its type. It runs on the
// session's single worker goroutine; Serve makes no other UI calls while it
// runs.
func (s *session) handle(ctx context.Context, mode proto.Mode, env proto.Envelope) outcome {
	h := requestHandlers[env.Type]
	if h == nil {
		return errorOutcome(env.ID, "unknown message type")
	}
	return h(s, ctx, mode, env)
}

// decodeBody decodes env's body as a T; ok is false if it is not one. No
// body counts as {}, so a request with only optional fields needs none.
func decodeBody[T any](env proto.Envelope) (body T, ok bool) {
	if len(env.Body) == 0 {
		return body, true
	}
	return body, json.Unmarshal(env.Body, &body) == nil
}

// errorOutcome answers request id with an error saying msg.
func errorOutcome(id, msg string) outcome {
	return outcome{proto.TError, id, proto.Error{Message: msg}}
}

// handleReadFile answers a read_file request. Reading needs no approval in
// either mode.
func (s *session) handleReadFile(ctx context.Context, mode proto.Mode, id string, r proto.ReadFile) outcome {
	p, err := checkPath(r.Path)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	s.d.UI.Activity(ActReadFile, noteOr(r.Note, pathDetail(p)))
	r.Path = p
	fd, err := readFile(r)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	return outcome{proto.TFileData, id, fd}
}

// handleListDir answers a list_dir request. Listing needs no approval in
// either mode.
func (s *session) handleListDir(ctx context.Context, mode proto.Mode, id string, l proto.ListDir) outcome {
	p, err := checkPath(l.Path)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	s.d.UI.Activity(ActListDir, noteOr(l.Note, pathDetail(p)))
	l.Path = p
	dl, err := listDir(l)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	return outcome{proto.TDirList, id, dl}
}

// handleWriteFile answers a write_file request. In Supervised mode every
// write needs the human's approval, bound to the path and data as received.
func (s *session) handleWriteFile(ctx context.Context, mode proto.Mode, id string, w proto.WriteFile) outcome {
	p, err := checkWrite(w)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	detail := noteOr(w.Note, pathDetail(p))
	if mode != proto.ModeAuto && w.ApprovedSHA256 != proto.WriteHash(w.Path, w.Data) {
		s.d.UI.Activity(ActApprovalAsked, detail)
		return outcome{proto.TApprovalRequired, id, proto.ApprovalRequired{Reason: "writes a file"}}
	}
	s.d.UI.Activity(ActWroteFile, detail)
	w.Path = p
	written, err := writeFile(w)
	if err != nil {
		return errorOutcome(id, err.Error())
	}
	return outcome{proto.TWritten, id, written}
}

// handleScreenshot answers a screenshot request. It needs no approval in
// either mode, only screen view, which the helpee alone switches on. Screen
// view is checked again once the picture is taken, so one the helpee
// switched off meanwhile is dropped; the activity is logged only when a
// picture is sent.
func (s *session) handleScreenshot(ctx context.Context, mode proto.Mode, id string, r proto.Screenshot) outcome {
	if msg := s.screenAway(); msg != "" {
		return errorOutcome(id, msg)
	}
	if !s.d.UI.ScreenViewOn() {
		return errorOutcome(id, proto.ErrScreenViewOff)
	}
	if s.d.Capture == nil {
		return errorOutcome(id, "screen capture is not available")
	}
	img, err := s.d.Capture(ctx)
	if err != nil {
		return errorOutcome(id, "screen could not be captured: "+err.Error())
	}
	if msg := s.screenAway(); msg != "" {
		return errorOutcome(id, msg)
	}
	if !s.d.UI.ScreenViewOn() {
		return errorOutcome(id, proto.ErrScreenViewOff)
	}
	s.d.UI.Activity(ActScreenshot, noteOr(r.Note, ""))
	return outcome{proto.TImage, id, img}
}

// presence says whether someone is at the PC's screen (Deps.Presence).
func (s *session) presence() Presence {
	if s.d.Presence == nil {
		return PresenceUser
	}
	return s.d.Presence()
}

// screenAway is the error a screenshot gets when nobody is logged in or the
// screen is locked, "" when someone is at the unlocked screen.
func (s *session) screenAway() string {
	switch s.presence() {
	case PresenceNobody:
		return proto.ErrNobodyLoggedIn
	case PresenceLocked:
		return proto.ErrScreenLocked
	}
	return ""
}

// handleSystemInfo answers a system_info request.
func (s *session) handleSystemInfo(ctx context.Context, mode proto.Mode, id string, r proto.SystemInfo) outcome {
	if s.d.SystemInfo == nil {
		return errorOutcome(id, "system information is not available")
	}
	info, err := s.d.SystemInfo(ctx)
	if err != nil {
		return errorOutcome(id, "could not read system information: "+err.Error())
	}
	s.d.UI.Activity(ActSystemInfo, noteOr(r.Note, ""))
	return outcome{proto.TSysInfo, id, proto.SysInfo{Info: info}}
}

// handleAskScreenView answers an ask_screen_view request with whether
// screen view is on. It needs no approval in either mode: the helpee is
// asked, with the note, unless screen view is already on, in which case it
// is answered at once and nothing is logged. A question the helpee leaves
// unanswered for AskScreenViewTimeout is closed and answered off. With
// nobody logged in or the screen locked there is nobody to ask: it is
// answered ErrNobodyAtPC at once, and nothing is logged.
func (s *session) handleAskScreenView(ctx context.Context, mode proto.Mode, id string, r proto.AskScreenView) outcome {
	if s.presence() != PresenceUser {
		return errorOutcome(id, proto.ErrNobodyAtPC)
	}
	if s.d.UI.ScreenViewOn() {
		return outcome{proto.TScreenView, id, proto.ScreenView{On: true}}
	}
	note := noteOr(r.Note, "")
	s.d.UI.Activity(ActScreenViewAsked, note)
	askCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	timeout := s.d.After(AskScreenViewTimeout)
	go func() {
		select {
		case <-timeout:
			cancel()
		case <-askCtx.Done():
		}
	}()
	on := s.d.UI.AskScreenView(askCtx, s.supporter, note)
	return outcome{proto.TScreenView, id, proto.ScreenView{On: on}}
}

// supporterKeySize is the length of the supporter's Ed25519 public key.
const supporterKeySize = 32

// handlePairRequest answers a pair_request: Deps.Pair asks the helpee and
// sets permanent access up. It needs no approval in either mode, as the
// helpee is asked; the supporter's cancel ends Pair's ctx.
func (s *session) handlePairRequest(ctx context.Context, mode proto.Mode, id string, r proto.PairRequest) outcome {
	if s.d.Pair == nil {
		return errorOutcome(id, "permanent access cannot be set up from this helper")
	}
	if len(r.SupporterKey) != supporterKeySize {
		return errorOutcome(id, "invalid supporter key")
	}
	res, err := s.d.Pair(ctx, s.supporter, r)
	if err != nil {
		return errorOutcome(id, "setup failed: "+err.Error())
	}
	if res.Allowed {
		detail := supporterName(s.supporter)
		if note := noteOr(r.Note, ""); note != "" {
			detail += "\n" + note
		}
		s.d.UI.Activity(ActPermanentOn, detail)
	}
	return outcome{proto.TPairResult, id, res}
}

// handleRun enforces the mode and executes r if allowed.
func (s *session) handleRun(ctx context.Context, mode proto.Mode, id string, r proto.Run) outcome {
	timeout := time.Duration(r.TimeoutSec) * time.Second
	switch {
	case r.TimeoutSec <= 0:
		timeout = DefaultTimeout
	case r.TimeoutSec >= int(MaxTimeout/time.Second):
		timeout = MaxTimeout
	}
	detail := noteOr(r.Note, firstLine(r.Script))

	kind := ActRanChange
	if mode != proto.ModeAuto && r.ApprovedSHA256 != proto.ScriptHash(r.Script) {
		ok, reason, err := s.d.Classify.ReadOnly(ctx, r.Script)
		switch {
		case err != nil:
			reason = "could not check the script: " + err.Error()
		case !ok && reason == "":
			reason = "the script may change the computer"
		}
		if err != nil || !ok {
			s.d.UI.Activity(ActApprovalAsked, detail)
			return outcome{proto.TApprovalRequired, id, proto.ApprovalRequired{Reason: reason}}
		}
		kind = ActRanReadOnly
	}

	s.d.UI.Activity(kind, detail)
	res, err := s.d.Exec.Run(ctx, r.Script, timeout)
	if err != nil {
		return outcome{proto.TError, id, proto.Error{Message: err.Error()}}
	}
	return outcome{proto.TResult, id, fitResult(id, proto.Result{
		Stdout:     res.Stdout,
		Stderr:     res.Stderr,
		ExitCode:   res.ExitCode,
		Truncated:  res.Truncated,
		TimedOut:   res.TimedOut,
		DurationMs: res.Duration.Milliseconds(),
	})}
}

// fitResult cuts r's stdout and stderr (on whole UTF-8 characters, keeping
// the start of each) until the encoded result message for id is at most
// maxReply bytes, and sets Truncated if it cut anything. JSON escapes can make
// output up to six times larger than its bytes (a NUL or a "<" becomes a
// six-byte escape), so the raw cap on output is not enough. A stream short
// enough to fit in half the room is kept whole. If the result cannot fit even
// with no output, it is returned with empty output.
func fitResult(id string, r proto.Result) proto.Result {
	empty := r
	empty.Stdout, empty.Stderr, empty.Truncated = "", "", true // the most it can take
	b, err := proto.Encode(proto.TResult, id, empty)
	if err != nil {
		return r
	}
	room := maxReply - len(b)
	out, errOut := encodedLen(r.Stdout), encodedLen(r.Stderr)
	if out+errOut <= room {
		return r
	}
	r.Truncated = true
	if room <= 0 {
		r.Stdout, r.Stderr = "", ""
		return r
	}
	outRoom, errRoom := room/2, room-room/2
	switch {
	case errOut <= errRoom:
		outRoom, errRoom = room-errOut, errOut
	case out <= outRoom:
		outRoom, errRoom = out, room-out
	}
	r.Stdout = cutEncoded(r.Stdout, outRoom)
	r.Stderr = cutEncoded(r.Stderr, errRoom)
	return r
}

// encodedLen is the length of s as a JSON string in a message, quotes included.
func encodedLen(s string) int {
	b, err := json.Marshal(s)
	if err != nil {
		return 6*len(s) + 2
	}
	return len(b)
}

// cutEncoded cuts s, keeping its start, until encodedLen(s) <= room. Escapes
// are not spread evenly, so this may take a few rounds.
func cutEncoded(s string, room int) string {
	for {
		n := encodedLen(s)
		if n <= room || s == "" {
			return s
		}
		s = shrink(s, room, n)
	}
}

// shrink cuts s to about want/have of its length, back to a UTF-8 character
// boundary, and always by at least one byte if s is not empty.
func shrink(s string, want, have int) string {
	n := int(int64(len(s)) * int64(want) / int64(have))
	if n >= len(s) {
		n = len(s) - 1
	}
	if n <= 0 {
		return ""
	}
	for i := 0; i < utf8.UTFMax-1 && n > 0 && !utf8.RuneStart(s[n]); i++ {
		n--
	}
	return s[:n]
}

// firstLine returns the script's first non-blank line, trimmed and cut to 60
// characters, for the helpee's activity log.
func firstLine(script string) string {
	line, _, _ := strings.Cut(strings.TrimSpace(script), "\n")
	line = strings.TrimSpace(line)
	if r := []rune(line); len(r) > 60 {
		line = string(r[:60])
	}
	return line
}
