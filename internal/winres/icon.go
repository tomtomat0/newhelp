// Package winres draws the RemoteHelp icon and writes Windows resources
// (icons and version information) as a COFF object that the Go linker picks
// up as rsrc_windows_amd64.syso. It uses only the standard library and builds
// on every platform.
package winres

import (
	"image"
	"image/color"
	"math"
)

var (
	accent = [3]float64{0x1A, 0x73, 0xE8}
	green  = [3]float64{0x1A, 0x7F, 0x37}
	white  = [3]float64{255, 255, 255}
)

const samples = 4 // 4x4 samples per pixel

// DrawIcon renders the app icon at size x size: an accent-blue rounded square
// with a white ring and a white arc (a screen being shared). With connected a
// green dot with a white border sits at the lower right.
func DrawIcon(size int, connected bool) *image.RGBA {
	img := image.NewRGBA(image.Rect(0, 0, size, size))
	s := float64(size)
	for y := 0; y < size; y++ {
		for x := 0; x < size; x++ {
			var r, g, b, a float64
			for sy := 0; sy < samples; sy++ {
				for sx := 0; sx < samples; sx++ {
					px := (float64(x) + (float64(sx)+0.5)/samples) / s
					py := (float64(y) + (float64(sy)+0.5)/samples) / s
					c, ok := sample(px, py, connected)
					if !ok {
						continue
					}
					r += c[0]
					g += c[1]
					b += c[2]
					a += 255
				}
			}
			n := float64(samples * samples)
			// image.RGBA is alpha-premultiplied; the sums already are.
			img.SetRGBA(x, y, color.RGBA{
				R: uint8(math.Round(r / n)), G: uint8(math.Round(g / n)),
				B: uint8(math.Round(b / n)), A: uint8(math.Round(a / n)),
			})
		}
	}
	return img
}

// sample returns the colour at (x, y) in unit coordinates (0..1), and false
// when the point is transparent.
func sample(x, y float64, connected bool) ([3]float64, bool) {
	if !insideRoundRect(x, y, 0.22) {
		return [3]float64{}, false
	}
	c := accent
	const cx, cy = 0.45, 0.55
	d := math.Hypot(x-cx, y-cy)
	// Ring: radius 0.22, stroke 0.09.
	if math.Abs(d-0.22) <= 0.045 {
		c = white
	}
	// Arc: 90 degrees centred on the top-right (-45 degrees on screen),
	// radius 0.36, same stroke, round ends.
	if arcDistance(x-cx, y-cy, 0.36) <= 0.045 {
		c = white
	}
	if connected {
		dd := math.Hypot(x-0.78, y-0.78)
		if dd <= 0.17 {
			c = white
			if dd <= 0.12 {
				c = green
			}
		}
	}
	return c, true
}

// insideRoundRect reports whether (x, y) lies in the unit square with
// corners of radius r.
func insideRoundRect(x, y, r float64) bool {
	if x < 0 || y < 0 || x > 1 || y > 1 {
		return false
	}
	dx := math.Max(r-x, x-(1-r))
	dy := math.Max(r-y, y-(1-r))
	if dx <= 0 || dy <= 0 {
		return true
	}
	return math.Hypot(dx, dy) <= r
}

// arcDistance is the distance from the point (dx, dy), relative to the arc's
// centre, to a 90 degree arc of radius rad centred on the top-right.
func arcDistance(dx, dy, rad float64) float64 {
	ang := math.Atan2(dy, dx) // 0 = right, -pi/2 = up
	mid := -math.Pi / 4
	diff := math.Remainder(ang-mid, 2*math.Pi)
	if math.Abs(diff) <= math.Pi/4 {
		return math.Abs(math.Hypot(dx, dy) - rad)
	}
	best := math.Inf(1)
	for _, e := range []float64{mid - math.Pi/4, mid + math.Pi/4} {
		best = math.Min(best, math.Hypot(dx-rad*math.Cos(e), dy-rad*math.Sin(e)))
	}
	return best
}
