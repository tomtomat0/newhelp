//go:build !windows

package device

import "errors"

// errWindowsOnly is what everything here returns off Windows: the package
// exists elsewhere only so that the rest builds and vets.
var errWindowsOnly = errors.New("device: Windows only")

func openStoreDir(dir, sddl string, create bool, trusted func(string) bool) (storeDir, error) {
	return nil, errWindowsOnly
}
