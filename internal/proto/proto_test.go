package proto

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"reflect"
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

func TestPairMessagesRoundTrip(t *testing.T) {
	key := bytes.Repeat([]byte{7}, 32)
	b, err := Encode(TPairRequest, "p1", PairRequest{PCName: "Müller office", SupporterKey: key, Note: "updates"})
	if err != nil {
		t.Fatal(err)
	}
	env, err := Decode(b)
	if err != nil {
		t.Fatal(err)
	}
	if env.Type != "pair_request" || env.ID != "p1" {
		t.Fatalf("envelope = %+v", env)
	}
	var req PairRequest
	if err := json.Unmarshal(env.Body, &req); err != nil {
		t.Fatal(err)
	}
	if req.PCName != "Müller office" || !bytes.Equal(req.SupporterKey, key) || req.Note != "updates" {
		t.Fatalf("pair_request = %+v", req)
	}
	if !strings.Contains(string(env.Body), `"pc_name"`) || !strings.Contains(string(env.Body), `"supporter_key"`) {
		t.Fatalf("pair_request body %s lacks its wire names", env.Body)
	}

	devKey := bytes.Repeat([]byte{9}, 32)
	b, err = Encode(TPairResult, "p1", PairResult{Allowed: true, DeviceID: "0123456789abcdef0123456789abcdef", DeviceKey: devKey, ScreenAway: true})
	if err != nil {
		t.Fatal(err)
	}
	if env, err = Decode(b); err != nil {
		t.Fatal(err)
	}
	if env.Type != "pair_result" {
		t.Fatalf("type = %q", env.Type)
	}
	var res PairResult
	if err := json.Unmarshal(env.Body, &res); err != nil {
		t.Fatal(err)
	}
	if !res.Allowed || res.DeviceID != "0123456789abcdef0123456789abcdef" || !bytes.Equal(res.DeviceKey, devKey) || !res.ScreenAway {
		t.Fatalf("pair_result = %+v", res)
	}
	for _, name := range []string{`"allowed"`, `"device_id"`, `"device_key"`, `"screen_away"`} {
		if !strings.Contains(string(env.Body), name) {
			t.Fatalf("pair_result body %s lacks %s", env.Body, name)
		}
	}

	// A refusal carries nothing but allowed:false.
	if b, err = json.Marshal(PairResult{}); err != nil || string(b) != `{"allowed":false}` {
		t.Fatalf("refusal = %s, %v", b, err)
	}
}

func TestHelloPermanentFieldsRoundTrip(t *testing.T) {
	in := Hello{
		Computer: "PC-OMA", User: `NT AUTHORITY\SYSTEM`, OSVersion: "Windows 11", Lang: "de", Mode: ModeAuto,
		Permanent:   true,
		ConsoleUser: &ConsoleUser{Name: `PC-OMA\oma`, SID: "S-1-5-21-1-2-3-1001", Profile: `C:\Users\oma`},
		Locked:      true,
		IdleSec:     -1,
		ScreenAway:  true,
	}
	b, err := json.Marshal(in)
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{`"permanent":true`, `"console_user":{"name":`, `"sid":`, `"profile":`, `"locked":true`, `"idle_sec":-1`, `"screen_away":true`} {
		if !strings.Contains(string(b), name) {
			t.Fatalf("hello %s lacks %s", b, name)
		}
	}
	var out Hello
	if err := json.Unmarshal(b, &out); err != nil {
		t.Fatal(err)
	}
	if out.ConsoleUser == nil || *out.ConsoleUser != *in.ConsoleUser {
		t.Fatalf("console user = %+v", out.ConsoleUser)
	}
	out.ConsoleUser = in.ConsoleUser
	if !reflect.DeepEqual(out, in) {
		t.Fatalf("round trip = %+v, want %+v", out, in)
	}

	// A one-time session's hello has none of the new fields; nobody logged
	// in is a missing console_user.
	b, err = json.Marshal(Hello{Computer: "PC", Mode: ModeSupervised})
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"permanent", "console_user", "locked", "idle_sec", "screen_away"} {
		if strings.Contains(string(b), name) {
			t.Fatalf("one-time hello %s has %s", b, name)
		}
	}
	out = Hello{}
	if err := json.Unmarshal([]byte(`{"computer":"PC","permanent":true,"idle_sec":12}`), &out); err != nil {
		t.Fatal(err)
	}
	if out.ConsoleUser != nil || out.IdleSec != 12 || !out.Permanent {
		t.Fatalf("hello = %+v", out)
	}
}

func TestPermanentTexts(t *testing.T) {
	for got, want := range map[string]string{
		ErrPCBusy:           "someone else is connected to this PC",
		ErrDataFolderUnsafe: `the RemoteHelp data folder on this PC is not safe to use: %ProgramData%\RemoteHelp`,
		ErrSessionLock:      "this PC could not check whether another session is running",
		ErrNobodyLoggedIn:   "nobody is logged in",
		ErrScreenLocked:     "the screen is locked",
		ErrNobodyAtPC:       "nobody is at the PC",
		ReasonEndedAtPC:     "ended at the PC",
		ReasonTurnedOff:     "permanent access turned off",
	} {
		if got != want {
			t.Errorf("%q, want %q", got, want)
		}
	}
}

func TestHelloHas(t *testing.T) {
	// A helper from before version 1.0 lists no capabilities: it has the M2
	// set, and nothing newer.
	var old Hello
	for _, c := range []string{CapCancel, CapSetMode, CapFiles, CapScreenshot, CapSystemInfo} {
		if !old.Has(c) {
			t.Errorf("hello without caps lacks %q", c)
		}
	}
	for _, c := range []string{CapPermanentSetup, CapPermanent, "", "made_up"} {
		if old.Has(c) {
			t.Errorf("hello without caps has %q", c)
		}
	}

	// An explicit list is taken as it is.
	h := Hello{Computer: "PC", Version: "1.4.0", Caps: []string{CapFiles, CapPermanentSetup}}
	for c, want := range map[string]bool{CapFiles: true, CapPermanentSetup: true, CapCancel: false, CapScreenshot: false, CapPermanent: false} {
		if got := h.Has(c); got != want {
			t.Errorf("Has(%q) = %v, want %v", c, got, want)
		}
	}

	b, err := json.Marshal(h)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(b), `"version":"1.4.0"`) || !strings.Contains(string(b), `"caps":["files","permanent_setup"]`) {
		t.Fatalf("hello = %s", b)
	}
	var out Hello
	if err := json.Unmarshal(b, &out); err != nil {
		t.Fatal(err)
	}
	if out.Version != "1.4.0" || len(out.Caps) != 2 || !out.Has(CapPermanentSetup) || out.Has(CapCancel) {
		t.Fatalf("round trip = %+v", out)
	}

	// An old hello has neither field.
	if b, _ := json.Marshal(Hello{Computer: "PC"}); strings.Contains(string(b), `"version"`) || strings.Contains(string(b), `"caps"`) {
		t.Fatalf("hello without version and caps = %s", b)
	}
	if len(LegacyCaps) != 5 {
		t.Fatalf("LegacyCaps = %q", LegacyCaps)
	}
}
