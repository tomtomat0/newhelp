package winui

import (
	"fmt"
	"runtime"
	"strings"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// testWindow creates a hidden window on its own locked thread, runs setup on
// that thread before the loop starts, and destroys the window when the test
// ends. It skips the test if there is no desktop to create windows on.
func testWindow(t *testing.T, o Options, setup func(w *Window)) *Window {
	t.Helper()
	o.Hidden = true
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
		w, err := NewWindow(o)
		if err != nil {
			ready <- made{nil, err}
			return
		}
		if setup != nil {
			setup(w)
		}
		ready <- made{w, nil}
		w.Loop()
	}()
	m := <-ready
	if m.err != nil {
		t.Skipf("no window: %v", m.err)
	}
	t.Cleanup(func() {
		m.w.Destroy()
		select {
		case <-loopDone:
		case <-time.After(5 * time.Second):
			t.Error("Loop did not return after Destroy")
		}
	})
	return m.w
}

// onUI runs f on w's UI thread and waits for it.
func onUI(t *testing.T, w *Window, f func()) {
	t.Helper()
	done := make(chan struct{})
	w.Post(func() {
		defer close(done)
		f()
	})
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("posted function did not run")
	}
}

func TestWindowPostRunsOnUIThread(t *testing.T) {
	var uiThread uint32
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		uiThread = windows.GetCurrentThreadId()
	})
	got := make(chan uint32, 1)
	w.Post(func() { got <- windows.GetCurrentThreadId() })
	select {
	case id := <-got:
		if id != uiThread {
			t.Fatalf("Post ran on thread %d, want the UI thread %d", id, uiThread)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("posted function did not run")
	}

	// Posts from many goroutines all run, in order per goroutine.
	const n = 200
	results := make(chan int, n)
	for i := range n {
		go w.Post(func() { results <- i })
	}
	seen := map[int]bool{}
	for range n {
		select {
		case i := <-results:
			seen[i] = true
		case <-time.After(5 * time.Second):
			t.Fatalf("only %d of %d posted functions ran", len(seen), n)
		}
	}
}

func TestPostAfterDestroyIsNoOp(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	w.Destroy() // from a goroutine other than the UI thread
	select {
	case <-w.Destroyed():
	case <-time.After(5 * time.Second):
		t.Fatal("Destroyed not closed after Destroy")
	}
	ran := make(chan struct{}, 1)
	w.Post(func() { ran <- struct{}{} })
	select {
	case <-ran:
		t.Fatal("function posted after Destroy ran")
	case <-time.After(200 * time.Millisecond):
	}
}

func TestControlsText(t *testing.T) {
	var label, single, multi, list *Control
	w := testWindow(t, Options{Title: "test", Width: 400, Height: 400}, func(w *Window) {
		label = w.Label(10, 10, 200, 20, "first")
		single = w.TextBox(10, 40, 200, 24, false, false)
		multi = w.TextBox(10, 70, 200, 100, true, true)
		list = w.ListBox(10, 180, 200, 150)
	})
	onUI(t, w, func() {
		if got := label.Text(); got != "first" {
			t.Errorf("label text = %q, want first", got)
		}
		label.SetText("Größe & Co ● 100 %")
		if got := label.Text(); got != "Größe & Co ● 100 %" {
			t.Errorf("label text = %q after SetText", got)
		}
		single.SetText("abc")
		if got := single.Text(); got != "abc" {
			t.Errorf("text box = %q", got)
		}
		// A multiline box shows \n as a line break; Text gives back \n.
		multi.SetText("line 1\nline 2\r\nline 3")
		if got := multi.Text(); got != "line 1\nline 2\nline 3" {
			t.Errorf("multiline text = %q", got)
		}
		// More than the default 32K edit limit fits.
		big := strings.Repeat("x", 100_000)
		multi.SetText(big)
		if got := multi.Text(); len(got) != len(big) {
			t.Errorf("multiline text has %d characters, want %d", len(got), len(big))
		}

		for i := range 505 {
			list.AddLine(fmt.Sprintf("line %d", i))
		}
		lines := list.Lines()
		if len(lines) != 500 {
			t.Errorf("list has %d lines, want the last 500", len(lines))
			return
		}
		if lines[0] != "line 5" || lines[499] != "line 504" {
			t.Errorf("list keeps %q..%q, want line 5..line 504", lines[0], lines[499])
		}
		// Scrolled to the end: the last line is visible.
		top := int(list.send(lbGetTopIndex, 0, 0))
		if top < 450 {
			t.Errorf("top index %d: list not scrolled to the end", top)
		}
	})
}

func TestButtonClickAndEnable(t *testing.T) {
	clicks := make(chan string, 10)
	var b *Control
	var cb *Control
	checked := make(chan bool, 10)
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		b = w.Button(10, 10, 100, 30, "Go", func() { clicks <- "go" })
		cb = w.CheckBox(10, 50, 200, 24, "Check", func(on bool) { checked <- on })
	})
	onUI(t, w, func() { b.Click() })
	expect(t, clicks, "go")

	onUI(t, w, func() {
		b.Enable(false)
		b.Click() // a disabled button can't be clicked
		b.Show(true)
		b.Enable(true)
		b.Show(false)
		b.Click() // nor a hidden one
	})
	select {
	case c := <-clicks:
		t.Fatalf("click %q on a disabled or hidden button", c)
	case <-time.After(100 * time.Millisecond):
	}

	onUI(t, w, func() {
		if cb.Checked() {
			t.Error("check box checked at start")
		}
		cb.Click()
	})
	expect(t, checked, true)
	onUI(t, w, func() {
		if !cb.Checked() {
			t.Error("check box not checked after a click")
		}
		cb.SetChecked(false) // no callback for a change made by the program
		if cb.Checked() {
			t.Error("check box checked after SetChecked(false)")
		}
	})
	select {
	case on := <-checked:
		t.Fatalf("SetChecked called the callback with %v", on)
	case <-time.After(100 * time.Millisecond):
	}
}

// TestEnterAndEsc checks the keyboard through the real message loop: Enter
// clicks nothing unless a button is the default, and Esc closes the window
// only when Options.EscCloses is set.
func TestEnterAndEsc(t *testing.T) {
	clicks := make(chan string, 10)
	closes := make(chan struct{}, 10)
	var allow, deny *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200, OnClose: func() { closes <- struct{}{} }}, func(w *Window) {
		allow = w.Button(10, 10, 100, 30, "Allow", func() { clicks <- "allow" })
		deny = w.Button(120, 10, 100, 30, "Deny", func() { clicks <- "deny" })
	})
	key := func(vk uintptr) {
		onUI(t, w, func() {
			procPostMessageW.Call(w.hwnd, wmKeyDown, vk, 0)
			procPostMessageW.Call(w.hwnd, wmKeyUp, vk, 0xC0000000)
		})
		time.Sleep(100 * time.Millisecond) // let the loop handle the keys
	}
	key(vkReturn)
	key(vkEscape)
	select {
	case c := <-clicks:
		t.Fatalf("Enter clicked %q with no default button", c)
	case <-closes:
		t.Fatal("Esc closed a window without EscCloses")
	case <-time.After(100 * time.Millisecond):
	}
	_ = allow

	onUI(t, w, func() { deny.SetDefault() })
	key(vkReturn)
	expect(t, clicks, "deny")
}

func TestEscCloses(t *testing.T) {
	closes := make(chan struct{}, 10)
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200, EscCloses: true, OnClose: func() { closes <- struct{}{} }}, nil)
	onUI(t, w, func() {
		procPostMessageW.Call(w.hwnd, wmKeyDown, vkEscape, 0)
	})
	select {
	case <-closes:
	case <-time.After(2 * time.Second):
		t.Fatal("Esc did not call OnClose")
	}
	select {
	case <-w.Destroyed():
		t.Fatal("window destroyed although OnClose is set")
	case <-time.After(100 * time.Millisecond):
	}
}

func TestCloseWithoutOnCloseDestroys(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() { procPostMessageW.Call(w.hwnd, wmClose, 0, 0) })
	select {
	case <-w.Destroyed():
	case <-time.After(2 * time.Second):
		t.Fatal("WM_CLOSE without OnClose did not destroy the window")
	}
}

func TestLayoutScalesWithDPI(t *testing.T) {
	var b *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		b = w.Button(10, 20, 100, 30, "x", nil)
	})
	onUI(t, w, func() {
		dpi := w.dpi
		x, y, cw, ch := b.rectPx()
		want := func(v int) int { return scale(v, dpi) }
		if x != want(10) || y != want(20) || cw != want(100) || ch != want(30) {
			t.Errorf("button at %d,%d %dx%d px at %d DPI, want %d,%d %dx%d", x, y, cw, ch, dpi, want(10), want(20), want(100), want(30))
		}
		// After a DPI change everything is laid out again at the new scale.
		w.setDPI(dpi*2, nil)
		x, y, cw, ch = b.rectPx()
		want = func(v int) int { return scale(v, dpi*2) }
		if x != want(10) || y != want(20) || cw != want(100) || ch != want(30) {
			t.Errorf("after DPI change: button at %d,%d %dx%d px, want %d,%d %dx%d", x, y, cw, ch, want(10), want(20), want(100), want(30))
		}
		cwPx, chPx := w.clientSizePx()
		if cwPx != want(300) || chPx != want(200) {
			t.Errorf("client area %dx%d px after DPI change, want %dx%d", cwPx, chPx, want(300), want(200))
		}
		// A moved control keeps its new place through the next DPI change.
		b.Move(40, 50, 60, 20)
		w.setDPI(dpi, nil)
		x, y, cw, ch = b.rectPx()
		if x != scale(40, dpi) || y != scale(50, dpi) || cw != scale(60, dpi) || ch != scale(20, dpi) {
			t.Errorf("moved button at %d,%d %dx%d px", x, y, cw, ch)
		}
	})
}

func TestFontsAndColors(t *testing.T) {
	var l *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		l = w.Label(10, 10, 200, 40, "123 456")
	})
	onUI(t, w, func() {
		l.SetFont(28, true)
		l.SetColors(0x00FFFFFF, 0x00327D2E)
		l.SetFont(10, false) // replaces the font without leaking it
		l.SetColors(0x00000000, 0x00E6E6E6)
		if l.font == 0 || l.brush == 0 {
			t.Error("font or brush missing")
		}
	})
}

func expect[T comparable](t *testing.T, ch <-chan T, want T) {
	t.Helper()
	select {
	case got := <-ch:
		if got != want {
			t.Fatalf("got %v, want %v", got, want)
		}
	case <-time.After(2 * time.Second):
		t.Fatalf("no %v within 2s", want)
	}
}

func TestTray(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	var skip string
	onUI(t, w, func() {
		if err := w.AddTray("RemoteHelp test"); err != nil {
			skip = "no notification area: " + err.Error()
			return
		}
		w.SetTrayTip(strings.Repeat("long tooltip ", 20)) // cut, not overflowing
		if !w.trayOn {
			t.Error("tray icon not on after AddTray")
		}
		w.RemoveTray()
		if w.trayOn {
			t.Error("tray icon on after RemoveTray")
		}
	})
	if skip != "" {
		t.Skip(skip)
	}
}

// TestStructSizes checks the Win32 structures against their sizes in C on
// 64-bit Windows.
func TestStructSizes(t *testing.T) {
	for _, tc := range []struct {
		name      string
		got, want uintptr
	}{
		{"LOGFONTW", unsafe.Sizeof(logFont{}), 92},
		{"NONCLIENTMETRICSW", unsafe.Sizeof(nonClientMetrics{}), 504},
		{"NOTIFYICONDATAW", unsafe.Sizeof(notifyIconData{}), 976},
		{"MSG", unsafe.Sizeof(msg{}), 48},
		{"WNDCLASSEXW", unsafe.Sizeof(wndClassEx{}), 80},
		{"ACTCTXW", unsafe.Sizeof(actCtx{}), 56},
		{"FLASHWINFO", unsafe.Sizeof(flashWInfo{}), 32},
		{"MONITORINFO", unsafe.Sizeof(monitorInfo{}), 40},
		{"DRAWITEMSTRUCT", unsafe.Sizeof(drawItemStruct{}), 64},
		{"NMCUSTOMDRAW", unsafe.Sizeof(nmCustomDrawInfo{}), 80},
		{"TRACKMOUSEEVENT", unsafe.Sizeof(trackMouseEvent{}), 24},
		{"GdiplusStartupInput", unsafe.Sizeof(gdiplusStartupInput{}), 24},
	} {
		if unsafe.Sizeof(uintptr(0)) == 8 && tc.got != tc.want {
			t.Errorf("%s is %d bytes, want %d", tc.name, tc.got, tc.want)
		}
	}
}

// TestFitsWorkArea: a window taller than the monitor's work area (high
// scaling on a small screen) is shrunk and moved inside it, also after a
// DPI change, and OnResize reports the new client size.
func TestFitsWorkArea(t *testing.T) {
	old := workAreaOf
	t.Cleanup(func() { workAreaOf = old })
	small := rect{Left: 100, Top: 50, Right: 900, Bottom: 450} // 800x400 px
	workAreaOf = func(uintptr) (rect, bool) { return small, true }

	resized := make(chan [2]int, 10)
	w := testWindow(t, Options{Title: "test", Width: 460, Height: 546,
		OnResize: func(cx, cy int) { resized <- [2]int{cx, cy} }}, nil)
	check := func(when string) {
		var r rect
		procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
		if r.Top < small.Top || r.Bottom > small.Bottom || r.Left < small.Left || r.Right > small.Right {
			t.Errorf("%s: window %+v outside the work area %+v", when, r, small)
		}
		_, cy := w.ClientSize()
		if cy >= 546 && scale(546, w.dpi) > int(small.Bottom-small.Top) {
			t.Errorf("%s: client height %d DIPs not shrunk", when, cy)
		}
	}
	onUI(t, w, func() { check("at creation") })
	onUI(t, w, func() {
		w.setDPI(w.dpi*2, nil)
		check("after a DPI change")
	})
	select {
	case got := <-resized:
		_, cy := 0, 0
		onUI(t, w, func() { _, cy = w.ClientSize() })
		if got[1] != cy {
			t.Errorf("OnResize got height %d, ClientSize says %d", got[1], cy)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("OnResize not called after the DPI change")
	}
}

func TestFullSizeWhenItFits(t *testing.T) {
	old := workAreaOf
	t.Cleanup(func() { workAreaOf = old })
	workAreaOf = func(uintptr) (rect, bool) { return rect{0, 0, 4000, 3000}, true }
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() {
		if cx, cy := w.ClientSize(); cx != 300 || cy != 200 {
			t.Errorf("client %dx%d DIPs, want 300x200", cx, cy)
		}
	})
}

func TestTrayClickRestores(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	var skip string
	onUI(t, w, func() {
		procShowWindow.Call(w.hwnd, 7) // SW_SHOWMINNOACTIVE
		if ic, _, _ := procIsIconic.Call(w.hwnd); ic == 0 {
			skip = "window could not be minimised"
			return
		}
		procSendMessageW.Call(w.hwnd, wmTray, trayID, wmLButtonUp)
		if ic, _, _ := procIsIconic.Call(w.hwnd); ic != 0 {
			t.Error("window still minimised after a tray click")
		}
		procShowWindow.Call(w.hwnd, swHide)
	})
	if skip != "" {
		t.Skip(skip)
	}
}

func TestTextHeightAndRect(t *testing.T) {
	var l *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		l = w.Label(10, 20, 200, 30, "short")
	})
	onUI(t, w, func() {
		if x, y, cx, cy := l.Rect(); x != 10 || y != 20 || cx != 200 || cy != 30 {
			t.Errorf("Rect = %d,%d %dx%d", x, y, cx, cy)
		}
		one := l.TextHeight()
		l.SetText(strings.Repeat("word ", 60))
		many := l.TextHeight()
		if one <= 0 || many < 3*one {
			t.Errorf("TextHeight: one line %d, wrapped text %d", one, many)
		}
	})
}

func TestWrapTextBoxFontFaceAndTextWidth(t *testing.T) {
	var wrap, plain *Control
	w := testWindow(t, Options{Title: "test", Width: 400, Height: 400}, func(w *Window) {
		wrap = w.WrapTextBox(10, 10, 200, 100, true)
		plain = w.TextBox(10, 120, 200, 100, true, true)
	})
	onUI(t, w, func() {
		if w.Handle() != w.hwnd || w.Handle() == 0 {
			t.Errorf("Handle = %#x, want %#x", w.Handle(), w.hwnd)
		}
		style, _, _ := procGetWindowLongPtrW.Call(wrap.hwnd, gwlStyle)
		if style&(esAutoHScroll|wsHScroll) != 0 || style&(esMultiline|esReadOnly|wsVScroll) != esMultiline|esReadOnly|wsVScroll {
			t.Errorf("wrap text box style %#x", style)
		}
		wrap.SetText("line 1\r\nline 2\nline 3")
		if got := wrap.Text(); got != "line 1\nline 2\nline 3" {
			t.Errorf("wrap text box text = %q", got)
		}
		// A long line goes on over several lines in the wrap box, on one in
		// the plain box.
		long := strings.Repeat("word ", 100)
		wrap.SetText(long)
		plain.SetText(long)
		const emGetLineCount = 0x00BA
		if n := wrap.send(emGetLineCount, 0, 0); n < 5 {
			t.Errorf("wrap text box shows a 500-character line on %d lines", n)
		}
		if n := plain.send(emGetLineCount, 0, 0); n != 1 {
			t.Errorf("plain text box shows a 500-character line on %d lines", n)
		}

		// Consolas is monospace: i and W are as wide.
		wrap.SetFontFace("Consolas", 10, false)
		if a, b := wrap.TextWidth("iiiiiiiiii"), wrap.TextWidth("WWWWWWWWWW"); a != b || a == 0 {
			t.Errorf("Consolas widths %d and %d", a, b)
		}
		if a, b := plain.TextWidth("iiiiiiiiii"), plain.TextWidth("WWWWWWWWWW"); a >= b {
			t.Errorf("message font widths %d and %d", a, b)
		}
		if wrap.font == 0 {
			t.Error("no font")
		}
		wrap.SetFont(9, false) // back to the message font's face
		if a, b := wrap.TextWidth("iiiiiiiiii"), wrap.TextWidth("WWWWWWWWWW"); a >= b {
			t.Errorf("SetFont kept the face: widths %d and %d", a, b)
		}
	})
}

// TestShowHide: Show shows a hidden window (without taking the focus) and
// Hide hides it again; the window stays.
func TestShowHide(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() {
		if w.Visible() {
			t.Error("hidden window is visible")
		}
		w.Show()
		if !w.Visible() {
			t.Error("not visible after Show")
		}
		w.Hide()
		if w.Visible() {
			t.Error("visible after Hide")
		}
	})
	select {
	case <-w.Destroyed():
		t.Fatal("Hide destroyed the window")
	default:
	}
}

// TestListBoxSelection: Selected is -1 until a line is selected; Select
// selects one, -1 none.
func TestListBoxSelection(t *testing.T) {
	var lb *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		lb = w.ListBox(0, 0, 300, 200)
	})
	onUI(t, w, func() {
		if got := lb.Selected(); got != -1 {
			t.Errorf("Selected() = %d on an empty list", got)
		}
		for i := range 3 {
			lb.AddLine(fmt.Sprint("line ", i))
		}
		if got := lb.Selected(); got != -1 {
			t.Errorf("Selected() = %d with nothing selected", got)
		}
		lb.Select(1)
		if got := lb.Selected(); got != 1 {
			t.Errorf("Selected() = %d after Select(1)", got)
		}
		lb.Select(-1)
		if got := lb.Selected(); got != -1 {
			t.Errorf("Selected() = %d after Select(-1)", got)
		}
	})
}

// TestMinimize: Minimize minimises a shown window, which stays visible (on
// the taskbar) and is not destroyed; Show restores it.
func TestMinimize(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() {
		w.Show()
		if w.Minimized() {
			t.Error("minimised after Show")
		}
		w.Minimize()
		if !w.Visible() || !w.Minimized() {
			t.Errorf("after Minimize: visible %v, minimised %v", w.Visible(), w.Minimized())
		}
		w.Show()
		if !w.Visible() || w.Minimized() {
			t.Errorf("after Show: visible %v, minimised %v", w.Visible(), w.Minimized())
		}
	})
	select {
	case <-w.Destroyed():
		t.Fatal("Minimize destroyed the window")
	default:
	}
}

// TestTaskbarCreatedAllowed: every window lets Explorer's TaskbarCreated
// message through UIPI, so an elevated window gets its tray icon back after
// Explorer restarts.
func TestTaskbarCreatedAllowed(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	if taskbarCreated == 0 {
		t.Skip("TaskbarCreated is not registered")
	}
	if w.taskbarFilterErr != nil {
		t.Fatalf("ChangeWindowMessageFilterEx: %v", w.taskbarFilterErr)
	}
}
