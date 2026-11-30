package agent

import (
	"context"
	"errors"
	"runtime"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/textsafe"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// Layout, in DIPs.
const (
	margin = 24
	pad    = 16 // between a card's border and its content
	// ring is how much a button's control is bigger than its shape on each
	// side, for the focus ring.
	ring   = 3
	btnH   = 40 // a button's control
	btnMin = 100
	btnGap = 8
	below  = 24 - ring // under the bottom row of buttons

	bannerW = 600
	bannerH = 44
	// bannerMaxW is the widest the banner grows for a long text.
	bannerMaxW = 900
	pillH      = 26
	checkH     = 24

	actW = 460
	actH = 420
	// minList is the least height the activity list gets.
	minList = 56

	sumW = 460
	sumH = 400
	// maxLine is the most characters of an activity or summary line shown.
	maxLine = 300
)

// resync is how long after a click on the screen view box the boxes show
// the service's state again (it says nothing if it refuses to switch on).
const resync = 2 * time.Second

// trayRetry is how often the tray icon is tried again while Windows has no
// taskbar for it (at logon).
const trayRetry = 5 * time.Second

const title = "RemoteHelp"

// PartUI is what the client sees of permanent access (UI): a hidden window
// that owns the tray icon and its menu, the connected banner at the top of
// the screen, the activity window (with the Allow and screen view
// questions), the End session confirmation and the summary of a missed
// session, in German or English. Every window runs on its own locked OS
// thread; the tray's is the one that calls NewPartUI and Loop. Its UI
// methods may be called from any goroutine but those threads.
type PartUI struct {
	lang   string
	a      Actions
	hidden bool // tests: no window is ever shown

	allowDelay time.Duration // tests set it
	// msgBox shows a message box over owner (nil: none) and returns the
	// button chosen; tests replace it.
	msgBox func(owner *winui.Window, text string, flags uint32) int

	tray *winui.Window
	ban  *bannerWin
	act  *actWin

	mu       sync.Mutex
	status   link.Status
	off      bool
	endClose chan struct{} // closed to close the open End confirmation; nil if none is open
	sums     map[*sumWin]bool

	notices sync.WaitGroup
	offOnce sync.Once

	// Tray thread only.
	asking   bool // the turn-off question is open
	retrying bool // a tray retry is scheduled
}

// bannerWin is the connected banner (its fields: banner thread).
type bannerWin struct {
	w                       *winui.Window
	pill, mode, screen, end *winui.Control // "Tom is connected", the mode (muted), the check box, End session
	shown                   bool
	width                   int // the client width set last, in DIPs
}

// actWin is the activity window (its fields: its thread).
type actWin struct {
	u                                *PartUI
	w                                *winui.Window
	card                             *winui.Card // behind an open question
	prompt, allow, deny, title, list *winui.Control
	asker                            *winui.Asker[*question]
	shown, placed, laying            bool
}

// question is an Allow/Deny question in the activity window.
type question struct {
	text   string
	screen bool // a screen view question
}

// sumWin is a summary window.
type sumWin struct {
	w                *winui.Window
	title, head      *winui.Control // the heading, and the time and name line
	lines            *winui.Control
	turnOff, ok      *winui.Control
	result           chan bool // buffered
	asking, answered bool      // its thread
	laying           bool      // layout is running (it can resize the window, which calls it again)
}

// NewPartUI makes the session part's windows in lang ("de" or "en"); a
// gets what the client does. The calling goroutine must have called
// runtime.LockOSThread and must then call Loop. Nothing shows until the
// first SetStatus.
func NewPartUI(lang string, a Actions) (*PartUI, error) { return newPartUI(lang, a, false) }

func newPartUI(lang string, a Actions, hidden bool) (*PartUI, error) {
	u := &PartUI{lang: lang, a: a, hidden: hidden, allowDelay: winui.AllowDelay, sums: map[*sumWin]bool{}}
	u.msgBox = func(owner *winui.Window, text string, flags uint32) int {
		return winui.MessageBox(owner, title, text, flags)
	}
	tray, err := winui.NewWindow(winui.Options{Title: title, Width: 200, Height: 100, Hidden: true,
		OnClose: func() {}}) // never shown; only Off closes it
	if err != nil {
		return nil, err
	}
	u.tray = tray
	if u.ban, err = u.newBanner(); err == nil {
		u.act, err = u.newActivity()
	}
	if err != nil {
		u.Off()
		return nil, err
	}
	return u, nil
}

// Loop handles the tray until Off. Call it on the goroutine that called
// NewPartUI.
func (u *PartUI) Loop() { u.tray.Loop() }

// Wait waits until the client has closed the messages TurnedOff and
// RequestFailed showed.
// Call it after Loop, before exiting.
func (u *PartUI) Wait() { u.notices.Wait() }

func (u *PartUI) text(key string, args ...any) string { return i18n.Tf(u.lang, key, args...) }

// name is the supporter's name fit to show: printable, cut, "Your
// supporter" if nothing is left.
func (u *PartUI) name(s string) string { return DisplayName(u.lang, s) }

// SetStatus shows the status: the tray (always, with the connected icon and
// End session while connected) and the banner while connected.
func (u *PartUI) SetStatus(st link.Status) {
	u.mu.Lock()
	if u.off {
		u.mu.Unlock()
		return
	}
	was := u.status.Connected
	u.status = st
	u.mu.Unlock()
	name := u.name(st.Supporter)
	u.tray.Post(func() { u.updateTray(st, name) })
	u.ban.w.Post(func() { u.updateBanner(st, name) })
	if !st.Connected {
		u.closeEnd()
		if was {
			u.act.w.Post(func() { u.act.closeScreenQuestion() })
		}
	}
}

func (u *PartUI) currentStatus() link.Status {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.status
}

// updateTray shows st in the tray (tray thread).
func (u *PartUI) updateTray(st link.Status, name string) {
	tip, icon := u.text("tray_permanent", name), winui.TrayIdle
	items := []winui.MenuItem{{Text: u.text("menu_activity"), OnClick: u.showActivity}}
	if st.Connected {
		tip, icon = u.text("tray_connected_perm", name), winui.TrayConnected
		on := st.ScreenOn
		items = append(items, winui.MenuItem{Text: u.text("screen_toggle"), Checked: on, OnClick: func() { u.screenClicked(!on) }})
	}
	items = append(items, winui.MenuItem{Text: u.text("menu_turn_off"), OnClick: u.askTurnOff})
	if st.Connected {
		items = append(items, winui.MenuItem{Text: u.text("menu_end"), OnClick: u.openEnd})
	}
	u.tray.SetTrayIcon(icon)
	u.tray.SetTrayMenu(items)
	if err := u.tray.AddTray(tip); err != nil {
		u.retryTray()
	}
}

// retryTray tries the tray icon again every trayRetry until it shows (tray
// thread); Windows adds it too once the taskbar starts.
func (u *PartUI) retryTray() {
	if u.retrying {
		return
	}
	u.retrying = true
	time.AfterFunc(trayRetry, func() {
		u.tray.Post(func() {
			u.retrying = false
			if !u.tray.TrayOn() && u.tray.AddTray(u.tray.TrayTip()) != nil {
				u.retryTray()
			}
		})
	})
}

// showActivity opens the activity window (any thread).
func (u *PartUI) showActivity() {
	u.act.w.Post(func() {
		u.act.show()
		u.act.w.Flash()
	})
}

// screenClicked switches screen view on or off from the banner's box or the
// menu (any thread). Ticking it while the supporter asks answers Allow.
func (u *PartUI) screenClicked(on bool) {
	u.act.w.Post(func() {
		if q, open := u.act.asker.Current(); on && open && q.screen {
			u.act.asker.Answer(true)
			return
		}
		u.a.ScreenView(on)
		time.AfterFunc(resync, func() {
			st := u.currentStatus()
			u.ban.w.Post(func() { u.ban.screen.SetChecked(st.Connected && st.ScreenOn) })
		})
	})
}

// askTurnOff asks turn_off_q (No the default) and turns permanent access off
// on Yes (tray thread).
func (u *PartUI) askTurnOff() {
	if u.asking {
		return
	}
	u.asking = true
	defer func() { u.asking = false }()
	name := u.name(u.currentStatus().Supporter)
	r := u.msgBox(nil, u.text("turn_off_q", name, name),
		winui.MBYesNo|winui.MBDefButton2|winui.MBIconWarning|winui.MBSetForeground|winui.MBTopMost)
	if r == winui.IDYes {
		u.a.TurnOff()
	}
}

// TurnedOff tells the client how their turn-off went, in a message box of
// its own (Wait waits for it).
func (u *PartUI) TurnedOff(err error) {
	key, icon := "turn_off_done", uint32(winui.MBIconInformation)
	var re *link.RemoteError
	switch {
	case err == nil:
	case errors.As(err, &re):
		key, icon = "turn_off_error", winui.MBIconError
	default:
		key, icon = "turn_off_failed", winui.MBIconError
	}
	u.notice(u.text(key), icon)
}

// RequestFailed tells the client plainly that their End session or screen
// view switch did not go through.
func (u *PartUI) RequestFailed(typ string, err error) {
	key := "screen_failed"
	if typ == link.TEndSession {
		key = "end_failed"
	}
	u.notice(u.text(key), winui.MBIconError)
}

// notice shows text in a message box of its own, on its own thread, so no
// window waits for it; Wait waits for it.
func (u *PartUI) notice(text string, icon uint32) {
	u.notices.Add(1)
	go func() {
		defer u.notices.Done()
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		u.msgBox(nil, text, winui.MBOK|icon|winui.MBSetForeground|winui.MBTopMost)
	}()
}

// Off closes every window; Loop returns.
func (u *PartUI) Off() {
	u.offOnce.Do(func() {
		u.mu.Lock()
		u.off = true
		var sums []*sumWin
		for s := range u.sums {
			sums = append(sums, s)
		}
		u.mu.Unlock()
		u.closeEnd()
		for _, s := range sums {
			s.w.Destroy()
		}
		if u.act != nil {
			u.act.w.Destroy()
		}
		if u.ban != nil {
			u.ban.w.Destroy()
		}
		u.tray.Destroy()
	})
}

// --- the banner ---

// bannerPad is the space left of the banner's first control, in DIPs.
const bannerPad = 16

func (u *PartUI) newBanner() (*bannerWin, error) {
	b := &bannerWin{}
	w, err := winui.Start(winui.Options{Title: title, Width: bannerW, Height: bannerH, TopMost: true, Popup: true,
		Hidden:   true,      // shown while connected
		OnClose:  func() {}, // Alt+F4 does not hide it: End session does
		OnResize: func(int, int) { u.layoutBanner(b) },
	}, func(w *winui.Window) {
		b.w = w
		b.pill = w.Pill(bannerPad, (bannerH-pillH)/2, 200, pillH, "")
		b.mode = w.Label(0, 0, 100, bannerH, "")
		b.mode.SetStyle(winui.StyleBody)
		b.mode.SetMuted(true)
		b.mode.SetSingleLine(true)
		b.screen = w.CheckBox(0, (bannerH-checkH)/2, 160, checkH, u.text("screen_toggle"), u.screenClicked)
		b.end = w.Button(0, (bannerH-btnH)/2, btnMin, btnH, u.text("btn_end"), u.openEnd)
		b.end.SetKind(winui.Danger)
	})
	if err != nil {
		return nil, err
	}
	w.Post(func() { u.layoutBanner(b) })
	return b, nil
}

// layoutBanner places the banner's controls: End session at the right, the
// screen view box beside it, the pill and the muted mode in the rest (banner
// thread). The mode is left out when no room is left for it.
func (u *PartUI) layoutBanner(b *bannerWin) {
	if b.end == nil {
		return
	}
	endW := max(btnMin, b.end.TextWidth(b.end.Text())+2*20+2*ring)
	boxW := b.screen.TextWidth(b.screen.Text()) + 28
	pillW := b.pill.TextWidth(b.pill.Text()) + 60
	modeW := b.mode.TextWidth(b.mode.Text()) + 4
	// 600 DIPs, wider (up to bannerMaxW) if the text needs it.
	need := bannerPad + pillW + btnGap + modeW + 16 + boxW + 12 + endW - 2*ring + 8
	if want := min(max(need, bannerW), bannerMaxW); want != b.width {
		b.width = want
		b.w.SetClientSize(want, bannerH)
	}
	cx, _ := b.w.ClientSize()
	endX := cx - 8 + ring - endW // the shape ends 8 DIPs from the edge
	b.end.Move(endX, (bannerH-btnH)/2, endW, btnH)
	boxX := endX + ring - 12 - boxW
	b.screen.Move(boxX, (bannerH-checkH)/2, boxW, checkH)
	room := boxX - 16 - bannerPad
	pw := min(pillW, max(room, 40))
	b.pill.Move(bannerPad, (bannerH-pillH)/2, pw, pillH)
	mw := min(modeW, room-pw-btnGap)
	b.mode.Show(mw >= 48)
	if mw >= 48 {
		b.mode.Move(bannerPad+pw+btnGap, 0, mw, bannerH)
	}
	if b.shown && !u.hidden {
		b.w.MoveTopCentre()
	}
}

// bannerPill is the connected text for the pill: the existing banner text
// without its leading dot (the pill draws its own) and without the mode
// (shown beside it, muted).
func (u *PartUI) bannerPill(name, mode string) string {
	text := strings.TrimPrefix(u.text("banner_permanent", name, mode), "● ")
	return strings.TrimSuffix(text, " – "+mode)
}

// updateBanner shows the banner with st while connected, else hides it
// (banner thread).
func (u *PartUI) updateBanner(st link.Status, name string) {
	b := u.ban
	if !st.Connected {
		if b.shown {
			b.shown = false
			b.w.Hide()
		}
		return
	}
	mode := helper.BannerMode(u.lang, st.Mode)
	b.pill.SetText(u.bannerPill(name, mode))
	b.mode.SetText(mode)
	b.screen.SetChecked(st.ScreenOn)
	u.layoutBanner(b) // for the new text
	if !b.shown {
		b.shown = true
		if !u.hidden {
			b.w.MoveTopCentre()
			b.w.Show()
		}
	}
}

// fit gives a label the height its wrapped text needs at x, y with width cx
// and returns it (at least one line).
func fit(c *winui.Control, x, y, cx int) int {
	c.Move(x, y, cx, 20)
	h := max(c.TextHeight(), 16)
	c.Move(x, y, cx, h)
	return h
}

// --- the activity window and its questions ---

// topGap is the space above an activity or summary window's first control.
const topGap = 20

func (u *PartUI) newActivity() (*actWin, error) {
	a := &actWin{u: u}
	_, err := winui.Start(winui.Options{Title: title, Width: actW, Height: actH, Hidden: true,
		EscCloses: true,
		OnClose:   func() { a.close() },
		OnResize:  func(int, int) { a.layout() },
	}, func(w *winui.Window) {
		a.w = w
		inner := actW - 2*margin
		// The question sits on an accent card above the list.
		a.card = w.Card(margin, topGap, inner, 100, winui.CardAccent)
		a.card.Show(false)
		a.prompt = w.Label(margin+pad, topGap+pad, inner-2*pad, 22, "")
		a.prompt.SetStyle(winui.StyleHeading)
		a.prompt.Show(false)
		// Both Secondary and neither the default; Allow comes first in the Tab
		// order, as in the other question windows.
		a.allow = w.Button(margin, 0, btnMin, btnH, u.text("btn_allow"), nil)
		a.deny = w.Button(margin, 0, btnMin, btnH, u.text("btn_deny"), nil)
		a.title = w.Label(margin, 0, inner, 20, u.text("activity"))
		a.title.SetFont(10, true)
		a.list = w.ListBox(margin, 0, inner, 100)
		// The M2 question panel: the question above the list.
		a.asker = winui.NewAsker(w, winui.AskerOptions[*question]{
			Allow: a.allow, Deny: a.deny,
			Focus: a.list, // a key pressed meanwhile can't answer
			Show: func(q *question) {
				a.prompt.SetText(q.text)
				a.prompt.Show(true)
				a.card.Show(true)
				a.show()
			},
			Hide: func(*question) {
				a.prompt.Show(false)
				a.card.Show(false)
			},
			Changed: a.layout,
		})
		a.layout()
	})
	if err != nil {
		return nil, err
	}
	return a, nil
}

// layout stacks the open question (if any, on its card) above the activity
// list; the window grows if they need more room than it has (its thread).
func (a *actWin) layout() {
	if a.asker == nil || a.laying {
		return
	}
	a.laying = true
	defer func() { a.laying = false }()
	inner := actW - 2*margin
	y := topGap
	if a.prompt.Visible() {
		cx, cw := margin+pad, inner-2*pad
		cy := y + pad
		cy += fit(a.prompt, cx, cy, cw) + 12
		aw := max(btnMin, a.allow.TextWidth(a.allow.Text())+2*20+2*ring)
		dw := max(btnMin, a.deny.TextWidth(a.deny.Text())+2*20+2*ring)
		a.allow.Move(cx-ring, cy-ring, aw, btnH)
		a.deny.Move(cx-ring+aw+btnGap, cy-ring, dw, btnH)
		cy += btnH - 2*ring + pad
		a.card.Move(margin, y, inner, cy-y)
		y = cy + 14
	}
	a.title.Move(margin, y, inner, 20)
	y += 24
	if need := y + minList + topGap; need > clientHeight(a.w) {
		a.w.SetClientSize(actW, need)
	}
	a.list.Move(margin, y, inner, max(clientHeight(a.w)-topGap-y, minList))
}

// clientHeight is w's client height in DIPs.
func clientHeight(w *winui.Window) int {
	_, h := w.ClientSize()
	return h
}

// show opens the window, centred the first time (its thread).
func (a *actWin) show() {
	a.shown = true
	if a.u.hidden {
		return
	}
	if !a.placed {
		a.placed = true
		a.w.MoveCentre()
	}
	a.w.Show()
}

// close hides the window; an open question is answered Deny (its thread).
func (a *actWin) close() {
	a.asker.Answer(false)
	a.shown = false
	a.w.Hide()
}

// closeScreenQuestion closes an open screen view question with Deny: the
// session has ended (its thread).
func (a *actWin) closeScreenQuestion() {
	if q, open := a.asker.Current(); open && q.screen {
		a.asker.Cancel()
	}
}

// AskAllow asks whether supporter may connect in mode (Allow, Deny; Allow
// disabled for a second). It returns false, closing the question, when ctx
// ends.
func (u *PartUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	q := &question{text: u.text("allow_prompt", u.name(supporter), helper.ModeText(u.lang, mode))}
	return u.act.asker.Ask(ctx, winui.NewQuestion(q), u.allowDelay, nil)
}

// AskScreen asks whether supporter may see the screen, giving note as the
// reason if there is one.
func (u *PartUI) AskScreen(ctx context.Context, supporter, note string) bool {
	name := u.name(supporter)
	text := u.text("screen_prompt", name)
	if note = textsafe.Cut(note, maxName); note != "" {
		text = u.text("screen_prompt_note", name, note)
	}
	return u.act.asker.Ask(ctx, winui.NewQuestion(&question{text: text, screen: true}), u.allowDelay, nil)
}

// AddActivity adds line to the activity list (the last 500 lines stay).
func (u *PartUI) AddActivity(line string) {
	line = cutLine(line)
	u.act.w.Post(func() { u.act.list.AddLine(line) })
}

// cutLine makes a line from the service fit to show.
func cutLine(s string) string {
	s = textsafe.Printable(s)
	if r := []rune(s); len(r) > maxLine {
		s = string(r[:maxLine]) + "…"
	}
	return s
}

// --- End session ---

// What the End confirmation's buttons return.
const (
	endCancel = iota + 1
	endOnly
	endOff
)

// endOpen reports whether the End confirmation is open.
func (u *PartUI) endOpen() bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.endClose != nil
}

// closeEnd closes the End confirmation if it is open (any thread).
func (u *PartUI) closeEnd() {
	u.mu.Lock()
	c := u.endClose
	u.endClose = nil
	u.mu.Unlock()
	if c != nil {
		close(c)
	}
}

// openEnd asks whether to end the session (any thread): End session, End and
// turn off permanent access, or Cancel (Esc too). The question is a dialog on
// a thread of its own. One at a time; while connected only; it closes, doing
// nothing, if the session ends or the client turns off meanwhile.
func (u *PartUI) openEnd() {
	u.mu.Lock()
	if u.off || !u.status.Connected || u.endClose != nil {
		u.mu.Unlock()
		return
	}
	done := make(chan struct{})
	u.endClose = done
	name := u.name(u.status.Supporter)
	u.mu.Unlock()

	go func() {
		r := winui.Dialog(nil, winui.DialogSpec{
			Title:   title,
			Heading: u.text("end_confirm", name),
			Icon:    winui.DialogQuestion,
			Buttons: []winui.DialogButton{
				{Text: u.text("btn_cancel"), Kind: winui.Secondary, Result: endCancel},
				{Text: u.text("btn_end_turn_off"), Kind: winui.Danger, Result: endOff},
				{Text: u.text("btn_end"), Kind: winui.Primary, Result: endOnly},
			},
			CancelResult: endCancel,
			TopMost:      true, // the banner is topmost
			Close:        done,
		})
		u.mu.Lock()
		if u.endClose == done {
			u.endClose = nil
		}
		u.mu.Unlock()
		select {
		case <-done:
			return // the session ended meanwhile
		default:
		}
		switch r {
		case endOnly:
			u.a.EndSession(false)
		case endOff:
			u.a.EndSession(true)
		}
	}()
}

// --- the summary ---

// currentSummaries are the open summary windows.
func (u *PartUI) currentSummaries() []*sumWin {
	u.mu.Lock()
	defer u.mu.Unlock()
	var s []*sumWin
	for w := range u.sums {
		s = append(s, w)
	}
	return s
}

// when formats t for the summary: the date and time, or the time alone if
// it is on the day of ref.
func (u *PartUI) when(t, ref time.Time) string {
	t = t.Local()
	if !ref.IsZero() {
		if ref = ref.Local(); t.YearDay() == ref.YearDay() && t.Year() == ref.Year() {
			return t.Format("15:04")
		}
	}
	if u.lang == "de" {
		return t.Format("02.01.2006, 15:04")
	}
	return t.Format("2 Jan 2006, 15:04")
}

// ShowSummary shows s until the client clicks OK (false) or Turn off
// permanent access and confirms it (true), or ctx ends. If the window can't
// be made it waits for ctx, so the summary is not taken as read.
func (u *PartUI) ShowSummary(ctx context.Context, s link.Summary) bool {
	sw := &sumWin{result: make(chan bool, 1)}
	finish := func(turnOff bool) {
		if sw.answered {
			return
		}
		sw.answered = true
		sw.result <- turnOff
		sw.w.Destroy()
	}
	name := u.name(s.Supporter)
	head := u.text("summary_head", name, u.when(s.Start, time.Time{}), u.when(s.End, s.Start))
	lines := make([]string, 0, len(s.Lines))
	for _, l := range s.Lines {
		lines = append(lines, cutLine(l))
	}
	u.mu.Lock()
	off := u.off
	u.mu.Unlock()
	if off {
		return false
	}
	w, err := winui.Start(winui.Options{Title: title, Width: sumW, Height: sumH, Hidden: u.hidden,
		EscCloses: true, OnClose: func() { finish(false) },
		OnResize: func(int, int) { sw.layout() },
	}, func(w *winui.Window) {
		sw.w = w
		inner := sumW - 2*margin
		sw.title = w.Label(margin, topGap, inner, 24, u.text("summary_title"))
		sw.title.SetStyle(winui.StyleHeading)
		sw.head = w.Label(margin, topGap+28, inner, 40, head)
		sw.head.SetStyle(winui.StyleBody)
		sw.head.SetMuted(true)
		sw.lines = w.ListBox(margin, 0, inner, 100)
		for _, l := range lines {
			sw.lines.AddLine(l)
		}
		sw.turnOff = w.Button(margin, 0, btnMin, btnH, u.text("menu_turn_off"), func() {
			if sw.asking {
				return
			}
			sw.asking = true
			yes := u.msgBox(w, u.text("turn_off_q", name, name),
				winui.MBYesNo|winui.MBDefButton2|winui.MBIconWarning|winui.MBSetForeground) == winui.IDYes
			sw.asking = false
			if yes {
				finish(true)
			}
		})
		sw.ok = w.Button(0, 0, btnMin, btnH, u.text("btn_ok"), func() { finish(false) })
		sw.ok.SetKind(winui.Primary)
		sw.ok.SetDefault()
		sw.layout()
		w.MoveCentre()
		sw.ok.Focus()
	})
	if err != nil {
		<-ctx.Done()
		return false
	}
	u.mu.Lock()
	u.sums[sw] = true
	if u.off {
		w.Destroy()
	}
	u.mu.Unlock()
	defer func() {
		u.mu.Lock()
		delete(u.sums, sw)
		u.mu.Unlock()
	}()
	select {
	case turnOff := <-sw.result:
		return turnOff
	case <-ctx.Done():
		w.Destroy()
		return false
	case <-w.Destroyed():
		select {
		case turnOff := <-sw.result:
			return turnOff
		default:
			return false
		}
	}
}

// layout places the heading, the time and name line, the list and the
// buttons; the window grows if they need more room than it has (its thread).
func (sw *sumWin) layout() {
	if sw.ok == nil || sw.laying {
		return
	}
	sw.laying = true
	defer func() { sw.laying = false }()
	cx, cy := sw.w.ClientSize()
	inner := cx - 2*margin
	y := topGap
	y += fit(sw.title, margin, y, inner) + 4
	y += fit(sw.head, margin, y, inner) + 12
	// The buttons' shapes are ring inside their controls.
	if need := y + minList + 12 - ring + btnH + below; need > cy {
		sw.w.SetClientSize(cx, need)
		_, cy = sw.w.ClientSize()
	}
	btnY := cy - below - btnH
	sw.lines.Move(margin, y, inner, max(btnY+ring-12-y, minList))
	tw := max(btnMin, sw.turnOff.TextWidth(sw.turnOff.Text())+2*20+2*ring)
	sw.turnOff.Move(margin-ring, btnY, tw, btnH)
	okW := max(btnMin, sw.ok.TextWidth(sw.ok.Text())+2*20+2*ring)
	sw.ok.Move(cx-margin+ring-okW, btnY, okW, btnH)
}
