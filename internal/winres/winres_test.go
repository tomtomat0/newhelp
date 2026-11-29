package winres

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/color"
	"image/png"
	"strings"
	"testing"
	"unicode/utf16"
)

var dot32, dot256 = 24, 199

func px(img *image.RGBA, x, y int) color.RGBA { return img.RGBAAt(x, y) }

func TestDrawIcon(t *testing.T) {
	img := DrawIcon(32, false)
	if b := img.Bounds(); b.Dx() != 32 || b.Dy() != 32 {
		t.Fatalf("bounds = %v", b)
	}
	if c := px(img, 0, 0); c.A != 0 {
		t.Errorf("corner (0,0) = %v, want transparent", c)
	}
	// Left side of the ring's stroke: centre (0.45,0.55), radius 0.22.
	if c := px(img, 7, 17); c != (color.RGBA{255, 255, 255, 255}) {
		t.Errorf("ring stroke = %v, want white", c)
	}
	if c := px(img, 16, 2); c != (color.RGBA{0x1A, 0x73, 0xE8, 255}) {
		t.Errorf("(16,2) = %v, want accent blue", c)
	}
	// Not connected: no green dot.
	if c := px(img, dot32, dot32); c.G == 0x7F && c.R == 0x1A && c.B == 0x37 {
		t.Errorf("dot drawn without connected")
	}
}

func TestDrawIconConnected(t *testing.T) {
	img := DrawIcon(256, true)
	p := dot256
	if c := px(img, p, p); c != (color.RGBA{0x1A, 0x7F, 0x37, 255}) {
		t.Errorf("dot centre = %v, want green", c)
	}
}

func TestICORoundTrip(t *testing.T) {
	data, err := ICO([]*image.RGBA{DrawIcon(16, false), DrawIcon(256, false)})
	if err != nil {
		t.Fatal(err)
	}
	if n := binary.LittleEndian.Uint16(data[4:]); n != 2 {
		t.Fatalf("count = %d, want 2", n)
	}
	for i, want := range []int{16, 256} {
		e := data[6+16*i:]
		w := int(e[0])
		if want == 256 {
			if w != 0 {
				t.Errorf("entry %d width byte = %d, want 0", i, w)
			}
			w = 256
		}
		if w != want {
			t.Errorf("entry %d width = %d, want %d", i, w, want)
		}
		size := binary.LittleEndian.Uint32(e[8:])
		off := binary.LittleEndian.Uint32(e[12:])
		img, err := png.Decode(bytes.NewReader(data[off : off+size]))
		if err != nil {
			t.Fatalf("entry %d: %v", i, err)
		}
		if img.Bounds().Dx() != want || img.Bounds().Dy() != want {
			t.Errorf("entry %d decoded size %v, want %d", i, img.Bounds(), want)
		}
	}
}

// resource walks the COFF object produced by Syso and returns the data blobs
// by [type][name id].
func parseSyso(t *testing.T, obj []byte) map[uint32]map[uint32][]byte {
	t.Helper()
	le := binary.LittleEndian
	if le.Uint16(obj[0:]) != 0x8664 {
		t.Fatalf("machine = %#x", le.Uint16(obj[0:]))
	}
	if n := le.Uint16(obj[2:]); n != 1 {
		t.Fatalf("sections = %d", n)
	}
	sh := obj[20:60]
	if !strings.HasPrefix(string(sh[:8]), ".rsrc\x00") {
		t.Fatalf("section name %q", sh[:8])
	}
	rawSize := le.Uint32(sh[16:])
	rawPtr := le.Uint32(sh[20:])
	sec := obj[rawPtr : rawPtr+rawSize]
	relocPtr := le.Uint32(sh[24:])
	nReloc := le.Uint16(sh[32:])
	// Every data entry RVA must carry a relocation.
	relocated := map[uint32]bool{}
	for i := 0; i < int(nReloc); i++ {
		r := obj[relocPtr+uint32(i)*10:]
		if le.Uint16(r[8:]) != 3 {
			t.Errorf("reloc type %d, want ADDR32NB", le.Uint16(r[8:]))
		}
		relocated[le.Uint32(r)] = true
	}
	readDir := func(off uint32) (ids []uint32, offs []uint32) {
		nn := uint32(le.Uint16(sec[off+12:]))
		ni := uint32(le.Uint16(sec[off+14:]))
		for i := uint32(0); i < nn+ni; i++ {
			e := sec[off+16+8*i:]
			ids = append(ids, le.Uint32(e))
			offs = append(offs, le.Uint32(e[4:])&0x7FFFFFFF)
		}
		return
	}
	out := map[uint32]map[uint32][]byte{}
	types, toffs := readDir(0)
	for i, ty := range types {
		out[ty] = map[uint32][]byte{}
		names, noffs := readDir(toffs[i])
		for j, id := range names {
			langs, loffs := readDir(noffs[j])
			if len(langs) != 1 || langs[0] != 0x409 {
				t.Errorf("type %d id %d languages %v, want [0x409]", ty, id, langs)
			}
			de := loffs[0]
			if !relocated[de] {
				t.Errorf("data entry at %d has no relocation", de)
			}
			rva, size := le.Uint32(sec[de:]), le.Uint32(sec[de+4:])
			out[ty][id] = sec[rva : rva+size]
		}
	}
	return out
}

func utf16At(b []byte, key string) (string, bool) {
	k := utf16.Encode([]rune(key))
	kb := make([]byte, 0, len(k)*2+2)
	for _, u := range k {
		kb = append(kb, byte(u), byte(u>>8))
	}
	kb = append(kb, 0, 0)
	i := bytes.Index(b, kb)
	if i < 0 {
		return "", false
	}
	p := i + len(kb)
	p = (p + 3) &^ 3 // the version blob starts 4-aligned inside the section
	var u []uint16
	for ; p+1 < len(b); p += 2 {
		c := binary.LittleEndian.Uint16(b[p:])
		if c == 0 {
			break
		}
		u = append(u, c)
	}
	return string(utf16.Decode(u)), true
}

func TestSysoRoundTrip(t *testing.T) {
	groups := []IconGroup{
		{ID: 1, Images: []*image.RGBA{DrawIcon(16, false), DrawIcon(32, false), DrawIcon(256, false)}},
		{ID: 2, Images: []*image.RGBA{DrawIcon(16, true), DrawIcon(256, true)}},
	}
	obj, err := Syso(groups, VersionInfo{Version: "1.2.3", FileDescription: "RemoteHelp", ProductName: "RemoteHelp", OriginalFilename: "helper.exe"})
	if err != nil {
		t.Fatal(err)
	}
	res := parseSyso(t, obj)
	for _, ty := range []uint32{3, 14, 16} {
		if len(res[ty]) == 0 {
			t.Fatalf("resource type %d missing: %v", ty, res)
		}
	}
	if len(res) != 3 {
		t.Errorf("types = %d, want 3", len(res))
	}
	if len(res[3]) != 5 {
		t.Errorf("RT_ICON entries = %d, want 5", len(res[3]))
	}
	for _, id := range []uint32{1, 2} {
		g := res[14][id]
		if g == nil {
			t.Fatalf("group %d missing", id)
		}
		n := int(binary.LittleEndian.Uint16(g[4:]))
		want := map[uint32]int{1: 3, 2: 2}[id]
		if n != want {
			t.Errorf("group %d count = %d, want %d", id, n, want)
		}
		for k := 0; k < n; k++ {
			e := g[6+14*k:]
			icon := res[3][uint32(binary.LittleEndian.Uint16(e[12:]))]
			if _, err := png.Decode(bytes.NewReader(icon)); err != nil {
				t.Errorf("group %d entry %d: %v", id, k, err)
			}
		}
	}
	v := res[16][1]
	if v == nil {
		t.Fatal("version resource ID 1 missing")
	}
	if got, ok := utf16At(v, "FileDescription"); !ok || got != "RemoteHelp" {
		t.Errorf("FileDescription = %q, %v", got, ok)
	}
	if got, ok := utf16At(v, "FileVersion"); !ok || got != "1.2.3.0" {
		t.Errorf("FileVersion = %q, %v", got, ok)
	}
	i := bytes.Index(v, []byte{0xBD, 0x04, 0xEF, 0xFE})
	if i < 0 {
		t.Fatal("no VS_FIXEDFILEINFO")
	}
	if ms := binary.LittleEndian.Uint32(v[i+8:]); ms != 0x00010002 {
		t.Errorf("FileVersionMS = %#x", ms)
	}
	if ls := binary.LittleEndian.Uint32(v[i+12:]); ls != 0x00030000 {
		t.Errorf("FileVersionLS = %#x", ls)
	}
	if !bytes.Contains(v, []byte{0x09, 0x04, 0xB0, 0x04}) {
		t.Error("no Translation 0x0409/0x04B0")
	}

	// Without the second group only group 1 exists.
	obj, err = Syso(groups[:1], VersionInfo{Version: "1.2.3"})
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := parseSyso(t, obj)[14][2]; ok {
		t.Error("group 2 present although not given")
	}
}

func TestSysoBadVersion(t *testing.T) {
	for _, v := range []string{"1.2", "", "a.b.c", "1.2.3.4", "1.2.70000"} {
		if _, err := Syso(nil, VersionInfo{Version: v}); err == nil {
			t.Errorf("version %q: want error", v)
		}
	}
}
