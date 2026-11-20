package relay

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestAccountsAddVerify(t *testing.T) {
	path := filepath.Join(t.TempDir(), "accounts.json")
	acc, err := LoadAccounts(path) // missing file = empty
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := acc.Verify("anything"); ok {
		t.Fatal("empty account list verified a token")
	}

	token, err := acc.Add("Tom")
	if err != nil {
		t.Fatal(err)
	}
	if name, ok := acc.Verify(token); !ok || name != "Tom" {
		t.Fatalf("Verify(token) = %q, %v; want Tom, true", name, ok)
	}
	if _, ok := acc.Verify(token + "x"); ok {
		t.Fatal("wrong token verified")
	}
	if _, ok := acc.Verify(""); ok {
		t.Fatal("empty token verified")
	}
	if _, err := acc.Add("Tom"); err == nil {
		t.Fatal("duplicate name accepted")
	}

	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(raw), token) {
		t.Fatal("accounts file contains the token itself")
	}

	reloaded, err := LoadAccounts(path)
	if err != nil {
		t.Fatal(err)
	}
	if name, ok := reloaded.Verify(token); !ok || name != "Tom" {
		t.Fatalf("after reload Verify(token) = %q, %v; want Tom, true", name, ok)
	}
}
