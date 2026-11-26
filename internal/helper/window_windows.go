package helper

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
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

// PermanentAllowDelay is how long Allow stays disabled once the permanent
// access setup question opens: it gives more away than a session, so the
// helpee gets longer to read it.
const PermanentAllowDelay = 2 * time.Second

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
	install               *winui.Control // "Install RemoteHelp on this PC", under the code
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
	permDelay             time.Duration // PermanentAllowDelay; tests set it
	installFunc           func() error  // SetInstall's f; nil: no link
	installing, installed bool          // installFunc is running / has succeeded

	// The permanent access setup panel, shown in place of prompt, with
	// permScreen: also allow screen view when the helpee is away.
	permQ, permNote, permBody, permHonest, permReplaces, permScreen *winui.Control
}

// question is an open Allow/Deny question.
type question struct {
	screen    bool      // a screen view question, not the Allow question
	permanent bool      // the permanent access setup question
	answer    chan bool // gets the answer; buffered
	// screenAway is, for a permanent question answered Allow, whether the
	// screen view box was ticked. It is set before the answer is sent.
	screenAway bool
}

// NewWindowUI creates the helpee's window in lang ("de" or "en"); noAdmin
// says in the title that it runs without administrator rights. The calling
// goroutine must have called runtime.LockOSThread and must then call Loop.
func NewWindowUI(lang string, noAdmin bool) (*WindowUI, error) {
	return newWindowUI(lang, noAdmin, false)
}

func newWindowUI(lang string, noAdmin, hidden bool) (*WindowUI, error) {
	u := &WindowUI{lang: lang, done: make(chan struct{}), mode: proto.ModeSupervised,
		allowDelay: allowDelay, permDelay: PermanentAllowDelay}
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
	u.install = w.Button(margin, 0, 150, 30, u.text("install_link"), u.installClicked)
	u.prompt = w.Label(margin, 0, inner, 68, "")
	u.prompt.SetFont(11, false)
	// The setup panel; its check box comes before Deny and Allow in the Tab
	// order and only says what to set up (it answers nothing).
	u.permQ = w.Label(margin, 0, inner, 40, "")
	u.permQ.SetFont(11, true)
	u.permNote = w.Label(margin, 0, inner, 20, "")
	u.permBody = w.Label(margin, 0, inner, 80, "")
	u.permHonest = w.Label(margin, 0, inner, 48, "")
	u.permReplaces = w.Label(margin, 0, inner, 20, "")
	u.permScreen = w.CheckBox(margin, 0, inner, 24, u.text("perm_screen"), nil)
	// Neither button is the default: Enter answers nothing. Deny is made
	// first so it is the first Tab stop.
	u.deny = w.Button(margin+142, 0, 130, 34, u.text("btn_deny"), func() { u.answer(false) })
	u.allow = w.Button(margin, 0, 130, 34, u.text("btn_allow"), func() { u.answer(true) })
	u.status = w.Label(margin, 0, inner, 36, "")
	for _, c := range append([]*winui.Control{u.codeTitle, u.code, u.hint, u.newCode, u.install, u.status}, u.questionControls()...) {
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
// rest of the room above End session. The permanent access setup panel
// needs that room too, so while it is open the status line, the check box
// and the activity list are hidden (nothing runs meanwhile: the session
// serves one request at a time). It works from the actual client height,
// which is less than winHeight on a screen too small for it (UI thread).
func (u *WindowUI) layout() {
	if u.end == nil {
		return // still being made
	}
	panel := u.ask != nil && u.ask.permanent
	u.status.Show(!panel && u.status.Text() != "")
	for _, c := range []*winui.Control{u.screen, u.actTitle, u.activity} {
		c.Show(!panel)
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
	place(u.install, margin, max(u.install.TextWidth(u.install.Text())+24, 150), 30, 12)
	place(u.prompt, margin, inner, max(u.prompt.TextHeight(), 20), 6)
	for _, c := range []*winui.Control{u.permQ, u.permNote, u.permBody, u.permHonest, u.permReplaces} {
		place(c, margin, inner, max(c.TextHeight(), 20), 6)
	}
	place(u.permScreen, margin, inner, 24, 6)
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
	u.showInstall()
}

// showInstall shows the install link under the code while there is one to
// offer (UI thread).
func (u *WindowUI) showInstall() {
	u.install.Show(u.installFunc != nil && !u.installed && u.code.Visible())
}

// SetInstall shows an "Install RemoteHelp on this PC" button under the code,
// which runs f (off the UI thread) and then says whether it worked; after a
// failure it can be clicked again, after success it goes. nil hides it.
func (u *WindowUI) SetInstall(f func() error) {
	u.post(func() {
		u.installFunc = f
		u.install.Enable(!u.installing)
		u.showInstall()
	})
}

// installClicked handles the install link (UI thread).
func (u *WindowUI) installClicked() {
	f := u.installFunc
	if f == nil || u.installing || u.installed {
		return
	}
	u.installing = true
	u.install.Enable(false)
	go func() {
		err := f()
		u.post(func() {
			u.installing = false
			if err == nil {
				u.installed = true
				u.setStatus(u.text("installed"))
			} else {
				u.setStatus(u.text("install_failed", err))
			}
			u.install.Enable(true)
			u.showInstall()
		})
	}()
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

// questionControls are the controls of every kind of question.
func (u *WindowUI) questionControls() []*winui.Control {
	return []*winui.Control{u.prompt, u.permQ, u.permNote, u.permBody, u.permHonest, u.permReplaces, u.permScreen, u.allow, u.deny}
}

// openQuestion shows q in place of the code, show making its text visible,
// and draws the helpee's attention (UI thread). Focus moves to the activity
// list so a key pressed meanwhile can't answer it, and Allow stays disabled
// for delay so a click meant for something else can't either.
func (u *WindowUI) openQuestion(q *question, delay time.Duration, show func()) {
	if u.ask != nil {
		old := u.ask
		u.closeQuestion(old)
		old.answer <- false
	}
	u.ask = q
	u.showCodePanel(false)
	show()
	u.activity.Focus()
	u.allow.Enable(delay <= 0)
	if delay > 0 {
		time.AfterFunc(delay, func() {
			u.w.Post(func() {
				if u.ask == q {
					u.allow.Enable(true)
				}
			})
		})
	}
	u.allow.Show(true)
	u.deny.Show(true)
	u.w.Flash()
}

// showPrompt shows text as an Allow/Deny question (UI thread).
func (u *WindowUI) showPrompt(text string) {
	u.prompt.SetText(text)
	u.prompt.Show(true)
}

// closeQuestion hides q if it is still open (UI thread).
func (u *WindowUI) closeQuestion(q *question) {
	if q == nil || u.ask != q {
		return
	}
	u.ask = nil
	for _, c := range u.questionControls() {
		c.Show(false)
	}
}

// answer handles Allow and Deny (UI thread).
func (u *WindowUI) answer(allow bool) {
	q := u.ask
	if q == nil {
		return
	}
	if q.permanent {
		q.screenAway = allow && u.permScreen.Checked()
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
		u.openQuestion(q, u.allowDelay, func() { u.showPrompt(u.text("allow_prompt", name, modeText(u.lang, mode))) })
	})
}

// AskPermanent is the permanent access setup question (install.PairDeps.Ask):
// it says what letting q.Supporter connect later means, with the
// supporter's note and the supporter whose access it replaces if there are
// any, and a check box, unticked, to also allow screen view when the helpee
// is away. Allow stays disabled for PermanentAllowDelay; neither button
// answers Enter. It returns whether the helpee allowed it and ticked the
// box; (false, false), closing the panel, when ctx ends.
func (u *WindowUI) AskPermanent(ctx context.Context, q install.Question) (allow, screenAway bool) {
	pq := &question{permanent: true, answer: make(chan bool, 1)}
	// install.Pair has made them printable and cut; again, to be sure.
	name := supporterName(q.Supporter)
	note := noteOr(q.Note, "")
	replaces := noteOr(q.Replaces, "")
	if !u.askQuestion(ctx, pq, func() {
		u.openQuestion(pq, u.permDelay, func() {
			u.permQ.SetText(u.text("perm_q", name))
			u.permBody.SetText(u.text("perm_body", name))
			u.permHonest.SetText(u.text("perm_honest", name))
			u.permNote.SetText("")
			if note != "" {
				u.permNote.SetText(u.text("perm_note", name, note))
			}
			u.permReplaces.SetText("")
			if replaces != "" {
				u.permReplaces.SetText(u.text("perm_replaces", replaces))
			}
			u.permScreen.SetChecked(false)
			for _, c := range []*winui.Control{u.permQ, u.permBody, u.permHonest, u.permScreen} {
				c.Show(true)
			}
			u.permNote.Show(note != "")
			u.permReplaces.Show(replaces != "")
		})
	}) {
		return false, false
	}
	return true, pq.screenAway // set before the answer was sent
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
		u.openQuestion(q, u.allowDelay, func() { u.showPrompt(text) })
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
		case errors.Is(err, ErrPCBusy):
			status = u.text("busy_permanent", BusyName(u.lang, err))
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
