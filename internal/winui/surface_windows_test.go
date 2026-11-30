package winui

import (
	"image/png"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"
)

var procGetBkColor = gdi32.NewProc("GetBkColor")

// bkColorOf returns the background colour ctlColor sets for c.
func bkColorOf(w *Window, c *Control) uint32 {
	hdc, _, _ := procGetDC.Call(w.hwnd)
	defer procReleaseDC.Call(w.hwnd, hdc)
	w.ctlColor(hdc, c.hwnd)
	bk, _, _ := procGetBkColor.Call(hdc)
	return uint32(bk)
}

func TestLabelInCardGetsCardColour(t *testing.T) {
	light := LightPalette()
	SetPaletteForTest(&light)
	t.Cleanup(func() { SetPaletteForTest(nil) })
	var card *Card
	var in, out, partly *Control
	w := testWindow(t, Options{Title: "card", Width: 400, Height: 300}, func(w *Window) {
		card = w.Card(10, 10, 300, 100, CardAccent)
		in = w.Label(20, 20, 100, 20, "in")
		out = w.Label(20, 150, 100, 20, "out")
		partly = w.Label(250, 20, 100, 20, "partly") // sticks out of the card
	})
	onUI(t, w, func() {
		p := w.Palette()
		if got := bkColorOf(w, in); got != p.AccentSurface {
			t.Errorf("inside the card: %x, want %x", got, p.AccentSurface)
		}
		if got := bkColorOf(w, out); got != p.Background {
			t.Errorf("outside: %x, want %x", got, p.Background)
		}
		if got := bkColorOf(w, partly); got != p.Background {
			t.Errorf("partly inside: %x, want %x", got, p.Background)
		}
		card.Show(false)
		if card.Visible() {
			t.Error("card still visible")
		}
		if got := bkColorOf(w, in); got != p.Background {
			t.Errorf("hidden card: %x, want %x", got, p.Background)
		}
		card.Show(true)
		card.Move(10, 10, 300, 100)
		if got := bkColorOf(w, in); got != p.AccentSurface {
			t.Errorf("shown again: %x", got)
		}
	})
}

func TestStepsStates(t *testing.T) {
	var s *Steps
	w := testWindow(t, Options{Title: "steps", Width: 300, Height: 200}, func(w *Window) {
		s = w.Steps(10, 10, 250, []string{"one", "two", "three"})
	})
	onUI(t, w, func() {
		for i := range 3 {
			if s.State(i) != StepTodo {
				t.Errorf("step %d starts as %d", i, s.State(i))
			}
		}
		s.Set(1, StepRunning)
		if s.State(1) != StepRunning || s.State(0) != StepTodo || s.State(2) != StepTodo {
			t.Errorf("states %d %d %d", s.State(0), s.State(1), s.State(2))
		}
		if !s.timerOn {
			t.Error("no timer while a step runs")
		}
		s.Set(1, StepDone)
		s.Set(2, StepRunning)
		if !s.timerOn {
			t.Error("timer stopped with a step still running")
		}
		s.Set(2, StepFailed)
		if s.timerOn {
			t.Error("timer still on with no step running")
		}
		if s.State(1) != StepDone || s.State(2) != StepFailed {
			t.Errorf("states %d %d", s.State(1), s.State(2))
		}
		s.Set(7, StepDone) // out of range: ignored
		if s.State(7) != StepTodo {
			t.Error("State of a missing step")
		}
	})
}

func TestStepsTimerAdvances(t *testing.T) {
	var s *Steps
	w := testWindow(t, Options{Title: "spin", Width: 300, Height: 200}, func(w *Window) {
		s = w.Steps(10, 10, 250, []string{"one"})
		s.Set(0, StepRunning)
	})
	var a0 int
	onUI(t, w, func() { a0 = s.rows[0].marker.angle })
	time.Sleep(400 * time.Millisecond)
	var a1 int
	onUI(t, w, func() { a1 = s.rows[0].marker.angle })
	if a0 == a1 {
		t.Errorf("the spinner did not advance (%d)", a0)
	}
}

func TestListLinesUnchanged(t *testing.T) {
	var list *Control
	testWindow(t, Options{Title: "list", Width: 300, Height: 200}, func(w *Window) {
		list = w.ListBox(10, 10, 250, 120)
		list.AddLine("02:44 Geprüft: x")
		list.AddLine("02:44 Geprüft: x")
		list.AddLine("02:45  two spaces")
	})
	want := []string{"02:44 Geprüft: x", "02:44 Geprüft: x", "02:45  two spaces"}
	if got := list.Lines(); !reflect.DeepEqual(got, want) {
		t.Errorf("Lines() = %q", got)
	}
	s, _, _ := procGetWindowLongPtrW.Call(list.hwnd, gwlStyle)
	if s&lbsOwnerDrawVariable == 0 || s&lbsHasStrings == 0 {
		t.Errorf("list style %x is not owner-drawn with strings", s)
	}
	ex, _, _ := procGetWindowLongPtrW.Call(list.hwnd, gwlExStyle)
	if ex&wsExClientEdge != 0 {
		t.Error("list box still has a client edge")
	}
}

func TestListRowHeight(t *testing.T) {
	var list *Control
	w := testWindow(t, Options{Title: "rows", Width: 300, Height: 200}, func(w *Window) {
		list = w.ListBox(10, 10, 250, 120)
		list.AddLine("a")
	})
	h := int(list.send(lbGetItemHeight, 0, 0))
	if h != w.px(28) {
		t.Errorf("row height %d, want %d", h, w.px(28))
	}
}

// TestListWrapsLongRows: a long line wraps into a taller row instead of being
// cut off or scrolled sideways: no horizontal scroll bar, short rows keep
// their height, and a narrower list makes the row taller still.
func TestListWrapsLongRows(t *testing.T) {
	var list *Control
	w := testWindow(t, Options{Title: "wrap", Width: 320, Height: 300}, func(w *Window) {
		list = w.ListBox(10, 10, 250, 200)
		list.AddLine("02:44  short")
		list.AddLine("02:45  " + strings.Repeat("a long line that has to wrap ", 6))
	})
	s, _, _ := procGetWindowLongPtrW.Call(list.hwnd, gwlStyle)
	if s&wsHScroll != 0 {
		t.Error("list box has a horizontal scroll bar")
	}
	var short, long, narrow int
	onUI(t, w, func() {
		short = int(list.send(lbGetItemHeight, 0, 0))
		long = int(list.send(lbGetItemHeight, 1, 0))
		list.Move(10, 10, 150, 200)
		narrow = int(list.send(lbGetItemHeight, 1, 0))
	})
	if short != w.px(28) {
		t.Errorf("short row %d, want %d", short, w.px(28))
	}
	if long < 3*short {
		t.Errorf("long row %d is not several lines high (short %d)", long, short)
	}
	if narrow <= long {
		t.Errorf("row %d after narrowing, was %d", narrow, long)
	}
}

func TestOverlaps(t *testing.T) {
	w := testWindow(t, Options{Title: "overlap", Width: 400, Height: 200}, func(w *Window) {
		w.Button(10, 10, 100, 34, "A", nil)
		w.Button(10, 10, 100, 34, "B", nil)
	})
	var got []string
	onUI(t, w, func() { got = Overlaps(w) })
	if !slices.Equal(got, []string{"A|B"}) {
		t.Errorf("same place: %q", got)
	}

	w2 := testWindow(t, Options{Title: "side", Width: 400, Height: 200}, func(w *Window) {
		w.Button(10, 10, 100, 34, "A", nil)
		w.Button(110, 10, 100, 34, "B", nil)
		c := w.Button(10, 100, 100, 34, "H", nil)
		c.Show(false)
		w.Button(10, 100, 100, 34, "C", nil) // only overlaps the hidden one
	})
	onUI(t, w2, func() { got = Overlaps(w2) })
	if len(got) != 0 {
		t.Errorf("side by side: %q", got)
	}

	w3 := testWindow(t, Options{Title: "edge", Width: 400, Height: 200}, func(w *Window) {
		w.Button(10, 10, 100, 34, "A", nil)
		w.Button(350, 10, 100, 34, "Far", nil)
	})
	onUI(t, w3, func() { got = Overlaps(w3) })
	if len(got) != 1 || got[0] != "Far|"+outsideName {
		t.Errorf("past the edge: %q", got)
	}
}

// TestCaptureBlackWindow: a window painted black (a high-contrast theme) with
// nothing on its lower half is a valid picture; only an unpainted bitmap is
// refused.
func TestCaptureBlackWindow(t *testing.T) {
	hc := HighContrastPalette(func(i int) uint32 {
		if i == 8 || i == 13 || i == 14 || i == 17 {
			return RGB(255, 255, 255)
		}
		return 0
	})
	SetPaletteForTest(&hc)
	t.Cleanup(func() { SetPaletteForTest(nil) })
	w := testWindow(t, Options{Title: "black", Width: 300, Height: 200}, func(w *Window) {
		w.Label(10, 10, 200, 20, "top only")
	})
	onUI(t, w, func() { w.Show() })
	if err := Capture(w, filepath.Join(t.TempDir(), "b.png")); err != nil {
		t.Fatal(err)
	}
	px := make([]byte, 16)
	fillSentinel(px)
	if !unpainted(px) {
		t.Error("an untouched bitmap counts as painted")
	}
	px[0] = 0
	if unpainted(px) {
		t.Error("a black pixel counts as unpainted")
	}
}

func TestCapturePNG(t *testing.T) {
	var cx, cy int
	w := testWindow(t, Options{Title: "capture", Width: 360, Height: 200}, func(w *Window) {
		w.Card(10, 10, 340, 120, CardAccent)
		w.Button(24, 24, 120, 36, "OK", nil)
	})
	onUI(t, w, func() {
		paintNow(w)
		cx, cy = w.windowSizePx()
	})
	path := filepath.Join(t.TempDir(), "w.png")
	if err := Capture(w, path); err != nil {
		t.Fatal(err)
	}
	f, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	img, err := png.Decode(f)
	if err != nil {
		t.Fatal(err)
	}
	if b := img.Bounds(); b.Dx() != cx || b.Dy() != cy {
		t.Errorf("png %v, window %dx%d", b, cx, cy)
	}
	// The card's fill and the button's (surface) fill must both be in the
	// picture: a frame with the card but empty controls must not pass.
	p := w.Palette()
	seen := map[uint32]bool{}
	for y := img.Bounds().Min.Y; y < img.Bounds().Max.Y; y += 2 {
		for x := img.Bounds().Min.X; x < img.Bounds().Max.X; x += 2 {
			r, g, b, _ := img.At(x, y).RGBA()
			seen[uint32(r>>8)|uint32(g>>8)<<8|uint32(b>>8)<<16] = true
		}
	}
	if !seen[p.AccentSurface] {
		t.Error("the card colour is not in the captured picture")
	}
	if !seen[p.Surface] {
		t.Error("the button is not in the captured picture")
	}
}

func TestDPIForTest(t *testing.T) {
	SetDPIForTest(192)
	t.Cleanup(func() { SetDPIForTest(0) })
	w := testWindow(t, Options{Title: "dpi", Width: 200, Height: 100}, nil)
	if got := w.px(10); got != 20 {
		t.Errorf("px(10) = %d at 192 DPI", got)
	}
	SetDPIForTest(0)
	w2 := testWindow(t, Options{Title: "dpi2", Width: 200, Height: 100}, nil)
	if w2.dpi == 192 && dpiForWindow(w2.hwnd) != 192 {
		t.Error("the override was not cleared")
	}
}

func TestPill(t *testing.T) {
	var p *Control
	w := testWindow(t, Options{Title: "pill", Width: 300, Height: 100}, func(w *Window) {
		p = w.Pill(10, 10, 160, 24, "Verbunden")
	})
	onUI(t, w, func() {
		if p.Text() != "Verbunden" {
			t.Errorf("text %q", p.Text())
		}
		p.SetText("Getrennt")
		if p.Text() != "Getrennt" {
			t.Errorf("text %q", p.Text())
		}
		paintNow(w)
	})
}

// TestRowStampWidthEqual: rows with different stamps start their text at the
// same x (the font is proportional).
func TestRowStampWidthEqual(t *testing.T) {
	var list *Control
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		list = w.ListBox(10, 10, 280, 100)
	})
	onUI(t, w, func() {
		_, _, a, _ := list.rowLayout("14:03  Geprüft")
		_, _, b, _ := list.rowLayout("11:11  Geändert")
		_, _, c, _ := list.rowLayout("01:11:11  Geändert")
		_, _, d, _ := list.rowLayout("22:22:22  Geändert")
		if a != b || c != d {
			t.Errorf("stamp widths differ: %d %d, %d %d", a, b, c, d)
		}
	})
}
