package supporter

import (
	"context"
	"runtime"
	"time"

	"github.com/tomtomat0/newhelp/internal/winui"
)

// Feed window layout, in DIPs (pixels at 100 % scaling).
const (
	feedWidth  = 720
	feedHeight = 440
	feedMargin = 20
	feedHintH  = 34
	// feedRing is room around a button for its focus ring: a button's
	// control is feedRing larger than the button on each side.
	feedRing    = 3
	feedButtonH = 36
	feedStopW   = 190
	feedSuperW  = 250
	feedEndW    = 130
	feedMinList = 60
)

// feedTitle is the feed window's title, also used for its message boxes.
const feedTitle = "RemoteHelp – activity"

// feedActionTimeout bounds what a button does.
const feedActionTimeout = 30 * time.Second

// feedControls are what the feed window's buttons act on; *Manager has
// them. None of them is an agent tool: only the human supporter stops a
// command, switches a session to Supervised or ends it from here.
type feedControls interface {
	List() []SessionInfo
	StopCurrent(ctx context.Context, id string) error
	SetSupervised(ctx context.Context, id string) error
	End(ctx context.Context, id string) error
}

var _ feedControls = (*Manager)(nil)

// feedWindowOpts are for tests: hidden never shows the window, notice
// replaces the message box, and opened is called with the window once it
// is made.
type feedWindowOpts struct {
	hidden bool
	notice func(text string)
	opened func(*feedWindow)
}

// feedWindow shows the live feed, one line per event, with Stop current
// command, Require approval (Supervised) and End session. The buttons act on
// the session of the selected line, or with no line selected on the only
// open session.
type feedWindow struct {
	w      *winui.Window
	ctl    feedControls
	hidden bool
	notice func(text string)

	// The rest is used on the UI thread only.
	hint, list, stop, supervise, end *winui.Control
	sessions                         []string // the session of each line in list
	shown                            int      // times the window was shown
	minimized                        int      // times closing it minimised it
}

// RunFeedWindow shows the live feed of m's sessions in a window until ctx
// ends. The window opens, on its own locked OS thread, when the first
// session connects; closing it only minimises it, so its buttons stay one
// click away, and the next connect shows it again. It returns an error if
// the window cannot be made.
func RunFeedWindow(ctx context.Context, m *Manager) error {
	return runFeedWindow(ctx, m.Feed(), m, feedWindowOpts{})
}

func runFeedWindow(ctx context.Context, feed *Feed, ctl feedControls, o feedWindowOpts) error {
	events, unsubscribe := feed.Subscribe()
	defer unsubscribe()
	var (
		fw       *feedWindow
		loopDone <-chan struct{}
		pending  []FeedEvent // events before the first connect
	)
	defer func() {
		if fw != nil {
			fw.w.Destroy()
			<-loopDone
		}
	}()
	for {
		select {
		case <-ctx.Done():
			return nil
		case e, ok := <-events:
			if !ok {
				return nil
			}
			if fw != nil {
				fw.w.Post(func() { fw.show(e) })
				continue
			}
			if pending = append(pending, e); len(pending) > feedBacklog {
				pending = pending[1:]
			}
			if e.Op != opConnect {
				continue
			}
			var err error
			if fw, loopDone, err = openFeedWindow(ctl, o); err != nil {
				return err
			}
			for _, e := range pending {
				fw.w.Post(func() { fw.show(e) })
			}
			pending = nil
			if o.opened != nil {
				o.opened(fw)
			}
		}
	}
}

// openFeedWindow makes the feed window, hidden, on its own locked OS thread
// and returns it with a channel closed when its loop has ended.
func openFeedWindow(ctl feedControls, o feedWindowOpts) (*feedWindow, <-chan struct{}, error) {
	type made struct {
		fw  *feedWindow
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		fw, err := newFeedWindow(ctl, o)
		ready <- made{fw, err}
		if err == nil {
			fw.w.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		return nil, nil, m.err
	}
	return m.fw, loopDone, nil
}

// newFeedWindow makes the window, hidden. The calling goroutine must have
// called runtime.LockOSThread and must then call fw.w.Loop.
func newFeedWindow(ctl feedControls, o feedWindowOpts) (*feedWindow, error) {
	fw := &feedWindow{ctl: ctl, hidden: o.hidden, notice: o.notice}
	w, err := winui.NewWindow(winui.Options{
		Title:  feedTitle,
		Width:  feedWidth,
		Height: feedHeight,
		// Closing only minimises it: hidden, it would take the human's
		// Stop, Require approval and End away while a session is open.
		OnClose:  fw.minimize,
		Hidden:   true, // show shows it, without taking the focus
		OnResize: func(int, int) { fw.layout() },
	})
	if err != nil {
		return nil, err
	}
	fw.w = w
	if fw.notice == nil {
		fw.notice = func(text string) { winui.MessageBox(w, feedTitle, text, winui.MBOK|winui.MBIconInformation) }
	}
	fw.hint = w.Label(0, 0, 0, 0, "What the AI agent does, as it happens. The buttons act on the session of the selected line, or the only open one.")
	// The hint is small and wraps: it is two lines in a narrow window.
	fw.hint.SetStyle(winui.StyleSmall)
	fw.hint.SetMuted(true)
	fw.list = w.ListBox(0, 0, 0, 0)
	fw.list.SetStyle(winui.StyleMono)
	fw.stop = w.Button(0, 0, 0, 0, "Stop current command", func() { fw.act("Stop current command", fw.ctl.StopCurrent) })
	fw.supervise = w.Button(0, 0, 0, 0, "Require approval (Supervised)", func() { fw.act("Require approval", fw.ctl.SetSupervised) })
	fw.end = w.Button(0, 0, 0, 0, "End session", func() { fw.act("End session", fw.ctl.End) })
	fw.layout()
	return fw, nil
}

// layout places the hint at the top, the buttons at the bottom and the list
// between them (UI thread).
func (fw *feedWindow) layout() {
	if fw.end == nil {
		return // still being made
	}
	cx, cy := fw.w.ClientSize()
	inner := cx - 2*feedMargin
	buttonsY := cy - feedMargin - feedButtonH
	fw.hint.Move(feedMargin, feedMargin, inner, feedHintH)
	listY := feedMargin + feedHintH + 8
	fw.list.Move(feedMargin, listY, inner, max(buttonsY-16-listY, feedMinList))
	// The buttons' controls are feedRing larger on each side than the
	// buttons, for the focus ring.
	by, bh := buttonsY-feedRing, feedButtonH+2*feedRing
	fw.stop.Move(feedMargin-feedRing, by, feedStopW+2*feedRing, bh)
	fw.supervise.Move(feedMargin+feedStopW+8-feedRing, by, feedSuperW+2*feedRing, bh)
	fw.end.Move(cx-feedMargin-feedEndW-feedRing, by, feedEndW+2*feedRing, bh)
}

// minimize handles the close box (UI thread).
func (fw *feedWindow) minimize() {
	fw.minimized++
	if !fw.hidden {
		fw.w.Minimize()
	}
}

// show adds e's line; a connect also shows the window, restoring it if it
// is minimised (UI thread).
func (fw *feedWindow) show(e FeedEvent) {
	fw.add(e.SessionID, e.Line())
	if e.Op == opConnect {
		fw.shown++
		if !fw.hidden {
			fw.w.Show()
		}
	}
}

// add adds line, about session id, to the list, which keeps the last 500
// (UI thread).
func (fw *feedWindow) add(id, line string) {
	fw.list.AddLine(line)
	fw.sessions = append(fw.sessions, id)
	if n := len(fw.sessions); n > feedBacklog {
		fw.sessions = append(fw.sessions[:0], fw.sessions[n-feedBacklog:]...)
	}
}

// target is the session the buttons act on: the selected line's, or with no
// line selected the only open session. If the selected line's session has
// ended, nothing is done to another one (the supporter meant that one):
// they are told, as they are when no session is open or several are and no
// line is selected, and ok is false (UI thread).
func (fw *feedWindow) target() (id string, ok bool) {
	open := fw.ctl.List()
	if i := fw.list.Selected(); i >= 0 && i < len(fw.sessions) {
		selected := fw.sessions[i]
		for _, s := range open {
			if s.ID == selected {
				return selected, true
			}
		}
		fw.notice("Session " + selected + " has ended. Select a line of an open session.")
		return "", false
	}
	switch len(open) {
	case 1:
		return open[0].ID, true
	case 0:
		fw.notice("No session is open.")
	default:
		fw.notice("Several sessions are open. Select a line of the session first.")
	}
	return "", false
}

// act runs f on the target session, off the UI thread; if it fails, a line
// saying so is added (UI thread).
func (fw *feedWindow) act(name string, f func(ctx context.Context, id string) error) {
	id, ok := fw.target()
	if !ok {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), feedActionTimeout)
		defer cancel()
		if err := f(ctx, id); err != nil {
			line := time.Now().Format("15:04:05") + "  " + id + "  " + name + " failed: " + feedText(err.Error(), maxFeedOutcome)
			fw.w.Post(func() { fw.add(id, line) })
		}
	}()
}
