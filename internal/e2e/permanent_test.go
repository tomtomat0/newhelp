//go:build windows

// Permanent access end to end (M3a): a real relay with a device registry,
// the real supporter.Manager (supporter key, device list), a real one-time
// helper (helper.RunClient) that sets permanent access up with install.Pair
// on a fake System, and the real service core (service.Service with
// service.NewRelay, the pinned handshake and helper.Serve) on an in-memory
// Store with fake Sessions and Launcher. Both sides take the real session
// lock (device.FileLock) in a temp folder, with the test user added to its
// access. Windows only: the session lock is.
//
// What these tests can't reach (the service control manager, WTS,
// CreateProcessAsUser, Program Files, HKLM, named pipes between sessions)
// is in the README's manual smoke test.
package e2e

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/service/servicetest"
	"github.com/tomtomat0/newhelp/internal/supporter"
	"github.com/tomtomat0/newhelp/internal/version"
)

const pcName = "Müller office"

var alice = proto.ConsoleUser{Name: `OMA-PC\Alice`, SID: "S-1-5-21-1-2-3-1001", Profile: `C:\Users\Alice`}

// permApprover is the human supporter: Supervised, and yes to permanent
// access (it keeps each request it was asked to confirm).
type permApprover struct {
	mu   sync.Mutex
	reqs []supporter.PermanentRequest
}

func (*permApprover) ChooseMode(context.Context) (proto.Mode, error) {
	return proto.ModeSupervised, nil
}
func (*permApprover) Approve(context.Context, supporter.Approval) (bool, error) { return false, nil }
func (a *permApprover) ConfirmPermanent(_ context.Context, r supporter.PermanentRequest) (bool, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.reqs = append(a.reqs, r)
	return true, nil
}

func (a *permApprover) requests() []supporter.PermanentRequest {
	a.mu.Lock()
	defer a.mu.Unlock()
	return slices.Clone(a.reqs)
}

// countExec is the service's executor: it echoes and counts.
type countExec struct{ n atomic.Int32 }

func (e *countExec) Run(_ context.Context, script string, _ time.Duration) (helper.ExecResult, error) {
	e.n.Add(1)
	return helper.ExecResult{Stdout: "service: " + script}, nil
}

// runningService is one start of the service, as Windows would start it.
type runningService struct {
	svc  *service.Service
	stop func() // cancels Run and waits for it
	done chan struct{}
	err  error // Run's result, once done is closed
}

// permRig is a relay with a device registry, a supporter with a key and a
// device list, and one PC: its device state, fake System, session lock and
// (once started) service.
type permRig struct {
	*rig
	t        *testing.T
	approver *permApprover
	client   *supporter.Client
	m        *supporter.Manager
	devices  *supporter.DeviceList
	sys      *installtest.System
	store    *servicetest.Store
	sessions *servicetest.Sessions
	svcExec  *countExec
	lockDir  string
	userSID  string

	relayErrs chan error    // the service's device connection: failed Connects and Nexts
	online    chan struct{} // the service's device connection is up

	mu    sync.Mutex
	asked []install.Question
	logs  []string
}

func newPermRig(t *testing.T) *permRig {
	t.Helper()
	// Not t.TempDir: the relay may still write a last-seen time while the
	// test's cleanup runs (removed after the relay is closed).
	dir, err := os.MkdirTemp("", "rh-e2e-devices-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	devs, err := relay.LoadDevices(filepath.Join(dir, "devices.json"))
	if err != nil {
		t.Fatal(err)
	}
	r := newRigWith(t, relay.Options{
		Devices:                    devs,
		SupporterAttemptsPerMinute: 1000, // the device list is asked often
		Logf:                       func(string, ...any) {},
	})

	t.Setenv("APPDATA", t.TempDir()) // the supporter's device list
	list, err := supporter.LoadDevices()
	if err != nil {
		t.Fatal(err)
	}
	_, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	u, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		t.Fatal(err)
	}
	a := &permApprover{}
	c := &supporter.Client{RelayURL: r.URL, Token: r.token, Approver: a, Key: key, Devices: list}
	p := &permRig{
		rig: r, t: t, approver: a, client: c, m: supporter.NewManager(c), devices: list,
		sys: installtest.New(), store: servicetest.NewStore(nil), sessions: servicetest.NewSessions(),
		svcExec: &countExec{}, lockDir: filepath.Join(t.TempDir(), "RemoteHelp"), userSID: u.User.Sid.String(),
		relayErrs: make(chan error, 64), online: make(chan struct{}, 64),
	}
	t.Cleanup(func() {
		for _, s := range p.m.List() {
			p.m.End(context.Background(), s.ID)
		}
	})
	return p
}

// newLock is the PC's session lock (session.lock in lockDir) as a new
// FileLock, as each process opens it; the test user may open it too.
func (p *permRig) newLock() device.Lock {
	sid := p.userSID
	return &device.FileLock{
		Dir:     p.lockDir,
		SDDL:    device.FileSDDL + "(A;;FA;;;" + sid + ")",
		DirSDDL: device.DataDirSDDL + "(A;OICI;FA;;;" + sid + ")",
		Trusted: func(s string) bool { return s == sid || device.TrustedSID(s) },
	}
}

// oneTimeLock is the one-time helper's Deps.Lock as cmd/helper wires it:
// a try-lock that names the paired supporter when the PC is busy.
func (p *permRig) oneTimeLock() func() (func(), error) {
	l := p.newLock()
	return func() (func(), error) {
		release, ok, err := l.TryLock()
		if err != nil {
			return nil, err
		}
		if !ok {
			busy := &helper.BusyError{}
			if st, ok := p.store.State(); ok && st.Pairing != nil {
				busy.Supporter = st.Pairing.SupporterName
			}
			return nil, busy
		}
		return release, nil
	}
}

// startOneTime starts a one-time helper (code, elevated) that can set up
// permanent access on this PC.
func (p *permRig) startOneTime() *helperRun {
	p.t.Helper()
	return p.startHelperWith(&echoExec{}, func(d *helper.Deps) {
		d.Pair = p.pair
		d.Lock = p.oneTimeLock()
	})
}

// pair is the one-time helper's Deps.Pair: install.Pair on the fake System
// and the PC's store; the helpee allows (without screen view while away).
func (p *permRig) pair(ctx context.Context, sup string, r proto.PairRequest) (proto.PairResult, error) {
	return install.Pair(ctx, install.PairDeps{
		Sys: p.sys, Store: p.store,
		Self: `C:\Users\oma\Downloads\helper.exe`, Version: version.Version,
		RelayURL: p.URL, Lang: "de",
		Ask: func(_ context.Context, q install.Question) (bool, bool) {
			p.mu.Lock()
			defer p.mu.Unlock()
			p.asked = append(p.asked, q)
			return true, false
		},
		Forget: func(ctx context.Context, st device.State) error {
			return relay.ForgetDevice(ctx, st.RelayURL, st.DeviceID, st.Key)
		},
	}, sup, r)
}

func (p *permRig) questions() []install.Question {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.Clone(p.asked)
}

func (p *permRig) log(line string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.logs = append(p.logs, line)
}

func (p *permRig) activity() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.Clone(p.logs)
}

// setUp connects to a one-time helper with its code and sets permanent
// access up as pcName. The one-time session stays open.
func (p *permRig) setUp() (sessionID string, dev supporter.Device, h *helperRun) {
	t := p.t
	t.Helper()
	h = p.startOneTime()
	id, hello, err := p.m.Connect(ctx5(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect with the code: %v", err)
	}
	if !slices.Contains(hello.Caps, proto.CapPermanentSetup) || hello.Version != version.Version {
		t.Fatalf("one-time hello: version %q caps %v, want %q with %s", hello.Version, hello.Caps, version.Version, proto.CapPermanentSetup)
	}
	dev, res, err := p.m.RequestPermanent(ctx5(t), id, pcName, "für später")
	if err != nil || !res.Allowed {
		t.Fatalf("RequestPermanent = %+v, %v", res, err)
	}
	return id, dev, h
}

// endOneTime ends the one-time session and waits for the helper to stop
// (it lets go of the session lock).
func (p *permRig) endOneTime(id string, h *helperRun) {
	p.t.Helper()
	if err := p.m.End(ctx5(p.t), id); err != nil {
		p.t.Fatalf("End the one-time session: %v", err)
	}
	h.wait(p.t)
}

// wait returns RunClient's result, leaving it for the cleanup.
func (h *helperRun) wait(t *testing.T) error {
	t.Helper()
	select {
	case err := <-h.done:
		h.done <- err
		return err
	case <-time.After(5 * time.Second):
		t.Fatal("helper did not stop")
		return nil
	}
}

// startService starts the service on the saved state, as Windows does once
// install started it, and waits until its device connection is up.
func (p *permRig) startService() *runningService {
	t := p.t
	t.Helper()
	if st := p.sys.State(); st != install.ServiceRunning {
		t.Fatalf("service state %v, want running: permanent access setup did not start it", st)
	}
	for len(p.online) > 0 {
		<-p.online
	}
	svc := service.New(service.Deps{
		Store:     p.store,
		Lock:      p.newLock(),
		Summaries: p.store,
		NewRelay:  p.newRelay,
		Sessions:  p.sessions,
		Launcher:  servicetest.NewLauncher(),
		Exec:      p.svcExec,
		Classify:  readOnly{},
		Info: func(lang string) proto.Hello {
			return proto.Hello{Computer: "OMA-PC", User: `NT AUTHORITY\SYSTEM`, OSVersion: "Windows 11", Lang: lang}
		},
		Log:    p.log,
		Remove: func() error { return install.RemovePermanent(p.sys) },
	})
	ctx, cancel := context.WithCancel(context.Background())
	rs := &runningService{svc: svc, done: make(chan struct{})}
	go func() {
		rs.err = svc.Run(ctx)
		close(rs.done)
	}()
	rs.stop = sync.OnceFunc(func() {
		cancel()
		select {
		case <-rs.done:
		case <-time.After(10 * time.Second):
			t.Error("service did not stop")
		}
	})
	t.Cleanup(rs.stop)
	select {
	case <-p.online:
	case <-rs.done:
		t.Fatalf("service stopped at start: %v", rs.err)
	case <-time.After(5 * time.Second):
		t.Fatal("the service's device connection did not come up")
	}
	return rs
}

// newRelay is Deps.NewRelay: service.NewRelay, watched.
func (p *permRig) newRelay(st device.State) service.Relay {
	return watchedRelay{Relay: service.NewRelay(st), p: p}
}

type watchedRelay struct {
	service.Relay
	p *permRig
}

func (r watchedRelay) Connect(ctx context.Context) (service.Incoming, error) {
	in, err := r.Relay.Connect(ctx)
	if err != nil {
		r.p.relayErr(err)
		return nil, err
	}
	select {
	case r.p.online <- struct{}{}:
	default:
	}
	return watchedIncoming{Incoming: in, p: r.p}, nil
}

type watchedIncoming struct {
	service.Incoming
	p *permRig
}

func (in watchedIncoming) Next(ctx context.Context) (string, error) {
	tok, err := in.Incoming.Next(ctx)
	if err != nil {
		in.p.relayErr(err)
	}
	return tok, err
}

func (p *permRig) relayErr(err error) {
	select {
	case p.relayErrs <- err:
	default:
	}
}

// waitRelayErr waits for the service's device connection to fail with want.
func (p *permRig) waitRelayErr(want error) {
	p.t.Helper()
	timeout := time.After(5 * time.Second)
	for {
		select {
		case err := <-p.relayErrs:
			if errors.Is(err, want) {
				return
			}
		case <-timeout:
			p.t.Fatalf("the service's device connection did not fail with %v", want)
		}
	}
}

// connect connects to target, trying again while the relay still has the
// previous session with the PC (or the PC between connections).
func (p *permRig) connect(target string) (string, proto.Hello, error) {
	end := time.Now().Add(5 * time.Second)
	for {
		id, hello, err := p.m.Connect(ctx5(p.t), target)
		if (errors.Is(err, relay.ErrDeviceBusy) || errors.Is(err, relay.ErrDeviceOffline)) && time.Now().Before(end) {
			time.Sleep(20 * time.Millisecond)
			continue
		}
		return id, hello, err
	}
}

// mustRun runs a script in session id through the service.
func (p *permRig) mustRun(id, script string) {
	p.t.Helper()
	s, err := p.m.Get(id)
	if err != nil {
		p.t.Fatal(err)
	}
	res, err := s.Run(ctx5(p.t), script, 10*time.Second, "")
	if err != nil || res.Stdout != "service: "+script {
		p.t.Fatalf("Run(%q) = %+v, %v", script, res, err)
	}
}

func (p *permRig) mustDevices() []supporter.DeviceInfo {
	p.t.Helper()
	infos, err := p.m.Devices(ctx5(p.t))
	if err != nil {
		p.t.Fatalf("Devices: %v", err)
	}
	return infos
}

func waitFor(t *testing.T, what string, cond func() bool) {
	t.Helper()
	end := time.Now().Add(5 * time.Second)
	for !cond() {
		if time.Now().After(end) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// TestE2EPairAndReconnect: permanent access is set up in a one-time
// session; the service, started on the saved state, lets the supporter in
// by name with nobody at the PC, and says who is there when someone is.
func TestE2EPairAndReconnect(t *testing.T) {
	p := newPermRig(t)
	id, dev, h := p.setUp()

	// The human supporter confirmed, then the helpee was asked.
	if reqs := p.approver.requests(); len(reqs) != 1 || reqs[0].PCName != pcName || reqs[0].Replaces != "" || reqs[0].Computer != "OMA-PC" {
		t.Fatalf("supporter confirmations = %+v", reqs)
	}
	want := install.Question{Supporter: "Tom", PCName: pcName, Note: "für später"}
	if qs := p.questions(); len(qs) != 1 || qs[0] != want {
		t.Fatalf("helpee questions = %+v, want [%+v]", qs, want)
	}
	// The PC keeps its identity and whom it lets in; the supporter keeps
	// the PC's key.
	st, ok := p.store.State()
	switch {
	case !ok || st.Pairing == nil:
		t.Fatalf("no pairing saved: %+v", st)
	case st.DeviceID != dev.ID || !st.Key.Public().(ed25519.PublicKey).Equal(dev.PublicKey):
		t.Fatalf("device %s/%x saved, supporter has %s/%x", st.DeviceID, st.Key.Public(), dev.ID, dev.PublicKey)
	case !st.Pairing.SupporterKey.Equal(p.client.Key.Public()) || st.Pairing.SupporterName != "Tom" || st.Pairing.ScreenAway:
		t.Fatalf("pairing = %+v", st.Pairing)
	case st.RelayURL != p.URL || st.Lang != "de":
		t.Fatalf("state relay %q lang %q", st.RelayURL, st.Lang)
	}
	// Installed, with the turn-off entry and the service started.
	if p.sys.Entry() == nil {
		t.Fatal("no Apps & features entry")
	}
	if _, ok := p.sys.Shortcuts()[install.TurnOffShortcut(p.sys, "de")]; !ok {
		t.Fatalf("no German turn-off entry in %v", p.sys.Shortcuts())
	}
	if infos := p.mustDevices(); len(infos) != 1 || infos[0].ID != dev.ID || infos[0].Name != pcName || !infos[0].Registered || infos[0].Online || infos[0].RelayOnly {
		t.Fatalf("devices before the service runs = %+v", infos)
	}

	p.endOneTime(id, h)
	p.startService()
	if infos := p.mustDevices(); len(infos) != 1 || !infos[0].Online {
		t.Fatalf("devices with the service running = %+v", infos)
	}

	// Nobody at the PC: no prompt, scripts run, screenshots can't.
	sid, hello, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect by name: %v", err)
	}
	switch {
	case !hello.Permanent || hello.ConsoleUser != nil || hello.Locked || hello.IdleSec != -1 || hello.ScreenAway:
		t.Fatalf("permanent hello = %+v", hello)
	case hello.Computer != "OMA-PC" || hello.User != `NT AUTHORITY\SYSTEM` || hello.Mode != proto.ModeSupervised:
		t.Fatalf("permanent hello = %+v", hello)
	case !slices.Contains(hello.Caps, proto.CapPermanent) || hello.Version != version.Version:
		t.Fatalf("permanent hello version %q caps %v", hello.Version, hello.Caps)
	}
	p.mustRun(sid, "Get-Date")
	s, _ := p.m.Get(sid)
	if _, err := s.Screenshot(ctx5(t), ""); err == nil || !strings.Contains(err.Error(), proto.ErrNobodyLoggedIn) {
		t.Fatalf("Screenshot with nobody logged in: %v", err)
	}
	if on, err := s.AskScreenView(ctx5(t), "Fehler ansehen"); on || err == nil || !strings.Contains(err.Error(), proto.ErrNobodyAtPC) {
		t.Fatalf("AskScreenView with nobody logged in = %v, %v; want %q at once", on, err, proto.ErrNobodyAtPC)
	}
	if err := p.m.End(ctx5(t), sid); err != nil {
		t.Fatal(err)
	}
	logged := strings.Join(p.activity(), "\n")
	if !strings.Contains(logged, "Tom") || !strings.Contains(logged, "Get-Date") {
		t.Fatalf("activity log:\n%s", logged)
	}

	// Alice is logged on with the screen locked; connect by ID this time.
	p.sessions.Logon(1, alice, true)
	p.sessions.SetLocked(1, true)
	sid, hello, err = p.connect(dev.ID)
	if err != nil {
		t.Fatalf("Connect by ID: %v", err)
	}
	if hello.ConsoleUser == nil || *hello.ConsoleUser != alice || !hello.Locked {
		t.Fatalf("hello with Alice at a locked screen = %+v", hello)
	}
	s, _ = p.m.Get(sid)
	if _, err := s.Screenshot(ctx5(t), ""); err == nil || !strings.Contains(err.Error(), proto.ErrScreenLocked) {
		t.Fatalf("Screenshot at a locked screen: %v", err)
	}
	p.mustRun(sid, "Get-Printer")
}

// TestE2ERemoveDevice: the supporter removes the PC; the relay drops the
// device's connection, and neither this supporter nor one that still has
// the PC's key can connect.
func TestE2ERemoveDevice(t *testing.T) {
	p := newPermRig(t)
	id, dev, h := p.setUp()
	p.endOneTime(id, h)
	p.startService()
	sid, _, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	p.m.End(ctx5(t), sid)

	if err := p.m.RemoveDevice(ctx5(t), pcName); err != nil {
		t.Fatalf("RemoveDevice: %v", err)
	}
	p.waitRelayErr(relay.ErrUnknownDevice)
	if _, _, err := p.m.Connect(ctx5(t), pcName); !errors.Is(err, supporter.ErrNoSuchDevice) {
		t.Fatalf("Connect after removal: %v, want ErrNoSuchDevice", err)
	}
	// A supporter PC that still lists the device (say, an old key export).
	if _, err := p.client.ConnectDevice(ctx5(t), dev); !errors.Is(err, relay.ErrNoSuchDevice) {
		t.Fatalf("ConnectDevice with the old entry: %v, want relay.ErrNoSuchDevice", err)
	}
	if infos := p.mustDevices(); len(infos) != 0 {
		t.Fatalf("devices after removal = %+v", infos)
	}
}

// TestE2ETurnOff: the client turns permanent access off during a session:
// the session ends, the relay forgets the device, the service and the
// turn-off entry are removed, and the supporter can't connect.
func TestE2ETurnOff(t *testing.T) {
	p := newPermRig(t)
	id, _, h := p.setUp()
	p.endOneTime(id, h)
	rs := p.startService()
	sid, _, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}

	if err := rs.svc.TurnOff(ctx5(t)); err != nil {
		t.Fatalf("TurnOff: %v", err)
	}
	// Get reports an ended session once, then forgets it.
	var ended error
	waitFor(t, "the session to end", func() bool {
		_, ended = p.m.Get(sid)
		return ended != nil
	})
	if err := ended; !errors.Is(err, supporter.ErrSessionEnded) || !strings.Contains(err.Error(), proto.ReasonTurnedOff) {
		t.Fatalf("session after turn-off: %v, want ended (%s)", err, proto.ReasonTurnedOff)
	}
	select {
	case <-rs.done:
		if rs.err != nil {
			t.Fatalf("Run after turn-off: %v", rs.err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return after turn-off")
	}

	if _, ok := p.store.State(); ok {
		t.Fatal("device.json is still there")
	}
	if st := p.sys.State(); st != install.ServiceMissing {
		t.Fatalf("service state %v, want deleted", st)
	}
	if _, ok := p.sys.Shortcuts()[install.TurnOffShortcut(p.sys, "de")]; ok {
		t.Fatal("the turn-off entry is still there")
	}
	if p.sys.Entry() == nil {
		t.Fatal("turning off uninstalled the program")
	}
	if infos := p.mustDevices(); len(infos) != 1 || infos[0].Registered || infos[0].Online || infos[0].RelayOnly {
		t.Fatalf("devices after turn-off = %+v, want one, not registered", infos)
	}
	if _, _, err := p.m.Connect(ctx5(t), pcName); !errors.Is(err, relay.ErrNoSuchDevice) {
		t.Fatalf("Connect after turn-off: %v, want relay.ErrNoSuchDevice", err)
	}
	if logs := p.activity(); !slices.Contains(logs, i18n.T("de", "act_permanent_off")) {
		t.Fatalf("activity log %q lacks the turn-off", logs)
	}
}

// TestE2ESwappedDeviceKey: with another key stored for the PC (a relay
// that swaps keys looks the same), the pinned handshake fails before any
// request; the PC runs nothing and logs nothing.
func TestE2ESwappedDeviceKey(t *testing.T) {
	p := newPermRig(t)
	id, dev, h := p.setUp()
	p.endOneTime(id, h)
	p.startService()

	otherPub, _, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	swapped := dev
	swapped.PublicKey = otherPub
	if err := p.devices.Put(swapped); err != nil {
		t.Fatal(err)
	}
	if _, _, err := p.connect(pcName); !errors.Is(err, secure.ErrPeerKey) {
		t.Fatalf("Connect with a swapped device key: %v, want ErrPeerKey", err)
	}
	if n := p.svcExec.n.Load(); n != 0 {
		t.Fatalf("the PC ran %d scripts", n)
	}
	if logs := p.activity(); len(logs) != 0 {
		t.Fatalf("the PC logged %q for a failed handshake", logs)
	}

	// With the right key back, the PC is reachable again.
	if err := p.devices.Put(dev); err != nil {
		t.Fatal(err)
	}
	sid, _, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect with the right key: %v", err)
	}
	p.mustRun(sid, "Get-Date")
}

// TestE2EBusy: one session per PC. A permanent connect while a one-time
// session holds the lock is refused, and works once it ends; a one-time
// helper started during a permanent session shows its code, but a
// supporter joining it is refused.
func TestE2EBusy(t *testing.T) {
	p := newPermRig(t)
	id, _, h := p.setUp() // the one-time session stays open: it holds the lock
	p.startService()

	if _, _, err := p.connect(pcName); !errors.Is(err, supporter.ErrPCBusy) {
		t.Fatalf("Connect during the one-time session: %v, want ErrPCBusy", err)
	}
	if n := p.svcExec.n.Load(); n != 0 {
		t.Fatalf("the PC ran %d scripts", n)
	}
	p.endOneTime(id, h)
	sid, _, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect after the one-time session: %v", err)
	}
	p.mustRun(sid, "Get-Date")

	h2 := p.startOneTime()
	code := h2.code(t) // the code shows during the permanent session (design §5.4)
	if _, _, err := p.manager().Connect(ctx5(t), code); !errors.Is(err, supporter.ErrPCBusy) {
		t.Fatalf("Connect with a code during the permanent session: %v, want ErrPCBusy", err)
	}
	err = h2.wait(t)
	var busy *helper.BusyError
	if !errors.Is(err, helper.ErrPCBusy) || !errors.As(err, &busy) || busy.Supporter != "Tom" {
		t.Fatalf("one-time helper: %v, want ErrPCBusy naming Tom", err)
	}
	p.mustRun(sid, "Get-Service") // the permanent session goes on
}

// TestE2ERePairSameSupporter: the same supporter sets the PC up again under
// the same name in a later one-time session: the PC keeps its device ID
// and key, the relay registration is updated in place, and there is still
// one device.
func TestE2ERePairSameSupporter(t *testing.T) {
	p := newPermRig(t)
	id, dev, h := p.setUp()
	p.endOneTime(id, h)
	rs := p.startService()
	sid, _, err := p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	p.m.End(ctx5(t), sid)

	p.sys.Reset()
	h2 := p.startOneTime()
	id2, _, err := p.m.Connect(ctx5(t), h2.code(t))
	if err != nil {
		t.Fatalf("Connect with the code: %v", err)
	}
	dev2, res, err := p.m.RequestPermanent(ctx5(t), id2, pcName, "")
	if err != nil || !res.Allowed {
		t.Fatalf("RequestPermanent again = %+v, %v", res, err)
	}
	if dev2.ID != dev.ID || res.DeviceID != dev.ID || !dev2.PublicKey.Equal(dev.PublicKey) {
		t.Fatalf("re-paired as %s/%x, was %s/%x", dev2.ID, dev2.PublicKey, dev.ID, dev.PublicKey)
	}
	if reqs := p.approver.requests(); len(reqs) != 2 || reqs[1].Replaces != pcName {
		t.Fatalf("supporter confirmations = %+v, want the second to replace %q", reqs, pcName)
	}
	if qs := p.questions(); len(qs) != 2 || qs[1].Replaces != "" {
		t.Fatalf("helpee questions = %+v, want no replacement for the same supporter", qs)
	}
	calls := p.sys.Calls()
	if !slices.Contains(calls, "StopService") || !slices.Contains(calls, "StartService") {
		t.Fatalf("System calls %q: the running service was not restarted", calls)
	}
	if infos := p.mustDevices(); len(infos) != 1 || infos[0].ID != dev.ID || !infos[0].Registered || infos[0].RelayOnly {
		t.Fatalf("devices after re-pairing = %+v, want one", infos)
	}
	if devs, err := p.devices.List(); err != nil || len(devs) != 1 {
		t.Fatalf("device list = %+v, %v", devs, err)
	}

	p.endOneTime(id2, h2)
	rs.stop() // Windows restarts the service with the new state
	p.startService()
	sid, _, err = p.connect(pcName)
	if err != nil {
		t.Fatalf("Connect after re-pairing: %v", err)
	}
	p.mustRun(sid, "Get-Date")
}
