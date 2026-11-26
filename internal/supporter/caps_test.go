package supporter

import (
	"context"
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
)

// scriptHelper is a helper on a code channel whose hello lists caps (nil:
// none, as from a helper before 1.0). Every message after start goes to
// got; auto, if set, answers it at once when it returns ok, else the test
// answers with send.
type scriptHelper struct {
	t    *testing.T
	code string
	got  chan proto.Envelope

	mu    sync.Mutex
	ch    *secure.Channel
	ready chan struct{} // closed once hello is sent
}

func newScriptHelper(t *testing.T, r *rig, caps []string, auto func(proto.Envelope) (typ string, body any, ok bool)) *scriptHelper {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	conn, channel, waitPaired, err := relay.DialHelper(ctx5(t), r.ts.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	secret := proto.NewSecret()
	h := &scriptHelper{t: t, code: proto.FormatCode(channel, secret), got: make(chan proto.Envelope, 100), ready: make(chan struct{})}
	go func() {
		if _, err := waitPaired(ctx); err != nil {
			return
		}
		ch, err := secure.Handshake(ctx, conn, secure.RoleHelper, secret)
		if err != nil {
			return
		}
		defer ch.Close()
		b, err := ch.Recv(ctx)
		if err != nil {
			return
		}
		env, _ := proto.Decode(b)
		var st proto.Start
		json.Unmarshal(env.Body, &st)
		hello := testInfo
		hello.Mode, hello.Caps = st.Mode, caps
		h.mu.Lock()
		h.ch = ch
		h.mu.Unlock()
		h.send(proto.THello, "", hello)
		close(h.ready)
		for {
			b, err := ch.Recv(ctx)
			if err != nil {
				return
			}
			env, err := proto.Decode(b)
			if err != nil {
				return
			}
			h.got <- env
			if env.Type == proto.TEnd {
				return
			}
			if auto != nil {
				if typ, body, ok := auto(env); ok {
					h.send(typ, env.ID, body)
				}
			}
		}
	}()
	return h
}

func (h *scriptHelper) send(typ, id string, body any) {
	b, err := proto.Encode(typ, id, body)
	if err != nil {
		h.t.Error(err)
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	h.ch.Send(ctx, b)
}

// next is the next message the helper got.
func (h *scriptHelper) next() proto.Envelope {
	h.t.Helper()
	select {
	case env := <-h.got:
		return env
	case <-time.After(10 * time.Second):
		h.t.Fatal("the helper got nothing")
		return proto.Envelope{}
	}
}

// none checks that the helper gets nothing for a while.
func (h *scriptHelper) none() {
	h.t.Helper()
	select {
	case env := <-h.got:
		h.t.Fatalf("the helper got %s/%s %s", env.Type, env.ID, env.Body)
	case <-time.After(200 * time.Millisecond):
	}
}

// m2Answers answers every M2 request as a helper would, but leaves a run of
// slowScript to the test.
func m2Answers(env proto.Envelope) (string, any, bool) {
	switch env.Type {
	case proto.TRun:
		var r proto.Run
		json.Unmarshal(env.Body, &r)
		if r.Script == slowScript {
			return "", nil, false
		}
		return proto.TResult, proto.Result{Stdout: "ok"}, true
	case proto.TReadFile:
		return proto.TFileData, proto.FileData{Path: "C:\\a.txt", Data: []byte("hi"), EOF: true}, true
	case proto.TListDir:
		return proto.TDirList, proto.DirList{Path: "C:\\"}, true
	case proto.TWriteFile:
		return proto.TWritten, proto.Written{Path: "C:\\a.txt", Bytes: 2}, true
	case proto.TScreenshot:
		return proto.TImage, proto.Image{MIME: "image/png", Data: []byte("png")}, true
	case proto.TSystemInfo:
		return proto.TSysInfo, proto.SysInfo{Info: json.RawMessage(`{}`)}, true
	case proto.TAskScreenView:
		return proto.TScreenView, proto.ScreenView{On: true}, true
	case proto.TSetMode:
		return proto.TModeSet, proto.ModeSet{Mode: proto.ModeSupervised}, true
	}
	return "", nil, false
}

const slowScript = "Start-Sleep 60"

// scriptSession connects a supporter in mode to h.
func scriptSession(t *testing.T, r *rig, h *scriptHelper, a *fakeApprover) *Session {
	t.Helper()
	c := r.client(a, nil)
	c.Devices = &DeviceList{path: filepath.Join(t.TempDir(), "devices.json")}
	c.Key = ed25519.NewKeyFromSeed(make([]byte, ed25519.SeedSize))
	s, err := c.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	t.Cleanup(func() { s.End(context.Background()) })
	<-h.ready
	return s
}

// tooOld checks that err says the helper lacks capability c.
func tooOld(t *testing.T, call string, err error, c string) {
	t.Helper()
	var e *TooOldError
	if !errors.Is(err, ErrHelperTooOld) || !errors.As(err, &e) || e.Cap != c {
		t.Fatalf("%s: err = %v, want ErrHelperTooOld for %q", call, err, c)
	}
}

// TestOldHelperNoCancel: a helper without cancel is not sent one when the
// agent gives up a call; the next request waits for the reply. Stop
// refuses.
func TestOldHelperNoCancel(t *testing.T) {
	r := newRig(t)
	h := newScriptHelper(t, r, []string{proto.CapFiles, proto.CapSetMode}, nil)
	s := scriptSession(t, r, h, &fakeApprover{mode: proto.ModeAuto})

	ctx, cancel := context.WithCancel(context.Background())
	runErr := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx, slowScript, 0, "")
		runErr <- err
	}()
	first := h.next()
	if first.Type != proto.TRun {
		t.Fatalf("helper got %q, want run", first.Type)
	}
	cancel()
	if err := <-runErr; !errors.Is(err, context.Canceled) {
		t.Fatalf("Run = %v, want context.Canceled", err)
	}

	err := s.StopCurrent(ctx5(t))
	tooOld(t, "StopCurrent", err, proto.CapCancel)

	second := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx5(t), "Get-Date", 0, "")
		second <- err
	}()
	h.none() // no cancel, and the second run waits for the first's reply

	h.send(proto.TResult, first.ID, proto.Result{Stdout: "late"})
	env := h.next()
	if env.Type != proto.TRun || env.ID == first.ID {
		t.Fatalf("helper got %s/%s, want the second run", env.Type, env.ID)
	}
	h.send(proto.TResult, env.ID, proto.Result{Stdout: "ok"})
	if err := <-second; err != nil {
		t.Fatalf("second Run: %v", err)
	}
}

// TestFeaturesGated: each call needing a capability the helper does not
// list fails before anything is sent.
func TestFeaturesGated(t *testing.T) {
	r := newRig(t)
	h := newScriptHelper(t, r, []string{"some_future_feature"}, m2Answers)
	a := &fakeApprover{mode: proto.ModeAuto, confirm: true}
	s := scriptSession(t, r, h, a)
	ctx := ctx5(t)

	_, err := s.ReadFile(ctx, `C:\a.txt`, 0, 0, "")
	tooOld(t, "ReadFile", err, proto.CapFiles)
	_, err = s.ListDir(ctx, `C:\`, "")
	tooOld(t, "ListDir", err, proto.CapFiles)
	_, err = s.WriteFile(ctx, `C:\a.txt`, []byte("hi"), "")
	tooOld(t, "WriteFile", err, proto.CapFiles)
	_, err = s.Screenshot(ctx, "")
	tooOld(t, "Screenshot", err, proto.CapScreenshot)
	_, err = s.AskScreenView(ctx, "")
	tooOld(t, "AskScreenView", err, proto.CapScreenshot)
	_, err = s.SystemInfo(ctx, "")
	tooOld(t, "SystemInfo", err, proto.CapSystemInfo)
	tooOld(t, "StopCurrent", s.StopCurrent(ctx), proto.CapCancel)

	_, _, err = s.RequestPermanent(ctx, "Office", "")
	tooOld(t, "RequestPermanent", err, proto.CapPermanentSetup)
	if !errors.Is(err, ErrNotSupported) {
		t.Fatalf("RequestPermanent = %v, want ErrNotSupported too", err)
	}
	if p := a.Perms(); len(p) != 0 {
		t.Fatalf("the supporter was asked to confirm %+v", p)
	}

	// Run needs nothing; it is the first thing the helper gets.
	if _, err := s.Run(ctx, "Get-Date", 0, ""); err != nil {
		t.Fatalf("Run: %v", err)
	}
	if env := h.next(); env.Type != proto.TRun {
		t.Fatalf("helper got %s %s first, want run", env.Type, env.Body)
	}

	// Switching to Supervised fails closed: the session ends, and the error
	// says why.
	err = s.SetSupervised(ctx)
	tooOld(t, "SetSupervised", err, proto.CapSetMode)
	if !strings.Contains(err.Error(), "ended") {
		t.Fatalf("SetSupervised error %q does not say the session was ended", err)
	}
	if env := h.next(); env.Type != proto.TEnd {
		t.Fatalf("helper got %s, want end", env.Type)
	}
	if !s.ended() {
		t.Fatal("the session goes on in Auto")
	}
	if _, err := s.Run(ctx, "Get-Date", 0, ""); !errors.Is(err, ErrSessionEnded) {
		t.Fatalf("Run after SetSupervised = %v, want ErrSessionEnded", err)
	}
}

// TestLegacyHelloAllowsM2Features: a hello without caps is a helper from
// before 1.0: every M2 feature is used, permanent setup is not.
func TestLegacyHelloAllowsM2Features(t *testing.T) {
	r := newRig(t)
	h := newScriptHelper(t, r, nil, m2Answers)
	a := &fakeApprover{mode: proto.ModeAuto, confirm: true}
	s := scriptSession(t, r, h, a)
	ctx := ctx5(t)
	if hello := s.Hello(); hello.Caps != nil || hello.Version != "" {
		t.Fatalf("hello = %+v", hello)
	}

	calls := []struct {
		typ  string
		call func() error
	}{
		{proto.TReadFile, func() error { _, err := s.ReadFile(ctx, `C:\a.txt`, 0, 0, ""); return err }},
		{proto.TListDir, func() error { _, err := s.ListDir(ctx, `C:\`, ""); return err }},
		{proto.TWriteFile, func() error { _, err := s.WriteFile(ctx, `C:\a.txt`, []byte("hi"), ""); return err }},
		{proto.TScreenshot, func() error { _, err := s.Screenshot(ctx, ""); return err }},
		{proto.TAskScreenView, func() error { _, err := s.AskScreenView(ctx, ""); return err }},
		{proto.TSystemInfo, func() error { _, err := s.SystemInfo(ctx, ""); return err }},
		{proto.TSetMode, func() error { return s.SetSupervised(ctx) }},
	}
	for _, c := range calls {
		if err := c.call(); err != nil {
			t.Fatalf("%s: %v", c.typ, err)
		}
		if env := h.next(); env.Type != c.typ {
			t.Fatalf("helper got %s, want %s", env.Type, c.typ)
		}
	}

	// Stop sends cancel for the request in flight.
	runErr := make(chan error, 1)
	go func() {
		_, err := s.Run(ctx, slowScript, 0, "")
		runErr <- err
	}()
	run := h.next()
	if run.Type != proto.TRun {
		t.Fatalf("helper got %s, want run", run.Type)
	}
	if err := s.StopCurrent(ctx); err != nil {
		t.Fatalf("StopCurrent: %v", err)
	}
	if env := h.next(); env.Type != proto.TCancel || env.ID != run.ID {
		t.Fatalf("helper got %s/%s, want cancel/%s", env.Type, env.ID, run.ID)
	}
	h.send(proto.TError, run.ID, proto.Error{Message: proto.ErrStopped})
	if err := <-runErr; !errors.Is(err, ErrStopped) {
		t.Fatalf("Run = %v, want ErrStopped", err)
	}

	_, _, err := s.RequestPermanent(ctx, "Office", "")
	if !errors.Is(err, ErrNotSupported) {
		t.Fatalf("RequestPermanent = %v, want ErrNotSupported", err)
	}
	h.none()
}

// TestHelloCapsFromHelper: a current helper's hello reaches Session.Hello
// with its version and caps.
func TestHelloCapsFromHelper(t *testing.T) {
	r := newRig(t)
	h := newScriptHelper(t, r, []string{proto.CapCancel, proto.CapFiles}, nil)
	s := scriptSession(t, r, h, &fakeApprover{mode: proto.ModeSupervised})
	if got := s.Hello().Caps; !reflect.DeepEqual(got, []string{proto.CapCancel, proto.CapFiles}) {
		t.Fatalf("caps = %q", got)
	}
}
