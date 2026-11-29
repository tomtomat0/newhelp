// Command mkwinres writes a Windows resource object (icons and version
// information) for the Go linker: build.ps1 runs it to create
// rsrc_windows_amd64.syso next to a main package.
package main

import (
	"flag"
	"fmt"
	"image"
	"os"

	"github.com/tomtomat0/newhelp/internal/winres"
)

var sizes = []int{16, 20, 24, 32, 40, 48, 64, 256}

func icons(connected bool) []*image.RGBA {
	var out []*image.RGBA
	for _, s := range sizes {
		out = append(out, winres.DrawIcon(s, connected))
	}
	return out
}

func main() {
	version := flag.String("version", "", "program version X.Y.Z")
	desc := flag.String("desc", "RemoteHelp", "file description")
	orig := flag.String("orig", "", "original file name")
	connected := flag.Bool("connected", false, "also add the connected icon as group 2")
	out := flag.String("out", "", "output .syso file")
	flag.Parse()
	if *version == "" || *out == "" {
		fmt.Fprintln(os.Stderr, "usage: mkwinres -version X.Y.Z [-desc TEXT] [-orig NAME] [-connected] -out FILE")
		os.Exit(2)
	}
	groups := []winres.IconGroup{{ID: 1, Images: icons(false)}}
	if *connected {
		groups = append(groups, winres.IconGroup{ID: 2, Images: icons(true)})
	}
	obj, err := winres.Syso(groups, winres.VersionInfo{
		Version:          *version,
		FileDescription:  *desc,
		ProductName:      "RemoteHelp",
		OriginalFilename: *orig,
	})
	if err != nil {
		fmt.Fprintln(os.Stderr, "mkwinres:", err)
		os.Exit(1)
	}
	if err := os.WriteFile(*out, obj, 0o644); err != nil {
		fmt.Fprintln(os.Stderr, "mkwinres:", err)
		os.Exit(1)
	}
}
