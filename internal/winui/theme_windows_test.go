package winui

import (
	"testing"
	"unsafe"

	"golang.org/x/sys/windows"
)

var procGetObjectW = gdi32.NewProc("GetObjectW")

func TestSettingChangeRepaints(t *testing.T) {
	w := testWindow(t, Options{Title: "theme", Width: 200, Height: 100}, nil)
	light := LightPalette()
	SetPaletteForTest(&light)
	t.Cleanup(func() { SetPaletteForTest(nil) })
	var got Palette
	onUI(t, w, func() { got = w.Palette() })
	if got.Dark {
		t.Fatalf("expected light first, got %+v", got)
	}
	dark := DarkPalette()
	SetPaletteForTest(&dark)
	onUI(t, w, func() { got = w.Palette() })
	if !got.Dark {
		t.Fatalf("SetPaletteForTest did not reach the window")
	}
	// A real settings change: the window reloads on its own.
	testPaletteMu.Lock()
	testPalette = &light
	testPaletteMu.Unlock()
	arg := windows.StringToUTF16("ImmersiveColorSet")
	procSendMessageW.Call(w.hwnd, wmSettingChange, 0, uintptr(unsafe.Pointer(&arg[0])))
	onUI(t, w, func() { got = w.Palette() })
	if got.Dark {
		t.Fatalf("WM_SETTINGCHANGE did not reload the palette")
	}
	testPaletteMu.Lock()
	testPalette = &dark
	testPaletteMu.Unlock()
	procSendMessageW.Call(w.hwnd, wmSettingChange, 0, uintptr(unsafe.Pointer(&arg[0])))
	onUI(t, w, func() { got = w.Palette() })
	if !got.Dark {
		t.Fatalf("WM_SETTINGCHANGE did not reload the dark palette")
	}
}

func TestStyleFonts(t *testing.T) {
	var lf logFont
	var mono logFont
	w := testWindow(t, Options{Title: "fonts", Width: 300, Height: 200}, func(w *Window) {
		c := w.Label(0, 0, 100, 30, "x")
		c.SetStyle(StyleTitle)
		procGetObjectW.Call(c.currentFont(), unsafe.Sizeof(lf), uintptr(unsafe.Pointer(&lf)))
		m := w.Label(0, 40, 100, 30, "y")
		m.SetStyle(StyleMono)
		procGetObjectW.Call(m.currentFont(), unsafe.Sizeof(mono), uintptr(unsafe.Pointer(&mono)))
		m.SetMuted(true)
		if !m.muted {
			t.Error("SetMuted did not stick")
		}
	})
	_ = w
	want := -int32(scale(22, w.dpi))
	if lf.Height != want || lf.Weight != 600 {
		t.Errorf("title font: height %d weight %d, want %d / 600", lf.Height, lf.Weight, want)
	}
	if face := windows.UTF16ToString(mono.FaceName[:]); face != "Consolas" {
		t.Errorf("mono face %q", face)
	}
	if mono.Weight != 400 {
		t.Errorf("mono weight %d", mono.Weight)
	}
}
