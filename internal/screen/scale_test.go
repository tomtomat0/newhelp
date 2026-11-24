package screen

import (
	"bytes"
	"image"
	"image/color"
	"image/jpeg"
	"math/rand"
	"testing"
)

// fill paints r of img in c.
func fill(img *image.RGBA, r image.Rectangle, c color.RGBA) {
	for y := r.Min.Y; y < r.Max.Y; y++ {
		for x := r.Min.X; x < r.Max.X; x++ {
			img.SetRGBA(x, y, c)
		}
	}
}

func TestScaleFitsMaxSide(t *testing.T) {
	cases := []struct {
		w, h, max, wantW, wantH int
	}{
		{7680, 2160, MaxSide, 1568, 441},
		{2160, 7680, MaxSide, 441, 1568},
		{100, 50, MaxSide, 100, 50},
		{3000, 1, 100, 100, 1}, // never rounds a side down to nothing
	}
	for _, tc := range cases {
		got := Scale(image.NewRGBA(image.Rect(0, 0, tc.w, tc.h)), tc.max).Bounds()
		if got != image.Rect(0, 0, tc.wantW, tc.wantH) {
			t.Errorf("Scale(%dx%d, %d) = %v, want %dx%d", tc.w, tc.h, tc.max, got, tc.wantW, tc.wantH)
		}
	}
}

func TestScaleUnchangedWhenItFits(t *testing.T) {
	src := image.NewRGBA(image.Rect(0, 0, 100, 50))
	fill(src, src.Bounds(), color.RGBA{1, 2, 3, 255})
	src.SetRGBA(99, 49, color.RGBA{9, 8, 7, 255})
	got := Scale(src, MaxSide)
	if got.Bounds() != src.Bounds() || !bytes.Equal(got.Pix, src.Pix) {
		t.Fatal("an image that fits was changed")
	}
}

// TestScaleUniformStaysUniform: scaling by ratios that are not whole
// numbers on both axes must not shift a uniform colour at any pixel.
func TestScaleUniformStaysUniform(t *testing.T) {
	c := color.RGBA{37, 141, 230, 255}
	src := image.NewRGBA(image.Rect(0, 0, 7680, 2160))
	fill(src, src.Bounds(), c)
	got := Scale(src, MaxSide)
	if got.Bounds() != image.Rect(0, 0, 1568, 441) {
		t.Fatalf("bounds = %v", got.Bounds())
	}
	for y := 0; y < 441; y++ {
		for x := 0; x < 1568; x++ {
			if p := got.RGBAAt(x, y); p != c {
				t.Fatalf("pixel %d,%d = %v, want %v", x, y, p, c)
			}
		}
	}
}

// TestScaleAveragesAtSeam: a 200x100 image, left half a and right half b,
// scaled to 3x2. The middle column covers a third of the source, half of it
// on each side of the seam, so it is the exact average; the outer columns
// are pure.
func TestScaleAveragesAtSeam(t *testing.T) {
	a, b := color.RGBA{200, 0, 100, 255}, color.RGBA{100, 200, 0, 255}
	src := image.NewRGBA(image.Rect(0, 0, 200, 100))
	fill(src, image.Rect(0, 0, 100, 100), a)
	fill(src, image.Rect(100, 0, 200, 100), b)
	got := Scale(src, 3)
	if got.Bounds() != image.Rect(0, 0, 3, 2) {
		t.Fatalf("bounds = %v", got.Bounds())
	}
	want := []color.RGBA{a, {150, 100, 50, 255}, b}
	for y := 0; y < 2; y++ {
		for x, w := range want {
			if c := got.RGBAAt(x, y); c != w {
				t.Errorf("pixel %d,%d = %v, want %v", x, y, c, w)
			}
		}
	}
}

// TestScaleNonRGBAAndOffset: any image.Image works, and its bounds need not
// start at 0,0; the result always does.
func TestScaleNonRGBAAndOffset(t *testing.T) {
	src := image.NewNRGBA(image.Rect(10, 20, 410, 220))
	for y := 20; y < 220; y++ {
		for x := 10; x < 410; x++ {
			src.SetNRGBA(x, y, color.NRGBA{60, 120, 180, 255})
		}
	}
	got := Scale(src, 200)
	if got.Bounds() != image.Rect(0, 0, 200, 100) {
		t.Fatalf("bounds = %v", got.Bounds())
	}
	if c := got.RGBAAt(150, 50); c != (color.RGBA{60, 120, 180, 255}) {
		t.Fatalf("pixel = %v", c)
	}
	small := image.NewRGBA(image.Rect(5, 5, 15, 10))
	fill(small, small.Bounds(), color.RGBA{1, 2, 3, 255})
	if got := Scale(small, 100); got.Bounds() != image.Rect(0, 0, 10, 5) || got.RGBAAt(0, 0) != (color.RGBA{1, 2, 3, 255}) {
		t.Fatalf("offset image that fits: bounds %v, pixel %v", got.Bounds(), got.RGBAAt(0, 0))
	}
}

// noisy is a test picture of gradients with noise on top. At MaxSide it is
// about 540 KB at quality 80 and 150 KB at 35, so fitting 200 000 bytes
// takes every step down.
func noisy(side int) *image.RGBA {
	r := rand.New(rand.NewSource(1))
	img := image.NewRGBA(image.Rect(0, 0, side, side))
	for y := 0; y < side; y++ {
		for x := 0; x < side; x++ {
			n := r.Intn(32)
			img.SetRGBA(x, y, color.RGBA{uint8(x*200/side + n), uint8(y*200/side + n), uint8(100 + n), 255})
		}
	}
	return img
}

func TestEncodeJPEGFits(t *testing.T) {
	img := noisy(MaxSide)
	var q80 bytes.Buffer
	if err := jpeg.Encode(&q80, img, &jpeg.Options{Quality: 80}); err != nil || q80.Len() <= 200_000 {
		t.Fatalf("test picture is %d bytes at quality 80 (%v); it must not fit", q80.Len(), err)
	}
	b, err := EncodeJPEG(img, 200_000)
	if err != nil {
		t.Fatal(err)
	}
	if len(b) > 200_000 {
		t.Fatalf("%d bytes, want at most 200000", len(b))
	}
	got, err := jpeg.Decode(bytes.NewReader(b))
	if err != nil {
		t.Fatal(err)
	}
	if got.Bounds() != img.Bounds() {
		t.Fatalf("decoded bounds %v", got.Bounds())
	}
	if _, err := EncodeJPEG(img, 100); err == nil {
		t.Fatal("100 bytes: no error")
	}
}
