package winres

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"image"
	"sort"
	"strconv"
	"strings"
	"unicode/utf16"
)

// VersionInfo is the content of the version resource. Version is "X.Y.Z"
// (each part 0-65535); it becomes FILEVERSION and PRODUCTVERSION X,Y,Z,0.
type VersionInfo struct {
	Version, FileDescription, ProductName, CompanyName, OriginalFilename string
}

// IconGroup is one RT_GROUP_ICON with the images it lists.
type IconGroup struct {
	ID     uint16
	Images []*image.RGBA
}

const (
	rtIcon      = 3
	rtGroupIcon = 14
	rtVersion   = 16
	langEnglish = 0x0409
)

var le = binary.LittleEndian

func parseVersion(v string) ([3]uint16, error) {
	var out [3]uint16
	parts := strings.Split(v, ".")
	if len(parts) != 3 {
		return out, fmt.Errorf("winres: version %q: want X.Y.Z", v)
	}
	for i, p := range parts {
		n, err := strconv.ParseUint(p, 10, 16)
		if err != nil || p[0] == '+' {
			return out, fmt.Errorf("winres: version %q: %q is not a number 0-65535", v, p)
		}
		out[i] = uint16(n)
	}
	return out, nil
}

// resource is one leaf of the resource tree: type, name ID, data.
type resource struct {
	typ, id uint32
	data    []byte
}

// Syso returns an AMD64 COFF object with a .rsrc section holding the icons
// (RT_ICON, IDs from 1), the icon groups (RT_GROUP_ICON) and the version
// (RT_VERSION, ID 1), all in language 0x0409.
func Syso(groups []IconGroup, v VersionInfo) ([]byte, error) {
	ver, err := parseVersion(v.Version)
	if err != nil {
		return nil, err
	}
	var res []resource
	nextIcon := uint32(1)
	seen := map[uint16]bool{}
	for _, g := range groups {
		if seen[g.ID] || g.ID == 0 {
			return nil, fmt.Errorf("winres: bad or duplicate icon group ID %d", g.ID)
		}
		seen[g.ID] = true
		if len(g.Images) == 0 {
			return nil, fmt.Errorf("winres: icon group %d is empty", g.ID)
		}
		var dir bytes.Buffer
		binary.Write(&dir, le, [3]uint16{0, 1, uint16(len(g.Images))})
		for _, img := range g.Images {
			b, err := pngBytes(img)
			if err != nil {
				return nil, err
			}
			n := img.Bounds().Dx()
			res = append(res, resource{rtIcon, nextIcon, b})
			dir.Write([]byte{dim(n), dim(n), 0, 0})
			binary.Write(&dir, le, [2]uint16{1, 32})
			binary.Write(&dir, le, uint32(len(b)))
			binary.Write(&dir, le, uint16(nextIcon))
			nextIcon++
		}
		res = append(res, resource{rtGroupIcon, uint32(g.ID), dir.Bytes()})
	}
	res = append(res, resource{rtVersion, 1, versionBlob(ver, v)})
	return buildObject(res), nil
}

// ---- version resource ----

func u16s(s string) []byte {
	var b []byte
	for _, u := range utf16.Encode([]rune(s)) {
		b = append(b, byte(u), byte(u>>8))
	}
	return append(b, 0, 0)
}

func pad4(b []byte) []byte {
	for len(b)%4 != 0 {
		b = append(b, 0)
	}
	return b
}

// verBlock is a VS_VERSIONINFO-style block: wLength, wValueLength, wType,
// key, padding, value, padding, children. The length excludes the block's own
// trailing padding; children are each padded to 4 bytes by the caller.
func verBlock(key string, text bool, valueLen int, value, children []byte) []byte {
	body := pad4(append([]byte{0, 0, 0, 0, 0, 0}, u16s(key)...))
	body = append(body, value...)
	if len(children) > 0 {
		body = pad4(body)
		body = append(body, children...)
	}
	le.PutUint16(body[0:], uint16(len(body)))
	le.PutUint16(body[2:], uint16(valueLen))
	if text {
		le.PutUint16(body[4:], 1)
	}
	return body
}

func versionBlob(ver [3]uint16, v VersionInfo) []byte {
	ms := uint32(ver[0])<<16 | uint32(ver[1])
	ls := uint32(ver[2]) << 16
	var fixed bytes.Buffer
	binary.Write(&fixed, le, []uint32{
		0xFEEF04BD, 0x00010000, ms, ls, ms, ls,
		0x3F, 0, 0x00040004, 1, 0, 0, 0,
	})
	vs := fmt.Sprintf("%d.%d.%d.0", ver[0], ver[1], ver[2])
	strs := [][2]string{
		{"CompanyName", v.CompanyName},
		{"FileDescription", v.FileDescription},
		{"FileVersion", vs},
		{"OriginalFilename", v.OriginalFilename},
		{"ProductName", v.ProductName},
		{"ProductVersion", vs},
	}
	var table []byte
	for _, kv := range strs {
		if kv[1] == "" {
			continue
		}
		val := u16s(kv[1])
		table = pad4(table)
		table = append(table, verBlock(kv[0], true, len(val)/2, val, nil)...)
	}
	table = verBlock("040904B0", true, 0, nil, table)
	sfi := verBlock("StringFileInfo", true, 0, nil, table)

	translation := []byte{0x09, 0x04, 0xB0, 0x04}
	varBlock := verBlock("Translation", false, 4, translation, nil)
	vfi := verBlock("VarFileInfo", true, 0, nil, varBlock)

	children := append(pad4(sfi), vfi...)
	return verBlock("VS_VERSION_INFO", false, fixed.Len(), fixed.Bytes(), children)
}

// ---- COFF object ----

// buildObject lays the resources out as a PE resource tree
// (type -> name -> language) in one .rsrc section and wraps it in an AMD64
// COFF object. Every data entry's RVA field is relocated against the section
// symbol with IMAGE_REL_AMD64_ADDR32NB.
func buildObject(res []resource) []byte {
	sort.SliceStable(res, func(i, j int) bool {
		if res[i].typ != res[j].typ {
			return res[i].typ < res[j].typ
		}
		return res[i].id < res[j].id
	})
	type typeGroup struct {
		typ   uint32
		items []resource
	}
	var types []typeGroup
	for _, r := range res {
		if n := len(types); n == 0 || types[n-1].typ != r.typ {
			types = append(types, typeGroup{typ: r.typ})
		}
		types[len(types)-1].items = append(types[len(types)-1].items, r)
	}

	// Offsets: root, type dirs, name dirs, data entries, data.
	off := 16 + 8*len(types)
	typeOff := make([]int, len(types))
	for i, tg := range types {
		typeOff[i] = off
		off += 16 + 8*len(tg.items)
	}
	nameOff := make([][]int, len(types))
	for i, tg := range types {
		for range tg.items {
			nameOff[i] = append(nameOff[i], off)
			off += 16 + 8
		}
	}
	entryOff := make([][]int, len(types))
	for i, tg := range types {
		for range tg.items {
			entryOff[i] = append(entryOff[i], off)
			off += 16
		}
	}
	dataOff := make([][]int, len(types))
	for i, tg := range types {
		for _, r := range tg.items {
			off = (off + 3) &^ 3
			dataOff[i] = append(dataOff[i], off)
			off += len(r.data)
		}
	}
	size := (off + 3) &^ 3

	sec := make([]byte, size)
	setIDCount := func(at, n int) { le.PutUint16(sec[at+14:], uint16(n)) }
	setIDCount(0, len(types))
	var relocs []uint32
	for i, tg := range types {
		le.PutUint32(sec[16+8*i:], tg.typ)
		le.PutUint32(sec[16+8*i+4:], 0x80000000|uint32(typeOff[i]))
		setIDCount(typeOff[i], len(tg.items))
		for j, r := range tg.items {
			e := typeOff[i] + 16 + 8*j
			le.PutUint32(sec[e:], r.id)
			le.PutUint32(sec[e+4:], 0x80000000|uint32(nameOff[i][j]))
			setIDCount(nameOff[i][j], 1)
			l := nameOff[i][j] + 16
			le.PutUint32(sec[l:], langEnglish)
			le.PutUint32(sec[l+4:], uint32(entryOff[i][j]))
			de := entryOff[i][j]
			le.PutUint32(sec[de:], uint32(dataOff[i][j]))
			le.PutUint32(sec[de+4:], uint32(len(r.data)))
			copy(sec[dataOff[i][j]:], r.data)
			relocs = append(relocs, uint32(de))
		}
	}

	const hdr = 20 + 40
	relocPtr := hdr + size
	symPtr := relocPtr + 10*len(relocs)
	var out bytes.Buffer
	binary.Write(&out, le, struct {
		Machine, Sections             uint16
		Time, SymPtr, SymCount        uint32
		OptHeaderSize, Characteristic uint16
	}{0x8664, 1, 0, uint32(symPtr), 1, 0, 0})
	var name [8]byte
	copy(name[:], ".rsrc")
	out.Write(name[:])
	binary.Write(&out, le, struct {
		VirtSize, VirtAddr, RawSize, RawPtr, RelocPtr, LinePtr uint32
		NumReloc, NumLine                                      uint16
		Characteristics                                        uint32
	}{0, 0, uint32(size), hdr, uint32(relocPtr), 0, uint16(len(relocs)), 0, 0xC0000040})
	out.Write(sec)
	for _, r := range relocs {
		binary.Write(&out, le, struct {
			Addr, Sym uint32
			Type      uint16
		}{r, 0, 3}) // IMAGE_REL_AMD64_ADDR32NB against symbol 0
	}
	// Symbol 0: the section symbol (static, section 1).
	var sym [18]byte
	copy(sym[:], ".rsrc")
	le.PutUint16(sym[12:], 1)
	sym[16] = 3
	out.Write(sym[:])
	binary.Write(&out, le, uint32(4)) // empty string table
	return out.Bytes()
}
