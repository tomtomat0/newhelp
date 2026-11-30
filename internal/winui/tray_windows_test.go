package winui

import (
	"testing"
	"time"
	"unsafe"
)

const (
	mfGrayedState  = 0x0001
	mfCheckedState = 0x0008
)

var (
	procGetMenuItemCount = user32.NewProc("GetMenuItemCount")
	procGetMenuState     = user32.NewProc("GetMenuState")
)

// TestTrayMenuItems: the tray menu is built from the items (disabled items
// greyed, checked ones ticked), and a WM_COMMAND with an item's ID runs its
// OnClick on the UI thread unless it is disabled.
func TestTrayMenuItems(t *testing.T) {
	ran := make(chan string, 4)
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() {
		w.SetTrayMenu([]MenuItem{
			{Text: "Show activity", OnClick: func() { ran <- "show" }},
			{Text: "Allow screen view", Checked: true, OnClick: func() { ran <- "screen" }},
			{Text: "End session", Disabled: true, OnClick: func() { ran <- "end" }},
		})
		if got := len(w.TrayMenu()); got != 3 {
			t.Errorf("TrayMenu has %d items, want 3", got)
			return
		}
		m := buildMenu(w.TrayMenu())
		if m == 0 {
			t.Error("no menu built")
			return
		}
		defer procDestroyMenu.Call(m)
		if n, _, _ := procGetMenuItemCount.Call(m); n != 3 {
			t.Errorf("menu has %d items, want 3", n)
		}
		state := func(i int) uintptr {
			s, _, _ := procGetMenuState.Call(m, uintptr(menuID(i)), mfByCommand)
			return s
		}
		if s := state(0); s&(mfGrayedState|mfCheckedState) != 0 {
			t.Errorf("item 0 state %#x, want enabled and unchecked", s)
		}
		if s := state(1); s&mfCheckedState == 0 {
			t.Errorf("item 1 state %#x, want checked", s)
		}
		if s := state(2); s&mfGrayedState == 0 {
			t.Errorf("item 2 state %#x, want greyed", s)
		}
	})

	post := func(i int) { procPostMessageW.Call(w.hwnd, wmCommand, uintptr(menuID(i)), 0) }
	post(0)
	expect(t, ran, "show")
	post(2) // disabled: nothing
	post(1)
	expect(t, ran, "screen")
	select {
	case got := <-ran:
		t.Fatalf("%q ran after the disabled item's command", got)
	case <-time.After(200 * time.Millisecond):
	}
	// A command beyond the items does nothing.
	post(7)
	select {
	case got := <-ran:
		t.Fatalf("%q ran for an unknown command", got)
	case <-time.After(100 * time.Millisecond):
	}
}

// TestTrayIconKinds: a new window's tray icon is the connected
// (information) icon; SetTrayIcon picks the idle (application) one, also
// before AddTray.
func TestTrayIconKinds(t *testing.T) {
	appIcon, _, _ := procLoadIconW.Call(0, idiApplication)
	infoIcon, _, _ := procLoadIconW.Call(0, idiInformation)
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	var skip string
	onUI(t, w, func() {
		if got := w.trayData(nifIcon, "").Icon; got != infoIcon {
			t.Errorf("default tray icon %#x, want the information icon %#x", got, infoIcon)
		}
		w.SetTrayIcon(TrayIdle)
		if got := w.trayData(nifIcon, "").Icon; got != appIcon {
			t.Errorf("idle tray icon %#x, want the application icon %#x", got, appIcon)
		}
		if err := w.AddTray("RemoteHelp test"); err != nil {
			skip = "no notification area: " + err.Error()
			return
		}
		w.SetTrayIcon(TrayConnected)
		if got := w.trayData(nifIcon, "").Icon; got != infoIcon {
			t.Errorf("connected tray icon %#x, want %#x", got, infoIcon)
		}
		if got := w.TrayTip(); got != "RemoteHelp test" {
			t.Errorf("TrayTip %q", got)
		}
		w.RemoveTray()
	})
	if skip != "" {
		t.Skip(skip)
	}
}

// TestStart: Start makes the window on its own locked thread, runs setup
// there before the loop, and the loop ends with Destroy.
func TestStart(t *testing.T) {
	var setupThread uint32
	w, err := Start(Options{Title: "test", Width: 200, Height: 100, Hidden: true}, func(w *Window) {
		setupThread = w.thread
		w.Label(0, 0, 100, 20, "x")
	})
	if err != nil {
		t.Skipf("no window: %v", err)
	}
	got := make(chan uint32, 1)
	w.Post(func() { got <- w.thread })
	select {
	case id := <-got:
		if id != setupThread || id == 0 {
			t.Errorf("posted function ran on thread %d, setup on %d", id, setupThread)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("posted function did not run")
	}
	w.Destroy()
	select {
	case <-w.Destroyed():
	case <-time.After(5 * time.Second):
		t.Fatal("window not destroyed")
	}
}

// TestPopupTopCentre: a Popup window has no title bar, close box or taskbar
// button, and MoveTopCentre puts it at the top centre of the primary
// monitor's work area.
func TestPopupTopCentre(t *testing.T) {
	old := primaryWorkArea
	t.Cleanup(func() { primaryWorkArea = old })
	work := rect{Left: 0, Top: 40, Right: 1600, Bottom: 900}
	primaryWorkArea = func() (rect, bool) { return work, true }

	w := testWindow(t, Options{Title: "banner", Width: 600, Height: 44, Popup: true, TopMost: true}, nil)
	onUI(t, w, func() {
		style, _, _ := procGetWindowLongPtrW.Call(w.hwnd, gwlStyle)
		// WS_CAPTION is WS_BORDER | WS_DLGFRAME: a thin border alone is no caption.
		if style&wsCaption == wsCaption || style&wsSysMenu != 0 {
			t.Errorf("popup style %#x has a caption or system menu", style)
		}
		ex, _, _ := procGetWindowLongPtrW.Call(w.hwnd, gwlExStyle)
		if ex&wsExToolWindow == 0 || ex&wsExTopmost == 0 {
			t.Errorf("popup ex style %#x, want tool window and topmost", ex)
		}
		w.MoveTopCentre()
		var r rect
		procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
		if r.Top != work.Top {
			t.Errorf("top %d, want the work area's %d", r.Top, work.Top)
		}
		if mid := (r.Left + r.Right) / 2; mid < 799 || mid > 801 {
			t.Errorf("centre %d, want 800 (window %+v)", mid, r)
		}
	})
}

// TestSetClientSize: the client area takes the new size in DIPs.
func TestSetClientSize(t *testing.T) {
	old := workAreaOf
	t.Cleanup(func() { workAreaOf = old })
	workAreaOf = func(uintptr) (rect, bool) { return rect{0, 0, 4000, 3000}, true }
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	onUI(t, w, func() {
		w.SetClientSize(420, 150)
		if cx, cy := w.ClientSize(); cx != 420 || cy != 150 {
			t.Errorf("client %dx%d DIPs, want 420x150", cx, cy)
		}
	})
}

// TestMoveCentreAndDefault: MoveCentre centres the window in the primary
// work area; IsDefault tells the default button.
func TestMoveCentreAndDefault(t *testing.T) {
	old := primaryWorkArea
	t.Cleanup(func() { primaryWorkArea = old })
	work := rect{Left: 0, Top: 0, Right: 1600, Bottom: 900}
	primaryWorkArea = func() (rect, bool) { return work, true }
	var a, b *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		a = w.Button(10, 10, 80, 30, "a", nil)
		b = w.Button(100, 10, 80, 30, "b", nil)
	})
	onUI(t, w, func() {
		w.MoveCentre()
		var r rect
		procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
		if mx, my := (r.Left+r.Right)/2, (r.Top+r.Bottom)/2; mx < 799 || mx > 801 || my < 449 || my > 451 {
			t.Errorf("centre %d,%d, want 800,450", mx, my)
		}
		if a.IsDefault() || b.IsDefault() {
			t.Error("a default button before SetDefault")
		}
		b.SetDefault()
		if a.IsDefault() || !b.IsDefault() {
			t.Error("IsDefault wrong after SetDefault")
		}
		if w.TrayIconKind() != TrayConnected {
			t.Error("new window's tray icon kind is not TrayConnected")
		}
	})
}
