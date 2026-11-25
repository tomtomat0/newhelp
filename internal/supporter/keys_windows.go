package supporter

import "github.com/tomtomat0/newhelp/internal/device"

// protectSeed wraps the key's seed with DPAPI for the current user, so the
// file is of no use to another account or another PC.
func protectSeed(seed []byte) ([]byte, error) { return device.UserDPAPI().Protect(seed) }

func unprotectSeed(b []byte) ([]byte, error) { return device.UserDPAPI().Unprotect(b) }
