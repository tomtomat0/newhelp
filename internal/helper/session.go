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
	"time"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/secure"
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
)

// sendTimeout bounds every message the helper sends.
const sendTimeout = 30 * time.Second

// maxReply is the largest encoded reply the helper sends: the channel's limit
// less some headroom.
const maxReply = secure.MaxPlaintext - 4096

// ErrDenied is returned by Serve when the helpee does not allow the session.
var ErrDenied = errors.New("helper: session denied by the helpee")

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
	ActConnected     ActivityKind = iota // detail: supporter name
	ActRanReadOnly                       // detail: first line of the script
	ActRanChange                         // detail: first line of the script
	ActApprovalAsked                     // detail: first line of the script
	ActEnded                             // detail: reason
)

// UI is the helpee-facing user interface. Serve never calls it concurrently.
type UI interface {
	AskAllow(supporter string, mode proto.Mode) bool
	Activity(kind ActivityKind, detail string)
	Ended(reason string)
}

// Deps are Serve's collaborators.
type Deps struct {
	Exec     Executor
	Classify Classifier
	UI       UI
	// Info describes this PC; Serve fills in Mode before sending it as hello.
	Info proto.Hello
	// Now and After replace the real clock in tests; nil means time.Now and time.After.
	Now   func() time.Time
	After func(time.Duration) <-chan time.Time
	// WaitRetry is called by RunClient after maxHandshakeFailures failed
	// handshakes in a row, so a relay or supporter can't keep guessing
	// codes: it asks the helpee and returns once they want a new code, or
	// returns an error to give up. nil gives up.
	WaitRetry func(ctx context.Context) error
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
// supporter, ctx cancelled, idle or time limit), and an error if the channel
// fails or the supporter breaks the protocol. When Serve returns, its reads
// have been cancelled, so a *secure.Channel is no longer usable.
func Serve(ctx context.Context, ch Chan, supporter string, d Deps) error {
	if d.Now == nil {
		d.Now = time.Now
	}
	if d.After == nil {
		d.After = time.After
	}
	s := &session{ch: ch, d: d, sendCtx: context.WithoutCancel(ctx)}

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

	mode, err := s.awaitStart(ctx, msgs)
	if err != nil {
		return err
	}
	if !d.UI.AskAllow(supporter, mode) {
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
	if err := s.send(proto.THello, "", hello); err != nil {
		return err
	}
	d.UI.Activity(ActConnected, supporter)
	return s.loop(ctx, msgs, mode, sessionEnd, idleEnd)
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
	ch      Chan
	d       Deps
	sendCtx context.Context // not cancelled with Serve's ctx, so end can still be sent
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

// awaitStart waits for the first message, which must be a valid start.
func (s *session) awaitStart(ctx context.Context, msgs <-chan inbound) (proto.Mode, error) {
	var in inbound
	select {
	case in = <-msgs:
	case <-ctx.Done():
		s.send(proto.TEnd, "", proto.End{Reason: reasonClosed})
		return "", ctx.Err()
	}
	if in.err != nil {
		return "", fmt.Errorf("helper: waiting for start: %w", in.err)
	}
	env, err := proto.Decode(in.b)
	if err != nil || env.Type != proto.TStart {
		s.send(proto.TError, env.ID, proto.Error{Message: "expected start"})
		return "", errors.New("helper: first message was not start")
	}
	var st proto.Start
	if err := json.Unmarshal(env.Body, &st); err != nil {
		s.send(proto.TError, env.ID, proto.Error{Message: "invalid start"})
		return "", fmt.Errorf("helper: invalid start: %w", err)
	}
	switch st.Mode {
	case proto.ModeSupervised, proto.ModeAuto:
		return st.Mode, nil
	case "":
		return proto.ModeSupervised, nil
	default:
		s.send(proto.TError, env.ID, proto.Error{Message: "invalid mode"})
		return "", fmt.Errorf("helper: invalid mode %q", st.Mode)
	}
}

// loop handles run and end messages until the session ends.
func (s *session) loop(ctx context.Context, msgs <-chan inbound, mode proto.Mode, sessionEnd, idleEnd time.Time) error {
	var (
		busy       bool
		cancelWork context.CancelFunc = func() {}
		workDone                      = make(chan outcome, 1)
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

	for {
		// While a command runs, only the session limit applies.
		deadline := sessionEnd
		if !busy && idleEnd.Before(deadline) {
			deadline = idleEnd
		}
		timer := s.d.After(deadline.Sub(s.d.Now()))

		select {
		case <-ctx.Done():
			finish(reasonClosed, true)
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
			busy = false
			cancelWork()
			idleEnd = s.d.Now().Add(IdleTimeout)
			if err := s.reply(o.typ, o.id, o.body); err != nil {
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
			switch env.Type {
			case proto.TEnd:
				var e proto.End
				json.Unmarshal(env.Body, &e)
				reason := e.Reason
				if reason == "" {
					reason = "ended by supporter"
				}
				finish(reason, false)
				return nil
			case proto.TRun:
				idleEnd = s.d.Now().Add(IdleTimeout)
				var r proto.Run
				switch {
				case busy:
					reply = s.reply(proto.TError, env.ID, proto.Error{Message: "busy"})
				case json.Unmarshal(env.Body, &r) != nil:
					reply = s.reply(proto.TError, env.ID, proto.Error{Message: "invalid run"})
				default:
					workCtx, cancel := context.WithCancel(ctx)
					cancelWork = cancel
					busy = true
					go func(id string) { workDone <- s.handleRun(workCtx, mode, id, r) }(env.ID)
				}
			default:
				reply = s.reply(proto.TError, env.ID, proto.Error{Message: "unknown message type"})
			}
			if reply != nil {
				return s.lost(finish, reply)
			}
		}
	}
}

// lost ends the session after the channel failed.
func (s *session) lost(finish func(string, bool) error, err error) error {
	finish("connection lost", false)
	return fmt.Errorf("helper: connection lost: %w", err)
}

// handleRun enforces the mode and executes r if allowed. It runs on its own
// goroutine; Serve makes no other UI calls while it runs.
func (s *session) handleRun(ctx context.Context, mode proto.Mode, id string, r proto.Run) outcome {
	timeout := time.Duration(r.TimeoutSec) * time.Second
	switch {
	case r.TimeoutSec <= 0:
		timeout = DefaultTimeout
	case r.TimeoutSec >= int(MaxTimeout/time.Second):
		timeout = MaxTimeout
	}
	detail := firstLine(r.Script)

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
