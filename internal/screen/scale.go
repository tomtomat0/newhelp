// Package screen takes pictures of the helpee's screen and makes them small
// enough to send: Capture reads the whole desktop, Scale shrinks it, and
// EncodeJPEG compresses it to fit a byte limit. Shot does all three.
//
// Errors from this package are written to follow "screen could not be
// captured: ", which the helper puts in front of them.
package screen

import (
	"bytes"
	"fmt"
	"image"
	"image/draw"
	"image/jpeg"
)

// MaxSide is the longest side, in pixels, of a picture Shot sends. Larger
// pictures are no clearer to a model, only bigger.
const MaxSide = 1568

// qualities are the JPEG qualities EncodeJPEG tries, best first.
var qualities = []int{80, 65, 50, 35}

// Scale shrinks src, keeping its aspect ratio, so neither side is longer
// than maxSide (at least 1). Each new pixel is the average of the source
// area it covers, weighted by how much of each source pixel falls inside it,
// so text and thin lines blur rather than vanish. If src already fits it is
// returned unchanged (src itself, when it is an *image.RGBA whose bounds
// start at 0,0). The result's bounds always start at 0,0.
func Scale(src image.Image, maxSide int) *image.RGBA {
	if maxSide < 1 {
		maxSide = 1
	}
	in := toRGBA(src)
	sw, sh := in.Rect.Dx(), in.Rect.Dy()
	if sw <= maxSide && sh <= maxSide {
		return in
	}
	dw, dh := maxSide, scaleSide(sh, maxSide, sw)
	if sh > sw {
		dw, dh = scaleSide(sw, maxSide, sh), maxSide
	}
	out := image.NewRGBA(image.Rect(0, 0, dw, dh))
	cols, rows := spans(sw, dw), spans(sh, dh)

	// For each new row: add up the source rows it covers (weights sum to
	// sh), then add up the columns each new pixel covers (weights sum to
	// sw), and divide by sw*sh.
	acc := make([]uint32, sw*4)
	total := uint64(sw) * uint64(sh)
	for y, rs := range rows {
		clear(acc)
		for _, r := range rs {
			line := in.Pix[r.i*in.Stride : r.i*in.Stride+sw*4]
			for k, v := range line {
				acc[k] += r.w * uint32(v)
			}
		}
		o := out.Pix[y*out.Stride:]
		for x, cs := range cols {
			var sum [4]uint64
			for _, c := range cs {
				p := acc[c.i*4 : c.i*4+4]
				for k := range sum {
					sum[k] += uint64(c.w) * uint64(p[k])
				}
			}
			for k := range sum {
				o[x*4+k] = uint8((sum[k] + total/2) / total)
			}
		}
	}
	return out
}

// scaleSide is side*num/den, rounded, and at least 1.
func scaleSide(side, num, den int) int {
	n := int((int64(side)*int64(num) + int64(den)/2) / int64(den))
	return max(n, 1)
}

// weight is how much of source pixel i falls inside a new pixel.
type weight struct {
	i int
	w uint32
}

// spans gives, for each of dn new pixels along a side of sn source pixels,
// the source pixels it covers and how much of each. Measured in units of
// 1/dn of a source pixel, new pixel d covers [d*sn, (d+1)*sn) and source
// pixel i covers [i*dn, (i+1)*dn), so the weights are whole numbers and
// each new pixel's weights sum to sn.
func spans(sn, dn int) [][]weight {
	out := make([][]weight, dn)
	for d := range out {
		lo, hi := d*sn, (d+1)*sn
		for i := lo / dn; i*dn < hi; i++ {
			w := min(hi, (i+1)*dn) - max(lo, i*dn)
			out[d] = append(out[d], weight{i, uint32(w)})
		}
	}
	return out
}

// toRGBA returns src as an *image.RGBA whose bounds start at 0,0, copying it
// only if it is not one already.
func toRGBA(src image.Image) *image.RGBA {
	if r, ok := src.(*image.RGBA); ok && r.Rect.Min == (image.Point{}) {
		return r
	}
	b := src.Bounds()
	r := image.NewRGBA(image.Rect(0, 0, b.Dx(), b.Dy()))
	draw.Draw(r, r.Rect, src, b.Min, draw.Src)
	return r
}

// EncodeJPEG compresses img as a JPEG of at most maxBytes bytes, trying
// quality 80, 65, 50 and 35 in turn. It fails if even the lowest quality is
// too large.
func EncodeJPEG(img image.Image, maxBytes int) ([]byte, error) {
	var buf bytes.Buffer
	for _, q := range qualities {
		buf.Reset()
		if err := jpeg.Encode(&buf, img, &jpeg.Options{Quality: q}); err != nil {
			return nil, fmt.Errorf("JPEG encoding failed: %w", err)
		}
		if buf.Len() <= maxBytes {
			return buf.Bytes(), nil
		}
	}
	return nil, fmt.Errorf("the picture is too large to send (%d bytes at the lowest quality, at most %d allowed)", buf.Len(), maxBytes)
}
