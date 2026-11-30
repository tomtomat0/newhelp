package helper

import (
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// SetupPage is the page a SetupWindow shows.
type SetupPage int

const (
	PageStart SetupPage = iota
	PageInstallConfirm
	PageUninstallConfirm
	PageProgress
	PageDone
	PageFailed
)

// SetupOptions describe a new SetupWindow.
type SetupOptions struct {
	Lang, Version string
	// X and Y are the window's top-left corner in pixels; both 0 centres it.
	X, Y   int
	Hidden bool
	// Caption is the window's title bar text; "" is "RemoteHelp". Only the start
	// page and the confirm pages change it.
	Caption string
}

// Layout of the setup window, in DIPs (pixels at 100 % scaling).
const (
	setupW       = 440
	setupH       = 380 // the least height; a long text makes the window taller
	setupMargin  = 28
	setupInner   = setupW - 2*setupMargin
	setupTop     = 28
	setupGap     = 8  // between the heading and the text under it
	setupChoiceH = 76 // a choice button; 3 DIPs of it on each side are room for the focus ring
	setupChoiceS = 80 // from one choice's top to the next
	setupBtnH    = 40 // a button; 3 DIPs of it on each side are room for the focus ring
	setupBtnGap  = 8
	setupBtnMin  = 100
	setupRing    = 3
	setupAbove   = 20 // between the content and the buttons
	setupBelow   = 24 - setupRing
	setupShield  = 24 // the shield and its gap in a button
	setupFootGap = 16
	setupBottom  = 24
)

// setupBtn is one button of a page.
type setupBtn struct {
	text   string
	kind   winui.ButtonKind
	shield bool
	act    func()
}

// setupSpec is everything a page shows.
type setupSpec struct {
	page         SetupPage
	heading      string
	danger       bool // the heading is red
	body, loc    string
	choices      int
	footer       bool
	btns         []setupBtn
	focusBtn     int  // the button that gets the focus; -1 none
	focusChoice  bool // the first choice gets the focus
	noClose      bool // the window cannot be closed
	enterDefault bool // the last (Primary) button is the default: Enter clicks it
	onClose      func()
	progressRows int
}

// Callbacks run on the UI thread and must not make synchronous winui calls
// (Window().Call). Page() reflects a Show call only once it has run.
// SetupWindow is RemoteHelp's start screen and install/uninstall wizard: one
// small window whose page is replaced as the flow goes on. Its methods may be
// called from any goroutine; they hand the work to the UI thread with Post
// (the callbacks run there, so they must not wait for the window). Create it
// on a goroutine locked to its OS thread (runtime.LockOSThread) and call Loop
// on that goroutine.
type SetupWindow struct {
	lang, version string
	w             *winui.Window
	page          atomic.Int32

	// The rest is used on the UI thread only.
	title, text, loc, notice, footer *winui.Control
	choice                           [2]*winui.Control
	btn                              [2]*winui.Control
	steps                            *winui.Steps
	stepCount                        int
	spec                             setupSpec
	noticeText                       string
	chAct                            [2]func() // what the choices do
	progressLabels                   []string
}

// NewSetupWindow creates the (hidden until Loop) window with no page; show
// one with ShowStart or another Show method.
func NewSetupWindow(o SetupOptions) (*SetupWindow, error) {
	s := &SetupWindow{lang: o.Lang, version: o.Version}
	caption := o.Caption
	if caption == "" {
		caption = "RemoteHelp"
	}
	w, err := winui.NewWindow(winui.Options{
		Title:      caption,
		Width:      setupW,
		Height:     setupH,
		Hidden:     o.Hidden,
		EscCloses:  true,
		NoMinimize: false,
		OnClose:    s.closed,
		OnResize:   func(int, int) { s.layout() },
	})
	if err != nil {
		return nil, err
	}
	s.w = w
	if o.X != 0 || o.Y != 0 {
		moveWindow(w.Handle(), o.X, o.Y)
	} else {
		w.MoveCentre()
	}

	s.title = w.Label(setupMargin, setupTop, setupInner, 30, "")
	s.title.SetStyle(winui.StyleTitle)
	s.text = w.Label(setupMargin, 0, setupInner, 20, "")
	s.text.SetStyle(winui.StyleBody)
	s.text.SetMuted(true)
	s.loc = w.Label(setupMargin, 0, setupInner, 16, "")
	s.loc.SetStyle(winui.StyleSmall)
	s.loc.SetMuted(true)
	for i := range s.choice {
		c := w.Button(setupMargin-setupRing, 0, setupInner+2*setupRing, setupChoiceH, "", func() { s.press(i, true) })
		c.SetKind(winui.Choice)
		s.choice[i] = c
	}
	s.choice[0].SetGlyph("?")
	s.choice[1].SetGlyph("↓")
	for i := range s.btn {
		s.btn[i] = w.Button(0, 0, setupBtnMin, setupBtnH, "", func() { s.press(i, false) })
	}
	s.notice = w.Label(setupMargin, 0, setupInner, 20, "")
	s.notice.SetStyle(winui.StyleBody)
	s.notice.SetDanger(true)
	s.footer = w.Label(setupMargin, 0, setupInner, 16, "")
	s.footer.SetStyle(winui.StyleSmall)
	s.footer.SetMuted(true)
	for _, c := range []*winui.Control{s.text, s.loc, s.choice[0], s.choice[1], s.btn[0], s.btn[1], s.notice, s.footer} {
		c.Show(false)
	}
	return s, nil
}

// moveWindow moves a window's top-left corner to x, y pixels.
func moveWindow(hwnd uintptr, x, y int) {
	const swpNoSize, swpNoZOrder, swpNoActivate = 0x0001, 0x0004, 0x0010
	setWindowPos.Call(hwnd, 0, uintptr(x), uintptr(y), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
}

var (
	setupUser32  = windows.NewLazySystemDLL("user32.dll")
	setWindowPos = setupUser32.NewProc("SetWindowPos")
	getWinRect   = setupUser32.NewProc("GetWindowRect")
)

// Loop shows the window and handles it until Destroy. Call it on the
// goroutine that created the SetupWindow.
func (s *SetupWindow) Loop() { s.w.Loop() }

// Destroy closes the window for good, which makes Loop return.
func (s *SetupWindow) Destroy() { s.w.Destroy() }

// Done returns a channel that is closed once the window is gone.
func (s *SetupWindow) Done() <-chan struct{} { return s.w.Destroyed() }

// Window returns the underlying window, for tests and pictures.
func (s *SetupWindow) Window() *winui.Window { return s.w }

// Page returns the page last shown (the start page before any is).
func (s *SetupWindow) Page() SetupPage { return SetupPage(s.page.Load()) }

// Position returns the window's top-left corner in pixels.
func (s *SetupWindow) Position() (x, y int) {
	var r struct{ Left, Top, Right, Bottom int32 }
	getWinRect.Call(s.w.Handle(), uintptr(unsafe.Pointer(&r)))
	return int(r.Left), int(r.Top)
}

func (s *SetupWindow) tr(key string, args ...any) string { return i18n.Tf(s.lang, key, args...) }

// closed handles the close box, Alt+F4 and Esc (UI thread).
func (s *SetupWindow) closed() {
	sp := s.spec
	switch {
	case sp.noClose:
	case sp.onClose != nil:
		sp.onClose()
	default:
		s.w.Destroy()
	}
}

// press runs the action of choice i or button i (UI thread).
func (s *SetupWindow) press(i int, choice bool) {
	if choice {
		if i < len(s.chAct) && s.chAct[i] != nil {
			s.chAct[i]()
		}
		return
	}
	// The buttons are right-aligned: with one button it is btn[1].
	sp := s.spec
	k := i - (2 - len(sp.btns))
	if k >= 0 && k < len(sp.btns) && sp.btns[k].act != nil {
		sp.btns[k].act()
	}
}

// show makes spec the current page (UI thread).
func (s *SetupWindow) show(sp setupSpec) {
	if s.steps != nil {
		// Stop any spinner and hide the old checklist.
		for i := 0; i < s.stepCount; i++ {
			if s.steps.State(i) == winui.StepRunning {
				s.steps.Set(i, winui.StepTodo)
			}
		}
		s.steps.Show(false)
		s.steps = nil
	}
	s.spec = sp
	s.noticeText = ""
	s.page.Store(int32(sp.page))
	end := s.layout()
	if sp.enterDefault && len(sp.btns) > 0 {
		s.btn[1].SetDefault()
	} else {
		s.w.ClearDefault()
	}
	if sp.progressRows > 0 {
		s.steps = s.w.Steps(setupMargin, end+setupFootGap, setupInner, s.progressLabels)
		s.stepCount = len(s.progressLabels)
	}
	switch {
	case sp.focusChoice:
		s.choice[0].Focus()
	case sp.focusBtn >= 0 && sp.focusBtn < len(sp.btns):
		s.btn[2-len(sp.btns)+sp.focusBtn].Focus()
	}
}

// placeText sets a label's text and gives it the height its wrapped text
// needs at y; it returns the y under it.
func placeText(c *winui.Control, text string, y int) int {
	c.SetText(text)
	c.Move(setupMargin, y, setupInner, 20)
	h := c.TextHeight()
	c.Move(setupMargin, y, setupInner, h)
	return y + h
}

// layout places the controls for the current page and sizes the window; it
// returns the y under the content (UI thread).
func (s *SetupWindow) layout() int {
	sp := s.spec
	if s.title == nil || sp.heading == "" {
		return setupTop
	}
	y := setupTop
	s.title.SetDanger(sp.danger)
	y = placeText(s.title, sp.heading, y)
	s.text.Show(sp.body != "")
	if sp.body != "" {
		y = placeText(s.text, sp.body, y+setupGap)
	}
	s.loc.Show(sp.loc != "")
	if sp.loc != "" {
		y = placeText(s.loc, sp.loc, y+setupGap)
	}
	if sp.choices > 0 {
		y += 18
	}
	for i, c := range s.choice {
		c.Show(i < sp.choices)
		if i < sp.choices {
			c.Move(setupMargin-setupRing, y, setupInner+2*setupRing, setupChoiceH)
			y += setupChoiceS
		}
	}
	if sp.choices > 0 {
		y += setupChoiceH - setupChoiceS
	}
	end := y

	// The window is as high as the content and the bottom row need.
	need := end
	nh := 0
	if s.noticeText != "" {
		s.notice.SetText(s.noticeText)
		s.notice.Move(setupMargin, 0, setupInner, 20)
		nh = s.notice.TextHeight()
		need += setupGap + nh
	}
	fh := 0
	if sp.footer {
		fh = 16
		need += setupFootGap + fh + setupBottom
	}
	if len(sp.btns) > 0 {
		need += setupAbove + setupBtnH + setupBelow
	} else if !sp.footer {
		need += setupBottom
	}
	h := max(setupH, need)
	s.w.SetClientSize(setupW, h)

	btnY := h - setupBelow - setupBtnH
	if s.noticeText != "" {
		ny := h - setupBottom - nh
		if len(sp.btns) > 0 {
			ny = btnY - setupAbove/2 - nh
		} else if sp.footer {
			ny = h - setupBottom - fh - setupFootGap - nh
		}
		s.notice.Move(setupMargin, ny, setupInner, nh)
	}
	if s.noticeText == "" {
		s.notice.SetText("")
	}
	s.notice.Show(s.noticeText != "")
	s.footer.Show(sp.footer)
	if sp.footer {
		s.footer.SetText(s.tr("version", s.version))
		s.footer.Move(setupMargin, h-setupBottom-fh, setupInner, fh)
	}
	right := setupW - setupMargin + setupRing
	for i := len(s.btn) - 1; i >= 0; i-- {
		k := i - (len(s.btn) - len(sp.btns))
		b := s.btn[i]
		if k < 0 {
			b.Show(false)
			continue
		}
		spec := sp.btns[k]
		b.SetText(spec.text)
		b.SetKind(spec.kind)
		b.SetShield(spec.shield)
		wd := max(setupBtnMin, b.TextWidth(spec.text)+2*20+2*setupRing)
		if spec.shield {
			wd += setupShield
		}
		right -= wd
		b.Move(right, btnY, wd, setupBtnH)
		b.Show(true)
		right -= setupBtnGap
	}
	return end
}

// post runs f on the UI thread.
func (s *SetupWindow) post(f func()) { s.w.Post(f) }

// ShowStart shows the start screen: "Get help now" and, if showInstall,
// "Install on this PC". onHelp and onInstall run on the UI thread. Closing
// the window ends it.
func (s *SetupWindow) ShowStart(showInstall bool, onHelp, onInstall func()) {
	s.post(func() {
		n := 1
		if showInstall {
			n = 2
		}
		s.choice[0].SetText(s.tr("start_help"))
		s.choice[0].SetDescription(s.tr("start_help_desc"))
		s.choice[1].SetText(s.tr("start_install"))
		s.choice[1].SetDescription(s.tr("start_install_desc"))
		s.chAct = [2]func(){onHelp, onInstall}
		s.w.SetTitle("RemoteHelp")
		s.show(setupSpec{page: PageStart, heading: "RemoteHelp", body: s.tr("start_sub"),
			choices: n, footer: true, focusBtn: -1, focusChoice: true})
	})
}

// ShowInstallConfirm shows what installing does and where; Install asks for
// administrator rights (the shield). Esc and the close box call onCancel.
func (s *SetupWindow) ShowInstallConfirm(dir string, onInstall, onCancel func()) {
	s.post(func() {
		s.w.SetTitle(s.tr("inst_title"))
		s.show(setupSpec{page: PageInstallConfirm, heading: s.tr("inst_title"), body: s.tr("inst_text"),
			loc: s.tr("inst_location", dir), onClose: onCancel, focusBtn: 1,
			btns: []setupBtn{
				{s.tr("cancel"), winui.Secondary, false, onCancel},
				{s.tr("inst_button"), winui.Primary, true, onInstall},
			}})
	})
}

// ShowUninstallConfirm shows what removing does; Remove asks for
// administrator rights (the shield). Esc and the close box call onCancel.
func (s *SetupWindow) ShowUninstallConfirm(onRemove, onCancel func()) {
	s.post(func() {
		s.w.SetTitle(s.tr("uninst_title"))
		s.show(setupSpec{page: PageUninstallConfirm, heading: s.tr("uninst_title"), body: s.tr("uninst_text"),
			onClose: onCancel, focusBtn: 0,
			btns: []setupBtn{
				{s.tr("cancel"), winui.Secondary, false, onCancel},
				{s.tr("uninst_button"), winui.Danger, true, onRemove},
			}})
	})
}

// ShowProgress shows title over a checklist of steps, all not yet done. The
// window cannot be closed until another page is shown.
func (s *SetupWindow) ShowProgress(title string, steps []string) {
	s.post(func() {
		s.progressLabels = steps
		s.show(setupSpec{page: PageProgress, heading: title, noClose: true, focusBtn: -1, progressRows: len(steps)})
	})
}

// SetStep sets the state of step i of the progress page; it does nothing on
// other pages or for an index outside the list.
func (s *SetupWindow) SetStep(i int, st winui.StepState) {
	s.post(func() {
		if s.steps != nil {
			s.steps.Set(i, st)
		}
	})
}

// ShowDone shows a finished page: title and text, Close and, if primary is
// not "", a Primary button with that text (without it Close is the Primary
// button). onClose also runs for Esc and the close box.
func (s *SetupWindow) ShowDone(title, text, primary string, onPrimary, onClose func()) {
	s.post(func() {
		if onClose == nil {
			onClose = s.w.Destroy
		}
		btns := []setupBtn{{s.tr("close"), winui.Primary, false, onClose}}
		if primary != "" {
			btns = []setupBtn{
				{s.tr("close"), winui.Secondary, false, onClose},
				{primary, winui.Primary, false, onPrimary},
			}
		}
		s.show(setupSpec{page: PageDone, heading: title, body: text, onClose: onClose,
			focusBtn: len(btns) - 1, enterDefault: true, btns: btns})
	})
}

// ShowFailed shows a failed page: the title in red, the text, Close and Try
// again. onClose also runs for Esc and the close box.
func (s *SetupWindow) ShowFailed(title, text string, onRetry, onClose func()) {
	s.post(func() {
		if onClose == nil {
			onClose = s.w.Destroy
		}
		s.show(setupSpec{page: PageFailed, heading: title, danger: true, body: text, onClose: onClose,
			focusBtn:     1,
			enterDefault: true,
			btns: []setupBtn{
				{s.tr("close"), winui.Secondary, false, onClose},
				{s.tr("try_again"), winui.Primary, false, onRetry},
			}})
	})
}

// ShowNotice shows a warning line above the buttons of the current page (for
// example that the administrator prompt was cancelled). The next page clears
// it.
func (s *SetupWindow) ShowNotice(text string) {
	s.post(func() {
		s.noticeText = text
		s.layout()
	})
}
