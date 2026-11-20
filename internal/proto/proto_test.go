package proto

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"testing"
)

func TestEncodeDecodeRun(t *testing.T) {
	in := Run{Script: "Get-Date", TimeoutSec: 30}
	b, err := Encode(TRun, "r1", in)
	if err != nil {
		t.Fatal(err)
	}
	env, err := Decode(b)
	if err != nil {
		t.Fatal(err)
	}
	if env.Type != TRun || env.ID != "r1" {
		t.Fatalf("envelope = %+v", env)
	}
	var out Run
	if err := json.Unmarshal(env.Body, &out); err != nil {
		t.Fatal(err)
	}
	if out != in {
		t.Fatalf("round trip = %+v, want %+v", out, in)
	}
}

func TestEncodeNoBody(t *testing.T) {
	b, err := Encode(TDenied, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if string(b) != `{"type":"denied"}` {
		t.Fatalf("encoded = %s", b)
	}
}

func TestDecodeRejects(t *testing.T) {
	for _, s := range []string{``, `not json`, `{}`, `{"type":""}`} {
		if _, err := Decode([]byte(s)); err == nil {
			t.Errorf("Decode(%q) succeeded, want error", s)
		}
	}
}

func TestParseCode(t *testing.T) {
	tests := []struct {
		in              string
		channel, secret string
		ok              bool
	}{
		{"4829 1355", "4829", "1355", true},
		{"4829-1355", "4829", "1355", true},
		{"48291355", "4829", "1355", true},
		{"4829 135", "", "", false},
		{"abcd 1355", "", "", false},
		{"4829 13555", "", "", false},
		{"", "", "", false},
	}
	for _, tt := range tests {
		ch, sec, err := ParseCode(tt.in)
		if tt.ok {
			if err != nil || ch != tt.channel || sec != tt.secret {
				t.Errorf("ParseCode(%q) = %q, %q, %v; want %q, %q", tt.in, ch, sec, err, tt.channel, tt.secret)
			}
		} else if err == nil {
			t.Errorf("ParseCode(%q) = %q, %q; want error", tt.in, ch, sec)
		}
	}
}

func TestFormatCode(t *testing.T) {
	if got := FormatCode("4829", "1355"); got != "4829 1355" {
		t.Fatalf("FormatCode = %q", got)
	}
}

func TestNewSecret(t *testing.T) {
	for range 50 {
		s := NewSecret()
		if len(s) != 4 {
			t.Fatalf("NewSecret() = %q, want 4 digits", s)
		}
		for _, r := range s {
			if r < '0' || r > '9' {
				t.Fatalf("NewSecret() = %q, want 4 digits", s)
			}
		}
	}
}

func TestScriptHash(t *testing.T) {
	sum := sha256.Sum256([]byte("Get-Date"))
	want := hex.EncodeToString(sum[:])
	if got := ScriptHash("Get-Date"); got != want {
		t.Fatalf("ScriptHash = %q, want %q", got, want)
	}
}
