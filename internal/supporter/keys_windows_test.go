package supporter

import (
	"bytes"
	"encoding/base64"
	"encoding/hex"
	"os"
	"testing"

	"github.com/tomtomat0/newhelp/internal/device"
)

// TestKeyFileProtected: the key file holds neither the seed nor its base64
// or hex form, and unwrapping it with DPAPI (user scope) gives the seed.
func TestKeyFileProtected(t *testing.T) {
	appdata(t)
	key, err := LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	raw, err := os.ReadFile(KeyPath())
	if err != nil {
		t.Fatal(err)
	}
	seed := key.Seed()
	for _, enc := range [][]byte{seed, []byte(base64.StdEncoding.EncodeToString(seed)), []byte(base64.RawStdEncoding.EncodeToString(seed)),
		[]byte(base64.URLEncoding.EncodeToString(seed)), []byte(hex.EncodeToString(seed))} {
		if bytes.Contains(raw, enc) {
			t.Fatal("the key file holds the seed in the clear")
		}
	}
	got, err := device.UserDPAPI().Unprotect(raw)
	if err != nil || !bytes.Equal(got, seed) {
		t.Fatalf("DPAPI unprotect of the file: %v", err)
	}
}
