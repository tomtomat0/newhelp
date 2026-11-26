// Package version is RemoteHelp's program version, set at build time, and
// the major.minor.patch numbers updates compare.
package version

import (
	"errors"
	"strconv"
)

// Version is the program's version, set by scripts/build.ps1 with
// -ldflags "-X github.com/tomtomat0/newhelp/internal/version.Version=1.4.0".
var Version = "0.0.0"

// V is a version major.minor.patch.
type V struct{ Major, Minor, Patch int }

// maxPart is the largest number in a version.
const maxPart = 99999

var errInvalid = errors.New("version: want major.minor.patch, three numbers 0–99999")

// Parse reads s as exactly three dot-separated decimal numbers, each 0–99999,
// such as "1.4.0". Signs, prefixes, suffixes and spaces are errors.
func Parse(s string) (V, error) {
	var parts [3]int
	i := 0
	for p := range parts {
		if p > 0 {
			if i >= len(s) || s[i] != '.' {
				return V{}, errInvalid
			}
			i++
		}
		start, n := i, 0
		for i < len(s) && s[i] >= '0' && s[i] <= '9' {
			n = n*10 + int(s[i]-'0')
			i++
			if n > maxPart {
				return V{}, errInvalid
			}
		}
		if i == start {
			return V{}, errInvalid
		}
		parts[p] = n
	}
	if i != len(s) {
		return V{}, errInvalid
	}
	return V{parts[0], parts[1], parts[2]}, nil
}

// Less reports whether a is older than b.
func (a V) Less(b V) bool {
	if a.Major != b.Major {
		return a.Major < b.Major
	}
	if a.Minor != b.Minor {
		return a.Minor < b.Minor
	}
	return a.Patch < b.Patch
}

// String is "major.minor.patch".
func (a V) String() string {
	return strconv.Itoa(a.Major) + "." + strconv.Itoa(a.Minor) + "." + strconv.Itoa(a.Patch)
}

// Current is Version parsed; 0.0.0 if it is not a valid version.
func Current() V {
	v, err := Parse(Version)
	if err != nil {
		return V{}
	}
	return v
}
