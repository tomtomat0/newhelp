// Package link is the connection between the RemoteHelp service and its
// session part (the agent role in each logged-on user's session): one
// proto.Envelope per frame on the session's named pipe, at most MaxFrame
// bytes.
//
// Either side may send a request (an envelope with an ID), which the other
// side answers with one of the reply types (answer, image, ack, error) and
// the same ID, or a notification (no ID), which gets no reply.
//
// Service → part:
//
//	status      Status       notification: who may connect, whether a session runs, its mode, screen view
//	activity    Activity     notification: one line of the session's activity
//	ask_allow   AskAllow     request → answer: may the supporter connect (after the client ended a session)
//	ask_screen  AskScreen    request → answer: may the supporter see the screen
//	capture     (none)       request → image (proto.Image) or error: a picture of the screen
//	summary     Summary      request → ack once the client has read it (OK)
//	off         (none)       notification: permanent access is off, close everything and exit
//
// Part → service (the first message is always part_hello):
//
//	part_hello    PartHello      notification: "part" (the tray) or "turn_off" (agent --turn-off, which may then only send turn_off)
//	end_session   EndSession     request → ack: the client ended the session (and maybe turns access off)
//	turn_off      (none)         request → ack once the PC's pairing is deleted, or error
//	screen_toggle ScreenToggle   request → ack: the client switched screen view on or off
//	idle          Idle           notification: seconds since the client last touched the PC
package link

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strconv"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// MaxFrame is the largest message on the pipe (a screenshot fits).
const MaxFrame = 8 << 20

// Message types.
const (
	// service → part
	TStatus    = "status"
	TActivity  = "activity"
	TAskAllow  = "ask_allow"
	TAskScreen = "ask_screen"
	TCapture   = "capture"
	TSummary   = "summary"
	TOff       = "off"
	// part → service
	TPartHello    = "part_hello"
	TEndSession   = "end_session"
	TTurnOff      = "turn_off"
	TScreenToggle = "screen_toggle"
	TIdle         = "idle"
	// replies
	TAnswer = "answer"
	TImage  = "image"
	TAck    = "ack"
	TError  = "error"
)

// PartHello kinds.
const (
	KindPart    = "part"
	KindTurnOff = "turn_off"
)

// PartHello is the session part's first message.
type PartHello struct {
	Kind string `json:"kind"` // KindPart or KindTurnOff
}

// Status tells the part about permanent access and the running session.
type Status struct {
	Supporter string     `json:"supporter"`
	Connected bool       `json:"connected"`
	Mode      proto.Mode `json:"mode,omitempty"`
	ScreenOn  bool       `json:"screen_on"`
	Lang      string     `json:"lang"`
}

// Activity is one line of a session's activity, already localized, with the
// time in front ("15:04  ").
type Activity struct {
	Line string `json:"line"`
}

// AskAllow asks whether Supporter may connect in Mode.
type AskAllow struct {
	Supporter string     `json:"supporter"`
	Mode      proto.Mode `json:"mode"`
}

// AskScreen asks whether Supporter may see the screen; Note says why ("" if
// nothing).
type AskScreen struct {
	Supporter string `json:"supporter"`
	Note      string `json:"note,omitempty"`
}

// Answer is the reply to AskAllow and AskScreen.
type Answer struct {
	Yes bool `json:"yes"`
}

// EndSession ends the running session; TurnOff also turns permanent access
// off.
type EndSession struct {
	TurnOff bool `json:"turn_off"`
}

// ScreenToggle switches screen view for the running session.
type ScreenToggle struct {
	On bool `json:"on"`
}

// Idle says how long the client has not touched the PC.
type Idle struct {
	Sec int64 `json:"sec"`
}

// Summary is a session the client may have missed: when, with whom and
// what was done (localized lines with the time in front).
type Summary struct {
	ID        string    `json:"id"`
	Start     time.Time `json:"start"`
	End       time.Time `json:"end"`
	Supporter string    `json:"supporter"`
	Lines     []string  `json:"lines"`
}

// ErrClosed is returned by requests on a closed connection.
var ErrClosed = errors.New("link: connection closed")

// RemoteError is an error reply.
type RemoteError struct{ Message string }

func (e *RemoteError) Error() string { return e.Message }

// writeTimeout bounds every write.
const writeTimeout = 10 * time.Second

// isReply reports whether typ is a reply type: those go to the request
// waiting for them, everything else to the handler.
func isReply(typ string) bool {
	return typ == TAnswer || typ == TImage || typ == TAck || typ == TError
}

// Conn is one end of the link. One reader (Run) dispatches replies to the
// requests waiting for them and passes everything else to the handler.
type Conn struct {
	c      transport.MsgConn
	handle func(ctx context.Context, env proto.Envelope) (string, any)

	wmu sync.Mutex // one write at a time

	mu      sync.Mutex
	nextID  int
	waiters map[string]chan proto.Envelope
	closed  bool
	done    chan struct{}
}

// NewConn makes a Conn on c. handle gets every message that is not a reply
// to one of this side's requests, in order, on Run's goroutine; if it
// returns a type and the message had an ID, that is sent back as the reply
// ("" sends nothing, and the handler may answer later with Reply). handle
// must not wait for a reply on this Conn. nil handle ignores them.
func NewConn(c transport.MsgConn, handle func(ctx context.Context, env proto.Envelope) (typ string, body any)) *Conn {
	return &Conn{c: c, handle: handle, waiters: map[string]chan proto.Envelope{}, done: make(chan struct{})}
}

// Run reads until the connection fails or ctx ends, then closes it and
// fails every waiting request with ErrClosed.
func (c *Conn) Run(ctx context.Context) error {
	defer c.Close()
	stop := context.AfterFunc(ctx, func() { c.Close() })
	defer stop()
	for {
		b, err := c.c.ReadMessage(ctx)
		if err != nil {
			return err
		}
		env, err := proto.Decode(b)
		if err != nil {
			return fmt.Errorf("link: %w", err)
		}
		if isReply(env.Type) && env.ID != "" {
			c.mu.Lock()
			w := c.waiters[env.ID]
			delete(c.waiters, env.ID)
			c.mu.Unlock()
			if w != nil {
				w <- env // buffered
			}
			continue // a late reply is dropped
		}
		if c.handle == nil {
			continue
		}
		typ, body := c.handle(ctx, env)
		if typ != "" && env.ID != "" {
			if err := c.Reply(env.ID, typ, body); err != nil {
				return err
			}
		}
	}
}

// Done is closed once the connection is closed.
func (c *Conn) Done() <-chan struct{} { return c.done }

// Request sends typ with body and waits for its reply. An error reply is
// returned as a *RemoteError (with the envelope).
func (c *Conn) Request(ctx context.Context, typ string, body any) (proto.Envelope, error) {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return proto.Envelope{}, ErrClosed
	}
	c.nextID++
	id := "s" + strconv.Itoa(c.nextID)
	w := make(chan proto.Envelope, 1)
	c.waiters[id] = w
	c.mu.Unlock()
	forget := func() {
		c.mu.Lock()
		delete(c.waiters, id)
		c.mu.Unlock()
	}
	if err := c.write(ctx, typ, id, body); err != nil {
		forget()
		return proto.Envelope{}, err
	}
	select {
	case env := <-w:
		if env.Type == TError {
			var e proto.Error
			json.Unmarshal(env.Body, &e)
			return env, &RemoteError{Message: e.Message}
		}
		return env, nil
	case <-c.done:
		forget()
		return proto.Envelope{}, ErrClosed
	case <-ctx.Done():
		forget()
		return proto.Envelope{}, ctx.Err()
	}
}

// Notify sends typ with body, expecting no reply.
func (c *Conn) Notify(typ string, body any) error {
	ctx, cancel := context.WithTimeout(context.Background(), writeTimeout)
	defer cancel()
	return c.write(ctx, typ, "", body)
}

// Reply answers the request with ID id.
func (c *Conn) Reply(id, typ string, body any) error {
	ctx, cancel := context.WithTimeout(context.Background(), writeTimeout)
	defer cancel()
	return c.write(ctx, typ, id, body)
}

func (c *Conn) write(ctx context.Context, typ, id string, body any) error {
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		return err
	}
	select {
	case <-c.done:
		return ErrClosed
	default:
	}
	c.wmu.Lock()
	defer c.wmu.Unlock()
	if err := c.c.WriteMessage(ctx, b); err != nil {
		// A write cut short leaves the peer out of step: give up on it.
		c.Close()
		return fmt.Errorf("link: send %s: %w", typ, err)
	}
	return nil
}

// Close closes the connection; Run returns and waiting requests fail.
func (c *Conn) Close() error {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return nil
	}
	c.closed = true
	close(c.done)
	c.mu.Unlock()
	return c.c.Close()
}
