package supporter

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/version"
)

// permanentInfo is what a PC's service says in a permanent session's hello.
var permanentInfo = proto.Hello{Computer: "MUELLER-PC", OSVersion: "Windows 11", Lang: "de", Permanent: true, IdleSec: -1}

// newDeviceRig is a rig whose relay keeps a device registry, with the
// supporter's files (key, device list) in a fresh APPDATA.
func newDeviceRig(t *testing.T) *rig {
	t.Helper()
	appdata(t)
	// Not t.TempDir: the relay may still write a last-seen time while the
	// test's cleanup runs, which would make removing the folder fail.
	dir, err := os.MkdirTemp("", "nh-relay-devices-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	devs, err := relay.LoadDevices(filepath.Join(dir, "devices.json"))
	if err != nil {
		t.Fatal(err)
	}
	return newRigWith(t, relay.Options{Devices: devs})
}

func (r *rig) api() relay.API { return relay.API{BaseURL: r.ts.URL, Token: r.token} }

// deviceClient is r.client with the device list in APPDATA.
func (r *rig) deviceClient(t *testing.T, a Approver, audit io.Writer) *Client {
	t.Helper()
	l, err := LoadDevices()
	if err != nil {
		t.Fatal(err)
	}
	c := r.client(a, audit)
	c.Devices = l
	return c
}

// testPC is a PC's device identity.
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
	var pc testPC
	rand.Read(pc.raw[:])
	pc.id, pc.pub, pc.key = hex.EncodeToString(pc.raw[:]), pub, key
	return pc
}

// pairPC stores pc under name in the supporter's list and registers it at
// the relay, as a finished pairing does.
func (r *rig) pairPC(t *testing.T, pc testPC, name string) Device {
	t.Helper()
	d := Device{ID: pc.id, Name: name, PublicKey: pc.pub, Paired: time.Now().UTC()}
	l, err := LoadDevices()
	if err != nil {
		t.Fatal(err)
	}
	if err := l.Put(d); err != nil {
		t.Fatal(err)
	}
	if err := r.api().RegisterDevice(ctx5(t), pc.id, pc.pub, name); err != nil {
		t.Fatal(err)
	}
	return d
}

// pcOpts says how a running PC behaves.
type pcOpts struct {
	deps helper.Deps // Info is set to permanentInfo
	// supporterKey is the key the PC pins; nil: the test supporter's.
	supporterKey ed25519.PublicKey
	// refuse closes each session right after the handshake.
	refuse bool
}

// runningPC is a PC's service in miniature: its device connection, and for
// each session the pinned handshake and helper.Serve.
type runningPC struct {
	stop          func()
	handshakeErrs chan error
}

func (r *rig) runPC(t *testing.T, pc testPC, o pcOpts) *runningPC {
	t.Helper()
	supPub := o.supporterKey
	if supPub == nil {
		k, err := LoadOrCreateKey()
		if err != nil {
			t.Fatal(err)
		}
		supPub = k.Public().(ed25519.PublicKey)
	}
	ctx, cancel := context.WithCancel(context.Background())
	dc, err := relay.DialDevice(ctx5(t), r.ts.URL, pc.id, pc.key)
	if err != nil {
		cancel()
		t.Fatal(err)
	}
	rp := &runningPC{handshakeErrs: make(chan error, 10)}
	done := make(chan struct{})
	go func() {
		defer close(done)
		for {
			token, err := dc.Next(ctx)
			if err != nil {
				return
			}
			conn, account, err := relay.DialDeviceSession(ctx, r.ts.URL, token)
			if err != nil {
				continue
			}
			ch, err := secure.PinnedHandshake(ctx, conn, secure.RoleHelper, pc.raw, pc.key, supPub)
			if err != nil {
				conn.Close()
				select {
				case rp.handshakeErrs <- err:
				default:
				}
				continue
			}
			if o.refuse {
				ch.Close()
				continue
			}
			d := o.deps
			d.Info = permanentInfo
			helper.Serve(ctx, ch, account, d)
			ch.Close()
		}
	}()
	var once sync.Once
	rp.stop = func() {
		once.Do(func() {
			cancel()
			dc.Close()
			<-done
		})
	}
	t.Cleanup(rp.stop)
	return rp
}

// allowDeps is a PC whose person allows every session and whose scripts
// are read-only.
func allowDeps(exec *fakeExec) helper.Deps {
	return helper.Deps{Exec: exec, Classify: fakeClassifier{ok: true}, UI: &fakeUI{allow: true}}
}

// pairFake is the helper's Deps.Pair: it records each request and answers
// with res.
type pairFake struct {
	res proto.PairResult
	err error

	mu         sync.Mutex
	reqs       []proto.PairRequest
	supporters []string
}

func (p *pairFake) pair(_ context.Context, supporter string, r proto.PairRequest) (proto.PairResult, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.reqs = append(p.reqs, r)
	p.supporters = append(p.supporters, supporter)
	return p.res, p.err
}

func (p *pairFake) Reqs() []proto.PairRequest {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]proto.PairRequest(nil), p.reqs...)
}

// pairingSession is a Manager with a code session to a helper whose
// Deps.Pair is p.pair.
func pairingSession(t *testing.T, r *rig, a Approver, p *pairFake, audit io.Writer) (*Manager, string) {
	t.Helper()
	h := r.helpeeDeps(helper.Deps{Exec: &fakeExec{}, Classify: fakeClassifier{ok: true}, UI: &fakeUI{allow: true}, Pair: p.pair})
	m := NewManager(r.deviceClient(t, a, audit))
	t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})
	id, _, err := m.Connect(ctx5(t), h.code)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	return m, id
}

func supporterPub(t *testing.T) ed25519.PublicKey {
	t.Helper()
	k, err := LoadOrCreateKey()
	if err != nil {
		t.Fatal(err)
	}
	return k.Public().(ed25519.PublicKey)
}

func localDevices(t *testing.T) []Device {
	t.Helper()
	l, err := LoadDevices()
	if err != nil {
		t.Fatal(err)
	}
	devs, err := l.List()
	if err != nil {
		t.Fatal(err)
	}
	return devs
}

func TestRequestPermanentFlow(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub, ScreenAway: true}}
	a := &fakeApprover{mode: proto.ModeSupervised, confirm: true}
	var audit bytes.Buffer
	m, id := pairingSession(t, r, a, p, &audit)

	d, res, err := m.RequestPermanent(ctx5(t), id, "  Müller office\x1b\u202e ", "for the backups")
	if err != nil {
		t.Fatalf("RequestPermanent: %v", err)
	}
	want := PermanentRequest{SessionID: id, Computer: testInfo.Computer, PCName: "Müller office", Note: "for the backups"}
	if got := a.Perms(); len(got) != 1 || got[0] != want {
		t.Fatalf("supporter asked %+v, want %+v", got, want)
	}
	reqs := p.Reqs()
	if len(reqs) != 1 || reqs[0].PCName != "Müller office" || reqs[0].Note != "for the backups" ||
		!bytes.Equal(reqs[0].SupporterKey, supporterPub(t)) {
		t.Fatalf("Pair got %+v", reqs)
	}
	if p.supporters[0] != "Tom" {
		t.Errorf("Pair's supporter = %q, want the account name", p.supporters[0])
	}
	if !res.ScreenAway || !res.Allowed {
		t.Errorf("result = %+v, want allowed with ScreenAway", res)
	}
	if d.ID != pc.id || d.Name != "Müller office" || !d.PublicKey.Equal(pc.pub) || d.Paired.IsZero() {
		t.Errorf("device = %+v", d)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id || devs[0].Name != "Müller office" {
		t.Errorf("local list = %+v", devs)
	}
	list, err := r.api().ListDevices(ctx5(t))
	if err != nil || len(list) != 1 || list[0].ID != pc.id || list[0].Name != "Müller office" {
		t.Errorf("relay list = %+v, %v", list, err)
	}
	pairs := auditOps(readAudit(t, &audit), opPair)
	if len(pairs) != 1 || pairs[0].Approval != approvalGiven || pairs[0].Error != "" || pairs[0].Session != id {
		t.Errorf("audit pair lines = %+v", pairs)
	}

	// The pairing works: the PC connects by name.
	exec := &fakeExec{stdout: "hi"}
	r.runPC(t, pc, pcOpts{deps: allowDeps(exec)})
	sid, hello, err := m.Connect(ctx5(t), "müller office")
	if err != nil {
		t.Fatalf("Connect by name: %v", err)
	}
	if !hello.Permanent {
		t.Errorf("hello = %+v, want Permanent", hello)
	}
	s, _ := m.Get(sid)
	if _, err := s.Run(ctx5(t), "Get-Date", 0, ""); err != nil {
		t.Fatalf("Run: %v", err)
	}
}

func TestRequestPermanentNotConfirmed(t *testing.T) {
	for _, a := range []*fakeApprover{
		{mode: proto.ModeSupervised, confirm: false},
		{mode: proto.ModeSupervised, confirm: true, confirmErr: errors.New("no window")},
	} {
		r := newDeviceRig(t)
		p := &pairFake{res: proto.PairResult{Allowed: true}}
		var audit bytes.Buffer
		m, id := pairingSession(t, r, a, p, &audit)
		_, _, err := m.RequestPermanent(ctx5(t), id, "Office", "")
		if !errors.Is(err, ErrNotConfirmed) {
			t.Fatalf("err = %v, want ErrNotConfirmed", err)
		}
		if len(p.Reqs()) != 0 {
			t.Fatal("pair_request sent without the supporter's confirmation")
		}
		if devs := localDevices(t); len(devs) != 0 {
			t.Fatalf("stored %+v", devs)
		}
		pairs := auditOps(readAudit(t, &audit), opPair)
		if len(pairs) != 1 || pairs[0].Approval != approvalDeclined {
			t.Fatalf("audit pair lines = %+v", pairs)
		}
	}
}

func TestRequestPermanentNilApprover(t *testing.T) {
	r := newDeviceRig(t)
	p := &pairFake{res: proto.PairResult{Allowed: true}}
	m, id := pairingSession(t, r, nil, p, nil)
	if _, _, err := m.RequestPermanent(ctx5(t), id, "Office", ""); !errors.Is(err, ErrNotConfirmed) {
		t.Fatalf("err = %v, want ErrNotConfirmed", err)
	}
	if len(p.Reqs()) != 0 {
		t.Fatal("pair_request sent without a supporter to confirm it")
	}
}

func TestRequestPermanentDenied(t *testing.T) {
	r := newDeviceRig(t)
	p := &pairFake{res: proto.PairResult{Allowed: false}}
	m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, nil)
	if _, _, err := m.RequestPermanent(ctx5(t), id, "Office", ""); !errors.Is(err, ErrPermanentDenied) {
		t.Fatalf("err = %v, want ErrPermanentDenied", err)
	}
	if devs := localDevices(t); len(devs) != 0 {
		t.Fatalf("stored %+v", devs)
	}
	if list, _ := r.api().ListDevices(ctx5(t)); len(list) != 0 {
		t.Fatalf("registered %+v", list)
	}
}

// TestRequestPermanentBadName: a name with nothing left after cleaning is
// refused before anyone is asked.
func TestRequestPermanentBadName(t *testing.T) {
	r := newDeviceRig(t)
	p := &pairFake{res: proto.PairResult{Allowed: true}}
	a := &fakeApprover{mode: proto.ModeSupervised, confirm: true}
	m, id := pairingSession(t, r, a, p, nil)
	if _, _, err := m.RequestPermanent(ctx5(t), id, " \x00\u202e ", ""); err == nil {
		t.Fatal("empty name accepted")
	}
	if len(a.Perms()) != 0 || len(p.Reqs()) != 0 {
		t.Fatal("asked although the name is empty")
	}
}

// TestRequestPermanentNameTaken: a name already in the list is put to the
// supporter as a replacement (R6), and the old entry is replaced after the
// helpee allowed it; declined, the old entry stays.
func TestRequestPermanentNameTaken(t *testing.T) {
	r := newDeviceRig(t)
	old := newPC(t)
	r.pairPC(t, old, "Müller office")
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}

	a := &fakeApprover{mode: proto.ModeSupervised, confirm: false}
	m, id := pairingSession(t, r, a, p, nil)
	if _, _, err := m.RequestPermanent(ctx5(t), id, "MÜLLER office", ""); !errors.Is(err, ErrNotConfirmed) {
		t.Fatalf("err = %v, want ErrNotConfirmed", err)
	}
	if got := a.Perms(); len(got) != 1 || got[0].Replaces != "Müller office" {
		t.Fatalf("supporter asked %+v, want it to name the entry it replaces", got)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != old.id {
		t.Fatalf("declined replacement changed the list: %+v", devs)
	}

	a.confirm = true
	d, _, err := m.RequestPermanent(ctx5(t), id, "MÜLLER office", "")
	if err != nil {
		t.Fatalf("RequestPermanent: %v", err)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id || devs[0].Name != "MÜLLER office" || d.ID != pc.id {
		t.Fatalf("list after replacing = %+v", devs)
	}
	list, err := r.api().ListDevices(ctx5(t))
	if err != nil || len(list) != 1 || list[0].ID != pc.id {
		t.Fatalf("relay list = %+v, %v (the replaced PC should be removed there)", list, err)
	}
}

// TestRequestPermanentRepairSameID: pairing a PC again under its name keeps
// one entry with its ID.
func TestRequestPermanentRepairSameID(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	r.pairPC(t, pc, "Office")
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}
	m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, nil)
	if _, _, err := m.RequestPermanent(ctx5(t), id, "office", ""); err != nil {
		t.Fatalf("RequestPermanent: %v", err)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id || devs[0].Name != "office" {
		t.Fatalf("list = %+v", devs)
	}
	if list, err := r.api().ListDevices(ctx5(t)); err != nil || len(list) != 1 || list[0].ID != pc.id {
		t.Fatalf("relay list = %+v, %v", list, err)
	}
}

func TestRequestPermanentBadResult(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	for _, res := range []proto.PairResult{
		{Allowed: true, DeviceID: "not-hex", DeviceKey: pc.pub},
		{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub[:31]},
	} {
		p := &pairFake{res: res}
		m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, nil)
		if _, _, err := m.RequestPermanent(ctx5(t), id, "Office", ""); err == nil {
			t.Fatalf("result %+v accepted", res)
		}
		if devs := localDevices(t); len(devs) != 0 {
			t.Fatalf("stored %+v", devs)
		}
	}
}

// TestRequestPermanentRegisterFails: the PC is set up and stored, but the
// relay refused the registration: the error says to run it again.
func TestRequestPermanentRegisterFails(t *testing.T) {
	appdata(t)
	r := newRig(t) // no device registry: the device endpoints answer 404
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}
	m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, nil)
	_, _, err := m.RequestPermanent(ctx5(t), id, "Office", "")
	if err == nil || !strings.Contains(err.Error(), "the PC is set up, but the relay did not register it (run request_permanent_access again): ") {
		t.Fatalf("err = %v", err)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id {
		t.Fatalf("local list = %+v", devs)
	}
}

// rawHelpee is a helper on a code channel that answers start with hello
// and every other request with answer.
func rawHelpee(t *testing.T, r *rig, answer func(env proto.Envelope) (typ string, body any)) string {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	conn, channel, waitPaired, err := relay.DialHelper(ctx5(t), r.ts.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	secret := proto.NewSecret()
	go func() {
		if _, err := waitPaired(ctx); err != nil {
			return
		}
		ch, err := secure.Handshake(ctx, conn, secure.RoleHelper, secret)
		if err != nil {
			return
		}
		defer ch.Close()
		for {
			b, err := ch.Recv(ctx)
			if err != nil {
				return
			}
			env, err := proto.Decode(b)
			if err != nil {
				return
			}
			var typ string
			var body any
			switch env.Type {
			case proto.TStart:
				var st proto.Start
				json.Unmarshal(env.Body, &st)
				hello := testInfo
				hello.Mode = st.Mode
				typ, body = proto.THello, hello
			case proto.TEnd:
				return
			default:
				typ, body = answer(env)
			}
			out, _ := proto.Encode(typ, env.ID, body)
			if ch.Send(ctx, out) != nil {
				return
			}
		}
	}()
	return proto.FormatCode(channel, secret)
}

// TestRequestPermanentOldHelper: a helper from before M3a answers
// pair_request "unknown message type".
func TestRequestPermanentOldHelper(t *testing.T) {
	r := newDeviceRig(t)
	code := rawHelpee(t, r, func(proto.Envelope) (string, any) {
		return proto.TError, proto.Error{Message: "unknown message type"}
	})
	m := NewManager(r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, nil))
	id, _, err := m.Connect(ctx5(t), code)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { m.End(context.Background(), id) })
	if _, _, err := m.RequestPermanent(ctx5(t), id, "Office", ""); !errors.Is(err, ErrNotSupported) {
		t.Fatalf("err = %v, want ErrNotSupported", err)
	}
	if devs := localDevices(t); len(devs) != 0 {
		t.Fatalf("stored %+v", devs)
	}
}

func TestConnectDeviceByName(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	r.pairPC(t, pc, "Müller office")
	exec := &fakeExec{stdout: "ok"}
	r.runPC(t, pc, pcOpts{deps: allowDeps(exec)})
	m := NewManager(r.deviceClient(t, &fakeApprover{mode: proto.ModeAuto}, nil))
	id, hello, err := m.Connect(ctx5(t), "müller OFFICE")
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	t.Cleanup(func() { m.End(context.Background(), id) })
	want := permanentInfo
	want.Mode = proto.ModeAuto
	want.Version = version.Version
	want.Caps = append(append([]string(nil), proto.LegacyCaps...), proto.CapPermanent)
	if !reflect.DeepEqual(hello, want) {
		t.Fatalf("hello = %+v, want %+v", hello, want)
	}
	s, err := m.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.Run(ctx5(t), "Restart-Service x", 0, ""); err != nil {
		t.Fatalf("Run: %v", err)
	}
	if got := exec.Scripts(); len(got) != 1 {
		t.Fatalf("scripts = %q", got)
	}
}

func TestConnectTargetResolution(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	r.pairPC(t, pc, "Müller office")
	r.pairPC(t, newPC(t), "Büro")
	r.runPC(t, pc, pcOpts{deps: allowDeps(&fakeExec{})})
	m := NewManager(r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil))
	t.Cleanup(func() {
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})

	// 8 digits: a code.
	h := r.helpee(&fakeExec{}, fakeClassifier{ok: true}, &fakeUI{allow: true})
	if _, hello, err := m.Connect(ctx5(t), h.code); err != nil || hello.Permanent || hello.Computer != testInfo.Computer {
		t.Fatalf("code: %+v, %v", hello, err)
	}
	// A device ID.
	if _, hello, err := m.Connect(ctx5(t), pc.id); err != nil || !hello.Permanent {
		t.Fatalf("ID: %+v, %v", hello, err)
	}
	// Anything else.
	_, _, err := m.Connect(ctx5(t), "Nowhere")
	if !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("unknown: err = %v, want ErrNoSuchDevice", err)
	}
	for _, s := range []string{"Nowhere", "Müller office", "Büro"} {
		if !strings.Contains(err.Error(), s) {
			t.Errorf("error %q does not name %q", err, s)
		}
	}
	var ue *UnknownDeviceError
	if !errors.As(err, &ue) || ue.Target != "Nowhere" || len(ue.Known) != 2 {
		t.Errorf("error = %#v, want an UnknownDeviceError with the known names", err)
	}
}

func TestConnectDeviceWrongKey(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	d := r.pairPC(t, pc, "Office")
	exec := &fakeExec{}
	r.runPC(t, pc, pcOpts{deps: allowDeps(exec)})
	d.PublicKey = newPC(t).pub // the relay or the list hands another key
	a := &fakeApprover{mode: proto.ModeAuto, onChoose: func() { t.Error("mode asked before the handshake succeeded") }}
	_, err := r.deviceClient(t, a, nil).ConnectDevice(ctx5(t), d)
	if !errors.Is(err, secure.ErrPeerKey) {
		t.Fatalf("err = %v, want ErrPeerKey", err)
	}
	if len(exec.Scripts()) != 0 {
		t.Fatal("something ran")
	}
}

func TestConnectDeviceBusy(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	d := r.pairPC(t, pc, "Office")
	deps := allowDeps(&fakeExec{})
	deps.Lock = func() (func(), error) { return nil, &helper.BusyError{Supporter: "Tom"} }
	r.runPC(t, pc, pcOpts{deps: deps})
	_, err := r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil).ConnectDevice(ctx5(t), d)
	if !errors.Is(err, ErrPCBusy) {
		t.Fatalf("err = %v, want ErrPCBusy", err)
	}
}

// TestConnectDeviceLockFails: a PC whose session lock fails (not taken)
// refuses the session with its own error, which is not ErrPCBusy.
func TestConnectDeviceLockFails(t *testing.T) {
	for _, c := range []struct {
		lockErr error
		want    error
	}{
		{device.ErrUnsafe, ErrPCDataFolder},
		{errors.New("disk on fire"), ErrPCSessionLock},
	} {
		r := newDeviceRig(t)
		pc := newPC(t)
		d := r.pairPC(t, pc, "Office")
		deps := allowDeps(&fakeExec{})
		deps.Lock = func() (func(), error) { return nil, c.lockErr }
		r.runPC(t, pc, pcOpts{deps: deps})
		_, err := r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil).ConnectDevice(ctx5(t), d)
		if !errors.Is(err, c.want) || errors.Is(err, ErrPCBusy) {
			t.Fatalf("lock %v: err = %v, want %v", c.lockErr, err, c.want)
		}
	}
}

// TestConnectDeviceRefused: the PC closes the session after the handshake.
// (A PC that pins another supporter's key is caught by the supporter's own
// side of the handshake, as secure.ErrPeerKey: the transcript binds both
// keys.)
func TestConnectDeviceRefused(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	d := r.pairPC(t, pc, "Office")
	r.runPC(t, pc, pcOpts{deps: allowDeps(&fakeExec{}), refuse: true})
	_, err := r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil).ConnectDevice(ctx5(t), d)
	if !errors.Is(err, ErrPCRefused) {
		t.Fatalf("err = %v, want ErrPCRefused", err)
	}

	other := newPC(t)
	d = r.pairPC(t, other, "Other")
	r.runPC(t, other, pcOpts{deps: allowDeps(&fakeExec{}), supporterKey: newPC(t).pub})
	if _, err := r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil).ConnectDevice(ctx5(t), d); !errors.Is(err, secure.ErrPeerKey) {
		t.Fatalf("PC pinning another supporter: err = %v, want ErrPeerKey", err)
	}
}

func TestConnectDeviceOffline(t *testing.T) {
	r := newDeviceRig(t)
	d := r.pairPC(t, newPC(t), "Office")
	_, err := r.deviceClient(t, &fakeApprover{mode: proto.ModeSupervised}, nil).ConnectDevice(ctx5(t), d)
	if !errors.Is(err, relay.ErrDeviceOffline) {
		t.Fatalf("err = %v, want relay.ErrDeviceOffline", err)
	}
}

func TestDevicesMerge(t *testing.T) {
	r := newDeviceRig(t)
	online, gone := newPC(t), newPC(t)
	r.pairPC(t, online, "Online PC")
	r.pairPC(t, gone, "Gone PC")
	local := Device{ID: newPC(t).id, Name: "Local only", PublicKey: newPC(t).pub}
	l, _ := LoadDevices()
	if err := l.Put(local); err != nil {
		t.Fatal(err)
	}
	r.runPC(t, online, pcOpts{deps: allowDeps(&fakeExec{})})
	r.runPC(t, gone, pcOpts{deps: allowDeps(&fakeExec{})}).stop()
	// Wait until the relay has seen the second PC go.
	deadline := time.Now().Add(5 * time.Second)
	for {
		list, err := r.api().ListDevices(ctx5(t))
		if err != nil {
			t.Fatal(err)
		}
		off := false
		for _, s := range list {
			off = off || s.ID == gone.id && !s.Online
		}
		if off {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("the relay still lists the stopped PC online")
		}
		time.Sleep(20 * time.Millisecond)
	}

	m := NewManager(r.deviceClient(t, nil, nil))
	infos, err := m.Devices(ctx5(t))
	if err != nil {
		t.Fatal(err)
	}
	byName := map[string]DeviceInfo{}
	for _, i := range infos {
		byName[i.Name] = i
	}
	if len(infos) != 3 {
		t.Fatalf("infos = %+v", infos)
	}
	if i := byName["Online PC"]; !i.Online || !i.Registered || i.LastSeen.IsZero() || i.ID != online.id {
		t.Errorf("online PC = %+v", i)
	}
	if i := byName["Gone PC"]; i.Online || !i.Registered || i.LastSeen.IsZero() {
		t.Errorf("gone PC = %+v", i)
	}
	if i := byName["Local only"]; i.Online || i.Registered || i.ID != local.ID {
		t.Errorf("local-only PC = %+v", i)
	}

	// The relay is down: the local list, and an error.
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	dead := "http://" + ln.Addr().String()
	ln.Close()
	c := r.deviceClient(t, nil, nil)
	c.RelayURL = dead
	infos, err = NewManager(c).Devices(ctx5(t))
	if err == nil {
		t.Fatal("no error with the relay down")
	}
	if len(infos) != 3 {
		t.Fatalf("infos with the relay down = %+v", infos)
	}
	for _, i := range infos {
		if i.Online || i.Registered {
			t.Errorf("relay down, but %+v", i)
		}
	}
}

func TestRemoveDevice(t *testing.T) {
	r := newDeviceRig(t)
	pc := newPC(t)
	r.pairPC(t, pc, "Office")
	m := NewManager(r.deviceClient(t, nil, nil))
	if err := m.RemoveDevice(ctx5(t), "OFFICE"); err != nil {
		t.Fatalf("RemoveDevice: %v", err)
	}
	if devs := localDevices(t); len(devs) != 0 {
		t.Fatalf("local list = %+v", devs)
	}
	if list, _ := r.api().ListDevices(ctx5(t)); len(list) != 0 {
		t.Fatalf("relay list = %+v", list)
	}

	// Not registered at the relay (404): still removed here.
	local := newPC(t)
	l, _ := LoadDevices()
	l.Put(Device{ID: local.id, Name: "Local", PublicKey: local.pub})
	if err := m.RemoveDevice(ctx5(t), local.id); err != nil {
		t.Fatalf("RemoveDevice (relay 404): %v", err)
	}
	if devs := localDevices(t); len(devs) != 0 {
		t.Fatalf("local list = %+v", devs)
	}

	if err := m.RemoveDevice(ctx5(t), "Nowhere"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("unknown: %v", err)
	}
}

// TestRemoveDeviceRelayDown: the relay can't be reached: nothing is removed,
// so it can be tried again.
func TestRemoveDeviceRelayDown(t *testing.T) {
	r := newDeviceRig(t)
	r.pairPC(t, newPC(t), "Office")
	c := r.deviceClient(t, nil, nil)
	ln, _ := net.Listen("tcp", "127.0.0.1:0")
	c.RelayURL = "http://" + ln.Addr().String()
	ln.Close()
	if err := NewManager(c).RemoveDevice(ctx5(t), "Office"); err == nil {
		t.Fatal("no error with the relay down")
	}
	if devs := localDevices(t); len(devs) != 1 {
		t.Fatalf("local list = %+v", devs)
	}
}

func TestPermanentText(t *testing.T) {
	got := permanentText(PermanentRequest{SessionID: "s1", Computer: "OMA\u202ePC", PCName: "Müller office", Note: "backups\nevery night"})
	for _, s := range []string{
		"Set up permanent access to OMA\\u202ePC (session s1) as \"Müller office\"?",
		"Agent's note: backups every night",
		"The helpee will be asked too.\nYes = set up, No = cancel",
	} {
		if !strings.Contains(got, s) {
			t.Errorf("text %q lacks %q", got, s)
		}
	}
	if strings.Contains(got, "replaces") {
		t.Errorf("text %q mentions a replacement", got)
	}
	got = permanentText(PermanentRequest{SessionID: "s1", Computer: "PC", PCName: "office", Replaces: "Office"})
	if !strings.Contains(got, `This replaces the PC paired as "Office".`) || strings.Contains(got, "Agent's note") {
		t.Errorf("text %q", got)
	}
}

func TestDeviceListReplaceByName(t *testing.T) {
	appdata(t)
	l, _ := LoadDevices()
	l.Put(testDevice("id1", "Office"))
	l.Put(testDevice("id2", "Home"))
	l.Put(testDevice("id3", "Other"))
	if err := l.ReplaceByName(testDevice("id4", "OFFICE")); err != nil {
		t.Fatal(err)
	}
	// Same ID under a new name replaces too.
	if err := l.ReplaceByName(testDevice("id2", "Home 2")); err != nil {
		t.Fatal(err)
	}
	// Both: the name of one and the ID of another.
	if err := l.ReplaceByName(testDevice("id3", "OFFICE")); err != nil {
		t.Fatal(err)
	}
	all := l.All()
	got := map[string]string{}
	for _, d := range all {
		got[d.ID] = d.Name
	}
	if len(all) != 2 || got["id2"] != "Home 2" || got["id3"] != "OFFICE" {
		t.Fatalf("list = %+v", all)
	}
	if err := l.ReplaceByName(Device{ID: "", Name: "x"}); err == nil {
		t.Fatal("device without ID accepted")
	}
}

// faultyREST is the relay REST client's transport: it fails the calls fail
// says with HTTP 500 and records every call.
type faultyREST struct {
	fail func(*http.Request) bool

	mu    sync.Mutex
	calls []string
}

func (f *faultyREST) RoundTrip(req *http.Request) (*http.Response, error) {
	f.mu.Lock()
	f.calls = append(f.calls, req.Method+" "+req.URL.Path)
	f.mu.Unlock()
	if f.fail(req) {
		return &http.Response{StatusCode: http.StatusInternalServerError, Status: "500 Internal Server Error",
			Header: http.Header{}, Body: io.NopCloser(strings.NewReader("injected")), Request: req}, nil
	}
	return http.DefaultTransport.RoundTrip(req)
}

func (f *faultyREST) Calls() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.calls...)
}

func failMethod(method string) func(*http.Request) bool {
	return func(r *http.Request) bool { return r.Method == method }
}

func relayIDs(t *testing.T, r *rig) map[string]bool {
	t.Helper()
	list, err := r.api().ListDevices(ctx5(t))
	if err != nil {
		t.Fatal(err)
	}
	ids := map[string]bool{}
	for _, d := range list {
		ids[d.ID] = true
	}
	return ids
}

// TestRequestPermanentStaleRegistration: replacing a PC whose old ID the
// relay won't remove: the pairing stands, the error names the old ID, the
// audit log has it, and the old ID stays visible and removable.
func TestRequestPermanentStaleRegistration(t *testing.T) {
	r := newDeviceRig(t)
	old := newPC(t)
	r.pairPC(t, old, "Office")
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}
	var audit bytes.Buffer
	m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, &audit)
	m.c.rest = &http.Client{Transport: &faultyREST{fail: failMethod(http.MethodDelete)}}

	d, res, err := m.RequestPermanent(ctx5(t), id, "Office", "")
	var stale *StaleRegistrationError
	if !errors.As(err, &stale) || stale.ID != old.id {
		t.Fatalf("err = %v, want a StaleRegistrationError for %s", err, old.id)
	}
	if !strings.Contains(err.Error(), "supporter devices remove "+old.id) || strings.Contains(err.Error(), "did not register") {
		t.Errorf("err text = %q", err)
	}
	if d.ID != pc.id || !res.Allowed {
		t.Errorf("device = %+v, result = %+v: the pairing should stand", d, res)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id {
		t.Errorf("local list = %+v", devs)
	}
	if ids := relayIDs(t, r); !ids[pc.id] || !ids[old.id] {
		t.Errorf("relay IDs = %v, want the new and the old", ids)
	}
	lines := auditOps(readAudit(t, &audit), opUnregisterOld)
	if len(lines) != 1 || lines[0].Device != old.id || !strings.Contains(lines[0].Error, "500") || lines[0].Session != id {
		t.Errorf("audit unregister_old lines = %+v", lines)
	}

	// The old ID is listed (relay only) and can be removed by it.
	m.c.rest = nil
	infos, err := m.Devices(ctx5(t))
	if err != nil {
		t.Fatal(err)
	}
	var found bool
	for _, i := range infos {
		if i.ID == old.id {
			found = i.RelayOnly && i.Registered && i.Name == "Office"
		}
	}
	if !found {
		t.Fatalf("infos = %+v, want the old ID as RelayOnly", infos)
	}
	if err := m.RemoveDevice(ctx5(t), old.id); err != nil {
		t.Fatalf("RemoveDevice(old ID): %v", err)
	}
	if ids := relayIDs(t, r); ids[old.id] || !ids[pc.id] {
		t.Errorf("relay IDs after removal = %v", ids)
	}
	if devs := localDevices(t); len(devs) != 1 || devs[0].ID != pc.id {
		t.Errorf("local list after removal = %+v", devs)
	}
}

// TestRequestPermanentReplaceRemovesOldID: the replaced PC's old ID is
// removed at the relay (audit "removed"), also when the new registration
// failed.
func TestRequestPermanentReplaceRemovesOldID(t *testing.T) {
	r := newDeviceRig(t)
	old := newPC(t)
	r.pairPC(t, old, "Office")
	pc := newPC(t)
	p := &pairFake{res: proto.PairResult{Allowed: true, DeviceID: pc.id, DeviceKey: pc.pub}}
	var audit bytes.Buffer
	m, id := pairingSession(t, r, &fakeApprover{mode: proto.ModeSupervised, confirm: true}, p, &audit)
	rest := &faultyREST{fail: failMethod(http.MethodPost)}
	m.c.rest = &http.Client{Transport: rest}

	_, _, err := m.RequestPermanent(ctx5(t), id, "Office", "")
	if err == nil || !strings.Contains(err.Error(), "the relay did not register it") {
		t.Fatalf("err = %v, want the registration failure", err)
	}
	var stale *StaleRegistrationError
	if errors.As(err, &stale) {
		t.Errorf("err = %v: the old ID was removed", err)
	}
	removed := false
	for _, c := range rest.Calls() {
		removed = removed || c == "DELETE /v1/devices/"+old.id
	}
	if !removed {
		t.Errorf("calls = %q, want the old ID removed", rest.Calls())
	}
	if ids := relayIDs(t, r); ids[old.id] {
		t.Errorf("relay IDs = %v: the old ID is still registered", ids)
	}
	lines := auditOps(readAudit(t, &audit), opUnregisterOld)
	if len(lines) != 1 || lines[0].Device != old.id || lines[0].Outcome != outcomeRemoved || lines[0].Error != "" {
		t.Errorf("audit unregister_old lines = %+v", lines)
	}
}

// TestRelayOnlyDevice: a device the relay lists for this account but the
// device list lacks is listed as RelayOnly and removable by its ID only.
func TestRelayOnlyDevice(t *testing.T) {
	r := newDeviceRig(t)
	stray := newPC(t)
	if err := r.api().RegisterDevice(ctx5(t), stray.id, stray.pub, "Stray"); err != nil {
		t.Fatal(err)
	}
	r.pairPC(t, newPC(t), "Office")
	m := NewManager(r.deviceClient(t, nil, nil))
	infos, err := m.Devices(ctx5(t))
	if err != nil {
		t.Fatal(err)
	}
	if len(infos) != 2 || infos[0].Name != "Office" || infos[0].RelayOnly ||
		infos[1] != (DeviceInfo{ID: stray.id, Name: "Stray", Registered: true, RelayOnly: true}) {
		t.Fatalf("infos = %+v", infos)
	}
	if err := m.RemoveDevice(ctx5(t), "Stray"); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("by the relay's name: err = %v, want ErrNoSuchDevice", err)
	}
	if err := m.RemoveDevice(ctx5(t), stray.id); err != nil {
		t.Fatalf("RemoveDevice(ID): %v", err)
	}
	if ids := relayIDs(t, r); ids[stray.id] || len(ids) != 1 {
		t.Fatalf("relay IDs = %v", ids)
	}
	if err := m.RemoveDevice(ctx5(t), newPC(t).id); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("unknown ID: err = %v, want ErrNoSuchDevice", err)
	}
	if devs := localDevices(t); len(devs) != 1 {
		t.Fatalf("local list = %+v", devs)
	}
}
