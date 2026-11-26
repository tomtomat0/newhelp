package install_test

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
	"github.com/tomtomat0/newhelp/internal/proto"
)

var now = time.Date(2026, 11, 26, 9, 30, 0, 0, time.UTC)

// pairFixture is a PairDeps over the fakes whose Ask and Forget record
// what they got.
type pairFixture struct {
	sys   *installtest.System
	store *memStore
	deps  install.PairDeps

	mu      sync.Mutex
	asked   []install.Question
	forgot  []device.State
	allow   bool
	screen  bool
	askHook func(ctx context.Context)
}

func newPair(t *testing.T) *pairFixture {
	t.Helper()
	f := &pairFixture{sys: installtest.New(), allow: true}
	f.store = &memStore{sys: f.sys}
	f.deps = install.PairDeps{
		Sys: f.sys, Store: f.store, Self: self, Version: "0.0.0", RelayURL: "wss://relay.test", Lang: "de",
		Ask: func(ctx context.Context, q install.Question) (bool, bool) {
			f.mu.Lock()
			f.asked = append(f.asked, q)
			hook := f.askHook
			f.mu.Unlock()
			if hook != nil {
				hook(ctx)
			}
			return f.allow, f.screen
		},
		Forget: func(ctx context.Context, st device.State) error {
			if _, ok := ctx.Deadline(); !ok {
				t.Error("Forget without a deadline")
			}
			f.mu.Lock()
			f.forgot = append(f.forgot, st)
			f.mu.Unlock()
			return nil
		},
		Now: func() time.Time { return now },
	}
	return f
}

func supporterKey(t *testing.T) ed25519.PublicKey {
	t.Helper()
	pub, _, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	return pub
}

// paired stores a state paired with key under name.
func (f *pairFixture) paired(t *testing.T, name string, key ed25519.PublicKey) device.State {
	t.Helper()
	id, dk, err := device.NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	st := device.State{DeviceID: id, Key: dk, RelayURL: "wss://old.relay", Lang: "en",
		Pairing:       &device.Pairing{SupporterName: name, SupporterKey: key, Paired: now.Add(-time.Hour)},
		LastClientEnd: now.Add(-time.Minute)}
	f.store.st = &st
	return st
}

func hasCall(calls []string, prefix string) bool {
	for _, c := range calls {
		if strings.HasPrefix(c, prefix) {
			return true
		}
	}
	return false
}

// checkSetUp checks that the PC was installed and set up for key.
func (f *pairFixture) checkSetUp(t *testing.T, res proto.PairResult, key ed25519.PublicKey, name string, screen bool) device.State {
	t.Helper()
	if !res.Allowed || res.ScreenAway != screen {
		t.Fatalf("result %+v", res)
	}
	if f.store.st == nil {
		t.Fatal("no state saved")
	}
	st := *f.store.st
	if st.DeviceID != res.DeviceID || !bytes.Equal(st.Key.Public().(ed25519.PublicKey), res.DeviceKey) {
		t.Errorf("result %s/%x does not match the state %s", res.DeviceID, res.DeviceKey, st.DeviceID)
	}
	want := device.Pairing{SupporterName: name, SupporterKey: key, ScreenAway: screen, Paired: now}
	if st.Pairing == nil || st.Pairing.SupporterName != want.SupporterName || !bytes.Equal(st.Pairing.SupporterKey, key) ||
		st.Pairing.ScreenAway != screen || !st.Pairing.Paired.Equal(now) {
		t.Errorf("pairing %+v, want %+v", st.Pairing, want)
	}
	if st.RelayURL != "wss://relay.test" || st.Lang != "de" || !st.LastClientEnd.IsZero() {
		t.Errorf("state %+v", st)
	}
	calls := f.sys.Calls()
	for _, c := range []string{"SameFile ", "SetUninstallEntry", "Store.Save", "CreateShortcut " + f.sys.StartMenu + `\` + turnOffDE, "StartService"} {
		if !hasCall(calls, c) {
			t.Errorf("no %q in %q", c, calls)
		}
	}
	if f.sys.State() != install.ServiceRunning {
		t.Errorf("service %v", f.sys.State())
	}
	return st
}

func TestPairFirstTime(t *testing.T) {
	f := newPair(t)
	key := supporterKey(t)
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "Müller office", SupporterKey: key, Note: "for the printer"})
	if err != nil {
		t.Fatal(err)
	}
	f.checkSetUp(t, res, key, "Anna", false)
	want := install.Question{Supporter: "Anna", PCName: "Müller office", Note: "for the printer"}
	if len(f.asked) != 1 || f.asked[0] != want {
		t.Errorf("asked %+v, want %+v", f.asked, want)
	}
	if len(f.forgot) != 0 {
		t.Errorf("forgot %+v", f.forgot)
	}
}

func TestPairSameSupporterReusesIdentity(t *testing.T) {
	f := newPair(t)
	f.screen = true
	key := supporterKey(t)
	old := f.paired(t, "Anna", key)
	res, err := install.Pair(context.Background(), f.deps, "Anna B.", proto.PairRequest{PCName: "Müller office", SupporterKey: key})
	if err != nil {
		t.Fatal(err)
	}
	st := f.checkSetUp(t, res, key, "Anna B.", true)
	if st.DeviceID != old.DeviceID || !st.Key.Equal(old.Key) {
		t.Errorf("identity changed: %s -> %s", old.DeviceID, st.DeviceID)
	}
	if len(f.asked) != 1 || f.asked[0].Replaces != "" {
		t.Errorf("asked %+v", f.asked)
	}
	if len(f.forgot) != 0 {
		t.Errorf("forgot %+v", f.forgot)
	}
}

func TestPairNewSupporterNewIdentity(t *testing.T) {
	f := newPair(t)
	old := f.paired(t, "Old Helper", supporterKey(t))
	key := supporterKey(t)
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "Müller office", SupporterKey: key})
	if err != nil {
		t.Fatal(err)
	}
	st := f.checkSetUp(t, res, key, "Anna", false)
	if st.DeviceID == old.DeviceID || st.Key.Equal(old.Key) {
		t.Error("identity reused for another supporter")
	}
	if len(f.asked) != 1 || f.asked[0].Replaces != "Old Helper" {
		t.Errorf("asked %+v", f.asked)
	}
	if len(f.forgot) != 1 || f.forgot[0].DeviceID != old.DeviceID || !f.forgot[0].Key.Equal(old.Key) || f.forgot[0].RelayURL != old.RelayURL {
		t.Errorf("forgot %+v, want the old state %s", f.forgot, old.DeviceID)
	}
}

func TestPairForgetFailsStillAllowed(t *testing.T) {
	f := newPair(t)
	f.paired(t, "Old Helper", supporterKey(t))
	f.deps.Forget = func(context.Context, device.State) error { return errors.New("relay down") }
	key := supporterKey(t)
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: key})
	if err != nil {
		t.Fatal(err)
	}
	f.checkSetUp(t, res, key, "Anna", false)
}

func TestPairDenied(t *testing.T) {
	f := newPair(t)
	f.allow, f.screen = false, true
	old := f.paired(t, "Old Helper", supporterKey(t))
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)})
	if err != nil {
		t.Fatal(err)
	}
	if res.Allowed || res.DeviceID != "" || res.DeviceKey != nil || res.ScreenAway {
		t.Errorf("result %+v", res)
	}
	if calls := f.sys.Calls(); len(calls) != 0 {
		t.Errorf("calls after a denial: %q", calls)
	}
	if f.store.st.DeviceID != old.DeviceID || f.store.st.Pairing.SupporterName != "Old Helper" || len(f.forgot) != 0 {
		t.Error("the old pairing changed")
	}
}

func TestPairAskTimeout(t *testing.T) {
	f := newPair(t)
	f.allow = false
	f.askHook = func(ctx context.Context) {
		dl, ok := ctx.Deadline()
		if !ok {
			t.Error("Ask without a deadline")
			return
		}
		if left := time.Until(dl); left > install.AskTimeout || left < install.AskTimeout-time.Minute {
			t.Errorf("Ask deadline in %v, want about %v", left, install.AskTimeout)
		}
	}
	if install.AskTimeout != 2*time.Minute {
		t.Errorf("AskTimeout = %v", install.AskTimeout)
	}
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)})
	if err != nil || res.Allowed {
		t.Errorf("res %+v, err %v", res, err)
	}
	if len(f.asked) != 1 {
		t.Errorf("asked %d times", len(f.asked))
	}
}

// TestPairCancelled: the supporter stops the request (ctx ends) while the
// helpee is asked: not allowed, no error, nothing changes, even if the
// dialog's answer comes in late as an Allow.
func TestPairCancelled(t *testing.T) {
	for _, late := range []bool{false, true} {
		f := newPair(t)
		ctx, cancel := context.WithCancel(context.Background())
		f.allow = late
		f.askHook = func(askCtx context.Context) {
			cancel()
			<-askCtx.Done()
		}
		res, err := install.Pair(ctx, f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)})
		if err != nil || res.Allowed {
			t.Errorf("late=%v: res %+v, err %v", late, res, err)
		}
		if calls := f.sys.Calls(); len(calls) != 0 {
			t.Errorf("late=%v: calls %q", late, calls)
		}
	}
}

func TestPairInstallFails(t *testing.T) {
	f := newPair(t)
	boom := errors.New("access denied")
	f.sys.Fail("CopyFile", boom)
	res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)})
	if !errors.Is(err, boom) || res.Allowed {
		t.Fatalf("res %+v, err %v", res, err)
	}
	if f.store.st != nil || hasCall(f.sys.Calls(), "Store.Save") {
		t.Error("state saved although the install failed")
	}
}

// callsAfter returns the calls after the last one that starts with prefix.
func callsAfter(calls []string, prefix string) []string {
	for i := len(calls) - 1; i >= 0; i-- {
		if strings.HasPrefix(calls[i], prefix) {
			return calls[i+1:]
		}
	}
	return nil
}

// TestPairEnableFails: when turning permanent access on fails after the
// new state was saved, Pair puts back what was there: no state and no
// service it made, or the old pairing (whose device ID is then not
// forgotten).
func TestPairEnableFails(t *testing.T) {
	boom := errors.New("scm says no")
	turnOff := func(f *pairFixture, name string) string { return f.sys.StartMenu + `\` + name + ".lnk" }

	t.Run("first pairing, create fails", func(t *testing.T) {
		f := newPair(t)
		f.sys.Fail("CreateService", boom)
		res, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)})
		if !errors.Is(err, boom) || res.Allowed {
			t.Fatalf("res %+v, err %v", res, err)
		}
		if f.store.st != nil {
			t.Errorf("state left behind: %+v", f.store.st)
		}
		want := []string{"Store.Delete", "RemoveFile " + turnOff(f, turnOffDE), "RemoveFile " + turnOff(f, turnOffEN)}
		if got := callsAfter(f.sys.Calls(), "CreateService"); !equal(got, want) {
			t.Errorf("rollback calls %q, want %q", got, want)
		}
		if len(f.sys.Shortcuts()) != 1 { // RemoteHelp.lnk from Install stays
			t.Errorf("shortcuts %v", f.sys.Shortcuts())
		}
	})

	t.Run("first pairing, start fails", func(t *testing.T) {
		f := newPair(t)
		f.sys.Fail("StartService", boom)
		if _, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)}); !errors.Is(err, boom) {
			t.Fatalf("err %v", err)
		}
		want := []string{"StopService", "DeleteService", "Store.Delete", "RemoveFile " + turnOff(f, turnOffDE), "RemoveFile " + turnOff(f, turnOffEN)}
		if got := callsAfter(f.sys.Calls(), "StartService"); !equal(got, want) {
			t.Errorf("rollback calls %q, want %q", got, want)
		}
		if f.store.st != nil || f.sys.State() != install.ServiceMissing {
			t.Errorf("state %+v, service %v", f.store.st, f.sys.State())
		}
	})

	t.Run("re-pairing, start fails", func(t *testing.T) {
		f := newPair(t)
		f.sys.Same = true
		f.sys.SetState(install.ServiceRunning)
		old := f.paired(t, "Old Helper", supporterKey(t)) // Lang "en", the new setup is "de"
		f.sys.Fail("StartService", boom)
		if _, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)}); !errors.Is(err, boom) {
			t.Fatalf("err %v", err)
		}
		if f.store.st == nil || f.store.st.DeviceID != old.DeviceID || !f.store.st.Key.Equal(old.Key) ||
			f.store.st.Pairing.SupporterName != "Old Helper" || f.store.st.Lang != "en" {
			t.Errorf("state %+v, want the old one back", f.store.st)
		}
		if len(f.forgot) != 0 {
			t.Errorf("old device forgotten: %+v", f.forgot)
		}
		calls := f.sys.Calls()
		if hasCall(calls, "DeleteService") || hasCall(calls, "CreateService") {
			t.Errorf("the existing service was touched: %q", calls)
		}
		rollback := callsAfter(calls, "StopService")[1:] // after the failed start
		want := []string{"Store.Save",
			"CreateShortcut " + turnOff(f, turnOffEN) + " " + exe(f.sys) + " agent --turn-off " + turnOffEN,
			"RemoveFile " + turnOff(f, turnOffDE),
			"Service", "StartService"}
		if !equal(rollback, want) {
			t.Errorf("rollback calls %q, want %q", rollback, want)
		}
		if sc := f.sys.Shortcuts(); len(sc) != 2 {
			t.Errorf("shortcuts %v, want RemoteHelp.lnk and the English turn-off entry", sc)
		}
	})

	t.Run("save fails", func(t *testing.T) {
		f := newPair(t)
		old := f.paired(t, "Old Helper", supporterKey(t))
		f.store.saveErr = boom
		if _, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: supporterKey(t)}); !errors.Is(err, boom) {
			t.Fatalf("err %v", err)
		}
		if got := callsAfter(f.sys.Calls(), "Store.Save"); len(got) != 0 {
			t.Errorf("calls after the failed save: %q", got)
		}
		if f.store.st.DeviceID != old.DeviceID || len(f.forgot) != 0 {
			t.Error("old state changed or forgotten")
		}
	})
}

func equal(a, b []string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

func TestPairBadSupporterKey(t *testing.T) {
	f := newPair(t)
	_, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "x", SupporterKey: make([]byte, 31)})
	if err == nil {
		t.Fatal("31-byte key accepted")
	}
	if len(f.asked) != 0 {
		t.Error("asked with a bad key")
	}
}

// TestPairSanitises: the supporter's name, pc_name and note are made
// printable and cut (80, 40 and 80 characters) before the helpee sees them,
// and the name is stored that way.
func TestPairSanitises(t *testing.T) {
	f := newPair(t)
	old := f.paired(t, "Old\x1b[2J ‮Helper", supporterKey(t))
	_ = old
	long := strings.Repeat("ä", 100)
	key := supporterKey(t)
	res, err := install.Pair(context.Background(), f.deps, "  Ev\x1b[31mil‮\r\n"+long, proto.PairRequest{
		PCName: "⁦PC\x07 " + long, SupporterKey: key, Note: "\tbecause‏ " + long,
	})
	if err != nil {
		t.Fatal(err)
	}
	q := f.asked[0]
	wantName := "Ev[31mil" + strings.Repeat("ä", 72)
	if q.Supporter != wantName {
		t.Errorf("supporter %q, want %q", q.Supporter, wantName)
	}
	if want := "PC " + strings.Repeat("ä", 37); q.PCName != want {
		t.Errorf("pc_name %q, want %q", q.PCName, want)
	}
	if want := "because " + strings.Repeat("ä", 72); q.Note != want {
		t.Errorf("note %q, want %q", q.Note, want)
	}
	if q.Replaces != "Old[2J Helper" {
		t.Errorf("replaces %q", q.Replaces)
	}
	f.checkSetUp(t, res, key, wantName, false)
}

func TestPairEmptyNameFallback(t *testing.T) {
	f := newPair(t)
	if _, err := install.Pair(context.Background(), f.deps, "\x1b‮ ", proto.PairRequest{PCName: "", SupporterKey: supporterKey(t)}); err != nil {
		t.Fatal(err)
	}
	if q := f.asked[0]; q.Supporter != "?" || q.PCName != "" || q.Note != "" {
		t.Errorf("question %+v", q)
	}
}

// TestPairShortcutRelay (M2): setting permanent access up from a helper
// started with a relay that is not built in gives the Start menu entry that
// relay.
func TestPairShortcutRelay(t *testing.T) {
	f := newPair(t)
	f.deps.ShortcutRelay = "ws://10.0.0.5:8080"
	key := supporterKey(t)
	if _, err := install.Pair(context.Background(), f.deps, "Anna", proto.PairRequest{PCName: "PC", SupporterKey: key}); err != nil {
		t.Fatal(err)
	}
	if sc := f.sys.Shortcuts()[startMenu(f.sys, "RemoteHelp.lnk")]; sc.Args != `--relay "ws://10.0.0.5:8080"` {
		t.Fatalf("Start menu entry %+v", sc)
	}
}
