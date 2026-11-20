package relay

import (
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
)

// Accounts is the relay's list of supporter accounts, kept in a JSON file.
// Only a SHA-256 hash of each token is stored, never the token itself.
type Accounts struct {
	mu   sync.Mutex
	path string
	list []account
}

type account struct {
	Name      string `json:"name"`
	TokenHash string `json:"token_sha256"` // hex
}

type accountsFile struct {
	Accounts []account `json:"accounts"`
}

// LoadAccounts reads the account list from path. A missing file yields an
// empty list that Add will create.
func LoadAccounts(path string) (*Accounts, error) {
	a := &Accounts{path: path}
	raw, err := os.ReadFile(path)
	if errors.Is(err, os.ErrNotExist) {
		return a, nil
	}
	if err != nil {
		return nil, err
	}
	var f accountsFile
	if err := json.Unmarshal(raw, &f); err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	a.list = f.Accounts
	return a, nil
}

// Add creates an account called name and saves the file. It returns the new
// token, which is shown once and cannot be recovered later.
func (a *Accounts) Add(name string) (string, error) {
	name = strings.TrimSpace(name)
	if name == "" {
		return "", errors.New("account name is empty")
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	for _, acc := range a.list {
		if acc.Name == name {
			return "", fmt.Errorf("account %q already exists", name)
		}
	}
	var b [32]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	token := base64.RawURLEncoding.EncodeToString(b[:])
	list := append(a.list[:len(a.list):len(a.list)], account{Name: name, TokenHash: hashToken(token)})
	if err := save(a.path, list); err != nil {
		return "", err
	}
	a.list = list
	return token, nil
}

// Verify returns the name of the account the token belongs to.
func (a *Accounts) Verify(token string) (string, bool) {
	if token == "" {
		return "", false
	}
	h := []byte(hashToken(token))
	a.mu.Lock()
	defer a.mu.Unlock()
	name, found := "", false
	for _, acc := range a.list { // no early exit: time does not depend on the match position
		if subtle.ConstantTimeCompare(h, []byte(acc.TokenHash)) == 1 {
			name, found = acc.Name, true
		}
	}
	return name, found
}

func hashToken(token string) string {
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:])
}

// save writes the list to a temporary file and renames it over path, so a
// crash never leaves a half-written account file.
func save(path string, list []account) error {
	raw, err := json.MarshalIndent(accountsFile{Accounts: list}, "", "  ")
	if err != nil {
		return err
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, append(raw, '\n'), 0o600); err != nil {
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		os.Remove(tmp)
		return err
	}
	return nil
}
