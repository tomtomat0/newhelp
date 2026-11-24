package screen

import (
	"bytes"
	"errors"
	"image"
	"image/color"
	"image/jpeg"
	"testing"
)

// skipWithoutDesktop skips the test when there is no desktop to read: no
// interactive session (a service, CI), or a locked or secure desktop.
func skipWithoutDesktop(t *testing.T, err error) {
	t.Helper()
	if errors.Is(err, errNoDesktop) {
		t.Skipf("no readable desktop: %v", err)
	}
}

func TestCaptureWindows(t *testing.T) {
	img, err := Capture()
	skipWithoutDesktop(t, err)
	if err != nil {
		t.Fatal(err)
	}
	b := img.Bounds()
	if b.Min.X != 0 || b.Min.Y != 0 || b.Dx() <= 0 || b.Dy() <= 0 {
		t.Fatalf("bounds = %v", b)
	}
	for i := 3; i < len(img.Pix); i += 4 {
		if img.Pix[i] != 255 {
			t.Fatalf("pixel %d is not opaque", i/4)
		}
	}
}

func TestShotWindows(t *testing.T) {
	const limit = 2 << 20
	im, err := Shot(limit)
	skipWithoutDesktop(t, err)
	if err != nil {
		t.Fatal(err)
	}
	if im.MIME != "image/jpeg" || len(im.Data) == 0 || len(im.Data) > limit {
		t.Fatalf("MIME %q, %d bytes", im.MIME, len(im.Data))
	}
	if im.Width <= 0 || im.Height <= 0 || max(im.Width, im.Height) > MaxSide {
		t.Fatalf("size %dx%d", im.Width, im.Height)
	}
	got, err := jpeg.Decode(bytes.NewReader(im.Data))
	if err != nil {
		t.Fatal(err)
	}
	if got.Bounds().Dx() != im.Width || got.Bounds().Dy() != im.Height {
		t.Fatalf("decoded %v, says %dx%d", got.Bounds(), im.Width, im.Height)
	}
}

// TestBGRAToRGBA: Windows bitmaps are blue, green, red, unused; the picture
// must come out red, green, blue and opaque, row by row.
func TestBGRAToRGBA(t *testing.T) {
	src := []byte{
		10, 20, 30, 0, 40, 50, 60, 7, // row 0: two pixels
		70, 80, 90, 0, 1, 2, 3, 255, // row 1
	}
	img := bgraToRGBA(src, 2, 2)
	if img.Bounds() != image.Rect(0, 0, 2, 2) {
		t.Fatalf("bounds = %v", img.Bounds())
	}
	want := map[image.Point]color.RGBA{
		{0, 0}: {30, 20, 10, 255},
		{1, 0}: {60, 50, 40, 255},
		{0, 1}: {90, 80, 70, 255},
		{1, 1}: {3, 2, 1, 255},
	}
	for p, w := range want {
		if c := img.RGBAAt(p.X, p.Y); c != w {
			t.Errorf("pixel %v = %v, want %v", p, c, w)
		}
	}
}
