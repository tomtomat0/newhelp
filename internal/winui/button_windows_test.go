package winui

import (
	"bytes"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"time"
)

// paintNow shows the window off-screen without activating it and makes it
// and its controls paint at once, so the owner-draw path runs.
func paintNow(w *Window) {
	off := int32(-4000)
	procSetWindowPos.Call(w.hwnd, 0, uintptr(off), uintptr(off), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
	procShowWindow.Call(w.hwnd, swShowNoActivate)
	procRedrawWindow.Call(w.hwnd, 0, 0, rdwInvalidate|rdwUpdateNow|rdwAllChildren|rdwErase)
}

func buttonType(c *Control) uintptr {
	s, _, _ := procGetWindowLongPtrW.Call(c.hwnd, gwlStyle)
	return s & 0xF
}

func TestButtonsKeepBehaviour(t *testing.T) {
	clicks := make(chan string, 10)
	checked := make(chan bool, 10)
	var a, b, off, cb *Control
	w := testWindow(t, Options{Title: "keep", Width: 400, Height: 200}, func(w *Window) {
		a = w.Button(10, 10, 100, 34, "Allow", func() { clicks <- "allow" })
		b = w.Button(120, 10, 100, 34, "Deny", func() { clicks <- "deny" })
		off = w.Button(230, 10, 100, 34, "Off", func() { clicks <- "off" })
		cb = w.CheckBox(10, 60, 200, 24, "Check", func(on bool) { checked <- on })
	})
	onUI(t, w, func() {
		if a.Kind() != Secondary {
			t.Errorf("new button kind %d, want Secondary", a.Kind())
		}
		if buttonType(a) != bsOwnerDraw {
			t.Errorf("button type %#x, want BS_OWNERDRAW", buttonType(a))
		}
		a.Click()
		off.Enable(false)
		off.Click()
	})
	expect(t, clicks, "allow")

	// Enter with no default button clicks nothing, also with a button focused.
	onUI(t, w, func() {
		paintNow(w)
		a.Focus()
		procPostMessageW.Call(a.hwnd, wmKeyDown, vkReturn, 0)
		procPostMessageW.Call(a.hwnd, wmKeyUp, vkReturn, 0xC0000000)
		procPostMessageW.Call(w.hwnd, wmKeyDown, vkReturn, 0)
		procPostMessageW.Call(w.hwnd, wmKeyUp, vkReturn, 0xC0000000)
	})
	time.Sleep(150 * time.Millisecond)
	select {
	case c := <-clicks:
		t.Fatalf("Enter clicked %q with no default button (or a disabled one clicked)", c)
	default:
	}
	// Space on the focused button clicks it, as before.
	onUI(t, w, func() {
		procPostMessageW.Call(a.hwnd, wmKeyDown, 0x20, 0)
		procPostMessageW.Call(a.hwnd, wmKeyUp, 0x20, 0xC0000000)
	})
	expect(t, clicks, "allow")

	// SetDefault keeps owner draw; Enter then clicks the default.
	onUI(t, w, func() {
		b.SetDefault()
		if !b.IsDefault() || a.IsDefault() {
			t.Error("IsDefault wrong after SetDefault")
		}
		a.SetDefault()
		b.SetDefault()
		for _, c := range []*Control{a, b} {
			if buttonType(c) != bsOwnerDraw {
				t.Errorf("%q type %#x after SetDefault, want BS_OWNERDRAW", c.Text(), buttonType(c))
			}
		}
		// Tab moves focus through IsDialogMessage; owner draw survives.
		procPostMessageW.Call(a.hwnd, wmKeyDown, 0x09, 0)
		procPostMessageW.Call(a.hwnd, wmKeyUp, 0x09, 0xC0000000)
	})
	time.Sleep(100 * time.Millisecond)
	onUI(t, w, func() {
		for _, c := range []*Control{a, b} {
			if buttonType(c) != bsOwnerDraw {
				t.Errorf("%q type %#x after Tab, want BS_OWNERDRAW", c.Text(), buttonType(c))
			}
		}
		procPostMessageW.Call(w.hwnd, wmKeyDown, vkReturn, 0)
		procPostMessageW.Call(w.hwnd, wmKeyUp, vkReturn, 0xC0000000)
	})
	expect(t, clicks, "deny")

	// A check box toggles on BM_CLICK and calls onChange; SetChecked works.
	onUI(t, w, func() {
		if cb.Checked() {
			t.Error("check box checked at start")
		}
		cb.send(bmClick, 0, 0)
	})
	expect(t, checked, true)
	onUI(t, w, func() {
		if !cb.Checked() {
			t.Error("check box not checked after BM_CLICK")
		}
		cb.SetChecked(false)
		if cb.Checked() {
			t.Error("SetChecked(false) did not uncheck")
		}
		cb.SetChecked(true)
		if !cb.Checked() {
			t.Error("SetChecked(true) did not check")
		}
	})
	select {
	case on := <-checked:
		t.Fatalf("SetChecked called onChange(%v)", on)
	case <-time.After(100 * time.Millisecond):
	}
}

func TestButtonKindShieldDescription(t *testing.T) {
	var c, l *Control
	w := testWindow(t, Options{Title: "kinds", Width: 400, Height: 200}, func(w *Window) {
		c = w.Button(10, 10, 300, 64, "Get help now", nil)
		l = w.Label(10, 100, 100, 20, "label")
	})
	onUI(t, w, func() {
		c.SetKind(Choice)
		c.SetDescription("Your helper connects once.")
		c.SetShield(true)
		if c.Kind() != Choice || c.desc != "Your helper connects once." || !c.shield {
			t.Errorf("kind %d desc %q shield %v", c.Kind(), c.desc, c.shield)
		}
		if c.Text() != "Get help now" {
			t.Errorf("window text %q, want the title only", c.Text())
		}
		l.SetKind(Primary) // not a button: ignored
		if l.Kind() != Secondary {
			t.Errorf("label kind %d", l.Kind())
		}
		for _, k := range allKinds {
			c.SetKind(k)
			paintNow(w)
			if c.paints == 0 {
				t.Errorf("kind %d never painted", k)
			}
			c.paints = 0
		}
	})
}

func TestFocusRingFromKeyboard(t *testing.T) {
	var b *Control
	w := testWindow(t, Options{Title: "kbd", Width: 300, Height: 100}, func(w *Window) {
		b = w.Button(10, 10, 100, 34, "Go", nil)
	})
	onUI(t, w, func() {
		procSendMessageW.Call(w.hwnd, wmUpdateUIState, uisClear|uisfHideFocus<<16, 0)
		b.Focus()
		paintNow(w)
		if b.paints == 0 {
			t.Error("button never painted")
			return
		}
		if !b.drawFocus {
			t.Error("no focus ring after keyboard cues were turned on")
		}
	})

	var m *Control
	w2 := testWindow(t, Options{Title: "mouse", Width: 300, Height: 100}, func(w *Window) {
		m = w.Button(10, 10, 100, 34, "Go", nil)
	})
	onUI(t, w2, func() {
		paintNow(w2)
		procSendMessageW.Call(m.hwnd, wmLButtonDown, 1, 10<<16|10)
		procSendMessageW.Call(m.hwnd, wmLButtonUp, 0, 10<<16|10)
		m.Focus()
		m.paints = 0
		procRedrawWindow.Call(w2.hwnd, 0, 0, rdwInvalidate|rdwUpdateNow|rdwAllChildren)
		if m.paints == 0 {
			t.Error("button never painted")
			return
		}
		if f, _, _ := procGetFocus.Call(); f != m.hwnd {
			t.Error("button has no focus after the click")
		}
		if m.drawFocus {
			t.Error("focus ring after a mouse click")
		}
	})
}

// TestTabShowsFocusRing: a real Tab through the message loop (no hand-sent
// WM_UPDATEUISTATE) shows the ring on the button and the check box it
// reaches.
func TestTabShowsFocusRing(t *testing.T) {
	var a, b, cb *Control
	w := testWindow(t, Options{Title: "tab ring", Width: 300, Height: 120}, func(w *Window) {
		a = w.Button(10, 10, 100, 34, "a", nil)
		b = w.Button(120, 10, 100, 34, "b", nil)
		cb = w.CheckBox(10, 60, 200, 24, "box", nil)
	})
	tab := func(from *Control) {
		onUI(t, w, func() {
			procPostMessageW.Call(from.hwnd, wmKeyDown, 0x09, 0)
			procPostMessageW.Call(from.hwnd, wmKeyUp, 0x09, 0xC0000000)
		})
		time.Sleep(100 * time.Millisecond)
	}
	onUI(t, w, func() {
		paintNow(w)
		a.Focus()
		procRedrawWindow.Call(w.hwnd, 0, 0, rdwInvalidate|rdwUpdateNow|rdwAllChildren)
		if a.drawFocus {
			t.Error("focus ring before any keyboard use")
		}
	})
	for _, want := range []*Control{b, cb} {
		from := a
		if want == cb {
			from = b
		}
		tab(from)
		onUI(t, w, func() {
			if f, _, _ := procGetFocus.Call(); f != want.hwnd {
				t.Errorf("Tab did not move focus to %q", want.Text())
				return
			}
			want.paints = 0
			procRedrawWindow.Call(w.hwnd, 0, 0, rdwInvalidate|rdwUpdateNow|rdwAllChildren)
			if want.paints == 0 {
				t.Errorf("%q never painted", want.Text())
				return
			}
			if !want.drawFocus {
				t.Errorf("no focus ring on %q after Tab", want.Text())
			}
		})
	}
}

// TestEnterClicksFocusedButton: with a default button, Enter clicks the
// focused button (the one showing the ring), not the default; with no
// default, Enter on a focused button still does nothing.
func TestEnterClicksFocusedButton(t *testing.T) {
	clicks := make(chan string, 10)
	var a, b *Control
	w := testWindow(t, Options{Title: "enter", Width: 300, Height: 100}, func(w *Window) {
		a = w.Button(10, 10, 100, 34, "a", func() { clicks <- "a" })
		b = w.Button(120, 10, 100, 34, "b", func() { clicks <- "b" })
	})
	key := func(to *Control, vk uintptr) {
		onUI(t, w, func() {
			procPostMessageW.Call(to.hwnd, wmKeyDown, vk, 0)
			procPostMessageW.Call(to.hwnd, wmKeyUp, vk, 0xC0000000)
		})
		time.Sleep(100 * time.Millisecond)
	}
	onUI(t, w, func() {
		paintNow(w)
		b.Focus()
	})
	key(b, vkReturn)
	select {
	case c := <-clicks:
		t.Fatalf("Enter clicked %q with no default button", c)
	default:
	}

	onUI(t, w, func() {
		a.SetDefault()
		a.Focus()
	})
	key(a, 0x09) // Tab to b
	onUI(t, w, func() {
		if f, _, _ := procGetFocus.Call(); f != b.hwnd {
			t.Error("Tab did not focus b")
			return
		}
	})
	key(b, vkReturn)
	expect(t, clicks, "b")
	select {
	case c := <-clicks:
		t.Fatalf("Enter also clicked %q", c)
	default:
	}
	// Back on the default, Enter clicks it.
	onUI(t, w, func() { a.Focus() })
	key(a, vkReturn)
	expect(t, clicks, "a")
}

// TestButtonSubclass: the subclass is installed: it keeps owner draw
// against BM_SETSTYLE and tracks hover.
func TestButtonSubclass(t *testing.T) {
	var b *Control
	w := testWindow(t, Options{Title: "subclass", Width: 300, Height: 100}, func(w *Window) {
		b = w.Button(10, 10, 100, 34, "b", nil)
	})
	onUI(t, w, func() {
		b.send(bmSetStyle, 1 /* BS_DEFPUSHBUTTON */, 1)
		if buttonType(b) != bsOwnerDraw {
			t.Errorf("type %#x after BM_SETSTYLE, want BS_OWNERDRAW", buttonType(b))
		}
		b.send(wmMouseMove, 0, 5<<16|5)
		if !b.hover {
			t.Error("no hover after WM_MOUSEMOVE")
		}
		b.send(wmMouseLeave, 0, 0)
		if b.hover {
			t.Error("still hover after WM_MOUSELEAVE")
		}
	})
}

func TestTabOrder(t *testing.T) {
	var hidden, disabled *Control
	w := testWindow(t, Options{Title: "tab", Width: 400, Height: 200}, func(w *Window) {
		w.Label(10, 0, 100, 20, "a label")
		w.Button(10, 20, 80, 30, "one", nil)
		hidden = w.Button(100, 20, 80, 30, "hidden", nil)
		w.Button(190, 20, 80, 30, "two", nil)
		disabled = w.Button(280, 20, 80, 30, "disabled", nil)
		w.Button(10, 60, 80, 30, "three", nil)
		w.CheckBox(10, 100, 200, 24, "box", nil)
	})
	onUI(t, w, func() {
		hidden.Show(false)
		disabled.Enable(false)
		want := []string{"one", "two", "three", "box"}
		if got := w.TabOrder(); !reflect.DeepEqual(got, want) {
			t.Errorf("TabOrder %q, want %q", got, want)
		}
	})
}

func TestChoiceGlyph(t *testing.T) {
	var c, l *Control
	w := testWindow(t, Options{Title: "glyph", Width: 360, Height: 120}, func(w *Window) {
		c = w.Button(10, 10, 320, 64, "Get help now", nil)
		l = w.Label(10, 90, 100, 20, "label")
	})
	onUI(t, w, func() {
		c.SetKind(Choice)
		if c.Glyph() != "" {
			t.Errorf("new choice glyph %q, want the chevron (empty)", c.Glyph())
		}
		c.SetGlyph("?")
		if c.Glyph() != "?" {
			t.Errorf("glyph %q after SetGlyph", c.Glyph())
		}
		l.SetGlyph("x") // not a button: ignored
		if l.Glyph() != "" {
			t.Errorf("label glyph %q", l.Glyph())
		}
		paintNow(w)
	})
	dir := t.TempDir()
	shot := func(name string) []byte {
		p := filepath.Join(dir, name)
		if err := Capture(w, p); err != nil {
			t.Fatal(err)
		}
		b, err := os.ReadFile(p)
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	question := shot("q.png")
	onUI(t, w, func() { c.SetGlyph("") })
	chevron := shot("c.png")
	if bytes.Equal(question, chevron) {
		t.Error("a glyph text and the chevron look the same")
	}
	onUI(t, w, func() { c.SetGlyph("\u2193") })
	if bytes.Equal(shot("d.png"), question) {
		t.Error("two different glyphs look the same")
	}
}
