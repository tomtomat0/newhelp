// Package device is the stored state of a PC that has permanent access set
// up: its identity and pairing (device.json), the lock that keeps two
// sessions from running at once (session.lock) and the folder they live in,
// %ProgramData%\RemoteHelp, which only SYSTEM and Administrators may write.
package device

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"time"
)

const (
	// OwnerSDDL makes Administrators the owner of a new folder or file. The
	// owner checks (TrustedSID) accept only Administrators or SYSTEM, and
	// without it the owner comes from the creator's token: under the policy
	// "default owner for objects created by members of the Administrators
	// group = Object creator" that is the admin user, and the folder the
	// elevated helper has just made would be refused. An elevated token and
	// SYSTEM may both set it; a standard user may not, so tests use the
	// DACLs below with an entry of their own.
	OwnerSDDL = "O:BA"
	// DataDirDACL is the access the data folder gets: full control for
	// SYSTEM and Administrators, inherited by what is in it, and read only
	// for Users. The folder sits in %ProgramData%, where every user may
	// create folders, and the service writes it with administrator rights:
	// users must not be able to put links in it.
	DataDirDACL = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"
	// DataDirSDDL is the data folder's owner and access.
	DataDirSDDL = OwnerSDDL + DataDirDACL
	// FileDACL is the access of device.json, session.lock, summaries.json
	// and the uninstall copy: SYSTEM and Administrators only, no Users
	// access.
	FileDACL = "D:P(A;;FA;;;SY)(A;;FA;;;BA)"
	// FileSDDL is those files' owner and access.
	FileSDDL = OwnerSDDL + FileDACL
)

// Trusted owners of the data folder and the files in it: Administrators and
// SYSTEM.
const (
	SIDAdministrators = "S-1-5-32-544"
	SIDSystem         = "S-1-5-18"
)

// TrustedSID reports whether sid is Administrators or SYSTEM, the owners
// the data folder and its files must have.
func TrustedSID(sid string) bool { return sid == SIDAdministrators || sid == SIDSystem }

// ErrNoState means permanent access is not set up on this PC.
var ErrNoState = errors.New("permanent access is not set up")

// ErrUnsafe means the data folder or a file in it is not what the service
// made: a link (junction, symbolic link, hard link), not a plain folder or
// file, or owned by someone other than Administrators or SYSTEM.
var ErrUnsafe = errors.New("device: unsafe folder or file")

// Pairing is the supporter this PC is paired with.
type Pairing struct {
	SupporterName string            `json:"supporter_name"`
	SupporterKey  ed25519.PublicKey `json:"supporter_key"`
	ScreenAway    bool              `json:"screen_away"`
	Paired        time.Time         `json:"paired"`
}

// State is what a PC with permanent access keeps: who it is, where the relay
// is and, once paired, whom it lets in.
type State struct {
	DeviceID      string             `json:"device_id"` // 32 lowercase hex
	Key           ed25519.PrivateKey `json:"-"`         // in the file as "key" = base64(Protect(seed))
	RelayURL      string             `json:"relay_url"`
	Lang          string             `json:"lang"`
	Pairing       *Pairing           `json:"pairing,omitempty"`
	LastClientEnd time.Time          `json:"last_client_end,omitempty"`
}

// NewIdentity makes a device ID (32 lowercase hex characters, 16 random
// bytes) and a signing key.
func NewIdentity() (id string, key ed25519.PrivateKey, err error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", nil, err
	}
	_, key, err = ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return "", nil, err
	}
	return hex.EncodeToString(b[:]), key, nil
}

// ParseID returns the 16 bytes of a device ID: exactly 32 lowercase hex
// characters.
func ParseID(id string) ([16]byte, error) {
	var out [16]byte
	if len(id) != 32 {
		return out, fmt.Errorf("device id: want 32 hex characters, got %d", len(id))
	}
	for _, c := range id {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return out, errors.New("device id: not lowercase hex")
		}
	}
	_, err := hex.Decode(out[:], []byte(id))
	return out, err
}

// Protector wraps secrets so they are unreadable outside this machine (or
// user).
type Protector interface {
	Protect([]byte) ([]byte, error)
	Unprotect([]byte) ([]byte, error)
}

// Store keeps the State.
type Store interface {
	// Load returns ErrNoState if there is none.
	Load() (State, error)
	Save(State) error
	// Delete removes the state; nothing there is not an error.
	Delete() error
}

// JSONStore keeps other small files (summaries.json) with the same safe
// write as the state.
type JSONStore interface {
	SaveJSON(name string, v any) error
	// LoadJSON returns ErrNoState if the file is missing.
	LoadJSON(name string, v any) error
}

// Lock is the session lock: only one session may run on the PC at a time.
type Lock interface {
	// TryLock takes the lock if it is free (ok), calling release lets it go.
	// It does not wait.
	TryLock() (release func(), ok bool, err error)
}

// FileLock is the Lock on session.lock in Dir. Zero fields are the
// production values (Dir = DataDir(), SDDL = FileSDDL, DirSDDL =
// DataDirSDDL, Trusted = TrustedSID); tests set their own to run without
// administrator rights.
type FileLock struct {
	Dir, SDDL, DirSDDL string
	Trusted            func(sid string) bool
}

// NewFileLock returns the lock in dir (the data folder if empty); sddl is
// the file's access ("" is FileSDDL).
func NewFileLock(dir, sddl string) Lock { return &FileLock{Dir: dir, SDDL: sddl} }

func (l *FileLock) dir() string {
	if l.Dir == "" {
		return DataDir()
	}
	return l.Dir
}

func (l *FileLock) sddl() string {
	if l.SDDL == "" {
		return FileSDDL
	}
	return l.SDDL
}

func (l *FileLock) dirSDDL() string {
	if l.DirSDDL == "" {
		return DataDirSDDL
	}
	return l.DirSDDL
}

func (l *FileLock) trusted() func(string) bool {
	if l.Trusted == nil {
		return TrustedSID
	}
	return l.Trusted
}

const lockName = "session.lock"
