package winres

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"image"
	"image/png"
)

// pngBytes encodes a square image of at most 256 px as PNG.
func pngBytes(img *image.RGBA) ([]byte, error) {
	b := img.Bounds()
	if b.Dx() != b.Dy() || b.Dx() < 1 || b.Dx() > 256 {
		return nil, fmt.Errorf("winres: icon image must be square, 1-256 px, got %dx%d", b.Dx(), b.Dy())
	}
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// dim is the directory byte for a size: 256 is stored as 0.
func dim(n int) byte {
	if n >= 256 {
		return 0
	}
	return byte(n)
}

// ICO builds a .ico file whose entries are all PNG-encoded.
func ICO(images []*image.RGBA) ([]byte, error) {
	if len(images) == 0 {
		return nil, errors.New("winres: no images")
	}
	blobs := make([][]byte, len(images))
	for i, img := range images {
		b, err := pngBytes(img)
		if err != nil {
			return nil, err
		}
		blobs[i] = b
	}
	var out bytes.Buffer
	le := binary.LittleEndian
	binary.Write(&out, le, [3]uint16{0, 1, uint16(len(images))})
	off := 6 + 16*len(images)
	for i, img := range images {
		n := img.Bounds().Dx()
		out.Write([]byte{dim(n), dim(n), 0, 0})
		binary.Write(&out, le, [2]uint16{1, 32})
		binary.Write(&out, le, [2]uint32{uint32(len(blobs[i])), uint32(off)})
		off += len(blobs[i])
	}
	for _, b := range blobs {
		out.Write(b)
	}
	return out.Bytes(), nil
}
