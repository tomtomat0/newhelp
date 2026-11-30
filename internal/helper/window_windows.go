package helper

import (
	"context"
	"errors"
	"strings"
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
	winWidth  = 440
	winHeight = 600
	margin    = 28
	inner     = winWidth - 2*margin
	pad       = 16 // between a card's border and its content
	ring      = 3  // a button's control is this much bigger than its shape, for the focus ring
	btnH      = 40
	btnMin    = 100
	btnGap    = 8
	pillH     = 26
	topGap    = 24
	gapY      = 8  // between the parts of a card
	secGap    = 14 // between the sections of the window
	below     = 24 - ring
	// minActivity is the least height the activity list gets; the window
	// grows when the rest needs more room (as far as the screen allows).
	minActivity = 56
	checkH      = 24
)

// maxStatus is the most characters the status line shows.
const maxStatus = 300

// allowDelay is how long Allow stays disabled once a question opens
// (winui.AllowDelay).
const allowDelay = winui.AllowDelay

// PermanentAllowDelay is how long Allow stays disabled once the permanent
// access setup question opens: it gives more away than a session, so the
// helpee gets longer to read it.
const PermanentAllowDelay = 2 * time.Second

// errWindowClosed is returned by WaitRetry when the window is gone.
var errWindowClosed = errors.New("the window was closed")

// WindowUI is the helpee's window: a pill saying who is connected, the code
// to read out, the Allow/Deny questions, the screen view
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
	pill, modeText        *winui.Control // while connected: "Connected: Tom" and the mode, muted
	codeTitle, code, hint *winui.Control
	codeCard, askCard     *winui.Card
	need                  int  // the client height the last layout wanted (tests read it)
	connNow               bool // someone is connected (the pill may still be hidden)
	laying                bool // layout is running (it can resize the window, which calls it again)
	active                bool // someone has connected: the activity parts are shown
	newCode               *winui.Control
	prompt, allow, deny   *winui.Control
	status, screen        *winui.Control
	actTitle, activity    *winui.Control
	end                   *winui.Control
	codes                 int                     // codes shown so far
	mode                  proto.Mode              // the session's mode, once asked
	supporter             string                  // printable, cut
	asker                 *winui.Asker[*question] // the Allow/Deny questions
	retry                 chan struct{}           // waiting for New code, if not nil
	ended                 bool                    // Ended has been called
	finished              bool                    // Finished has been called
	allowDelay            time.Duration           // allowDelay; tests set it
	permDelay             time.Duration           // PermanentAllowDelay; tests set it

	// The permanent access setup panel, shown in place of prompt, with
	// permScreen: also allow screen view when the helpee is away.
	permQ, permNote, permBody, permHonest, permReplaces, permScreen *winui.Control
}

// question is an open Allow/Deny question.
type question struct {
	screen    bool   // a screen view question, not the Allow question
	permanent bool   // the permanent access setup question
	show      func() // shows its text (UI thread)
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

	u.pill = w.Pill(margin, topGap, inner, pillH, "")
	u.modeText = w.Label(margin, topGap, inner, 16, "")
	u.modeText.SetStyle(winui.StyleSmall)
	u.modeText.SetMuted(true)
	u.pill.Show(false)
	u.modeText.Show(false)

	// The cards sit behind the controls on them.
	u.codeCard = w.Card(margin, 0, inner, 100, winui.CardSurface)
	u.askCard = w.Card(margin, 0, inner, 100, winui.CardAccent)
	u.codeCard.Show(false)
	u.askCard.Show(false)

	// The code, or the question in its place; layout places them.
	u.codeTitle = w.Label(margin, 0, inner, 30, u.text("code_title"))
	u.codeTitle.SetStyle(winui.StyleTitle)
	u.hint = w.Label(margin, 0, inner, 20, u.text("code_hint"))
	u.hint.SetStyle(winui.StyleBody)
	u.hint.SetMuted(true)
	u.code = w.Label(margin+pad, 0, inner-2*pad, 54, "")
	u.code.SetStyle(winui.StyleCode)
	u.newCode = w.Button(margin-ring, 0, btnMin, btnH, u.text("btn_new_code"), u.newCodeClicked)
	u.newCode.SetKind(winui.Primary)
	u.prompt = w.Label(margin+pad, 0, inner-2*pad, 22, "")
	u.prompt.SetStyle(winui.StyleHeading)
	// The setup panel; its check box only says what to set up (it answers
	// nothing).
	u.permQ = w.Label(margin+pad, 0, inner-2*pad, 22, "")
	u.permQ.SetStyle(winui.StyleHeading)
	u.permNote = w.Label(margin+pad, 0, inner-2*pad, 16, "")
	u.permNote.SetStyle(winui.StyleSmall)
	u.permNote.SetMuted(true)
	u.permBody = w.Label(margin+pad, 0, inner-2*pad, 16, "")
	u.permBody.SetStyle(winui.StyleSmall)
	u.permHonest = w.Label(margin+pad, 0, inner-2*pad, 16, "")
	u.permHonest.SetStyle(winui.StyleSmall)
	u.permReplaces = w.Label(margin+pad, 0, inner-2*pad, 16, "")
	u.permReplaces.SetStyle(winui.StyleSmall)
	u.permReplaces.SetMuted(true)
	u.permScreen = w.CheckBox(margin+pad, 0, inner-2*pad, checkH, u.text("perm_screen"), nil)
	// Both buttons are Secondary and neither is the default: Enter answers
	// nothing. The setup check box comes first in the Tab order, then Allow.
	u.allow = w.Button(margin+pad-ring, 0, btnMin, btnH, u.text("btn_allow"), nil)
	u.deny = w.Button(margin+pad-ring+btnMin+btnGap, 0, btnMin, btnH, u.text("btn_deny"), nil)
	u.status = w.Label(margin, 0, inner, 16, "")
	u.status.SetStyle(winui.StyleSmall)
	u.status.SetMuted(true)
	for _, c := range append([]*winui.Control{u.codeTitle, u.code, u.hint, u.newCode, u.status}, u.questionControls()...) {
		c.Show(false)
	}

	u.actTitle = w.Label(margin, 0, inner, 20, u.text("activity"))
	u.actTitle.SetFont(10, true)
	u.activity = w.ListBox(margin, 0, inner, 100)
	u.screen = w.CheckBox(margin, 0, inner, checkH, u.text("screen_toggle"), u.screenToggled)
	u.screen.Enable(false)
	u.end = w.Button(winWidth-margin+ring-btnMin, winHeight-below-btnH, btnMin, btnH, u.text("btn_end"), u.close)
	for _, c := range []*winui.Control{u.actTitle, u.activity, u.screen} {
		c.Show(false)
	}
	u.asker = winui.NewAsker(w, winui.AskerOptions[*question]{
		Allow: u.allow, Deny: u.deny,
		Focus: u.activity, // a key pressed meanwhile can't answer
		Show: func(q *question) {
			u.showCodePanel(false) // the question takes the code's place
			q.show()
		},
		Hide:     u.hideQuestion,
		OnAnswer: u.answered,
		Changed:  u.layout,
	})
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

// fit gives a label the height its wrapped text needs at x, y with width cx
// and returns it (at least one line).
func fit(c *winui.Control, x, y, cx int) int {
	c.Move(x, y, cx, 20)
	h := max(c.TextHeight(), 16)
	c.Move(x, y, cx, h)
	return h
}

// fitCheck gives a check box the height its wrapped label needs at x, y with
// width cx and returns it (at least checkH). The label starts 26 DIPs from
// the left of the control.
func fitCheck(c *winui.Control, x, y, cx int) int {
	c.Move(x, y, cx-26, checkH)
	h := max(checkH, c.TextHeight()+6)
	c.Move(x, y, cx, h)
	return h
}

// layout stacks the shown parts of the window: the pill, the code (or New
// code) or the question card, the status line, and the activity parts: the
// list takes the room left above the check box and End session. The permanent
// access setup panel needs that room too, so while it is open the status
// line and the activity parts are hidden (nothing runs meanwhile: the
// session serves one request at a time). The window grows when the parts
// need more than winHeight, as far as the screen allows; the activity list
// takes what is left (UI thread).
func (u *WindowUI) layout() {
	if u.end == nil || u.asker == nil || u.laying {
		return // still being made, or called by its own resize
	}
	u.laying = true
	defer func() { u.laying = false }()
	if !u.layoutMode(false) {
		// Too little room (a small screen at 200 %): the tight form. It drops
		// the status line (the activity list says the same), shrinks the list
		// and the air, and the setup panel, the tallest part, also gives up
		// the pill and shares its button row with End session.
		u.layoutMode(true)
	}
}

// layoutMode places the parts; compact is the tight form for a small screen. It
// reports whether the window got the height it wanted (UI thread).
func (u *WindowUI) layoutMode(compact bool) bool {
	q, open := u.asker.Current()
	panel := open && q.permanent
	pad, gapY, secGap, topGap := pad, gapY, secGap, topGap
	if compact {
		pad, gapY, secGap, topGap = 12, 4, 8, 12
	}
	u.pill.Show(u.connNow && !(compact && panel))
	u.modeText.Show(u.connNow && !(compact && panel))
	minAct := minActivity
	if compact {
		minAct = 28
	}
	group := u.active && !panel
	u.status.Show(!panel && u.status.Text() != "" && !(compact && group))
	for _, c := range []*winui.Control{u.screen, u.actTitle, u.activity} {
		c.Show(group)
	}

	y := topGap
	if u.pill.Visible() {
		pw := min(u.pill.TextWidth(u.pill.Text())+60, inner)
		u.pill.Move(margin, y, pw, pillH)
		mode := u.modeText.Text()
		if mw := u.modeText.TextWidth(mode) + 4; pw+btnGap+mw <= inner {
			u.modeText.Move(margin+pw+btnGap, y+(pillH-16)/2, mw, 16)
			y += pillH
		} else {
			y += pillH + 4
			y += fit(u.modeText, margin, y, inner)
		}
		y += secGap + 2
	}
	if u.codeTitle.Visible() {
		y += fit(u.codeTitle, margin, y, inner) + 6
	}
	if u.hint.Visible() {
		y += fit(u.hint, margin, y, inner) + secGap
	}
	if u.newCode.Visible() {
		u.newCode.Move(margin-ring, y, max(btnMin, u.newCode.TextWidth(u.newCode.Text())+2*20+2*ring), btnH)
		y += btnH + secGap
	}
	u.codeCard.Show(u.code.Visible())
	if u.code.Visible() {
		cw := min(u.code.TextWidth(u.code.Text())+16, inner-2*pad)
		u.code.Move(margin+(inner-cw)/2, y+pad+2, cw, 54)
		ch := max(u.code.TextHeight(), 40)
		u.code.Move(margin+(inner-cw)/2, y+pad+2, cw, ch)
		u.codeCard.Move(margin, y, inner, ch+2*pad+4)
		y += ch + 2*pad + 4 + secGap
	}

	u.askCard.Show(open)
	if open {
		cx, cw := margin+pad, inner-2*pad
		cy := y + pad
		if panel {
			for _, c := range []*winui.Control{u.permQ, u.permNote, u.permBody, u.permHonest, u.permReplaces} {
				if c.Visible() {
					cy += fit(c, cx, cy, cw) + gapY
				}
			}
			cy += fitCheck(u.permScreen, cx, cy, cw) + gapY
		} else {
			cy += fit(u.prompt, cx, cy, cw) + gapY + 4
		}
		bmin, bpad := btnMin, 20
		if compact {
			bmin, bpad = 80, 12 // three buttons share the row
		}
		aw := max(bmin, u.allow.TextWidth(u.allow.Text())+2*bpad+2*ring)
		dw := max(bmin, u.deny.TextWidth(u.deny.Text())+2*bpad+2*ring)
		u.allow.Move(cx-ring, cy-ring, aw, btnH)
		u.deny.Move(cx-ring+aw+btnGap, cy-ring, dw, btnH)
		if compact && panel {
			ew := max(bmin, u.end.TextWidth(u.end.Text())+2*bpad+2*ring)
			u.end.Move(margin+inner-pad+ring-ew, cy-ring, ew, btnH)
		}
		cy += btnH - 2*ring + pad
		u.askCard.Move(margin, y, inner, cy-y)
		y = cy + secGap
	}
	if u.status.Visible() {
		y += fit(u.status, margin, y, inner) + 10
	}
	if group {
		u.actTitle.Move(margin, y, inner, 20)
		y += 24
	}

	// The window is as high as the parts above and the bottom row need, but
	// never less than winHeight.
	need := y + 12 + btnH + below
	if compact && panel {
		need = y + 12
	}
	sh := checkH
	if group {
		sh = fitCheck(u.screen, margin, y, inner)
		need = y + minAct + 10 + sh + 12 + btnH + below
	}
	u.need = need
	want := max(winHeight, need)
	if compact && panel {
		want = need
	}
	if _, cur := u.w.ClientSize(); cur != want {
		u.w.SetClientSize(winWidth, want)
	}
	_, height := u.w.ClientSize()

	endY := height - below - btnH
	if !(compact && panel) {
		ew := max(btnMin, u.end.TextWidth(u.end.Text())+2*20+2*ring)
		u.end.Move(winWidth-margin+ring-ew, endY, ew, btnH)
	}
	if group {
		scrY := endY - 10 - sh
		u.screen.Move(margin, scrY, inner, sh)
		u.activity.Move(margin, y, inner, max(scrY-10-y, minAct))
	}
	return height >= u.need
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
	return u.w.Call(func() {
		f()
		u.layout()
	})
}

func (u *WindowUI) text(key string, args ...any) string {
	return i18n.Tf(u.lang, key, args...)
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

// setBanner shows whether someone is connected: the pill with who and the
// muted mode next to it, and End session as a Danger button; nobody is
// connected: no pill, End session Secondary (UI thread).
func (u *WindowUI) setBanner(connected bool) {
	u.connNow = connected
	u.pill.Show(connected)
	u.modeText.Show(connected)
	if connected {
		mode := BannerMode(u.lang, u.mode)
		// The existing text says "Connected: Tom – <mode>"; the pill gets
		// the first part and the mode goes beside it.
		u.pill.SetText(strings.TrimSuffix(u.text("banner_connected", u.supporter, mode), " – "+mode))
		u.modeText.SetText(mode)
		u.end.SetKind(winui.Danger)
	} else {
		u.pill.SetText("")
		u.modeText.SetText("")
		u.end.SetKind(winui.Secondary)
	}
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

// MoveTo moves the window's top-left corner to x, y pixels (a one-time
// helper started with --at opens where the start screen was). Call it on the
// goroutine that created the window, before Loop.
func (u *WindowUI) MoveTo(x, y int) { u.w.MoveTo(x, y) }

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
		u.code.SetText(displayCode(code))
		u.hint.SetText(u.text("code_hint"))
		u.showCodePanel(true)
		u.setStatus("")
	})
}

// displayCode is code as the window shows it: eight digits as "1234 5678"
// (a space after the fourth; display only), anything else as it is.
func displayCode(code string) string {
	if len(code) == 8 && strings.Trim(code, "0123456789") == "" {
		return code[:4] + " " + code[4:]
	}
	return code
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

// showPrompt shows text as an Allow/Deny question (UI thread).
func (u *WindowUI) showPrompt(text string) {
	u.prompt.SetText(text)
	u.prompt.Show(true)
}

// hideQuestion hides a question's text and panel (UI thread); the Asker
// hides Allow and Deny.
func (u *WindowUI) hideQuestion(*question) {
	for _, c := range u.questionControls() {
		c.Show(false)
	}
}

// answered runs as the helpee answers q, before it closes (UI thread): the
// setup question notes the screen view box, Allow on a screen view question
// switches screen view on.
func (u *WindowUI) answered(q *question, allow bool) {
	if q.permanent {
		q.screenAway = allow && u.permScreen.Checked()
	}
	if allow && q.screen {
		u.setScreen(true)
	}
}

// AskAllow asks the helpee whether supporter may connect in mode, with
// Allow and Deny buttons (neither answers Enter). It returns false, closing
// the question, when ctx ends.
func (u *WindowUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	name := supporterName(supporter)
	text := u.text("allow_prompt", name, ModeText(u.lang, mode))
	q := winui.NewQuestion(&question{show: func() { u.showPrompt(text) }})
	return u.asker.Ask(ctx, q, u.allowDelay, func() { u.mode, u.supporter = mode, name })
}

// AskPermanent is the permanent access setup question (install.PairDeps.Ask):
// it says what letting q.Supporter connect later means, with the
// supporter's note and the supporter whose access it replaces if there are
// any, and a check box, unticked, to also allow screen view when the helpee
// is away. Allow stays disabled for PermanentAllowDelay; neither button
// answers Enter. It returns whether the helpee allowed it and ticked the
// box; (false, false), closing the panel, when ctx ends.
func (u *WindowUI) AskPermanent(ctx context.Context, q install.Question) (allow, screenAway bool) {
	// install.Pair has made them printable and cut; again, to be sure.
	name := supporterName(q.Supporter)
	note := noteOr(q.Note, "")
	replaces := noteOr(q.Replaces, "")
	pq := &question{permanent: true, show: func() {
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
	}}
	if !u.asker.Ask(ctx, winui.NewQuestion(pq), u.permDelay, nil) {
		return false, false
	}
	return true, pq.screenAway // set before the answer was sent
}

// AskScreenView asks the helpee to let supporter see the screen, giving the
// supporter's note as the reason if there is one. Allow (or ticking the
// check box meanwhile) switches screen view on. It returns whether it did;
// false, closing the question, when ctx ends.
func (u *WindowUI) AskScreenView(ctx context.Context, supporter, note string) bool {
	name := supporterName(supporter)
	text := u.text("screen_prompt", name)
	if note = noteOr(note, ""); note != "" {
		text = u.text("screen_prompt_note", name, note)
	}
	q := winui.NewQuestion(&question{screen: true, show: func() { u.showPrompt(text) }})
	return u.asker.Ask(ctx, q, u.allowDelay, nil)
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
	if q, open := u.asker.Current(); on && open && q.screen {
		u.asker.Answer(true)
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
	u.active = true
	u.setBanner(true)
	u.screen.Enable(true)
	u.setStatus(u.text("connected", u.supporter))
	u.w.AddTray(u.text("tray_tip", u.supporter)) // the banner still shows it if this fails
}

// disconnected shows that nobody is connected any more: the banner goes
// grey, screen view goes off and the tray icon goes away (UI thread).
func (u *WindowUI) disconnected() {
	u.asker.Cancel()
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
