//go:build !windows

package device

type noDPAPI struct{}

func (noDPAPI) Protect([]byte) ([]byte, error)   { return nil, errWindowsOnly }
func (noDPAPI) Unprotect([]byte) ([]byte, error) { return nil, errWindowsOnly }

// MachineDPAPI is DPAPI at machine scope, on Windows only.
func MachineDPAPI() Protector { return noDPAPI{} }

// UserDPAPI is DPAPI at user scope, on Windows only.
func UserDPAPI() Protector { return noDPAPI{} }
