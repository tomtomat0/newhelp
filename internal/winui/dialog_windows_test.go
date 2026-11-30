package winui

import (
	"reflect"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
	"unsafe"
)

// runDialog opens a dialog the way a caller does (from its own goroutine) and
// returns its result. onOpen runs on the dialog's UI thread when it has
// opened, before its loop starts, so it must not block and must not call
// t.Fatal; it starts goroutines for anything that waits. The dialog stays
// hidden. A dialog that does not close within 10 s is closed with result
// -1000 and the test fails (from the test goroutine).
func runDialog(t *testing.T, owner *Window, s DialogSpec, onOpen func(d *dialogWin)) int {
	t.Helper()
	var mu sync.Mutex
	var opened *dialogWin
	oldOpened, oldHidden := dialogOpened, dialogHidden
	dialogHidden = true
	dialogOpened = func(d *dialogWin) {
		mu.Lock()
		opened = d
		mu.Unlock()
		if onOpen != nil {
			onOpen(d)
		}
	}
	defer func() { dialogOpened, dialogHidden = oldOpened, oldHidden }()
	res := make(chan int, 1)
	go func() { res <- Dialog(owner, s) }()
	select {
	case r := <-res:
		return r
	case <-time.After(10 * time.Second):
		mu.Lock()
		d := opened
		mu.Unlock()
		if d != nil {
			d.press(-1000)
			<-res
		}
		t.Fatal("dialog did not close")
		return 0
	}
}

func twoButtons() DialogSpec {
	return DialogSpec{
		Title: "t", Heading: "Heading", Text: "Some text", Icon: DialogWarning,
		Buttons: []DialogButton{
			{Text: "No", Kind: Secondary, Result: 10},
			{Text: "Yes", Kind: Primary, Result: 20},
		},
		CancelResult: 99,
	}
}

func TestDialogResult(t *testing.T) {
	got := runDialog(t, nil, twoButtons(), func(d *dialogWin) {
		go d.press(d.spec.Buttons[1].Result)
	})
	if got != 20 {
		t.Fatalf("Dialog returned %d, want 20", got)
	}
}

func TestDialogButtonClick(t *testing.T) {
	got := runDialog(t, nil, twoButtons(), func(d *dialogWin) {
		go d.w.Post(func() { d.buttons[0].Click() })
	})
	if got != 10 {
		t.Fatalf("clicking the first button returned %d, want 10", got)
	}
}

func TestDialogEscAndClose(t *testing.T) {
	for name, m := range map[string]struct{ msg, wp uintptr }{
		"esc":   {wmCommand, idCancel},
		"close": {wmClose, 0},
	} {
		got := runDialog(t, nil, twoButtons(), func(d *dialogWin) {
			go procSendMessageW.Call(d.w.hwnd, m.msg, m.wp, 0)
		})
		if got != 99 {
			t.Errorf("%s: Dialog returned %d, want CancelResult 99", name, got)
		}
	}
}

func TestDialogNoDefault(t *testing.T) {
	var mu sync.Mutex
	var closedEarly bool
	got := runDialog(t, nil, twoButtons(), func(d *dialogWin) {
		go func() {
			procSendMessageW.Call(d.w.hwnd, wmCommand, idOK, 0)
			// Enter on a focused button must not click it either.
			d.w.Post(func() {
				d.buttons[0].Focus()
				procPostMessageW.Call(d.buttons[0].hwnd, wmKeyDown, vkReturn, 0)
				procPostMessageW.Call(d.buttons[0].hwnd, wmKeyUp, vkReturn, 0xC0000000)
			})
			time.Sleep(250 * time.Millisecond)
			mu.Lock()
			closedEarly = d.w.isDestroyed()
			mu.Unlock()
			d.press(77)
		}()
	})
	mu.Lock()
	defer mu.Unlock()
	if closedEarly {
		t.Error("the dialog closed on Enter; it has no default button")
	}
	if got != 77 {
		t.Errorf("Dialog returned %d, want 77 (pressed after Enter)", got)
	}
}

func TestDialogFromGoroutine(t *testing.T) {
	done := make(chan int, 1)
	oldOpened, oldHidden := dialogOpened, dialogHidden
	dialogHidden = true
	dialogOpened = func(d *dialogWin) { go d.press(20) }
	defer func() { dialogOpened, dialogHidden = oldOpened, oldHidden }()
	go func() { done <- Dialog(nil, twoButtons()) }()
	select {
	case r := <-done:
		if r != 20 {
			t.Fatalf("got %d, want 20", r)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("Dialog from a fresh goroutine did not return")
	}
}

// seenSpec is what a MessageBox put in its dialog.
type seenSpec struct {
	texts []string
	kinds []ButtonKind
	spec  DialogSpec
}

// messageBoxSpec runs MessageBox(nil, "Title", "Body", flags), closes the
// dialog with Esc, and returns what it showed and its result.
func messageBoxSpec(t *testing.T, flags uint32) (seenSpec, int) {
	t.Helper()
	var mu sync.Mutex
	var s seenSpec
	oldOpened, oldHidden := dialogOpened, dialogHidden
	dialogHidden = true
	dialogOpened = func(d *dialogWin) {
		mu.Lock()
		s.spec = d.spec
		for _, b := range d.spec.Buttons {
			s.texts = append(s.texts, b.Text)
			s.kinds = append(s.kinds, b.Kind)
		}
		mu.Unlock()
		go procSendMessageW.Call(d.w.hwnd, wmCommand, idCancel, 0)
	}
	defer func() { dialogOpened, dialogHidden = oldOpened, oldHidden }()
	done := make(chan int, 1)
	go func() { done <- MessageBox(nil, "Title", "Body", flags) }()
	select {
	case r := <-done:
		mu.Lock()
		defer mu.Unlock()
		return s, r
	case <-time.After(10 * time.Second):
		t.Fatal("MessageBox did not return")
		return s, 0
	}
}

func TestMessageBoxMapping(t *testing.T) {
	SetLanguage("de")
	defer SetLanguage("")

	s, esc := messageBoxSpec(t, MBYesNo|MBIconWarning)
	if want := []string{"Nein", "Ja"}; !reflect.DeepEqual(s.texts, want) {
		t.Errorf("YesNo buttons %v, want %v", s.texts, want)
	}
	if want := []ButtonKind{Secondary, Primary}; !reflect.DeepEqual(s.kinds, want) {
		t.Errorf("YesNo kinds %v, want %v", s.kinds, want)
	}
	if want := []int{IDNo, IDYes}; s.spec.Buttons[0].Result != want[0] || s.spec.Buttons[1].Result != want[1] {
		t.Errorf("YesNo results %+v, want %v", s.spec.Buttons, want)
	}
	if esc != IDNo || s.spec.CancelResult != IDNo {
		t.Errorf("YesNo Esc returned %d (cancel %d), want IDNo", esc, s.spec.CancelResult)
	}
	if s.spec.Icon != DialogWarning || s.spec.TopMost || s.spec.Title != "Title" || s.spec.Text != "Body" {
		t.Errorf("YesNo spec %+v", s.spec)
	}

	s, esc = messageBoxSpec(t, MBOK|MBIconError|MBTopMost|MBSetForeground)
	if want := []string{"OK"}; !reflect.DeepEqual(s.texts, want) {
		t.Errorf("OK buttons %v, want %v", s.texts, want)
	}
	if esc != IDOK || s.spec.Icon != DialogError || !s.spec.TopMost || s.kinds[0] != Primary {
		t.Errorf("OK: esc %d, spec %+v", esc, s.spec)
	}

	SetLanguage("en")
	s, _ = messageBoxSpec(t, MBYesNo|MBDefButton2|MBIconInformation)
	if want := []string{"No", "Yes"}; !reflect.DeepEqual(s.texts, want) {
		t.Errorf("en buttons %v, want %v", s.texts, want)
	}
	if s.spec.Icon != DialogInfo {
		t.Errorf("icon %d, want DialogInfo", s.spec.Icon)
	}
}

func TestDialogOwnerDisabled(t *testing.T) {
	owner := testWindow(t, Options{Title: "owner", Width: 300, Height: 200}, func(w *Window) { w.MoveCentre() }) // mid-screen, so clamping to the work area cannot shift the dialog
	enabled := func() bool {
		r, _, _ := procIsWindowEnabled.Call(owner.hwnd)
		return r != 0
	}
	if !enabled() {
		t.Fatal("owner starts disabled")
	}
	var during, centred bool
	got := runDialog(t, owner, twoButtons(), func(d *dialogWin) {
		during = enabled()
		var o, r rect
		procGetWindowRect.Call(owner.hwnd, uintptr(unsafe.Pointer(&o)))
		procGetWindowRect.Call(d.w.hwnd, uintptr(unsafe.Pointer(&r)))
		dx := (o.Left+o.Right)/2 - (r.Left+r.Right)/2
		dy := (o.Top+o.Bottom)/2 - (r.Top+r.Bottom)/2
		centred = abs32(dx) <= 2 && abs32(dy) <= 2
		go d.press(10)
	})
	if got != 10 {
		t.Errorf("result %d, want 10", got)
	}
	if during {
		t.Error("owner enabled while the dialog was open")
	}
	if !enabled() {
		t.Error("owner not enabled after the dialog closed")
	}
	if !centred {
		t.Error("dialog not centred on its owner")
	}
}

func abs32(v int32) int32 {
	if v < 0 {
		return -v
	}
	return v
}

func TestDialogLongText(t *testing.T) {
	defer SetDPIForTest(0) // also when runDialog fails the test
	for _, dpi := range []uint32{96, 192} {
		SetDPIForTest(dpi)
		s := twoButtons()
		s.Text = strings.Repeat("Wort Satz lang. ", 320)[:5000]
		var overlaps []string
		var h, limit int
		var scrolls bool
		got := runDialog(t, nil, s, func(d *dialogWin) {
			overlaps = Overlaps(d.w)
			_, h = d.w.windowSizePx()
			work, _ := workAreaOf(d.w.hwnd)
			limit = int(work.Bottom-work.Top) * 70 / 100
			scrolls = d.textBox != nil
			go d.press(20)
		})
		SetDPIForTest(0)
		if got != 20 {
			t.Errorf("dpi %d: result %d", dpi, got)
		}
		if h > limit {
			t.Errorf("dpi %d: window height %d px > 70 %% of work area (%d px)", dpi, h, limit)
		}
		if len(overlaps) != 0 {
			t.Errorf("dpi %d: overlaps %v", dpi, overlaps)
		}
		if !scrolls {
			t.Errorf("dpi %d: long text not in a scrolling text box", dpi)
		}
	}
}

func TestDialogShortTextFits(t *testing.T) {
	var overlaps []string
	var scrolls bool
	var textBottom, btnTop int
	runDialog(t, nil, twoButtons(), func(d *dialogWin) {
		overlaps = Overlaps(d.w)
		scrolls = d.textBox != nil
		_, y, _, cy := d.text.Rect()
		textBottom = y + cy
		_, btnTop, _, _ = d.buttons[0].Rect()
		go d.press(10)
	})
	if len(overlaps) != 0 || scrolls {
		t.Errorf("overlaps %v, scrolls %v", overlaps, scrolls)
	}
	if textBottom > btnTop {
		t.Errorf("text bottom %d below buttons top %d", textBottom, btnTop)
	}
}

func TestSetDialogTestHook(t *testing.T) {
	type call struct {
		spec  DialogSpec
		press func(int)
	}
	calls := make(chan call, 1)
	SetDialogTestHook(func(s DialogSpec, press func(int)) { calls <- call{s, press} })
	defer SetDialogTestHook(nil)
	oldHidden := dialogHidden
	dialogHidden = true
	defer func() { dialogHidden = oldHidden }()
	res := make(chan int, 1)
	go func() { res <- Dialog(nil, twoButtons()) }()
	select {
	case c := <-calls:
		if c.spec.Heading != "Heading" || len(c.spec.Buttons) != 2 {
			t.Errorf("hook got spec %+v", c.spec)
		}
		c.press(20)
	case <-time.After(10 * time.Second):
		t.Fatal("hook did not fire")
	}
	select {
	case r := <-res:
		if r != 20 {
			t.Errorf("Dialog returned %d, want 20", r)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("press did not close the dialog")
	}
}

// TestDialogCloseChannel: closing DialogSpec.Close closes the dialog with the
// cancel result (the thing the dialog asks about is gone).
func TestDialogCloseChannel(t *testing.T) {
	closeCh := make(chan struct{})
	s := twoButtons()
	s.Close = closeCh
	opened := make(chan struct{})
	res := make(chan int, 1)
	go func() {
		res <- runDialog(t, nil, s, func(*dialogWin) { close(opened) })
	}()
	<-opened
	close(closeCh)
	select {
	case r := <-res:
		if r != s.CancelResult {
			t.Errorf("result %d, want the cancel result %d", r, s.CancelResult)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("closing Close did not close the dialog")
	}
}

// TestDialogWidensForButtons: buttons that don't fit in the usual width make
// the dialog wider instead of leaving the window.
func TestDialogWidensForButtons(t *testing.T) {
	s := DialogSpec{Title: "t", Heading: "Heading", Icon: DialogQuestion, CancelResult: 99,
		Buttons: []DialogButton{
			{Text: "Abbrechen", Kind: Secondary, Result: 1},
			{Text: "Beenden und dauerhaften Zugang ausschalten", Kind: Danger, Result: 2},
			{Text: "Sitzung beenden", Kind: Primary, Result: 3},
		}}
	var problems []string
	var width int
	runDialog(t, nil, s, func(d *dialogWin) {
		problems = Overlaps(d.w)
		width, _ = d.w.ClientSize()
		go d.press(1)
	})
	if len(problems) > 0 {
		t.Errorf("overlaps: %q", problems)
	}
	if width <= dialogWidth {
		t.Errorf("dialog %d DIPs wide, want more than %d", width, dialogWidth)
	}
}

// TestDialogShotHook: the hook gets the dialog's window.
func TestDialogShotHook(t *testing.T) {
	got := make(chan *Window, 1)
	SetDialogShotHook(func(w *Window, press func(int)) { got <- w; press(5) })
	defer SetDialogShotHook(nil)
	if r := runDialog(t, nil, twoButtons(), nil); r != 5 {
		t.Errorf("result %d, want 5", r)
	}
	select {
	case w := <-got:
		if w == nil {
			t.Error("nil window")
		}
	case <-time.After(5 * time.Second):
		t.Error("hook did not fire")
	}
}

// TestDialogFromOwnCallbackQuitsOwner: a dialog opened from its owner's own
// UI callback runs nested on the owner's thread; destroying the owner while
// it is open must still end the owner's Loop.
func TestDialogFromOwnCallbackQuitsOwner(t *testing.T) {
	oldHidden, oldOpened := dialogHidden, dialogOpened
	dialogHidden = true
	opened := make(chan struct{}, 1)
	dialogOpened = func(*dialogWin) {
		select {
		case opened <- struct{}{}:
		default:
		}
	}
	defer func() { dialogHidden, dialogOpened = oldHidden, oldOpened }()

	type made struct {
		w   *Window
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		w, err := NewWindow(Options{Title: "owner", Width: 300, Height: 200, Hidden: true})
		ready <- made{w, err}
		if err == nil {
			w.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	owner := m.w
	owner.Post(func() { MessageBox(owner, "t", "text", MBIconInformation) })
	select {
	case <-opened:
	case <-time.After(5 * time.Second):
		t.Fatal("the dialog did not open")
	}
	owner.Destroy()
	select {
	case <-loopDone:
	case <-time.After(2 * time.Second):
		t.Fatal("the owner's Loop did not return after Destroy with a dialog open")
	}
}
