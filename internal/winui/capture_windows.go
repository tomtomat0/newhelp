package winui

import (
	"bytes"
	"errors"
	"image"
	"image/png"
	"os"
	"sync/atomic"
	"time"
	"unsafe"
)

// Test and screenshot hooks.

var (
	procPrintWindow      = user32.NewProc("PrintWindow")
	procCreateDIBSection = gdi32.NewProc("CreateDIBSection")
)

const (
	pwRenderFullContent = 0x00000002
	captureTries        = 8
)

// testDPI, if not 0, is the DPI new windows use instead of their monitor's.
var testDPI atomic.Uint32

// SetDPIForTest makes windows created from now on use dpi (for example 192
// for 200 % scaling) instead of the monitor's DPI; 0 clears it.
func SetDPIForTest(dpi uint32) { testDPI.Store(dpi) }

// windowDPI is the DPI a new window starts with.
func windowDPI(hwnd uintptr) uint32 {
	if d := testDPI.Load(); d != 0 {
		return d
	}
	return dpiForWindow(hwnd)
}

// windowSizePx returns the size of the whole window (frame included) in pixels.
func (w *Window) windowSizePx() (int, int) {
	var r rect
	procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	return int(r.Right - r.Left), int(r.Bottom - r.Top)
}

// bitmapInfoHeader is BITMAPINFOHEADER.
type bitmapInfoHeader struct {
	Size          uint32
	Width, Height int32
	Planes, Bits  uint16
	Compression   uint32
	SizeImage     uint32
	XPels, YPels  int32
	ClrUsed       uint32
	ClrImportant  uint32
}

// Capture writes a PNG of the whole window (frame included) to path, drawn
// with PrintWindow(PW_RENDERFULLCONTENT). The window must be shown (it may be
// off-screen).
func Capture(w *Window, path string) error {
	cx, cy := w.windowSizePx()
	if cx <= 0 || cy <= 0 {
		return errors.New("window has no size")
	}
	screen, _, _ := procGetDC.Call(0)
	if screen == 0 {
		return errors.New("GetDC failed")
	}
	defer procReleaseDC.Call(0, screen)
	dc, _, _ := procCreateCompatibleDC.Call(screen)
	if dc == 0 {
		return errors.New("CreateCompatibleDC failed")
	}
	defer procDeleteDC.Call(dc)
	bi := bitmapInfoHeader{Width: int32(cx), Height: -int32(cy), Planes: 1, Bits: 32}
	bi.Size = uint32(unsafe.Sizeof(bi))
	var bits unsafe.Pointer
	bmp, _, _ := procCreateDIBSection.Call(dc, uintptr(unsafe.Pointer(&bi)), 0, uintptr(unsafe.Pointer(&bits)), 0, 0)
	if bmp == 0 || bits == nil {
		return errors.New("CreateDIBSection failed")
	}
	defer procDeleteObject.Call(bmp)
	old, _, _ := procSelectObject.Call(dc, bmp)
	defer procSelectObject.Call(dc, old)
	src := unsafe.Slice((*byte)(bits), cx*cy*4) // BGRA, top-down
	// A window shown a moment ago may not have its composed surface yet, or
	// only part of it (cards but no controls). Force a synchronous repaint and
	// capture until two captures in a row are the same and not blank.
	var prev []byte
	ok := false
	for try := 0; try < captureTries && !ok; try++ {
		procRedrawWindow.Call(w.hwnd, 0, 0, rdwInvalidate|rdwUpdateNow|rdwAllChildren|rdwErase)
		fillSentinel(src)
		if r, _, _ := procPrintWindow.Call(w.hwnd, dc, pwRenderFullContent); r != 0 && !unpainted(src[len(src)/2:]) {
			if prev != nil && bytes.Equal(prev, src) {
				ok = true
				break
			}
			prev = append(prev[:0], src...)
		}
		time.Sleep(40 * time.Millisecond)
	}
	if !ok {
		return errors.New("PrintWindow gave no complete, stable picture")
	}
	img := image.NewNRGBA(image.Rect(0, 0, cx, cy))
	for i := 0; i < cx*cy; i++ {
		img.Pix[i*4+0] = src[i*4+2]
		img.Pix[i*4+1] = src[i*4+1]
		img.Pix[i*4+2] = src[i*4+0]
		img.Pix[i*4+3] = 0xFF
	}
	f, err := os.Create(path)
	if err != nil {
		return err
	}
	if err := png.Encode(f, img); err != nil {
		f.Close()
		return err
	}
	return f.Close()
}

// sentinel is a pixel (BGRA) that no palette uses; Capture fills its bitmap
// with it so it can tell a window that was not painted from one painted black
// (high contrast).
var sentinel = [4]byte{0x5A, 0xA5, 0x5A, 0x00}

// fillSentinel fills a BGRA bitmap with the sentinel pixel.
func fillSentinel(bgra []byte) {
	for i := 0; i+3 < len(bgra); i += 4 {
		copy(bgra[i:i+4], sentinel[:])
	}
}

// unpainted reports whether every pixel of a BGRA bitmap is still the
// sentinel, that is, nothing was drawn into it. Capture looks at the lower
// half of the window, below the caption.
func unpainted(bgra []byte) bool {
	for i := 0; i+3 < len(bgra); i += 4 {
		if bgra[i] != sentinel[0] || bgra[i+1] != sentinel[1] || bgra[i+2] != sentinel[2] {
			return false
		}
	}
	return true
}

// outsideName is the second half of an Overlaps entry for a control that
// sticks out of the client area.
const outsideName = "window"

// Overlaps returns the visible controls' problems: for each pair whose
// rectangles intersect, "A|B" with their texts, and for each that is not
// entirely inside the client area, "A|window". Cards are not controls and
// never count. Call it on the UI thread.
func Overlaps(w *Window) []string {
	cw, ch := w.ClientSize()
	var vis []*Control
	for _, c := range w.controls {
		if c.Visible() {
			vis = append(vis, c)
		}
	}
	var out []string
	for i, a := range vis {
		if a.x < 0 || a.y < 0 || a.x+a.cx > cw || a.y+a.cy > ch {
			out = append(out, a.Text()+"|"+outsideName)
		}
		for _, b := range vis[i+1:] {
			if a.x < b.x+b.cx && b.x < a.x+a.cx && a.y < b.y+b.cy && b.y < a.y+a.cy {
				out = append(out, a.Text()+"|"+b.Text())
			}
		}
	}
	return out
}
