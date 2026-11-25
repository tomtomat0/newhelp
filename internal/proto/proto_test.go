package proto

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"strings"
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

func TestWriteHash(t *testing.T) {
	// SHA-256 of "write_file\x00C:\a.txt\x00" + hex(SHA-256("hi")).
	const want = "ee9a735258018a186c935a0eb6a54f02b5c897b048c09e60db04c373c17e00f6"
	got := WriteHash(`C:\a.txt`, []byte("hi"))
	if got != want {
		t.Fatalf("WriteHash = %q, want %q", got, want)
	}
	for name, other := range map[string]string{
		"other path": WriteHash(`C:\b.txt`, []byte("hi")),
		"other data": WriteHash(`C:\a.txt`, []byte("ho")),
		"no data":    WriteHash(`C:\a.txt`, nil),
		"ScriptHash": ScriptHash("hi"),
	} {
		if other == got {
			t.Errorf("%s gives the same hash", name)
		}
	}
	// The separator keeps path and data apart: moving a byte across it changes the hash.
	if WriteHash("ab", []byte("c")) == WriteHash("a", []byte("bc")) {
		t.Error("path and data run together")
	}
}

func TestFileDataRoundTrip(t *testing.T) {
	in := FileData{Path: `C:\x.bin`, Size: 300, Offset: 4, Data: []byte{0, 1, 0xff, '"', '\n'}, EOF: true}
	b, err := Encode(TFileData, "f1", in)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(b), `"data":"AAH/Igo="`) {
		t.Fatalf("data is not base64 in %s", b)
	}
	env, err := Decode(b)
	if err != nil {
		t.Fatal(err)
	}
	var out FileData
	if err := json.Unmarshal(env.Body, &out); err != nil {
		t.Fatal(err)
	}
	if env.Type != TFileData || out.Path != in.Path || out.Size != in.Size || out.Offset != in.Offset ||
		!bytes.Equal(out.Data, in.Data) || out.EOF != in.EOF {
		t.Fatalf("round trip = %s %+v, want %+v", env.Type, out, in)
	}
}

func TestEncodeDecodeSetMode(t *testing.T) {
	for _, c := range []struct {
		typ  string
		body any
	}{
		{TSetMode, SetMode{Mode: ModeSupervised}},
		{TModeSet, ModeSet{Mode: ModeSupervised}},
	} {
		b, err := Encode(c.typ, "r7", c.body)
		if err != nil {
			t.Fatal(err)
		}
		env, err := Decode(b)
		if err != nil || env.Type != c.typ || env.ID != "r7" {
			t.Fatalf("Decode(%s) = %+v, %v", b, env, err)
		}
		if string(env.Body) != `{"mode":"supervised"}` {
			t.Fatalf("%s body = %s", c.typ, env.Body)
		}
	}
	var sm SetMode
	if err := json.Unmarshal([]byte(`{"mode":"supervised"}`), &sm); err != nil || sm.Mode != ModeSupervised {
		t.Fatalf("SetMode = %+v, %v", sm, err)
	}
	var ms ModeSet
	if err := json.Unmarshal([]byte(`{"mode":"supervised"}`), &ms); err != nil || ms.Mode != ModeSupervised {
		t.Fatalf("ModeSet = %+v, %v", ms, err)
	}
	// cancel carries only the ID of the request to stop.
	b, err := Encode(TCancel, "r3", nil)
	if err != nil || string(b) != `{"type":"cancel","id":"r3"}` {
		t.Fatalf("cancel = %s, %v", b, err)
	}
}
