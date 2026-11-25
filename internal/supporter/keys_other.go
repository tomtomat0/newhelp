//go:build !windows

package supporter

// Off Windows there is no DPAPI: the seed is kept as it is, in a file only
// the current user can read (0600, in a 0700 folder).
func protectSeed(seed []byte) ([]byte, error) { return append([]byte(nil), seed...), nil }

func unprotectSeed(b []byte) ([]byte, error) { return append([]byte(nil), b...), nil }
