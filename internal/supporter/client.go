// Package supporter is the supporter side of RemoteHelp: it connects to a
// helpee's PC with the code they read out and runs PowerShell there. The
// decisions an AI agent must not make on its own — the session mode and
// approving changes — are put to the human supporter through an Approver.
package supporter

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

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
)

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
	// An approval shows at most maxApprovalScript characters of a script, in
	// at most maxApprovalLines lines of at most maxApprovalLineLen characters:
	// a message box does not scroll.
	maxApprovalScript  = 1500
	maxApprovalLines   = 40
	maxApprovalLineLen = 100
)

// helloTimeout bounds the wait for the helpee to allow the session.
var helloTimeout = 2 * time.Minute

// Approver puts decisions to the human supporter. ChooseMode is asked after
// the handshake and before the session is requested; Approve when the helper
// says a script needs approval. An error counts as the safe answer:
// supervised mode, change declined.
type Approver interface {
	ChooseMode(ctx context.Context) (proto.Mode, error)
	Approve(ctx context.Context, sessionID, computer, script, reason string) (bool, error)
}

// Client connects to helpees through a relay.
type Client struct {
	RelayURL, Token string
	// Approver asks the human supporter; nil means supervised mode and every
	// change declined.
	Approver Approver
	// Audit receives one JSON line per run; nil means no audit log.
	Audit io.Writer

	auditMu sync.Mutex
}

// Session is a connected session with one helpee.
type Session struct {
	c     *Client
	ch    *secure.Channel
	hello proto.Hello
	id    string // set by Manager before the session is shared; used in approvals and the audit log

	busy     chan struct{} // holds a token while a run is in flight
	stopRead context.CancelFunc
	// readerDone is closed when the reader goroutine has exited.
	readerDone chan struct{}

	mu      sync.Mutex
	nextID  int
	waiters map[string]chan proto.Envelope
	ending  bool          // End has been called
	reason  string        // why the session ended
	done    chan struct{} // closed when the session has ended
}

const reasonEndedBySupporter = "ended by supporter"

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
	s := c.newSession(ch)
	// The start message has no ID, so the hello/denied answer comes to "".
	reply := s.wait("")

	mode := proto.ModeSupervised
	if c.Approver != nil {
		if m, err := c.Approver.ChooseMode(ctx); err == nil && m == proto.ModeAuto {
			mode = proto.ModeAuto
		}
	}
	if s.ended() {
		return nil, s.endedErr()
	}
	if err := ctx.Err(); err != nil {
		// Cancelled while the supporter chose: no session is requested.
		s.shutdown(reasonEndedBySupporter)
		<-s.readerDone
		return nil, err
	}
	if err := s.send(proto.TStart, "", proto.Start{Mode: mode}); err != nil {
		s.shutdown("connection lost")
		return nil, s.endedErr()
	}

	timer := time.NewTimer(helloTimeout)
	defer timer.Stop()
	var env proto.Envelope
	select {
	case env = <-reply:
	case <-s.done:
		return nil, s.endedErr()
	case <-timer.C:
		s.abort()
		return nil, ErrNoAnswer
	case <-ctx.Done():
		s.abort()
		return nil, ctx.Err()
	}

	switch env.Type {
	case proto.THello:
		if err := json.Unmarshal(env.Body, &s.hello); err != nil {
			s.abort()
			return nil, fmt.Errorf("invalid hello: %w", err)
		}
		if s.hello.Mode != mode {
			s.abort()
			return nil, fmt.Errorf("helper started the session in %q mode, not %q", s.hello.Mode, mode)
		}
		return s, nil
	case proto.TDenied:
		s.shutdown("denied")
		<-s.readerDone
		return nil, ErrDenied
	default:
		s.abort()
		return nil, fmt.Errorf("unexpected %q answer to start: %s", env.Type, errorMessage(env))
	}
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
			s.shutdown("connection lost")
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
	s.mu.Lock()
	defer s.mu.Unlock()
	return &SessionEndedError{Reason: s.reason}
}

func (s *Session) ended() bool {
	select {
	case <-s.done:
		return true
	default:
		return false
	}
}

// Hello describes the helpee's PC and the session mode.
func (s *Session) Hello() proto.Hello { return s.hello }

// Run runs script on the helpee's PC. If the helper asks for approval, the
// supporter is asked once; ErrApprovalDeclined if they decline. Runs on one
// session are serialised. It returns ErrSessionEnded if the session ends
// first, and an error carrying the helper's message if the helper reports one.
func (s *Session) Run(ctx context.Context, script string, timeout time.Duration) (proto.Result, error) {
	select {
	case s.busy <- struct{}{}:
	case <-s.done:
		return proto.Result{}, s.endedErr()
	case <-ctx.Done():
		return proto.Result{}, ctx.Err()
	}
	release := func() { <-s.busy }

	rec := auditRecord{Script: script, Approval: approvalNotNeeded}
	res, err := s.run(ctx, script, timeout, &rec, &release)
	release()
	if err == nil {
		rec.ExitCode, rec.TimedOut = &res.ExitCode, res.TimedOut
	} else {
		rec.Error = err.Error()
	}
	s.audit(rec)
	return res, err
}

func (s *Session) run(ctx context.Context, script string, timeout time.Duration, rec *auditRecord, release *func()) (proto.Result, error) {
	run := proto.Run{Script: script, TimeoutSec: timeoutSec(timeout)}
	env, err := s.request(ctx, run, release)
	if err != nil {
		return proto.Result{}, err
	}
	if env.Type == proto.TApprovalRequired {
		var ar proto.ApprovalRequired
		json.Unmarshal(env.Body, &ar)
		ok := false
		if a := s.c.Approver; a != nil {
			ok, err = a.Approve(ctx, s.id, s.hello.Computer, script, ar.Reason)
			ok = ok && err == nil
		}
		if !ok {
			rec.Approval = approvalDeclined
			return proto.Result{}, ErrApprovalDeclined
		}
		rec.Approval = approvalGiven
		if err := ctx.Err(); err != nil {
			// The approval came after the call was cancelled: don't run it.
			return proto.Result{}, err
		}
		run.ApprovedSHA256 = proto.ScriptHash(script)
		if env, err = s.request(ctx, run, release); err != nil {
			return proto.Result{}, err
		}
	}
	switch env.Type {
	case proto.TResult:
		var res proto.Result
		if err := json.Unmarshal(env.Body, &res); err != nil {
			return proto.Result{}, fmt.Errorf("invalid result: %w", err)
		}
		return res, nil
	case proto.TError:
		return proto.Result{}, fmt.Errorf("helper: %s", errorMessage(env))
	default:
		return proto.Result{}, fmt.Errorf("unexpected %q answer to run", env.Type)
	}
}

// request sends run under a new ID and waits for its reply. If ctx ends
// first, the helper is still working on the run, so the next run must not
// start before its reply arrives: *release is replaced so the busy token is
// handed back only then.
func (s *Session) request(ctx context.Context, run proto.Run, release *func()) (proto.Envelope, error) {
	if s.ended() {
		return proto.Envelope{}, s.endedErr()
	}
	s.mu.Lock()
	s.nextID++
	id := "r" + strconv.Itoa(s.nextID)
	s.mu.Unlock()
	reply := s.wait(id)
	if err := s.send(proto.TRun, id, run); err != nil {
		s.shutdown("connection lost")
		return proto.Envelope{}, s.endedErr()
	}
	select {
	case env := <-reply:
		return env, nil
	case <-s.done:
		return proto.Envelope{}, s.endedErr()
	case <-ctx.Done():
		free := *release
		*release = func() {}
		go func() {
			select {
			case <-reply:
			case <-s.done:
			}
			free()
		}()
		return proto.Envelope{}, ctx.Err()
	}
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

// approvalText is what the supporter reads before approving a change. The
// script, reason and computer name come from the agent or the helper side, so
// anything that could make the text look different from what is approved
// (control characters, bidi and zero-width characters, screens of blank
// lines) is shown as a visible escape. A script that does not fit is cut, with
// a warning to decline unless it has been reviewed in full.
func approvalText(sessionID, computer, script, reason string) string {
	shown, warning := approvalScript(script)
	if warning != "" {
		warning += " Decline unless you have reviewed the full script.\n\n"
	}
	return fmt.Sprintf("The AI agent wants to make a change on %s (session %s).\n\nReason: %s\n\n%sScript:\n%s\n\nAllow this change?",
		visible(computer), sessionID, visible(reason), warning, shown)
}

// approvalScript returns the part of script an approval shows, and what was
// left out ("" if nothing). The script is cut to maxApprovalScript
// characters, then to maxApprovalLines lines, and each line longer than
// maxApprovalLineLen characters is cut with a marker saying how much is
// missing.
func approvalScript(script string) (shown, warning string) {
	allLines := strings.Count(visible(script), "\n") + 1
	chars := utf8.RuneCountInString(script)
	charsCut := chars > maxApprovalScript
	if charsCut {
		script = string([]rune(script)[:maxApprovalScript])
	}
	lines := strings.Split(visible(script), "\n")
	linesCut := len(lines) > maxApprovalLines
	if linesCut {
		lines = lines[:maxApprovalLines]
	}
	longCut := false
	for i, l := range lines {
		if r := []rune(l); len(r) > maxApprovalLineLen {
			lines[i] = fmt.Sprintf("%s…[+%d chars]", string(r[:maxApprovalLineLen]), len(r)-maxApprovalLineLen)
			longCut = true
		}
	}
	shown = strings.Join(lines, "\n")
	switch {
	case linesCut:
		shown += "\n… (truncated)"
	case charsCut:
		shown += "… (truncated)"
	}

	if !linesCut && !longCut {
		if charsCut {
			warning = fmt.Sprintf("Only the first %d of %d characters are shown.", maxApprovalScript, chars)
		}
		return shown, warning
	}
	var detail strings.Builder
	fmt.Fprintf(&detail, "%d of %d lines", len(lines), allLines)
	if longCut {
		detail.WriteString(", long lines cut")
	}
	if charsCut {
		fmt.Fprintf(&detail, ", the first %d of %d characters", maxApprovalScript, chars)
	}
	return shown, fmt.Sprintf("Only part of the script is shown (%s).", detail.String())
}

// visible escapes control and format characters (except newline and tab) and
// collapses runs of more than two blank lines into "[N blank lines]". CRLF
// counts as a newline.
func visible(s string) string {
	s = strings.ReplaceAll(s, "\r\n", "\n")
	var b strings.Builder
	for _, r := range s {
		switch {
		case r == '\n' || r == '\t':
			b.WriteRune(r)
		case r == '\r':
			b.WriteString(`\r`)
		case r < 0x20 || r == 0x7f:
			fmt.Fprintf(&b, `\x%02x`, r)
		case unicode.IsControl(r) || unicode.In(r, unicode.Cf, unicode.Zl, unicode.Zp):
			fmt.Fprintf(&b, `\u%04x`, r)
		default:
			b.WriteRune(r)
		}
	}

	lines := strings.Split(b.String(), "\n")
	out := make([]string, 0, len(lines))
	blank := 0
	flush := func() {
		if blank > 2 {
			out = append(out, fmt.Sprintf("[%d blank lines]", blank))
		} else {
			for range blank {
				out = append(out, "")
			}
		}
		blank = 0
	}
	for _, l := range lines {
		if strings.TrimSpace(l) == "" {
			blank++
			continue
		}
		flush()
		out = append(out, l)
	}
	flush()
	return strings.Join(out, "\n")
}

// Approval values in the audit log.
const (
	approvalNotNeeded = "not_needed"
	approvalGiven     = "given"
	approvalDeclined  = "declined"
)

type auditRecord struct {
	Time     string `json:"time"`
	Session  string `json:"session"`
	Computer string `json:"computer"`
	Mode     string `json:"mode"`
	Script   string `json:"script"`
	Approval string `json:"approval"`
	ExitCode *int   `json:"exit_code"` // null when the script did not run to a result
	TimedOut bool   `json:"timed_out"`
	Error    string `json:"error,omitempty"`
}

func (s *Session) audit(rec auditRecord) {
	if s.c.Audit == nil {
		return
	}
	rec.Time = time.Now().Format(time.RFC3339)
	rec.Session, rec.Computer, rec.Mode = s.id, s.hello.Computer, string(s.hello.Mode)
	b, err := json.Marshal(rec)
	if err != nil {
		return
	}
	s.c.auditMu.Lock()
	defer s.c.auditMu.Unlock()
	s.c.Audit.Write(append(b, '\n'))
}
