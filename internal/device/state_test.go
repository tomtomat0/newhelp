package device

import (
	"bytes"
	"testing"
)

func TestNewIdentity(t *testing.T) {
	id1, k1, err := NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	id2, k2, err := NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	if len(id1) != 32 || len(k1) != 64 {
		t.Fatalf("id %q (%d), key %d bytes", id1, len(id1), len(k1))
	}
	for _, c := range id1 {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			t.Fatalf("id %q is not lowercase hex", id1)
		}
	}
	if id1 == id2 || bytes.Equal(k1, k2) {
		t.Fatal("two identities are equal")
	}
	if _, err := ParseID(id1); err != nil {
		t.Fatal(err)
	}
	for _, bad := range []string{"", "xyz", id1[:31], id1 + "0", "ABCDEF0123456789ABCDEF0123456789"} {
		if _, err := ParseID(bad); err == nil {
			t.Errorf("ParseID(%q) accepted", bad)
		}
	}
}
