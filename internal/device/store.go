package device

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"path/filepath"
	"strings"
	"time"
)

const stateName = "device.json"

// storeDir is the data folder held open and checked (Windows: a handle that
// stops the folder being renamed or swapped; files are opened relative to
// it).
type storeDir interface {
	Close()
	// ReadFile returns fs.ErrNotExist if name is not there and ErrUnsafe if
	// it is a link or has the wrong owner.
	ReadFile(name string, trusted func(sid string) bool) ([]byte, error)
	// WriteFile replaces name with data: a temp file made with sddl, flushed,
	// then renamed over name.
	WriteFile(name string, data []byte, sddl string) error
	// Remove deletes name; not there is not an error.
	Remove(name string) error
}

// FileStore is the Store (and JSONStore) in the data folder. Zero SDDL,
// DirSDDL and Trusted are the production values (FileSDDL, DataDirSDDL,
// TrustedSID), Dir "" is DataDir(); tests set their own to run without
// administrator rights.
//
// The folder is in %ProgramData%, which users can write to, so Save makes it
// with DirSDDL or, if it is there, requires a real folder (no link) owned by
// a trusted owner; Load requires the same. Files are written to a temp file
// created with SDDL, flushed and renamed over the old one.
type FileStore struct {
	Dir     string
	Protect Protector
	SDDL    string
	DirSDDL string
	Trusted func(sid string) bool
}

// NewFileStore returns the store in DataDir() protecting the key with
// machine-scope DPAPI.
func NewFileStore() *FileStore { return &FileStore{Dir: DataDir(), Protect: MachineDPAPI()} }

func (s *FileStore) dir() string {
	if s.Dir == "" {
		return DataDir()
	}
	return s.Dir
}

func (s *FileStore) sddl() string {
	if s.SDDL == "" {
		return FileSDDL
	}
	return s.SDDL
}

func (s *FileStore) dirSDDL() string {
	if s.DirSDDL == "" {
		return DataDirSDDL
	}
	return s.DirSDDL
}

func (s *FileStore) trusted() func(string) bool {
	if s.Trusted == nil {
		return TrustedSID
	}
	return s.Trusted
}

func (s *FileStore) protector() Protector {
	if s.Protect == nil {
		return MachineDPAPI()
	}
	return s.Protect
}

// stateFile is device.json.
type stateFile struct {
	V             int        `json:"v"`
	DeviceID      string     `json:"device_id"`
	Key           string     `json:"key"`
	RelayURL      string     `json:"relay_url"`
	Lang          string     `json:"lang"`
	Pairing       *Pairing   `json:"pairing,omitempty"`
	LastClientEnd *time.Time `json:"last_client_end,omitempty"`
}

// Load reads the state; ErrNoState if there is none.
func (s *FileStore) Load() (State, error) {
	b, err := s.read(stateName)
	if err != nil {
		return State{}, err
	}
	var f stateFile
	if err := json.Unmarshal(b, &f); err != nil {
		return State{}, fmt.Errorf("device: parse %s: %w", stateName, err)
	}
	if f.V != 1 {
		return State{}, fmt.Errorf("device: %s has version %d, want 1", stateName, f.V)
	}
	if _, err := ParseID(f.DeviceID); err != nil {
		return State{}, err
	}
	blob, err := base64.StdEncoding.DecodeString(f.Key)
	if err != nil {
		return State{}, fmt.Errorf("device: key: %w", err)
	}
	seed, err := s.protector().Unprotect(blob)
	if err != nil {
		return State{}, fmt.Errorf("device: key: %w", err)
	}
	if len(seed) != ed25519.SeedSize {
		return State{}, errors.New("device: key has the wrong size")
	}
	st := State{DeviceID: f.DeviceID, Key: ed25519.NewKeyFromSeed(seed), RelayURL: f.RelayURL, Lang: f.Lang, Pairing: f.Pairing}
	if f.LastClientEnd != nil {
		st.LastClientEnd = *f.LastClientEnd
	}
	return st, nil
}

// Save writes the state.
func (s *FileStore) Save(st State) error {
	if _, err := ParseID(st.DeviceID); err != nil {
		return err
	}
	if len(st.Key) != ed25519.PrivateKeySize {
		return errors.New("device: no key")
	}
	blob, err := s.protector().Protect(st.Key.Seed())
	if err != nil {
		return fmt.Errorf("device: key: %w", err)
	}
	f := stateFile{V: 1, DeviceID: st.DeviceID, Key: base64.StdEncoding.EncodeToString(blob),
		RelayURL: st.RelayURL, Lang: st.Lang, Pairing: st.Pairing}
	if !st.LastClientEnd.IsZero() {
		t := st.LastClientEnd
		f.LastClientEnd = &t
	}
	b, err := json.Marshal(f)
	if err != nil {
		return err
	}
	return s.write(stateName, b)
}

// Delete removes the state.
func (s *FileStore) Delete() error { return s.Remove(stateName) }

// Remove deletes the file name in the data folder (uninstall removes
// summaries.json and session.lock with it); not there is not an error.
func (s *FileStore) Remove(name string) error {
	if !validName(name) {
		return fmt.Errorf("device: bad file name %q", name)
	}
	d, err := openStoreDir(s.dir(), s.dirSDDL(), false, s.trusted())
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer d.Close()
	return d.Remove(name)
}

// SaveJSON writes v as the file name in the data folder.
func (s *FileStore) SaveJSON(name string, v any) error {
	if !validName(name) {
		return fmt.Errorf("device: bad file name %q", name)
	}
	b, err := json.Marshal(v)
	if err != nil {
		return err
	}
	return s.write(name, b)
}

// LoadJSON reads the file name into v; ErrNoState if it is not there.
func (s *FileStore) LoadJSON(name string, v any) error {
	if !validName(name) {
		return fmt.Errorf("device: bad file name %q", name)
	}
	b, err := s.read(name)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(b, v); err != nil {
		return fmt.Errorf("device: parse %s: %w", name, err)
	}
	return nil
}

func (s *FileStore) read(name string) ([]byte, error) {
	d, err := openStoreDir(s.dir(), s.dirSDDL(), false, s.trusted())
	if errors.Is(err, fs.ErrNotExist) {
		return nil, ErrNoState
	}
	if err != nil {
		return nil, err
	}
	defer d.Close()
	b, err := d.ReadFile(name, s.trusted())
	if errors.Is(err, fs.ErrNotExist) {
		return nil, ErrNoState
	}
	return b, err
}

func (s *FileStore) write(name string, b []byte) error {
	d, err := openStoreDir(s.dir(), s.dirSDDL(), true, s.trusted())
	if err != nil {
		return err
	}
	defer d.Close()
	return d.WriteFile(name, b, s.sddl())
}

// validName reports whether name is a plain file name (no folder, no drive,
// no stream).
func validName(name string) bool {
	return name != "" && name != "." && name != ".." && filepath.Base(name) == name && !strings.ContainsAny(name, `/\:`)
}

var _ Store = (*FileStore)(nil)
var _ JSONStore = (*FileStore)(nil)
