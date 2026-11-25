package device

import (
	"errors"
	"unsafe"

	"golang.org/x/sys/windows"
)

// dpapi is DPAPI with the given flags (on top of CRYPTPROTECT_UI_FORBIDDEN).
type dpapi struct{ flags uint32 }

// MachineDPAPI returns a Protector that ties secrets to this machine
// (CRYPTPROTECT_LOCAL_MACHINE): the service can read them whichever account
// it runs as, but they do not leave the PC. Any local account can unprotect
// them, so the file they are in must be protected by its access.
func MachineDPAPI() Protector {
	return dpapi{windows.CRYPTPROTECT_LOCAL_MACHINE | windows.CRYPTPROTECT_UI_FORBIDDEN}
}

// UserDPAPI returns a Protector that ties secrets to the current user.
func UserDPAPI() Protector { return dpapi{windows.CRYPTPROTECT_UI_FORBIDDEN} }

func blob(b []byte) windows.DataBlob {
	if len(b) == 0 {
		return windows.DataBlob{}
	}
	return windows.DataBlob{Size: uint32(len(b)), Data: &b[0]}
}

func takeBlob(out windows.DataBlob) []byte {
	if out.Data == nil {
		return nil
	}
	b := append([]byte(nil), unsafe.Slice(out.Data, out.Size)...)
	windows.LocalFree(windows.Handle(unsafe.Pointer(out.Data)))
	return b
}

func (d dpapi) Protect(b []byte) ([]byte, error) {
	if len(b) == 0 {
		return nil, errors.New("device: nothing to protect")
	}
	in := blob(b)
	var out windows.DataBlob
	if err := windows.CryptProtectData(&in, nil, nil, 0, nil, d.flags, &out); err != nil {
		return nil, err
	}
	return takeBlob(out), nil
}

func (d dpapi) Unprotect(b []byte) ([]byte, error) {
	if len(b) == 0 {
		return nil, errors.New("device: nothing to unprotect")
	}
	in := blob(b)
	var out windows.DataBlob
	if err := windows.CryptUnprotectData(&in, nil, nil, 0, nil, d.flags&windows.CRYPTPROTECT_UI_FORBIDDEN, &out); err != nil {
		return nil, err
	}
	return takeBlob(out), nil
}
