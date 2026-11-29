package winui

import (
	"math"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

// Anti-aliased shapes through the GDI+ flat API (gdiplus.dll). GDI+ is
// started once per process and never shut down. If it cannot start, the
// shapes fall back to plain GDI (jagged corners, but drawn).

var (
	gdiplus = windows.NewLazySystemDLL("gdiplus.dll")

	procGdiplusStartup         = gdiplus.NewProc("GdiplusStartup")
	procGdipCreateFromHDC      = gdiplus.NewProc("GdipCreateFromHDC")
	procGdipDeleteGraphics     = gdiplus.NewProc("GdipDeleteGraphics")
	procGdipSetSmoothingMode   = gdiplus.NewProc("GdipSetSmoothingMode")
	procGdipSetPixelOffsetMode = gdiplus.NewProc("GdipSetPixelOffsetMode")
	procGdipCreateSolidFill    = gdiplus.NewProc("GdipCreateSolidFill")
	procGdipDeleteBrush        = gdiplus.NewProc("GdipDeleteBrush")
	procGdipCreatePen1         = gdiplus.NewProc("GdipCreatePen1")
	procGdipDeletePen          = gdiplus.NewProc("GdipDeletePen")
	procGdipSetPenLineJoin     = gdiplus.NewProc("GdipSetPenLineJoin")
	procGdipSetPenStartCap     = gdiplus.NewProc("GdipSetPenStartCap")
	procGdipSetPenEndCap       = gdiplus.NewProc("GdipSetPenEndCap")
	procGdipCreatePath         = gdiplus.NewProc("GdipCreatePath")
	procGdipDeletePath         = gdiplus.NewProc("GdipDeletePath")
	procGdipAddPathArc         = gdiplus.NewProc("GdipAddPathArc")
	procGdipAddPathRectangle   = gdiplus.NewProc("GdipAddPathRectangle")
	procGdipAddPathEllipse     = gdiplus.NewProc("GdipAddPathEllipse")
	procGdipClosePathFigure    = gdiplus.NewProc("GdipClosePathFigure")
	procGdipFillPath           = gdiplus.NewProc("GdipFillPath")
	procGdipDrawArc            = gdiplus.NewProc("GdipDrawArc")
	procGdipDrawLines          = gdiplus.NewProc("GdipDrawLines")

	procCreateCompatibleDC     = gdi32.NewProc("CreateCompatibleDC")
	procCreateCompatibleBitmap = gdi32.NewProc("CreateCompatibleBitmap")
	procDeleteDC               = gdi32.NewProc("DeleteDC")
	procBitBlt                 = gdi32.NewProc("BitBlt")
	procSetBkMode              = gdi32.NewProc("SetBkMode")
	procCreatePen              = gdi32.NewProc("CreatePen")
	procGetStockObject         = gdi32.NewProc("GetStockObject")
	procRoundRect              = gdi32.NewProc("RoundRect")
	procEllipse                = gdi32.NewProc("Ellipse")
	procPolyline               = gdi32.NewProc("Polyline")
)

const (
	smoothingModeAntiAlias = 4
	pixelOffsetModeHalf    = 4
	unitPixel              = 2
	fillModeAlternate      = 0
	lineJoinRound          = 2
	lineCapRound           = 2

	srcCopy       = 0x00CC0020
	bkTransparent = 1
	psSolid       = 0
	psNull        = 5
	psInsideFrame = 6
	nullBrush     = 5
)

// gdiplusStartupInput is GdiplusStartupInput.
type gdiplusStartupInput struct {
	Version                  uint32
	DebugEventCallback       uintptr
	SuppressBackgroundThread int32
	SuppressExternalCodecs   int32
}

var (
	gdiplusOnce sync.Once
	gdiplusOK   bool
)

// gdiplusReady starts GDI+ once and reports whether it runs.
func gdiplusReady() bool {
	gdiplusOnce.Do(func() {
		if procGdiplusStartup.Find() != nil {
			return
		}
		in := gdiplusStartupInput{Version: 1}
		var token uintptr
		r, _, _ := procGdiplusStartup.Call(uintptr(unsafe.Pointer(&token)), uintptr(unsafe.Pointer(&in)), 0)
		gdiplusOK = r == 0
	})
	return gdiplusOK
}

// argb turns a COLORREF (0x00BBGGRR) into an opaque GDI+ ARGB (0xFFRRGGBB).
func argb(c uint32) uintptr {
	r, g, b := c&0xFF, c>>8&0xFF, c>>16&0xFF
	return uintptr(0xFF000000 | r<<16 | g<<8 | b)
}

// f32 passes a float32 to a GDI+ function (REAL). On amd64 Windows the
// runtime copies the first four arguments into XMM0-3 too, and later ones
// are read from the low 32 bits of their stack slots.
func f32(v float32) uintptr { return uintptr(math.Float32bits(v)) }

// graphics is a GDI+ Graphics on an HDC, anti-aliased, with pixel centres
// at +0.5 so integer rectangles cover whole pixels.
type graphics uintptr

func newGraphics(hdc uintptr) graphics {
	if !gdiplusReady() {
		return 0
	}
	var g uintptr
	if r, _, _ := procGdipCreateFromHDC.Call(hdc, uintptr(unsafe.Pointer(&g))); r != 0 {
		return 0
	}
	procGdipSetSmoothingMode.Call(g, smoothingModeAntiAlias)
	procGdipSetPixelOffsetMode.Call(g, pixelOffsetModeHalf)
	return graphics(g)
}

func (g graphics) close() {
	if g != 0 {
		procGdipDeleteGraphics.Call(uintptr(g))
	}
}

// addRoundRect adds a closed rounded rectangle x, y, w, h with corner
// radius r to path.
func addRoundRect(path uintptr, x, y, w, h, r float32) {
	r = min(r, w/2, h/2)
	if r <= 0 {
		procGdipAddPathRectangle.Call(path, f32(x), f32(y), f32(w), f32(h))
		return
	}
	d := 2 * r
	procGdipAddPathArc.Call(path, f32(x), f32(y), f32(d), f32(d), f32(180), f32(90))
	procGdipAddPathArc.Call(path, f32(x+w-d), f32(y), f32(d), f32(d), f32(270), f32(90))
	procGdipAddPathArc.Call(path, f32(x+w-d), f32(y+h-d), f32(d), f32(d), f32(0), f32(90))
	procGdipAddPathArc.Call(path, f32(x), f32(y+h-d), f32(d), f32(d), f32(90), f32(90))
	procGdipClosePathFigure.Call(path)
}

// fillPath fills what build adds to a new path in color.
func (g graphics) fillPath(color uint32, build func(path uintptr)) {
	var path, brush uintptr
	if r, _, _ := procGdipCreatePath.Call(fillModeAlternate, uintptr(unsafe.Pointer(&path))); r != 0 {
		return
	}
	defer procGdipDeletePath.Call(path)
	if r, _, _ := procGdipCreateSolidFill.Call(argb(color), uintptr(unsafe.Pointer(&brush))); r != 0 {
		return
	}
	defer procGdipDeleteBrush.Call(brush)
	build(path)
	procGdipFillPath.Call(uintptr(g), brush, path)
}

// pen returns a round-capped GDI+ pen; the caller deletes it.
func pen(color uint32, width float32) uintptr {
	var p uintptr
	if r, _, _ := procGdipCreatePen1.Call(argb(color), f32(width), unitPixel, uintptr(unsafe.Pointer(&p))); r != 0 {
		return 0
	}
	procGdipSetPenLineJoin.Call(p, lineJoinRound)
	procGdipSetPenStartCap.Call(p, lineCapRound)
	procGdipSetPenEndCap.Call(p, lineCapRound)
	return p
}

func rf(r rect) (x, y, w, h float32) {
	return float32(r.Left), float32(r.Top), float32(r.Right - r.Left), float32(r.Bottom - r.Top)
}

// fillRoundRect fills r (pixels) with corner radius radius (pixels).
func fillRoundRect(hdc uintptr, r rect, radius int, fill uint32) {
	g := newGraphics(hdc)
	if g == 0 {
		gdiRoundRect(hdc, r, radius, fill, true, 0, 0)
		return
	}
	defer g.close()
	x, y, w, h := rf(r)
	g.fillPath(fill, func(p uintptr) { addRoundRect(p, x, y, w, h, float32(radius)) })
}

// strokeRoundRect draws a border width pixels wide just inside r, with
// outer corner radius radius. It fills the ring between the outer shape
// and the shape inset by width, so the border stays crisp and the inside
// is left as it is.
func strokeRoundRect(hdc uintptr, r rect, radius, width int, color uint32) {
	if width <= 0 {
		return
	}
	g := newGraphics(hdc)
	if g == 0 {
		gdiRoundRect(hdc, r, radius, 0, false, width, color)
		return
	}
	defer g.close()
	x, y, w, h := rf(r)
	bw := float32(width)
	g.fillPath(color, func(p uintptr) {
		addRoundRect(p, x, y, w, h, float32(radius))
		if w > 2*bw && h > 2*bw {
			addRoundRect(p, x+bw, y+bw, w-2*bw, h-2*bw, max(float32(radius)-bw, 0))
		}
	})
}

// fillEllipse fills the ellipse in r.
func fillEllipse(hdc uintptr, r rect, fill uint32) {
	g := newGraphics(hdc)
	if g == 0 {
		gdiRoundRect(hdc, r, int(r.Right-r.Left), fill, true, 0, 0)
		return
	}
	defer g.close()
	x, y, w, h := rf(r)
	g.fillPath(fill, func(p uintptr) { procGdipAddPathEllipse.Call(p, f32(x), f32(y), f32(w), f32(h)) })
}

// strokeArc draws part of a ring inside r, width pixels thick: sweep
// degrees clockwise from start (0 is 3 o'clock). A sweep of 360 is a full
// ring.
func strokeArc(hdc uintptr, r rect, start, sweep float32, width int, color uint32) {
	g := newGraphics(hdc)
	if g == 0 {
		return
	}
	defer g.close()
	p := pen(color, float32(width))
	if p == 0 {
		return
	}
	defer procGdipDeletePen.Call(p)
	x, y, w, h := rf(r)
	half := float32(width) / 2
	procGdipDrawArc.Call(uintptr(g), p, f32(x+half), f32(y+half), f32(w-2*half), f32(h-2*half), f32(start), f32(sweep))
}

// pointF is GpPointF.
type pointF struct{ X, Y float32 }

// strokeLines draws a polyline through pts (pixels) with a round pen
// width pixels wide: ticks and crosses.
func strokeLines(hdc uintptr, pts []pointF, width float32, color uint32) {
	if len(pts) < 2 {
		return
	}
	g := newGraphics(hdc)
	if g == 0 {
		gdiPolyline(hdc, pts, width, color)
		return
	}
	defer g.close()
	p := pen(color, width)
	if p == 0 {
		return
	}
	defer procGdipDeletePen.Call(p)
	procGdipDrawLines.Call(uintptr(g), p, uintptr(unsafe.Pointer(&pts[0])), uintptr(len(pts)))
}

// gdiRoundRect is the GDI fallback: fill (if filled) or a border width
// wide in color.
func gdiRoundRect(hdc uintptr, r rect, radius int, fill uint32, filled bool, width int, color uint32) {
	var brush, pn uintptr
	if filled {
		brush, _, _ = procCreateSolidBrush.Call(uintptr(fill))
		pn, _, _ = procCreatePen.Call(psNull, 0, 0)
	} else {
		brush, _, _ = procGetStockObject.Call(nullBrush)
		pn, _, _ = procCreatePen.Call(psInsideFrame, uintptr(width), uintptr(color))
	}
	oldB, _, _ := procSelectObject.Call(hdc, brush)
	oldP, _, _ := procSelectObject.Call(hdc, pn)
	right, bottom := r.Right, r.Bottom
	if filled {
		right, bottom = right+1, bottom+1 // a null pen leaves the last row and column
	}
	procRoundRect.Call(hdc, uintptr(r.Left), uintptr(r.Top), uintptr(right), uintptr(bottom), uintptr(2*radius), uintptr(2*radius))
	procSelectObject.Call(hdc, oldB)
	procSelectObject.Call(hdc, oldP)
	if filled {
		procDeleteObject.Call(brush)
	}
	procDeleteObject.Call(pn)
}

func gdiPolyline(hdc uintptr, pts []pointF, width float32, color uint32) {
	pn, _, _ := procCreatePen.Call(psSolid, uintptr(max(int(width+0.5), 1)), uintptr(color))
	old, _, _ := procSelectObject.Call(hdc, pn)
	ip := make([]struct{ X, Y int32 }, len(pts))
	for i, p := range pts {
		ip[i].X, ip[i].Y = int32(p.X+0.5), int32(p.Y+0.5)
	}
	procPolyline.Call(hdc, uintptr(unsafe.Pointer(&ip[0])), uintptr(len(ip)))
	procSelectObject.Call(hdc, old)
	procDeleteObject.Call(pn)
}

// buffer is an off-screen bitmap the size of a control, painted and then
// copied to the screen in one go so nothing flickers.
type buffer struct {
	dst, dc, bmp, old uintptr
	w, h              int32
}

func newBuffer(dst uintptr, r rect) *buffer {
	b := &buffer{dst: dst, w: r.Right - r.Left, h: r.Bottom - r.Top}
	b.dc, _, _ = procCreateCompatibleDC.Call(dst)
	if b.dc == 0 || b.w <= 0 || b.h <= 0 {
		if b.dc != 0 {
			procDeleteDC.Call(b.dc)
		}
		return nil
	}
	b.bmp, _, _ = procCreateCompatibleBitmap.Call(dst, uintptr(b.w), uintptr(b.h))
	if b.bmp == 0 {
		procDeleteDC.Call(b.dc)
		return nil
	}
	b.old, _, _ = procSelectObject.Call(b.dc, b.bmp)
	return b
}

// flush copies the bitmap to x, y on the target and frees it.
func (b *buffer) flush(x, y int32) {
	procBitBlt.Call(b.dst, uintptr(x), uintptr(y), uintptr(b.w), uintptr(b.h), b.dc, 0, 0, srcCopy)
	procSelectObject.Call(b.dc, b.old)
	procDeleteObject.Call(b.bmp)
	procDeleteDC.Call(b.dc)
}

// fillRect fills r with a solid colour (no anti-aliasing needed).
func fillSolid(hdc uintptr, r rect, color uint32) {
	br, _, _ := procCreateSolidBrush.Call(uintptr(color))
	procFillRect.Call(hdc, uintptr(unsafe.Pointer(&r)), br)
	procDeleteObject.Call(br)
}
