package agent

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/textsafe"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// Layout, in DIPs.
const (
	margin = 16

	bannerW    = 600
	bannerH    = 44
	bannerEdge = 12
	// bannerMaxW is the widest the banner grows for a long text.
	bannerMaxW = 900

	actW = 460
	actH = 420

	sumW = 460
	sumH = 400

	endW = 460
	endH = 116

	btnH = 34
	// maxLine is the most characters of an activity or summary line shown.
	maxLine = 300
)

// Banner colours, as 0x00BBGGRR (M2's connected banner).
const (
	connectedFG = 0x00FFFFFF
	connectedBG = 0x00327D2E // green, RGB(46,125,50)
)

// allowDelay is how long Allow stays disabled once a question opens (M2).
const allowDelay = time.Second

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

	mu         sync.Mutex
	status     link.Status
	off        bool
	endWin     *endWin
	endOpening bool
	sums       map[*sumWin]bool

	notices sync.WaitGroup
	offOnce sync.Once

	// Tray thread only.
	asking   bool // the turn-off question is open
	retrying bool // a tray retry is scheduled
}

// bannerWin is the connected banner (its fields: banner thread).
type bannerWin struct {
	w                       *winui.Window
	edge, text, screen, end *winui.Control
	shown                   bool
	width                   int // the client width set last, in DIPs
}

// actWin is the activity window (its fields: its thread).
type actWin struct {
	u                                *PartUI
	w                                *winui.Window
	prompt, allow, deny, title, list *winui.Control
	ask                              *question
	shown, placed                    bool
}

// question is an open Allow/Deny question.
type question struct {
	screen bool
	answer chan bool // buffered
}

// endWin is the End session confirmation.
type endWin struct {
	w                          *winui.Window
	label, end, endOff, cancel *winui.Control
}

// sumWin is a summary window.
type sumWin struct {
	w                *winui.Window
	head, lines      *winui.Control
	turnOff, ok      *winui.Control
	result           chan bool // buffered
	asking, answered bool      // its thread
}

// NewPartUI makes the session part's windows in lang ("de" or "en"); a
// gets what the client does. The calling goroutine must have called
// runtime.LockOSThread and must then call Loop. Nothing shows until the
// first SetStatus.
func NewPartUI(lang string, a Actions) (*PartUI, error) { return newPartUI(lang, a, false) }

func newPartUI(lang string, a Actions, hidden bool) (*PartUI, error) {
	u := &PartUI{lang: lang, a: a, hidden: hidden, allowDelay: allowDelay, sums: map[*sumWin]bool{}}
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

// Wait waits until the client has closed the messages TurnedOff showed.
// Call it after Loop, before exiting.
func (u *PartUI) Wait() { u.notices.Wait() }

func (u *PartUI) text(key string, args ...any) string {
	s := i18n.T(u.lang, key)
	if len(args) > 0 {
		s = fmt.Sprintf(s, args...)
	}
	return s
}

// name is the supporter's name fit to show: printable, cut, "Your
// supporter" if nothing is left.
func (u *PartUI) name(s string) string { return DisplayName(u.lang, s) }

// modeText names mode as the Allow question does.
func (u *PartUI) modeText(mode proto.Mode) string {
	if mode == proto.ModeAuto {
		return u.text("mode_auto")
	}
	return u.text("mode_supervised")
}

// bannerMode names mode as M2's banner does (shorter).
func (u *PartUI) bannerMode(mode proto.Mode) string {
	if mode == proto.ModeAuto {
		return u.text("banner_auto")
	}
	return u.text("mode_supervised")
}

// call runs f on w's thread and waits; false if w is gone.
func call(w *winui.Window, f func()) bool {
	ran := make(chan struct{})
	w.Post(func() {
		f()
		close(ran)
	})
	select {
	case <-ran:
		return true
	case <-w.Destroyed():
		return false
	}
}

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
	end := u.endWin
	u.mu.Unlock()
	name := u.name(st.Supporter)
	u.tray.Post(func() { u.updateTray(st, name) })
	u.ban.w.Post(func() { u.updateBanner(st, name) })
	if !st.Connected {
		if end != nil {
			end.w.Destroy()
		}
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
func (u *PartUI) showActivity() { u.act.w.Post(u.act.show) }

// screenClicked switches screen view on or off from the banner's box or the
// menu (any thread). Ticking it while the supporter asks answers Allow.
func (u *PartUI) screenClicked(on bool) {
	u.act.w.Post(func() {
		if on && u.act.ask != nil && u.act.ask.screen {
			u.act.answer(true)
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
	text := u.text(key)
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
		end := u.endWin
		var sums []*sumWin
		for s := range u.sums {
			sums = append(sums, s)
		}
		u.mu.Unlock()
		if end != nil {
			end.w.Destroy()
		}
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

func (u *PartUI) newBanner() (*bannerWin, error) {
	b := &bannerWin{}
	w, err := winui.Start(winui.Options{Title: title, Width: bannerW, Height: bannerH, TopMost: true, Popup: true,
		Hidden:   true,      // shown while connected
		OnClose:  func() {}, // Alt+F4 does not hide it: End session does
		OnResize: func(int, int) { u.layoutBanner(b) },
	}, func(w *winui.Window) {
		b.w = w
		b.edge = w.Label(0, 0, bannerEdge, bannerH, "")
		b.text = w.Label(bannerEdge, 0, 300, bannerH, "")
		b.text.SetSingleLine(true)
		b.text.SetFont(10, true)
		for _, c := range []*winui.Control{b.edge, b.text} {
			c.SetColors(connectedFG, connectedBG)
		}
		b.screen = w.CheckBox(0, 10, 160, 24, u.text("screen_toggle"), u.screenClicked)
		b.end = w.Button(0, 5, 120, btnH, u.text("btn_end"), u.openEnd)
	})
	if err != nil {
		return nil, err
	}
	w.Post(func() { u.layoutBanner(b) })
	return b, nil
}

// layoutBanner places the banner's controls: End session at the right, the
// screen view box beside it, the green text in the rest (banner thread).
func (u *PartUI) layoutBanner(b *bannerWin) {
	if b.end == nil {
		return
	}
	endW := max(b.end.TextWidth(b.end.Text())+28, 110)
	boxW := b.screen.TextWidth(b.screen.Text()) + 28
	// 600 DIPs, wider (up to bannerMaxW) if the text needs it.
	need := bannerEdge + b.text.TextWidth(b.text.Text()) + 8 + 12 + boxW + 12 + endW + 6
	if want := min(max(need, bannerW), bannerMaxW); want != b.width {
		b.width = want
		b.w.SetClientSize(want, bannerH)
	}
	cx, _ := b.w.ClientSize()
	endX := cx - 6 - endW
	b.end.Move(endX, (bannerH-btnH)/2, endW, btnH)
	boxX := endX - 12 - boxW
	b.screen.Move(boxX, (bannerH-24)/2, boxW, 24)
	b.text.Move(bannerEdge, 0, max(boxX-12-bannerEdge, 40), bannerH)
	if b.shown && !u.hidden {
		b.w.MoveTopCentre()
	}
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
	b.text.SetText(u.text("banner_permanent", name, u.bannerMode(st.Mode)))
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

// --- the activity window and its questions ---

func (u *PartUI) newActivity() (*actWin, error) {
	a := &actWin{u: u}
	_, err := winui.Start(winui.Options{Title: title, Width: actW, Height: actH, Hidden: true,
		EscCloses: true,
		OnClose:   func() { a.close() },
		OnResize:  func(int, int) { a.layout() },
	}, func(w *winui.Window) {
		a.w = w
		inner := actW - 2*margin
		a.prompt = w.Label(margin, 12, inner, 60, "")
		a.prompt.SetFont(11, false)
		// Neither is the default; Deny comes first in the Tab order.
		a.deny = w.Button(margin+142, 0, 130, btnH, u.text("btn_deny"), func() { a.answer(false) })
		a.allow = w.Button(margin, 0, 130, btnH, u.text("btn_allow"), func() { a.answer(true) })
		a.title = w.Label(margin, 0, inner, 20, u.text("activity"))
		a.title.SetFont(9, true)
		a.list = w.ListBox(margin, 0, inner, 100)
		for _, c := range []*winui.Control{a.prompt, a.allow, a.deny} {
			c.Show(false)
		}
		a.layout()
	})
	if err != nil {
		return nil, err
	}
	return a, nil
}

// layout stacks the open question (if any) above the activity list (its
// thread).
func (a *actWin) layout() {
	if a.list == nil {
		return
	}
	inner := actW - 2*margin
	_, height := a.w.ClientSize()
	y := 12
	if a.prompt.Visible() {
		h := max(a.prompt.TextHeight(), 20)
		a.prompt.Move(margin, y, inner, h)
		y += h + 8
		a.allow.Move(margin, y, 130, btnH)
		a.deny.Move(margin+142, y, 130, btnH)
		y += btnH + 14
	}
	a.title.Move(margin, y, inner, 20)
	y += 22
	a.list.Move(margin, y, inner, max(height-12-y, 40))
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
	a.w.Flash()
}

// close hides the window; an open question is answered Deny (its thread).
func (a *actWin) close() {
	if a.ask != nil {
		a.answer(false)
	}
	a.shown = false
	a.w.Hide()
}

// open shows q with text (its thread), closing an older one with Deny. The
// focus goes to the list and Allow stays disabled for allowDelay, so a key
// or click meant for something else can't answer it.
func (a *actWin) open(q *question, text string) {
	if old := a.ask; old != nil {
		a.closeQuestion(old)
		old.answer <- false
	}
	a.ask = q
	a.prompt.SetText(text)
	for _, c := range []*winui.Control{a.prompt, a.allow, a.deny} {
		c.Show(true)
	}
	delay := a.u.allowDelay
	a.allow.Enable(delay <= 0)
	if delay > 0 {
		time.AfterFunc(delay, func() {
			a.w.Post(func() {
				if a.ask == q {
					a.allow.Enable(true)
				}
			})
		})
	}
	a.layout()
	a.show()
	a.list.Focus()
}

// closeQuestion hides q if it is still open (its thread).
func (a *actWin) closeQuestion(q *question) {
	if q == nil || a.ask != q {
		return
	}
	a.ask = nil
	for _, c := range []*winui.Control{a.prompt, a.allow, a.deny} {
		c.Show(false)
	}
	a.layout()
}

// closeScreenQuestion closes an open screen view question with Deny: the
// session has ended (its thread).
func (a *actWin) closeScreenQuestion() {
	if q := a.ask; q != nil && q.screen {
		a.closeQuestion(q)
		q.answer <- false
	}
}

// answer answers the open question (its thread).
func (a *actWin) answer(yes bool) {
	q := a.ask
	if q == nil {
		return
	}
	a.closeQuestion(q)
	q.answer <- yes
}

// ask shows q and waits for the answer; false when ctx ends (closing it)
// or the window is gone.
func (u *PartUI) ask(ctx context.Context, q *question, text string) bool {
	if ctx.Err() != nil || !call(u.act.w, func() { u.act.open(q, text) }) {
		return false
	}
	select {
	case yes := <-q.answer:
		return yes
	case <-ctx.Done():
		// Too late (no answer in time, or the link closed): Deny.
		call(u.act.w, func() { u.act.closeQuestion(q) })
		return false
	case <-u.act.w.Destroyed():
		return false
	}
}

// AskAllow asks whether supporter may connect in mode (Allow, Deny).
func (u *PartUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	q := &question{answer: make(chan bool, 1)}
	return u.ask(ctx, q, u.text("allow_prompt", u.name(supporter), u.modeText(mode)))
}

// AskScreen asks whether supporter may see the screen, giving note as the
// reason if there is one.
func (u *PartUI) AskScreen(ctx context.Context, supporter, note string) bool {
	q := &question{screen: true, answer: make(chan bool, 1)}
	name := u.name(supporter)
	text := u.text("screen_prompt", name)
	if note = textsafe.Cut(note, maxName); note != "" {
		text = u.text("screen_prompt_note", name, note)
	}
	return u.ask(ctx, q, text)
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

// currentEnd is the open End confirmation, nil if none.
func (u *PartUI) currentEnd() *endWin {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.endWin
}

// openEnd asks whether to end the session (any thread): End session, End and
// turn off permanent access, or Cancel (the default, and Esc). One at a
// time; while connected only.
func (u *PartUI) openEnd() {
	u.mu.Lock()
	if u.off || !u.status.Connected || u.endOpening {
		u.mu.Unlock()
		return
	}
	if e := u.endWin; e != nil {
		u.mu.Unlock()
		e.w.Post(e.w.Flash)
		return
	}
	u.endOpening = true
	name := u.name(u.status.Supporter)
	u.mu.Unlock()

	e := &endWin{}
	done := func() { e.w.Destroy() }
	w, err := winui.Start(winui.Options{Title: title, Width: endW, Height: endH, Hidden: u.hidden,
		EscCloses: true, OnClose: done,
	}, func(w *winui.Window) {
		e.w = w
		e.label = w.Label(margin, 14, endW-2*margin, 40, u.text("end_confirm", name))
		e.label.SetFont(11, false)
		e.end = w.Button(0, 0, 120, btnH, u.text("btn_end"), func() { u.a.EndSession(false); done() })
		e.endOff = w.Button(0, 0, 200, btnH, u.text("btn_end_turn_off"), func() { u.a.EndSession(true); done() })
		e.cancel = w.Button(0, 0, 100, btnH, u.text("btn_cancel"), done)
		e.cancel.SetDefault()
		e.layout()
		w.MoveCentre()
		e.cancel.Focus()
	})
	u.mu.Lock()
	u.endOpening = false
	if err == nil {
		u.endWin = e
		if u.off || !u.status.Connected {
			w.Destroy() // ended or turned off meanwhile
		}
	}
	u.mu.Unlock()
	if err != nil {
		return
	}
	go func() {
		<-w.Destroyed()
		u.mu.Lock()
		if u.endWin == e {
			u.endWin = nil
		}
		u.mu.Unlock()
	}()
}

// layout sizes the confirmation for its buttons, right-aligned in one row
// under the question (its thread).
func (e *endWin) layout() {
	widths := make([]int, 3)
	btns := []*winui.Control{e.end, e.endOff, e.cancel}
	total := 0
	for i, b := range btns {
		widths[i] = max(b.TextWidth(b.Text())+28, 100)
		total += widths[i]
	}
	total += 2 * 8
	cx := max(endW, total+2*margin)
	h := max(e.label.TextHeight(), 20)
	e.label.Move(margin, 14, cx-2*margin, h)
	cy := 14 + h + 16 + btnH + 14
	e.w.SetClientSize(cx, cy)
	x := cx - margin - total
	for i, b := range btns {
		b.Move(x, 14+h+16, widths[i], btnH)
		x += widths[i] + 8
	}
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
	w, err := winui.Start(winui.Options{Title: u.text("summary_title"), Width: sumW, Height: sumH, Hidden: u.hidden,
		EscCloses: true, OnClose: func() { finish(false) },
		OnResize: func(int, int) { sw.layout() },
	}, func(w *winui.Window) {
		sw.w = w
		inner := sumW - 2*margin
		sw.head = w.Label(margin, 14, inner, 40, head)
		sw.head.SetFont(10, true)
		sw.lines = w.WrapTextBox(margin, 0, inner, 100, true)
		sw.lines.SetText(strings.Join(lines, "\n"))
		sw.turnOff = w.Button(margin, 0, 200, btnH, u.text("menu_turn_off"), func() {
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
		sw.ok = w.Button(0, 0, 100, btnH, u.text("btn_ok"), func() { finish(false) })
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

// layout places the head, the lines and the buttons (its thread).
func (sw *sumWin) layout() {
	if sw.ok == nil {
		return
	}
	cx, cy := sw.w.ClientSize()
	inner := cx - 2*margin
	h := max(sw.head.TextHeight(), 20)
	sw.head.Move(margin, 14, inner, h)
	y := 14 + h + 10
	btnY := cy - 12 - btnH
	sw.lines.Move(margin, y, inner, max(btnY-12-y, 40))
	tw := max(sw.turnOff.TextWidth(sw.turnOff.Text())+28, 160)
	sw.turnOff.Move(margin, btnY, tw, btnH)
	sw.ok.Move(cx-margin-100, btnY, 100, btnH)
}
