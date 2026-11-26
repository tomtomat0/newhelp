// Package agent is the session part (`helper.exe agent`): the small program
// the RemoteHelp service starts in each logged-on user's session while
// permanent access is on. Over the session's pipe (internal/link) it shows
// the client what the service tells it (the tray icon, the connected banner,
// the activity list, the summary of sessions they missed), answers the
// service's questions (Allow, screen view), takes screenshots, reports how
// long the client has been idle, and sends what the client does at the PC
// (End session, screen view on or off, turn permanent access off).
//
// This file is portable: the link logic, tested against a fake UI. The
// window (PartUI) and the idle time are Windows-only.
package agent

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"sync/atomic"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/textsafe"
	"github.com/tomtomat0/newhelp/internal/transport"
)

const (
	// IdleEvery is how often the part says how long the client has been idle.
	IdleEvery = 30 * time.Second
	// AskTimeout is how long an Allow or screen view question stays open: no
	// answer is Deny. The service gives up on its side as long, but does not
	// tell the part, so the part closes the question itself.
	AskTimeout = 2 * time.Minute
	// requestWait bounds End session and the screen view box.
	requestWait = 30 * time.Second
	// turnOffWait bounds a turn-off: the service answers once the PC's
	// pairing is deleted.
	turnOffWait = 60 * time.Second
	// statusWait is how long TurnOff waits for the service's status.
	statusWait = 10 * time.Second
)

// Actions are what the client does at the PC. They return at once; the
// request runs in the background.
type Actions interface {
	// EndSession ends the running session, turning permanent access off too
	// if turnOff (the result then goes to UI.TurnedOff).
	EndSession(turnOff bool)
	// TurnOff turns permanent access off (the result goes to UI.TurnedOff).
	TurnOff()
	// ScreenView switches screen view for the running session on or off.
	ScreenView(on bool)
}

// UI is what the client sees. Run calls SetStatus, AddActivity, TurnedOff
// and Off on its reader goroutine (they must not wait for the client), the
// Ask functions and ShowSummary on their own goroutines (they wait for the
// client's answer, or ctx).
type UI interface {
	// SetStatus shows who may connect and whether a session runs.
	SetStatus(st link.Status)
	// AddActivity adds a line (localized, with the time) to the activity list.
	AddActivity(line string)
	// AskAllow asks whether supporter may connect in mode; false when ctx
	// ends (closing the question).
	AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool
	// AskScreen asks whether supporter may see the screen, note saying why;
	// false when ctx ends.
	AskScreen(ctx context.Context, supporter, note string) bool
	// ShowSummary shows a session the client missed until they click OK
	// (false) or turn permanent access off (true), or ctx ends (false).
	ShowSummary(ctx context.Context, s link.Summary) (turnOff bool)
	// TurnedOff tells how this part's turn-off went: nil once permanent
	// access is off, a *link.RemoteError if the service could not turn it
	// off, another error if the service did not answer.
	TurnedOff(err error)
	// RequestFailed tells the client that their End session (typ
	// link.TEndSession) or screen view switch (link.TScreenToggle) failed:
	// the service answered with an error or not at all, and the link is
	// still open (a closed link ends the session and the part anyway).
	RequestFailed(typ string, err error)
	// Off closes everything: permanent access is off.
	Off()
}

// Link is the session part's end of the link: Run serves the service's
// messages, and its Actions send the client's.
type Link struct {
	lc     *link.Conn
	ctx    context.Context // ends when Run returns
	cancel context.CancelFunc

	mu      sync.Mutex
	ui      UI
	capture func(context.Context) (proto.Image, error)
	after   func(time.Duration) <-chan time.Time
	running bool // Run has sent part_hello
	closed  bool // Run is returning: start nothing new
	wg      sync.WaitGroup

	off atomic.Bool // the service said off
}

// NewLink makes the part's end of the link on c (the session's pipe).
func NewLink(c transport.MsgConn) *Link {
	l := &Link{}
	l.ctx, l.cancel = context.WithCancel(context.Background())
	l.lc = link.NewConn(c, l.handle)
	return l
}

// Run is NewLink(c).Run(ctx, ui, capture, idle, after).
func Run(ctx context.Context, c transport.MsgConn, ui UI, capture func(context.Context) (proto.Image, error), idle func() time.Duration, after func(time.Duration) <-chan time.Time) error {
	return NewLink(c).Run(ctx, ui, capture, idle, after)
}

// Run says part_hello{part}, then serves the service until the link closes
// (an error: the service stopped) or the service says off (nil, after
// UI.Off). Either way the caller then closes the UI and exits, so an
// uninstall can delete the program. capture takes a screenshot (nil: none
// can be taken); idle (if not nil) is how long the client has not touched
// the PC, reported at once and every IdleEvery; after is the clock for that
// and for the questions' AskTimeout (nil: time.After). Questions still open
// are closed before Run returns.
func (l *Link) Run(ctx context.Context, ui UI, capture func(context.Context) (proto.Image, error), idle func() time.Duration, after func(time.Duration) <-chan time.Time) error {
	if after == nil {
		after = time.After
	}
	if capture == nil {
		capture = func(context.Context) (proto.Image, error) {
			return proto.Image{}, errors.New("this session can't take screenshots")
		}
	}
	stop := context.AfterFunc(ctx, l.cancel)
	defer stop()
	defer l.cancel()

	l.mu.Lock()
	l.ui, l.capture, l.after = ui, capture, after
	l.mu.Unlock()
	if err := l.lc.Notify(link.TPartHello, link.PartHello{Kind: link.KindPart}); err != nil {
		l.lc.Close()
		return err
	}
	l.mu.Lock()
	l.running = true
	l.mu.Unlock()
	if idle != nil {
		l.spawn(func() { l.reportIdle(idle) })
	}

	err := l.lc.Run(l.ctx)
	l.mu.Lock()
	l.closed = true
	l.mu.Unlock()
	l.cancel()
	l.wg.Wait()
	if l.off.Load() {
		return nil
	}
	return err
}

// spawn runs f on its own goroutine, which Run waits for; once Run is
// returning (or before it has started) it does nothing.
func (l *Link) spawn(f func()) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if !l.running || l.closed {
		return false
	}
	l.wg.Add(1)
	go func() {
		defer l.wg.Done()
		f()
	}()
	return true
}

func (l *Link) reportIdle(idle func() time.Duration) {
	for {
		if l.lc.Notify(link.TIdle, link.Idle{Sec: int64(max(idle(), 0) / time.Second)}) != nil {
			return
		}
		select {
		case <-l.ctx.Done():
			return
		case <-l.after(IdleEvery):
		}
	}
}

// handle handles one message from the service (on the link's reader).
func (l *Link) handle(_ context.Context, env proto.Envelope) (string, any) {
	l.mu.Lock()
	ui := l.ui
	l.mu.Unlock()
	if ui == nil {
		return "", nil
	}
	switch env.Type {
	case link.TStatus:
		var st link.Status
		if json.Unmarshal(env.Body, &st) == nil {
			ui.SetStatus(st)
		}
		return "", nil
	case link.TActivity:
		var a link.Activity
		if json.Unmarshal(env.Body, &a) == nil {
			ui.AddActivity(a.Line)
		}
		return "", nil
	case link.TOff:
		l.off.Store(true)
		ui.Off()
		l.lc.Close()
		return "", nil
	}
	if env.ID == "" {
		return "", nil // an unknown notification
	}
	switch env.Type {
	case link.TAskAllow:
		var q link.AskAllow
		if json.Unmarshal(env.Body, &q) != nil {
			return link.TError, proto.Error{Message: "bad ask_allow"}
		}
		l.answer(env.ID, func(ctx context.Context) bool { return ui.AskAllow(ctx, q.Supporter, q.Mode) })
		return "", nil
	case link.TAskScreen:
		var q link.AskScreen
		if json.Unmarshal(env.Body, &q) != nil {
			return link.TError, proto.Error{Message: "bad ask_screen"}
		}
		l.answer(env.ID, func(ctx context.Context) bool { return ui.AskScreen(ctx, q.Supporter, q.Note) })
		return "", nil
	case link.TCapture:
		l.spawn(func() {
			img, err := l.capture(l.ctx)
			if err != nil {
				l.lc.Reply(env.ID, link.TError, proto.Error{Message: err.Error()})
				return
			}
			l.lc.Reply(env.ID, link.TImage, img)
		})
		return "", nil
	case link.TSummary:
		var s link.Summary
		if json.Unmarshal(env.Body, &s) != nil {
			return link.TError, proto.Error{Message: "bad summary"}
		}
		l.spawn(func() {
			turnOff := ui.ShowSummary(l.ctx, s)
			if l.ctx.Err() != nil {
				return // not read: the service offers it again
			}
			l.lc.Reply(env.ID, link.TAck, nil)
			if turnOff {
				l.turnOff(ui, link.TTurnOff, nil)
			}
		})
		return "", nil
	}
	return link.TError, proto.Error{Message: "unknown message type"}
}

// answer asks with ask (its ctx ends after AskTimeout or when Run returns)
// and sends the answer to request id.
func (l *Link) answer(id string, ask func(ctx context.Context) bool) {
	l.spawn(func() {
		ctx, cancel := context.WithCancel(l.ctx)
		defer cancel()
		timeout := l.after(AskTimeout)
		go func() {
			select {
			case <-timeout:
				cancel()
			case <-ctx.Done():
			}
		}()
		yes := ask(ctx)
		if l.ctx.Err() == nil {
			l.lc.Reply(id, link.TAnswer, link.Answer{Yes: yes})
		}
	})
}

// request sends typ with body and waits up to d for the reply.
func (l *Link) request(d time.Duration, typ string, body any) error {
	ctx, cancel := context.WithTimeout(l.ctx, d)
	defer cancel()
	_, err := l.lc.Request(ctx, typ, body)
	return err
}

// turnOff sends a turn-off request (turn_off, or end_session with turn_off)
// and tells ui how it went. If the link closed because the service said
// off, it went well.
func (l *Link) turnOff(ui UI, typ string, body any) {
	err := l.request(turnOffWait, typ, body)
	if err != nil && l.off.Load() {
		err = nil
	}
	ui.TurnedOff(err)
}

func (l *Link) getUI() UI {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.ui
}

// EndSession ends the running session (Actions).
func (l *Link) EndSession(turnOff bool) {
	ui := l.getUI()
	l.spawn(func() {
		if turnOff {
			l.turnOff(ui, link.TEndSession, link.EndSession{TurnOff: true})
			return
		}
		l.reportFailure(ui, link.TEndSession, l.request(requestWait, link.TEndSession, link.EndSession{}))
	})
}

// TurnOff turns permanent access off (Actions).
func (l *Link) TurnOff() {
	ui := l.getUI()
	l.spawn(func() { l.turnOff(ui, link.TTurnOff, nil) })
}

// ScreenView switches screen view on or off (Actions). The service only
// lets the unlocked console's part switch it on; the status it sends then
// shows whether it is.
func (l *Link) ScreenView(on bool) {
	ui := l.getUI()
	l.spawn(func() {
		l.reportFailure(ui, link.TScreenToggle, l.request(requestWait, link.TScreenToggle, link.ScreenToggle{On: on}))
	})
}

// reportFailure tells ui that request typ failed with err, unless it did not
// fail or the link is closed (the service stopped or turned off: the
// session is over and the part exits).
func (l *Link) reportFailure(ui UI, typ string, err error) {
	if err == nil || l.off.Load() || l.ctx.Err() != nil {
		return
	}
	select {
	case <-l.lc.Done():
		return
	default:
	}
	ui.RequestFailed(typ, err)
}

// TurnOff is `helper.exe agent --turn-off` on c (the session's pipe): it
// says part_hello{turn_off}, waits for the service's status, asks confirm
// with the supporter's name from it, and if confirmed sends turn_off and
// waits for the ack (the service sends it once the PC's pairing is
// deleted). done says whether permanent access was turned off; err is a
// *link.RemoteError if the service could not, another error if the link
// failed. c is closed on return.
func TurnOff(ctx context.Context, c transport.MsgConn, confirm func(supporter string) bool) (supporter string, done bool, err error) {
	status := make(chan link.Status, 1)
	lc := link.NewConn(c, func(_ context.Context, env proto.Envelope) (string, any) {
		var st link.Status
		if env.Type == link.TStatus && json.Unmarshal(env.Body, &st) == nil {
			select {
			case status <- st:
			default:
			}
		}
		return "", nil
	})
	defer lc.Close()
	go lc.Run(ctx)
	if err := lc.Notify(link.TPartHello, link.PartHello{Kind: link.KindTurnOff}); err != nil {
		return "", false, err
	}
	wait, cancel := context.WithTimeout(ctx, statusWait)
	defer cancel()
	var st link.Status
	select {
	case st = <-status:
	case <-lc.Done():
		return "", false, link.ErrClosed
	case <-wait.Done():
		return "", false, errors.New("agent: the service sent no status")
	}
	if !confirm(st.Supporter) {
		return st.Supporter, false, nil
	}
	rctx, cancel2 := context.WithTimeout(ctx, turnOffWait)
	defer cancel2()
	if _, err := lc.Request(rctx, link.TTurnOff, nil); err != nil {
		return st.Supporter, false, err
	}
	return st.Supporter, true, nil
}

// maxName is the most characters of the supporter's name the client sees.
const maxName = 80

// DisplayName is the supporter's name as the client sees it in lang:
// printable, cut to 80 characters, "Your supporter" if nothing is left.
func DisplayName(lang, supporter string) string {
	if s := textsafe.Cut(supporter, maxName); s != "" {
		return s
	}
	return i18n.T(lang, "your_supporter")
}
