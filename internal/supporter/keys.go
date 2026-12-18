package supporter

import (
	"bytes"
	"crypto/cipher"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"golang.org/x/crypto/chacha20poly1305"
	"golang.org/x/crypto/scrypt"
)

// Errors of the key and the device list.
var (
	ErrWrongPassphrase = errors.New("wrong passphrase, or the file is damaged")
	ErrKeyExists       = errors.New("a different supporter key already exists")
	ErrNoSuchDevice    = errors.New("no such device")
	ErrNameTaken       = errors.New("another device already has that name")
)

// minPassphrase is the fewest characters an export passphrase may have.
const minPassphrase = 10

// Parameters of the export's key derivation (the file states them; only
// these are accepted when reading it).
const (
	exportN  = 32768
	exportR  = 8
	exportP  = 1
	exportAD = "nh-supporter-export-v1"
)

// KeyPath is where the supporter's long-term key is kept: supporter.key next
// to the config.
func KeyPath() string { return filepath.Join(filepath.Dir(ConfigPath()), "supporter.key") }

// DevicesPath is where the paired devices are kept: devices.json next to
// the config.
func DevicesPath() string { return filepath.Join(filepath.Dir(ConfigPath()), "devices.json") }

// LoadOrCreateKey returns the supporter's signing key, making and saving a
// new one the first time. On Windows the file holds the key's seed wrapped
// with DPAPI for the current user.
func LoadOrCreateKey() (ed25519.PrivateKey, error) {
	key, err := loadKey()
	if err == nil || !errors.Is(err, fs.ErrNotExist) {
		return key, err
	}
	seed := make([]byte, ed25519.SeedSize)
	if _, err := rand.Read(seed); err != nil {
		return nil, err
	}
	created, err := writeKey(seed, false)
	if err != nil {
		return nil, err
	}
	if !created { // someone made it meanwhile
		return loadKey()
	}
	return ed25519.NewKeyFromSeed(seed), nil
}

// loadKey reads the key file; an error matching fs.ErrNotExist if none.
func loadKey() (ed25519.PrivateKey, error) {
	b, err := os.ReadFile(KeyPath())
	if err != nil {
		return nil, err
	}
	seed, err := unprotectSeed(b)
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", KeyPath(), err)
	}
	if len(seed) != ed25519.SeedSize {
		return nil, fmt.Errorf("read %s: the key has the wrong size", KeyPath())
	}
	return ed25519.NewKeyFromSeed(seed), nil
}

// writeKey saves the seed. Without replace it leaves an existing file alone
// (created is false then).
func writeKey(seed []byte, replace bool) (created bool, err error) {
	b, err := protectSeed(seed)
	if err != nil {
		return false, err
	}
	return writeFileAtomic(KeyPath(), b, replace)
}

// writeFileAtomic writes data to path, readable only by the current user,
// through a temp file that is flushed and renamed, so a half-written file
// never replaces a good one. Without replace an existing file is kept
// (created is false).
func writeFileAtomic(path string, data []byte, replace bool) (created bool, err error) {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return false, err
	}
	// CreateTemp makes the file 0600.
	f, err := os.CreateTemp(dir, filepath.Base(path)+"-*.tmp")
	if err != nil {
		return false, err
	}
	defer os.Remove(f.Name())
	_, werr := f.Write(data)
	if werr == nil {
		werr = f.Sync()
	}
	if cerr := f.Close(); werr == nil {
		werr = cerr
	}
	if werr != nil {
		return false, werr
	}
	if replace {
		return true, rename(f.Name(), path)
	}
	// A hard link fails if the file is there: it is never overwritten.
	if err := os.Link(f.Name(), path); err != nil {
		if errors.Is(err, fs.ErrExist) {
			return false, nil
		}
		return false, err
	}
	return true, nil
}

// Fingerprint is the first 16 hex characters of the SHA-256 of the public
// key, in groups of four: "ab12 cd34 ef56 7890".
func Fingerprint(pub ed25519.PublicKey) string {
	sum := sha256.Sum256(pub)
	h := hex.EncodeToString(sum[:8])
	return h[0:4] + " " + h[4:8] + " " + h[8:12] + " " + h[12:16]
}

// exportFile is what ExportKey writes.
type exportFile struct {
	V     int    `json:"v"`
	KDF   string `json:"kdf"`
	N     int    `json:"n"`
	R     int    `json:"r"`
	P     int    `json:"p"`
	Salt  string `json:"salt"`
	Nonce string `json:"nonce"`
	Box   string `json:"box"`
}

// exportBundle is what is inside the box.
type exportBundle struct {
	Seed    string   `json:"seed"`
	Devices []Device `json:"devices"`
}

// ExportKey writes the key and the paired devices to w, encrypted with the
// passphrase (scrypt, then ChaCha20-Poly1305).
func ExportKey(w io.Writer, pass []byte) error {
	if utf8.RuneCount(pass) < minPassphrase {
		return fmt.Errorf("the passphrase needs at least %d characters", minPassphrase)
	}
	key, err := loadKey()
	if errors.Is(err, fs.ErrNotExist) {
		return errors.New("there is no supporter key to export yet")
	}
	if err != nil {
		return err
	}
	devs, err := LoadDevices()
	if err != nil {
		return err
	}
	devList, err := devs.List()
	if err != nil {
		return fmt.Errorf("read the paired devices: %w", err)
	}
	plain, err := json.Marshal(exportBundle{Seed: base64.StdEncoding.EncodeToString(key.Seed()), Devices: devList})
	if err != nil {
		return err
	}
	salt := make([]byte, 16)
	nonce := make([]byte, chacha20poly1305.NonceSize)
	if _, err := rand.Read(salt); err != nil {
		return err
	}
	if _, err := rand.Read(nonce); err != nil {
		return err
	}
	aead, err := exportAEAD(pass, salt)
	if err != nil {
		return err
	}
	f := exportFile{V: 1, KDF: "scrypt", N: exportN, R: exportR, P: exportP,
		Salt: base64.StdEncoding.EncodeToString(salt), Nonce: base64.StdEncoding.EncodeToString(nonce),
		Box: base64.StdEncoding.EncodeToString(aead.Seal(nil, nonce, plain, []byte(exportAD)))}
	b, err := json.Marshal(f)
	if err != nil {
		return err
	}
	_, err = w.Write(append(b, '\n'))
	return err
}

func exportAEAD(pass, salt []byte) (cipher.AEAD, error) {
	k, err := scrypt.Key(pass, salt, exportN, exportR, exportP, chacha20poly1305.KeySize)
	if err != nil {
		return nil, err
	}
	return chacha20poly1305.New(k)
}

// ImportKey reads a file written by ExportKey and makes its key and devices
// this supporter's. If a different key is already here, it returns
// ErrKeyExists unless force is set, which replaces the key and the devices.
// The same key is kept and the devices are added to the ones here.
func ImportKey(r io.Reader, pass []byte, force bool) error {
	raw, err := io.ReadAll(io.LimitReader(r, 1<<20))
	if err != nil {
		return err
	}
	var f exportFile
	if err := json.Unmarshal(raw, &f); err != nil {
		return fmt.Errorf("not a supporter key file: %w", err)
	}
	if f.V != 1 || f.KDF != "scrypt" || f.N != exportN || f.R != exportR || f.P != exportP {
		return errors.New("not a supporter key file (unknown format)")
	}
	salt, err1 := base64.StdEncoding.DecodeString(f.Salt)
	nonce, err2 := base64.StdEncoding.DecodeString(f.Nonce)
	box, err3 := base64.StdEncoding.DecodeString(f.Box)
	if err1 != nil || err2 != nil || err3 != nil || len(nonce) != chacha20poly1305.NonceSize {
		return errors.New("not a supporter key file (damaged)")
	}
	aead, err := exportAEAD(pass, salt)
	if err != nil {
		return err
	}
	plain, err := aead.Open(nil, nonce, box, []byte(exportAD))
	if err != nil {
		return ErrWrongPassphrase
	}
	var bundle exportBundle
	if err := json.Unmarshal(plain, &bundle); err != nil {
		return fmt.Errorf("not a supporter key file: %w", err)
	}
	seed, err := base64.StdEncoding.DecodeString(bundle.Seed)
	if err != nil || len(seed) != ed25519.SeedSize {
		return errors.New("not a supporter key file (bad key)")
	}
	newKey := ed25519.NewKeyFromSeed(seed)
	have, err := loadKey()
	switch {
	case errors.Is(err, fs.ErrNotExist):
		have = nil
	case err != nil && !force:
		return err // unreadable: don't overwrite it unasked
	case err != nil:
		have = nil
	}
	same := have != nil && bytes.Equal(have, newKey)
	if have != nil && !same && !force {
		return ErrKeyExists
	}
	if !same {
		if _, err := writeKey(seed, true); err != nil {
			return err
		}
	}
	return mergeDevices(bundle.Devices, !same)
}

// CleanPCName makes a name the supporter gave a PC fit to show and store:
// control characters and format characters (such as the bidirectional
// overrides) are dropped, spaces are trimmed and it is cut to 40 characters.
// A name with nothing left is an error.
func CleanPCName(s string) (string, error) {
	s = strings.Map(func(r rune) rune {
		if r == utf8.RuneError || !unicode.IsGraphic(r) {
			return -1
		}
		return r
	}, s)
	s = strings.TrimSpace(s)
	if r := []rune(s); len(r) > 40 {
		s = strings.TrimSpace(string(r[:40]))
	}
	if s == "" {
		return "", errors.New("the PC name is empty")
	}
	return s, nil
}

// rename replaces newpath with oldpath. A reader in another process can
// hold the file open for a moment (on Windows that makes the rename fail),
// so it tries a few times.
func rename(oldpath, newpath string) (err error) {
	for i := 0; i < 10; i++ {
		if err = os.Rename(oldpath, newpath); err == nil {
			return nil
		}
		time.Sleep(20 * time.Millisecond)
	}
	return err
}
