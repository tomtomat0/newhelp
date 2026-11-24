package screen

import (
	"errors"
	"fmt"
	"image"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/proto"
)

var (
	user32 = windows.NewLazySystemDLL("user32.dll")
	gdi32  = windows.NewLazySystemDLL("gdi32.dll")

	procGetSystemMetrics   = user32.NewProc("GetSystemMetrics")
	procGetDC              = user32.NewProc("GetDC")
	procReleaseDC          = user32.NewProc("ReleaseDC")
	procCreateCompatibleDC = gdi32.NewProc("CreateCompatibleDC")
	procDeleteDC           = gdi32.NewProc("DeleteDC")
	procCreateDIBSection   = gdi32.NewProc("CreateDIBSection")
	procSelectObject       = gdi32.NewProc("SelectObject")
	procDeleteObject       = gdi32.NewProc("DeleteObject")
	procBitBlt             = gdi32.NewProc("BitBlt")
	procGdiFlush           = gdi32.NewProc("GdiFlush")
)

const (
	smXVirtualScreen  = 76
	smYVirtualScreen  = 77
	smCXVirtualScreen = 78
	smCYVirtualScreen = 79

	srcCopy    = 0x00CC0020
	captureBlt = 0x40000000 // include layered (see-through) windows

	biRGB        = 0
	dibRGBColors = 0
)

// errNoDesktop is wrapped by Capture's errors when there is no desktop it
// may read: no interactive session, or a locked or secure desktop.
var errNoDesktop = errors.New("the desktop could not be read")

// bitmapInfo is a BITMAPINFO with a BITMAPINFOHEADER and one (unused) colour.
type bitmapInfo struct {
	Size          uint32
	Width         int32
	Height        int32
	Planes        uint16
	BitCount      uint16
	Compression   uint32
	SizeImage     uint32
	XPelsPerMeter int32
	YPelsPerMeter int32
	ClrUsed       uint32
	ClrImportant  uint32
	Colors        [1]uint32
}

// Capture takes a picture of the whole virtual desktop (every monitor) of
// the session the program runs in, at the resolution Windows reports to it.
// It fails, rather than returning a black picture, when the desktop can't be
// read (for example while it is locked or a UAC prompt shows), and releases
// every GDI object it made on all paths.
func Capture() (*image.RGBA, error) {
	x, y := metric(smXVirtualScreen), metric(smYVirtualScreen)
	w, h := metric(smCXVirtualScreen), metric(smCYVirtualScreen)
	if w <= 0 || h <= 0 {
		return nil, fmt.Errorf("%w: the screen size is unknown", errNoDesktop)
	}

	screen, _, e := procGetDC.Call(0)
	if screen == 0 {
		return nil, fmt.Errorf("%w (GetDC%s)", errNoDesktop, detail(e))
	}
	defer procReleaseDC.Call(0, screen)

	mem, _, e := procCreateCompatibleDC.Call(screen)
	if mem == 0 {
		return nil, fmt.Errorf("no memory for the picture (CreateCompatibleDC%s)", detail(e))
	}
	defer procDeleteDC.Call(mem)

	bi := bitmapInfo{
		Width:       int32(w),
		Height:      -int32(h), // negative: rows run top to bottom
		Planes:      1,
		BitCount:    32,
		Compression: biRGB,
	}
	bi.Size = uint32(unsafe.Offsetof(bi.Colors))
	var bits unsafe.Pointer
	bmp, _, e := procCreateDIBSection.Call(mem, uintptr(unsafe.Pointer(&bi)), dibRGBColors,
		uintptr(unsafe.Pointer(&bits)), 0, 0)
	if bmp == 0 {
		return nil, fmt.Errorf("no memory for a %dx%d picture (CreateDIBSection%s)", w, h, detail(e))
	}
	defer procDeleteObject.Call(bmp)
	if bits == nil {
		return nil, fmt.Errorf("no memory for a %dx%d picture (CreateDIBSection gave no pixels)", w, h)
	}

	old, _, e := procSelectObject.Call(mem, bmp)
	if old == 0 {
		return nil, fmt.Errorf("the picture could not be prepared (SelectObject%s)", detail(e))
	}
	// Deferred after DeleteObject, so it runs first: a bitmap must be
	// deselected before it is deleted.
	defer procSelectObject.Call(mem, old)

	ok, _, e := procBitBlt.Call(mem, 0, 0, uintptr(w), uintptr(h), screen,
		uintptr(int32(x)), uintptr(int32(y)), srcCopy|captureBlt)
	if ok == 0 {
		return nil, fmt.Errorf("%w; it may be locked or showing a secure prompt (BitBlt%s)", errNoDesktop, detail(e))
	}
	procGdiFlush.Call()

	return bgraToRGBA(unsafe.Slice((*byte)(bits), w*h*4), w, h), nil
}

// bgraToRGBA copies a top-down w x h bitmap whose pixels are blue, green,
// red, unused (as Windows stores them) into a new picture of red, green,
// blue, opaque pixels.
func bgraToRGBA(src []byte, w, h int) *image.RGBA {
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	dst := img.Pix
	for i := 0; i+3 < len(src) && i+3 < len(dst); i += 4 {
		dst[i], dst[i+1], dst[i+2], dst[i+3] = src[i+2], src[i+1], src[i], 255
	}
	return img
}

// Shot captures the screen, scales it to at most MaxSide pixels a side and
// encodes it as a JPEG of at most maxBytes bytes.
//
// maxBytes limits the JPEG itself. In a message the bytes are sent as base64,
// which is 4/3 as long, so a caller fitting a reply into n bytes should pass
// well under 3n/4; cmd/helper is to pass about half the helper's reply limit.
func Shot(maxBytes int) (proto.Image, error) {
	img, err := Capture()
	if err != nil {
		return proto.Image{}, err
	}
	small := Scale(img, MaxSide)
	data, err := EncodeJPEG(small, maxBytes)
	if err != nil {
		return proto.Image{}, err
	}
	return proto.Image{MIME: "image/jpeg", Data: data, Width: small.Rect.Dx(), Height: small.Rect.Dy()}, nil
}

// metric returns GetSystemMetrics(index), which is signed: the virtual
// desktop's left or top edge is negative when a monitor sits left of or
// above the main one.
func metric(index uintptr) int {
	r, _, _ := procGetSystemMetrics.Call(index)
	return int(int32(r))
}

// detail is ": <Windows error>" for a failed call, or "" if Windows gave no
// reason.
func detail(e error) string {
	if errno, ok := e.(syscall.Errno); ok && errno != 0 {
		return ": " + errno.Error()
	}
	return ""
}
