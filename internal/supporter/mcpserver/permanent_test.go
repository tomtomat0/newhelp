package mcpserver

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

type testPC struct {
	id  string
	raw [16]byte
	pub ed25519.PublicKey
	key ed25519.PrivateKey
}

func newPC(t *testing.T) testPC {
	t.Helper()
	pub, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	pc := testPC{pub: pub, key: key}
	rand.Read(pc.raw[:])
	pc.id = hex.EncodeToString(pc.raw[:])
	return pc
}

// pairFn is a helper Deps.Pair that answers as pc.
func pairFn(pc testPC, allowed bool) func(context.Context, string, proto.PairRequest) (proto.PairResult, error) {
	return func(context.Context, string, proto.PairRequest) (proto.PairResult, error) {
		return proto.PairResult{Allowed: allowed, DeviceID: pc.id, DeviceKey: pc.pub, ScreenAway: true}, nil
	}
}

type allowUI struct {
	fakeUI
	allow bool
}

func (u allowUI) AskAllow(context.Context, string, proto.Mode) bool { return u.allow }

// runPC is a PC's service in miniature: its device connection and, for each
// session, the pinned handshake and helper.Serve. The person at the PC
// allows sessions if allow is set.
func runPC(t *testing.T, r *rig, pc testPC, info proto.Hello, allow bool) {
	t.Helper()
	k, err := supporter.LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	supporterKey := k.Public().(ed25519.PublicKey)
	ctx, cancel := context.WithCancel(context.Background())
	dc, err := relay.DialDevice(ctx, r.relayURL, pc.id, pc.key)
	if err != nil {
		cancel()
		t.Fatal(err)
	}
	done := make(chan struct{})
	go func() {
		defer close(done)
		for {
			token, err := dc.Next(ctx)
			if err != nil {
				return
			}
			conn, account, err := relay.DialDeviceSession(ctx, r.relayURL, token)
			if err != nil {
				continue
			}
			ch, err := secure.PinnedHandshake(ctx, conn, secure.RoleHelper, pc.raw, pc.key, supporterKey)
			if err != nil {
				conn.Close()
				continue
			}
			d := helper.Deps{Exec: fakeExec{}, Classify: fakeClassifier{ok: true}, UI: allowUI{allow: allow}, Info: info}
			helper.Serve(ctx, ch, account, d)
			ch.Close()
		}
	}()
	var once sync.Once
	t.Cleanup(func() {
		once.Do(func() {
			cancel()
			dc.Close()
			<-done
		})
	})
}

// paired is a rig with a PC paired as "Müller office" through the tool.
func paired(t *testing.T) (*rig, testPC) {
	t.Helper()
	pc := newPC(t)
	r := setupWith(t, config{devices: true, confirm: true, pair: pairFn(pc, true)})
	res := call(t, r.cs, "connect", map[string]any{"code": r.code})
	if res.IsError {
		t.Fatalf("connect: %s", text(res))
	}
	res = call(t, r.cs, "request_permanent_access", map[string]any{"session": "s1", "pc_name": "Müller office", "note": "backups"})
	if res.IsError {
		t.Fatalf("request_permanent_access: %s", text(res))
	}
	return r, pc
}

func TestRequestPermanentTool(t *testing.T) {
	pc := newPC(t)
	r := setupWith(t, config{devices: true, confirm: true, pair: pairFn(pc, true)})
	call(t, r.cs, "connect", map[string]any{"code": r.code})
	res := call(t, r.cs, "request_permanent_access", map[string]any{"session": "s1", "pc_name": "Müller office", "note": "backups"})
	if res.IsError {
		t.Fatalf("error: %s", text(res))
	}
	want := `Permanent access set up as "Müller office" (device ` + pc.id + `). Screen view while away: allowed. Connect later with connect("Müller office").`
	if got := text(res); got != want {
		t.Fatalf("text = %q\nwant   %q", got, want)
	}
	var out struct {
		ID         string `json:"id"`
		Name       string `json:"name"`
		ScreenAway bool   `json:"screen_away"`
	}
	structured(t, res, &out)
	if out.ID != pc.id || out.Name != "Müller office" || !out.ScreenAway {
		t.Fatalf("structured = %+v", out)
	}
	r.approver.mu.Lock()
	defer r.approver.mu.Unlock()
	if len(r.approver.perms) != 1 || r.approver.perms[0].PCName != "Müller office" || r.approver.perms[0].Note != "backups" {
		t.Errorf("supporter asked %+v", r.approver.perms)
	}
}

func TestRequestPermanentToolErrors(t *testing.T) {
	pc := newPC(t)
	for _, tc := range []struct {
		name string
		cfg  config
		want string
	}{
		{"not confirmed", config{devices: true, confirm: false, pair: pairFn(pc, true)}, "The supporter did not confirm permanent access."},
		{"denied", config{devices: true, confirm: true, pair: pairFn(pc, false)}, "The helpee did not allow permanent access."},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := setupWith(t, tc.cfg)
			call(t, r.cs, "connect", map[string]any{"code": r.code})
			res := call(t, r.cs, "request_permanent_access", map[string]any{"session": "s1", "pc_name": "X"})
			if !res.IsError || text(res) != tc.want {
				t.Fatalf("got %v %q, want %q", res.IsError, text(res), tc.want)
			}
		})
	}
	r := setupWith(t, config{devices: true})
	res := call(t, r.cs, "request_permanent_access", map[string]any{"session": "s9", "pc_name": "X"})
	if !res.IsError || text(res) != "Unknown session s9." {
		t.Fatalf("unknown session: %v %q", res.IsError, text(res))
	}
}

func TestPermanentResultText(t *testing.T) {
	d := supporter.Device{ID: strings.Repeat("ab", 16), Name: "PC"}
	stale := &supporter.StaleRegistrationError{ID: "oldid", Err: context.Canceled}
	note := "Note: the old registration oldid could not be removed at the relay; ask the human supporter to run `supporter devices remove oldid`."
	// A bare stale registration: the pairing worked.
	got, isErr := permanentResult(d, true, stale)
	if isErr || !strings.HasPrefix(got, `Permanent access set up as "PC"`) || !strings.HasSuffix(got, note) {
		t.Errorf("bare stale: %v %q", isErr, got)
	}
	// Joined with another error: the pairing failed.
	got, isErr = permanentResult(d, true, errors.Join(context.DeadlineExceeded, stale))
	if !isErr || strings.HasPrefix(got, "Permanent access set up") || !strings.HasSuffix(got, note) {
		t.Errorf("joined stale: %v %q", isErr, got)
	}
	// No error.
	got, isErr = permanentResult(d, false, nil)
	if isErr || !strings.Contains(got, "Screen view while away: not allowed.") {
		t.Errorf("plain: %v %q", isErr, got)
	}
}

func TestListDevicesTool(t *testing.T) {
	r := setupWith(t, config{devices: true})
	res := call(t, r.cs, "list_devices", map[string]any{})
	if res.IsError || text(res) != "No PCs with permanent access." {
		t.Fatalf("empty: %v %q", res.IsError, text(res))
	}
	var empty struct {
		Devices []map[string]any `json:"devices"`
	}
	structured(t, res, &empty)
	if empty.Devices == nil {
		t.Error("structured devices is null, want []")
	}

	r, pc := paired(t)
	res = call(t, r.cs, "list_devices", map[string]any{})
	if res.IsError {
		t.Fatalf("list_devices: %s", text(res))
	}
	if got, want := text(res), "Müller office  offline  "+pc.id; got != want {
		t.Fatalf("offline text = %q, want %q", got, want)
	}
	runPC(t, r, pc, proto.Hello{Computer: "MUELLER-PC", Permanent: true, IdleSec: -1}, true)
	var out struct {
		Devices []struct {
			ID         string    `json:"id"`
			Name       string    `json:"name"`
			Online     bool      `json:"online"`
			LastSeen   time.Time `json:"last_seen"`
			Registered bool      `json:"registered"`
		} `json:"devices"`
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		res = call(t, r.cs, "list_devices", map[string]any{})
		out.Devices = nil
		structured(t, res, &out)
		if len(out.Devices) == 1 && out.Devices[0].Online || time.Now().After(deadline) {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if len(out.Devices) != 1 || !out.Devices[0].Online || !out.Devices[0].Registered || out.Devices[0].Name != "Müller office" || out.Devices[0].ID != pc.id {
		t.Fatalf("structured = %+v", out)
	}
	if got, want := text(res), "Müller office  online  "+pc.id; got != want {
		t.Fatalf("online text = %q, want %q", got, want)
	}

	// A device only the relay lists.
	other := newPC(t)
	api := relay.API{BaseURL: r.relayURL, Token: r.token}
	if err := api.RegisterDevice(context.Background(), other.id, other.pub, "Old PC"); err != nil {
		t.Fatal(err)
	}
	res = call(t, r.cs, "list_devices", map[string]any{})
	want := "Old PC  relay only (no key on this PC; remove with supporter devices remove " + other.id + ")  " + other.id
	if !strings.Contains(text(res), want) {
		t.Fatalf("relay-only text = %q, want it to contain %q", text(res), want)
	}
}

func TestConnectToolPermanentFields(t *testing.T) {
	r, pc := paired(t)
	runPC(t, r, pc, proto.Hello{
		Computer: "MUELLER-PC", OSVersion: "Windows 11", Lang: "de", Permanent: true, Locked: true, IdleSec: 600, ScreenAway: true,
		ConsoleUser: &proto.ConsoleUser{Name: `MUELLER-PC\anna`, SID: "S-1-5-21-1-2-3-1001", Profile: `C:\Users\anna`},
	}, true)
	res := call(t, r.cs, "connect", map[string]any{"code": "müller OFFICE"})
	if res.IsError {
		t.Fatalf("connect by name: %s", text(res))
	}
	got := text(res)
	for _, want := range []string{
		"Permanent session: scripts run as SYSTEM, so HKCU and $env:USERPROFILE are SYSTEM's. ",
		`Logged in: MUELLER-PC\anna (SID S-1-5-21-1-2-3-1001, profile C:\Users\anna; screen locked; idle 10 min). Use Registry::HKEY_USERS\S-1-5-21-1-2-3-1001 for their registry.`,
		"Screen view while away: allowed.",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("text %q lacks %q", got, want)
		}
	}
	var out struct {
		Permanent   bool `json:"permanent"`
		ConsoleUser *struct {
			Name    string `json:"name"`
			SID     string `json:"sid"`
			Profile string `json:"profile"`
		} `json:"console_user"`
		Locked     bool  `json:"locked"`
		IdleSec    int64 `json:"idle_sec"`
		ScreenAway bool  `json:"screen_away"`
	}
	structured(t, res, &out)
	if !out.Permanent || out.ConsoleUser == nil || out.ConsoleUser.SID != "S-1-5-21-1-2-3-1001" || out.ConsoleUser.Profile != `C:\Users\anna` || !out.Locked || out.IdleSec != 600 || !out.ScreenAway {
		t.Fatalf("structured = %+v", out)
	}
}

func TestConnectToolNobodyLoggedIn(t *testing.T) {
	r, pc := paired(t)
	runPC(t, r, pc, proto.Hello{Computer: "MUELLER-PC", Permanent: true, IdleSec: -1}, true)
	res := call(t, r.cs, "connect", map[string]any{"code": pc.id})
	if res.IsError {
		t.Fatalf("connect by ID: %s", text(res))
	}
	got := text(res)
	if !strings.Contains(got, "Permanent session: scripts run as SYSTEM") || !strings.Contains(got, "Nobody is logged in.") ||
		!strings.Contains(got, "Screen view while away: not allowed.") || strings.Contains(got, "Logged in:") {
		t.Errorf("text = %q", got)
	}
}

func TestConnectToolIdleUnknown(t *testing.T) {
	r, pc := paired(t)
	runPC(t, r, pc, proto.Hello{Computer: "P", Permanent: true, IdleSec: -1,
		ConsoleUser: &proto.ConsoleUser{Name: "anna", SID: "S-1-5-21-9", Profile: `C:\Users\anna`}}, true)
	res := call(t, r.cs, "connect", map[string]any{"code": "Müller office"})
	if res.IsError || !strings.Contains(text(res), "screen unlocked; idle unknown)") {
		t.Fatalf("text = %q", text(res))
	}
}

func TestConnectDeviceErrors(t *testing.T) {
	r, pc := paired(t)
	// Offline: nothing runs the PC.
	res := call(t, r.cs, "connect", map[string]any{"code": "Müller office"})
	if want := "Müller office is offline. The PC must be switched on and connected to the internet."; !res.IsError || text(res) != want {
		t.Fatalf("offline: %v %q", res.IsError, text(res))
	}
	// Unknown name.
	res = call(t, r.cs, "connect", map[string]any{"code": "Nowhere"})
	if want := `Unknown PC "Nowhere". Known: Müller office.`; !res.IsError || text(res) != want {
		t.Fatalf("unknown: %v %q", res.IsError, text(res))
	}
	// The person at the PC says no.
	runPC(t, r, pc, proto.Hello{Computer: "P", Permanent: true, IdleSec: -1}, false)
	res = call(t, r.cs, "connect", map[string]any{"code": "Müller office"})
	if want := "The person at the PC did not allow the session (they ended a session less than an hour ago)."; !res.IsError || text(res) != want {
		t.Fatalf("denied: %v %q", res.IsError, text(res))
	}
}
