package helper

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// Window layout, in DIPs (pixels at 100 % scaling).
const (
	winWidth  = 460
	winHeight = 546
	margin    = 16
	inner     = winWidth - 2*margin
	bannerH   = 44
	endW      = 170
	endH      = 34
	// minActivity is the least height the activity list gets on a screen
	// too small for the whole window.
	minActivity = 40
)

// Banner colours, as 0x00BBGGRR.
const (
	idleFG      = 0x00202020
	idleBG      = 0x00E6E6E6 // light grey
	connectedFG = 0x00FFFFFF
	connectedBG = 0x00327D2E // green, RGB(46,125,50)
)

// maxStatus is the most characters the status line shows.
const maxStatus = 300

// allowDelay is how long Allow stays disabled once a question opens, so a
// click meant for something else (the helpee was about to click where the
// button appears) cannot consent.
const allowDelay = time.Second

// errWindowClosed is returned by WaitRetry when the window is gone.
var errWindowClosed = errors.New("the window was closed")

// WindowUI is the helpee's window: a banner saying whether someone is
// connected, the code to read out, the Allow/Deny questions, the screen view
// check box, the activity list and the End session button, in German or
// English, plus a tray icon while connected. It implements UI.
//
// Its methods may be called from any goroutine except the window's UI
// thread; they hand the work to the UI thread with Post. AskAllow,
// AskScreenView and WaitRetry wait for the helpee's answer.
type WindowUI struct {
	lang string
	w    *winui.Window

	screenOn atomic.Bool
	done     chan struct{} // closed when the helpee ends or closes
	doneOnce sync.Once

	// The rest is used on the UI thread only.
	bannerText            *winui.Control
	bannerEdges           [2]*winui.Control // coloured strips left and right of bannerText
	codeTitle, code, hint *winui.Control
	newCode               *winui.Control
	prompt, allow, deny   *winui.Control
	status, screen        *winui.Control
	actTitle, activity    *winui.Control
	end                   *winui.Control
	codes                 int           // codes shown so far
	mode                  proto.Mode    // the session's mode, once asked
	supporter             string        // printable, cut
	ask                   *question     // the open question, if any
	retry                 chan struct{} // waiting for New code, if not nil
	ended                 bool          // Ended has been called
	finished              bool          // Finished has been called
	allowDelay            time.Duration // allowDelay; tests set it
}

// question is an open Allow/Deny question.
type question struct {
	screen bool      // a screen view question, not the Allow question
	answer chan bool // gets the answer; buffered
}

// NewWindowUI creates the helpee's window in lang ("de" or "en"); noAdmin
// says in the title that it runs without administrator rights. The calling
// goroutine must have called runtime.LockOSThread and must then call Loop.
func NewWindowUI(lang string, noAdmin bool) (*WindowUI, error) {
	return newWindowUI(lang, noAdmin, false)
}

func newWindowUI(lang string, noAdmin, hidden bool) (*WindowUI, error) {
	u := &WindowUI{lang: lang, done: make(chan struct{}), mode: proto.ModeSupervised, allowDelay: allowDelay}
	title := "RemoteHelp"
	if noAdmin {
		title = u.text("title_no_admin")
	}
	w, err := winui.NewWindow(winui.Options{
		Title:   title,
		Width:   winWidth,
		Height:  winHeight,
		OnClose: u.close,
		Hidden:  hidden,
		// After a DPI change the client area may have a new height.
		OnResize: func(int, int) { u.layout() },
	})
	if err != nil {
		return nil, err
	}
	u.w = w

	// The banner: text with coloured strips beside it (no overlapping
	// controls).
	u.bannerEdges[0] = w.Label(0, 0, margin, bannerH, "")
	u.bannerText = w.Label(margin, 0, inner, bannerH, "")
	u.bannerEdges[1] = w.Label(winWidth-margin, 0, margin, bannerH, "")
	u.bannerText.SetSingleLine(true)
	u.bannerText.SetFont(11, true)
	u.setBanner(false)

	// The code, or the question in its place; layout places them.
	u.codeTitle = w.Label(margin, 0, inner, 20, u.text("code_title"))
	u.code = w.Label(margin, 0, inner, 52, "")
	u.code.SetFont(28, true)
	u.hint = w.Label(margin, 0, inner, 36, u.text("code_hint"))
	u.newCode = w.Button(margin, 0, 150, 30, u.text("btn_new_code"), u.newCodeClicked)
	u.prompt = w.Label(margin, 0, inner, 68, "")
	u.prompt.SetFont(11, false)
	// Neither button is the default: Enter answers nothing. Deny is made
	// first so it is the first Tab stop.
	u.deny = w.Button(margin+142, 0, 130, 34, u.text("btn_deny"), func() { u.answer(false) })
	u.allow = w.Button(margin, 0, 130, 34, u.text("btn_allow"), func() { u.answer(true) })
	u.status = w.Label(margin, 0, inner, 36, "")
	for _, c := range []*winui.Control{u.codeTitle, u.code, u.hint, u.newCode, u.prompt, u.allow, u.deny, u.status} {
		c.Show(false)
	}

	u.screen = w.CheckBox(margin, 0, inner, 24, u.text("screen_toggle"), u.screenToggled)
	u.screen.Enable(false)
	u.actTitle = w.Label(margin, 0, inner, 20, u.text("activity"))
	u.actTitle.SetFont(9, true)
	u.activity = w.ListBox(margin, 0, inner, 100)
	u.end = w.Button(winWidth-margin-endW, winHeight-12-endH, endW, endH, u.text("btn_end"), u.close)
	u.layout()
	return u, nil
}

// Loop shows the window and handles it until Destroy. Call it on the
// goroutine that created the WindowUI.
func (u *WindowUI) Loop() { u.w.Loop() }

// Destroy closes the window for good, which makes Loop return. It may be
// called from any goroutine.
func (u *WindowUI) Destroy() { u.w.Destroy() }

// Done returns a channel that is closed when the helpee presses End session
// (or Close) or closes the window. The caller then ends the session and
// calls Destroy.
func (u *WindowUI) Done() <-chan struct{} { return u.done }

// layout stacks the shown parts of the window below the banner: the code
// (or New code), the question and the status line (as high as their text
// needs), the screen view check box and the activity list, which takes the
// rest of the room above End session. It works from the actual client
// height, which is less than winHeight on a screen too small for it (UI
// thread).
func (u *WindowUI) layout() {
	if u.end == nil {
		return // still being made
	}
	_, height := u.w.ClientSize()
	endY := height - 12 - endH
	u.end.Move(winWidth-margin-endW, endY, endW, endH)
	activityBottom := endY - 12

	y := bannerH + 12
	place := func(c *winui.Control, x, cx, cy, gap int) {
		if c.Visible() {
			c.Move(x, y, cx, cy)
			y += cy + gap
		}
	}
	place(u.codeTitle, margin, inner, 20, 0)
	place(u.code, margin, inner, 52, 2)
	place(u.hint, margin, inner, 36, 2)
	place(u.newCode, margin, 150, 30, 12)
	place(u.prompt, margin, inner, max(u.prompt.TextHeight(), 20), 6)
	if u.deny.Visible() {
		u.deny.Move(margin+142, y, 130, 34)
	}
	place(u.allow, margin, 130, 34, 12)
	place(u.status, margin, inner, max(u.status.TextHeight(), 20), 6)
	place(u.screen, margin, inner, 24, 10)
	place(u.actTitle, margin, inner, 20, 2)
	u.activity.Move(margin, y, inner, max(activityBottom-y, minActivity))
}

// post runs f on the UI thread, then lays the window out again.
func (u *WindowUI) post(f func()) {
	u.w.Post(func() {
		f()
		u.layout()
	})
}

// call runs f on the UI thread, lays the window out again and waits; false
// means the window is gone and f did not run.
func (u *WindowUI) call(f func()) bool {
	ran := make(chan struct{})
	u.w.Post(func() {
		f()
		u.layout()
		close(ran)
	})
	select {
	case <-ran:
		return true
	case <-u.w.Destroyed():
		return false
	}
}

func (u *WindowUI) text(key string, args ...any) string {
	s := i18n.T(u.lang, key)
	if len(args) > 0 {
		s = fmt.Sprintf(s, args...)
	}
	return s
}

// bannerMode names mode in the banner, which has room for less than the
// Allow question: "changes need approval" or "changes without asking".
func (u *WindowUI) bannerMode(mode proto.Mode) string {
	if mode == proto.ModeAuto {
		return u.text("banner_auto")
	}
	return u.text("mode_supervised")
}

// close handles End session, Close and the window's close box (UI thread).
func (u *WindowUI) close() {
	u.end.Enable(false)
	if !u.finished {
		// Ending can take a few seconds: say so.
		u.setStatus(u.text("ending"))
		u.layout()
	}
	u.doneOnce.Do(func() { close(u.done) })
}

// setBanner shows whether someone is connected (UI thread).
func (u *WindowUI) setBanner(connected bool) {
	fg, bg, text := uint32(idleFG), uint32(idleBG), u.text("banner_idle")
	if connected {
		fg, bg = connectedFG, connectedBG
		text = "● " + u.text("banner_connected", u.supporter, u.bannerMode(u.mode))
	}
	for _, c := range u.bannerEdges {
		c.SetColors(fg, bg)
	}
	u.bannerText.SetColors(fg, bg)
	u.bannerText.SetText(text)
}

// setStatus shows text, made printable and cut, in the status line (UI thread).
func (u *WindowUI) setStatus(text string) {
	text = printable(text)
	if r := []rune(text); len(r) > maxStatus {
		text = string(r[:maxStatus]) + "…"
	}
	u.status.SetText(text)
	u.status.Show(text != "")
}

func (u *WindowUI) showCodePanel(on bool) {
	for _, c := range []*winui.Control{u.codeTitle, u.code, u.hint} {
		c.Show(on)
	}
	if !on {
		u.newCode.Show(false)
	}
}

// ShowCode shows the code to read out. Every code after the first follows a
// failed attempt, so it is introduced as a new code.
func (u *WindowUI) ShowCode(code string) {
	u.post(func() {
		title := "code_title"
		if u.codes > 0 {
			title = "wrong_code"
		}
		u.codes++
		u.codeTitle.SetText(u.text(title))
		u.code.SetText(code)
		u.hint.SetText(u.text("code_hint"))
		u.showCodePanel(true)
		u.setStatus("")
	})
}

// Status shows the text for key, formatted with args, in the status line.
func (u *WindowUI) Status(key string, args ...any) {
	text := u.text(key, args...)
	u.post(func() { u.setStatus(text) })
}

// openQuestion shows q with text in place of the code and draws the
// helpee's attention (UI thread). Focus moves to the activity list so a key
// pressed meanwhile can't answer it, and Allow stays disabled for
// allowDelay so a click meant for something else can't either.
func (u *WindowUI) openQuestion(q *question, text string) {
	if u.ask != nil {
		old := u.ask
		u.closeQuestion(old)
		old.answer <- false
	}
	u.ask = q
	u.showCodePanel(false)
	u.prompt.SetText(text)
	u.activity.Focus()
	u.allow.Enable(u.allowDelay <= 0)
	if u.allowDelay > 0 {
		time.AfterFunc(u.allowDelay, func() {
			u.w.Post(func() {
				if u.ask == q {
					u.allow.Enable(true)
				}
			})
		})
	}
	for _, c := range []*winui.Control{u.prompt, u.allow, u.deny} {
		c.Show(true)
	}
	u.w.Flash()
}

// closeQuestion hides q if it is still open (UI thread).
func (u *WindowUI) closeQuestion(q *question) {
	if q == nil || u.ask != q {
		return
	}
	u.ask = nil
	for _, c := range []*winui.Control{u.prompt, u.allow, u.deny} {
		c.Show(false)
	}
}

// answer handles Allow and Deny (UI thread).
func (u *WindowUI) answer(allow bool) {
	q := u.ask
	if q == nil {
		return
	}
	u.closeQuestion(q)
	if allow && q.screen {
		u.setScreen(true)
	}
	u.layout()
	q.answer <- allow
}

// askQuestion runs open (which shows q) on the UI thread and waits for the
// answer; false when ctx ends (closing the question) or the window is gone.
func (u *WindowUI) askQuestion(ctx context.Context, q *question, open func()) bool {
	if ctx.Err() != nil || !u.call(open) {
		return false
	}
	select {
	case a := <-q.answer:
		return a
	case <-ctx.Done():
		u.call(func() { u.closeQuestion(q) })
		return false
	case <-u.w.Destroyed():
		return false
	}
}

// AskAllow asks the helpee whether supporter may connect in mode, with
// Allow and Deny buttons (neither answers Enter). It returns false, closing
// the question, when ctx ends.
func (u *WindowUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	q := &question{answer: make(chan bool, 1)}
	name := supporterName(supporter)
	return u.askQuestion(ctx, q, func() {
		u.mode, u.supporter = mode, name
		u.openQuestion(q, u.text("allow_prompt", name, modeText(u.lang, mode)))
	})
}

// AskScreenView asks the helpee to let supporter see the screen, giving the
// supporter's note as the reason if there is one. Allow (or ticking the
// check box meanwhile) switches screen view on. It returns whether it did;
// false, closing the question, when ctx ends.
func (u *WindowUI) AskScreenView(ctx context.Context, supporter, note string) bool {
	q := &question{screen: true, answer: make(chan bool, 1)}
	name := supporterName(supporter)
	text := u.text("screen_prompt", name)
	if note = noteOr(note, ""); note != "" {
		text = u.text("screen_prompt_note", name, note)
	}
	return u.askQuestion(ctx, q, func() {
		u.openQuestion(q, text)
	})
}

// ScreenViewOn reports whether the helpee has switched screen view on. It
// is safe to call from any goroutine.
func (u *WindowUI) ScreenViewOn() bool { return u.screenOn.Load() }

// setScreen switches screen view on or off and shows it (UI thread).
func (u *WindowUI) setScreen(on bool) {
	u.screenOn.Store(on)
	u.screen.SetChecked(on)
}

// screenToggled handles a click on the check box (UI thread): unticking
// switches screen view off at once; ticking it while the supporter asks
// answers the question.
func (u *WindowUI) screenToggled(on bool) {
	u.screenOn.Store(on)
	if on && u.ask != nil && u.ask.screen {
		u.answer(true)
	}
}

// Activity adds a line to the activity list; ActConnected also turns the
// banner green, enables the screen view check box and adds the tray icon.
func (u *WindowUI) Activity(kind ActivityKind, detail string) {
	stamp := time.Now().Format("15:04")
	u.post(func() {
		var line string
		switch kind {
		case ActConnected:
			u.supporter = supporterName(detail)
			u.connected()
			line, _ = activityText(u.lang, u.mode, kind, detail)
		case ActEnded:
			line = u.text("ended")
		default:
			var ok bool
			if line, ok = activityText(u.lang, u.mode, kind, detail); !ok {
				return
			}
		}
		u.activity.AddLine(stamp + "  " + line)
	})
}

// ModeChanged shows the session's new mode in the banner; the activity line
// comes with Activity(ActModeSupervised).
func (u *WindowUI) ModeChanged(mode proto.Mode) {
	u.post(func() {
		u.mode = mode
		if !u.ended && !u.finished {
			u.setBanner(true)
		}
	})
}

// connected shows the session as connected (UI thread).
func (u *WindowUI) connected() {
	u.setBanner(true)
	u.screen.Enable(true)
	u.setStatus(u.text("connected", u.supporter))
	u.w.AddTray(u.text("tray_tip", u.supporter)) // the banner still shows it if this fails
}

// disconnected shows that nobody is connected any more: the banner goes
// grey, screen view goes off and the tray icon goes away (UI thread).
func (u *WindowUI) disconnected() {
	if q := u.ask; q != nil {
		u.closeQuestion(q)
		q.answer <- false
	}
	u.setScreen(false)
	u.screen.Enable(false)
	u.setBanner(false)
	u.w.RemoveTray()
}

// Ended tells the helpee the session is over.
func (u *WindowUI) Ended(reason string) {
	u.post(func() {
		u.ended = true
		u.disconnected()
		u.setStatus(u.text("ended"))
	})
}

// WaitRetry tells the helpee that several connection attempts failed and
// waits until they click New code. It returns ctx.Err() when ctx ends and
// an error when the window is gone. It is Deps.WaitRetry.
func (u *WindowUI) WaitRetry(ctx context.Context) error {
	retry := make(chan struct{}, 1)
	if !u.call(func() {
		u.retry = retry
		u.codeTitle.Show(false)
		u.code.Show(false)
		u.hint.SetText(u.text("retry_click"))
		u.hint.Show(true)
		u.newCode.Show(true)
		u.w.Flash()
	}) {
		return errWindowClosed
	}
	select {
	case <-retry:
		return nil
	case <-ctx.Done():
		u.call(func() {
			if u.retry == retry {
				u.retry = nil
				u.newCode.Show(false)
			}
		})
		return ctx.Err()
	case <-u.w.Destroyed():
		return errWindowClosed
	}
}

// newCodeClicked handles New code (UI thread).
func (u *WindowUI) newCodeClicked() {
	r := u.retry
	if r == nil {
		return
	}
	u.retry = nil
	u.newCode.Show(false)
	u.hint.SetText(u.text("connecting"))
	u.layout()
	r <- struct{}{}
}

// Finished shows how the session ended, given RunClient's result, in plain
// words (an unreachable relay gets its own message, any other error a
// general one), and turns End session into Close; the window stays until
// the helpee closes it.
func (u *WindowUI) Finished(err error) {
	u.post(func() {
		u.finished = true
		u.disconnected()
		u.retry = nil
		u.showCodePanel(false)
		// Plain words only: the technical error is for the console and logs.
		var status string
		switch {
		case errors.Is(err, ErrDenied):
			status = u.text("denied")
		case err == nil || u.ended:
			status = u.text("ended")
		case errors.Is(err, ErrRelayUnreachable):
			status = u.text("relay_unreachable")
		default:
			status = u.text("error_generic")
		}
		u.setStatus(status)
		u.end.SetText(u.text("btn_close"))
		u.end.Enable(true)
	})
}
