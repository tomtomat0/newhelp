//go:build windows

package main

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/transport"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// turnOffCase is one run of turnOffFlow with fakes.
type turnOffCase struct {
	pidErr    error
	lookupErr error
	dialErr   error
	supporter string
	confirm   bool
	result    error // agent.TurnOff's error
	done      bool

	told    []string
	asked   []string
	dialled string // the name dialled
	sent    bool
}

// testPipeName is the name the fake directory publishes.
const testPipeName = `\.\pipe\RemoteHelp.1.0123456789abcdef0123456789abcdef`

func (tc *turnOffCase) run(t *testing.T, lang string) int {
	t.Helper()
	return turnOffFlow(lang, turnOffDeps{
		servicePID: func() (uint32, error) { return 42, tc.pidErr },
		lookup: func() (string, error) {
			if tc.lookupErr != nil {
				return "", tc.lookupErr
			}
			return testPipeName, nil
		},
		dial: func(ctx context.Context, name string) (transport.MsgConn, error) {
			tc.dialled = name
			if _, ok := ctx.Deadline(); !ok {
				t.Error("the pipe is dialled without a timeout")
			}
			if tc.dialErr != nil {
				return nil, tc.dialErr
			}
			a, _ := transport.Pipe()
			return a, nil
		},
		turnOff: func(ctx context.Context, c transport.MsgConn, confirm func(string) bool) (string, bool, error) {
			if !confirm(tc.supporter) {
				return tc.supporter, false, nil
			}
			tc.sent = true
			return tc.supporter, tc.done, tc.result
		},
		ask:  func(text string) bool { tc.asked = append(tc.asked, text); return tc.confirm },
		tell: func(text string, flags uint32) { tc.told = append(tc.told, text) },
	})
}

func TestTurnOffNoService(t *testing.T) {
	tc := &turnOffCase{pidErr: service.ErrNoService}
	if code := tc.run(t, "en"); code != 0 {
		t.Errorf("exit %d, want 0", code)
	}
	if len(tc.told) != 1 || tc.told[0] != "Permanent access is not on." || tc.dialled != "" {
		t.Errorf("told %q, dialled %v; want turn_off_none only", tc.told, tc.dialled)
	}
	// Installed but not running: RemoteHelp is not responding.
	tc = &turnOffCase{pidErr: errors.New("service: RemoteHelp is not running")}
	if code := tc.run(t, "de"); code != 1 || len(tc.told) != 1 ||
		tc.told[0] != "RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal." || tc.dialled != "" {
		t.Errorf("stopped service: exit %d, told %q, dialled %v", code, tc.told, tc.dialled)
	}
}

// TestTurnOffPipeFails: a running service that can't be reached is not
// "not responding": the text names the problem (I2), whether no pipe is
// published, it is not there, or another program answers.
func TestTurnOffPipeFails(t *testing.T) {
	for _, c := range []struct {
		lang      string
		lookupErr error
		dialErr   error
		want      string
	}{
		{"en", nil, fmt.Errorf("%w (process 7, not 42)", service.ErrWrongServer),
			"Permanent access could not be turned off: the connection to the RemoteHelp service failed (another program answered instead of the service). Another program may be in the way. Restart the PC and try again; if that does not help, an administrator can remove RemoteHelp in Settings > Apps."},
		{"en", service.ErrNoPipe, nil,
			"Permanent access could not be turned off: the connection to the RemoteHelp service failed (the service has no connection ready for this session). Another program may be in the way. Restart the PC and try again; if that does not help, an administrator can remove RemoteHelp in Settings > Apps."},
		{"de", nil, context.DeadlineExceeded,
			"Der dauerhafte Zugang konnte nicht ausgeschaltet werden: Die Verbindung zum RemoteHelp-Dienst ist fehlgeschlagen (der Dienst hat für diese Sitzung keine Verbindung bereit). Möglicherweise ist ein anderes Programm im Weg. Starten Sie den PC neu und versuchen Sie es noch einmal; wenn das nicht hilft, kann ein Administrator RemoteHelp unter Einstellungen > Apps entfernen."},
		{"de", nil, errors.New("access denied"),
			"Der dauerhafte Zugang konnte nicht ausgeschaltet werden: Die Verbindung zum RemoteHelp-Dienst ist fehlgeschlagen (der Dienst hat nicht geantwortet). Möglicherweise ist ein anderes Programm im Weg. Starten Sie den PC neu und versuchen Sie es noch einmal; wenn das nicht hilft, kann ein Administrator RemoteHelp unter Einstellungen > Apps entfernen."},
	} {
		tc := &turnOffCase{lookupErr: c.lookupErr, dialErr: c.dialErr}
		if code := tc.run(t, c.lang); code != 1 {
			t.Errorf("exit %d, want 1", code)
		}
		if len(tc.told) != 1 || tc.told[0] != c.want {
			t.Errorf("told %q, want %q", tc.told, c.want)
		}
		if c.lookupErr == nil && tc.dialled != testPipeName {
			t.Errorf("dialled %q, want the published name", tc.dialled)
		} else if c.lookupErr != nil && tc.dialled != "" {
			t.Errorf("dialled %q without a published name", tc.dialled)
		}
	}
}

func TestTurnOffConfirmed(t *testing.T) {
	tc := &turnOffCase{supporter: "Tom\x1b", confirm: true, done: true}
	if code := tc.run(t, "en"); code != 0 {
		t.Errorf("exit %d", code)
	}
	if want := "Turn off permanent access for Tom? Tom will no longer be able to connect to this PC without you."; len(tc.asked) != 1 || tc.asked[0] != want {
		t.Errorf("asked %q, want %q", tc.asked, want)
	}
	if !tc.sent || len(tc.told) != 1 || tc.told[0] != "Permanent access is off." {
		t.Errorf("sent %v, told %q", tc.sent, tc.told)
	}
}

func TestTurnOffDeclined(t *testing.T) {
	tc := &turnOffCase{supporter: "", confirm: false}
	if code := tc.run(t, "en"); code != 0 {
		t.Errorf("exit %d", code)
	}
	if len(tc.asked) != 1 || tc.asked[0] != "Turn off permanent access for Your supporter? Your supporter will no longer be able to connect to this PC without you." {
		t.Errorf("asked %q", tc.asked)
	}
	if tc.sent || len(tc.told) != 0 {
		t.Errorf("declined: sent %v, told %q", tc.sent, tc.told)
	}
}

func TestTurnOffServiceError(t *testing.T) {
	tc := &turnOffCase{supporter: "Tom", confirm: true, result: &link.RemoteError{Message: "permanent access could not be turned off"}}
	if code := tc.run(t, "en"); code != 1 {
		t.Errorf("exit %d", code)
	}
	if len(tc.told) != 1 || tc.told[0] != "Permanent access could not be turned off. Try again in a minute." {
		t.Errorf("told %q", tc.told)
	}
	tc = &turnOffCase{supporter: "Tom", confirm: true, result: link.ErrClosed}
	tc.run(t, "en")
	if len(tc.told) != 1 || tc.told[0] != "RemoteHelp is not responding. Try again in a minute." {
		t.Errorf("link closed: told %q", tc.told)
	}
}

// TestTurnOffQuestionFlags: the real question is Yes/No with No the
// default.
func TestTurnOffQuestionFlags(t *testing.T) {
	if turnOffQuestionFlags&winui.MBYesNo == 0 || turnOffQuestionFlags&winui.MBDefButton2 == 0 {
		t.Errorf("flags %#x, want Yes/No with No the default", turnOffQuestionFlags)
	}
}

// partCase runs connectPart with fakes: dials answers each dial in turn
// (nil: connected; the last one repeats), installed says whether the
// service is installed (it can change while the fallback shows).
type partCase struct {
	mu        sync.Mutex
	pipe      string
	published string
	dials     []error
	installed bool
	dialled   []string

	shown   chan string // the fallback's reason
	stopped chan struct{}
}

func newPartCase(pipe string, installed bool, dials ...error) *partCase {
	return &partCase{pipe: pipe, published: testPipeName, dials: dials, installed: installed,
		shown: make(chan string, 1), stopped: make(chan struct{})}
}

func (pc *partCase) setInstalled(on bool) {
	pc.mu.Lock()
	defer pc.mu.Unlock()
	pc.installed = on
}

func (pc *partCase) setDials(errs ...error) {
	pc.mu.Lock()
	defer pc.mu.Unlock()
	pc.dials = errs
}

func (pc *partCase) run(t *testing.T, lang string) transport.MsgConn {
	t.Helper()
	return connectPart(lang, partDeps{
		pipe: pc.pipe,
		lookup: func() (string, error) {
			pc.mu.Lock()
			defer pc.mu.Unlock()
			if pc.published == "" {
				return "", service.ErrNoPipe
			}
			return pc.published, nil
		},
		dial: func(ctx context.Context, name string) (transport.MsgConn, error) {
			if _, ok := ctx.Deadline(); !ok {
				t.Error("dialled without a timeout")
			}
			pc.mu.Lock()
			defer pc.mu.Unlock()
			pc.dialled = append(pc.dialled, name)
			err := pc.dials[0]
			if len(pc.dials) > 1 {
				pc.dials = pc.dials[1:]
			}
			if err != nil {
				return nil, err
			}
			a, _ := transport.Pipe()
			return a, nil
		},
		servicePID: func() (uint32, error) {
			pc.mu.Lock()
			defer pc.mu.Unlock()
			if !pc.installed {
				return 0, service.ErrNoService
			}
			return 42, nil
		},
		fallback: func(reason string, stop <-chan struct{}) error {
			pc.shown <- reason
			<-stop
			close(pc.stopped)
			return nil
		},
		firstWait: time.Second, retry: 5 * time.Millisecond, retryWait: time.Second,
	})
}

func (pc *partCase) names() []string {
	pc.mu.Lock()
	defer pc.mu.Unlock()
	return append([]string(nil), pc.dialled...)
}

// TestConnectPartDirect: the name from the command line is dialled; without
// one, the published name. No fallback.
func TestConnectPartDirect(t *testing.T) {
	pc := newPartCase(`\.\pipe\RemoteHelp.1.ffffffffffffffffffffffffffffffff`, true, nil)
	if c := pc.run(t, "en"); c == nil {
		t.Fatal("not connected")
	}
	if n := pc.names(); len(n) != 1 || n[0] != pc.pipe {
		t.Fatalf("dialled %q", n)
	}
	pc = newPartCase("", true, nil)
	if c := pc.run(t, "en"); c == nil {
		t.Fatal("not connected")
	}
	if n := pc.names(); len(n) != 1 || n[0] != testPipeName {
		t.Fatalf("dialled %q, want the published name", n)
	}
	select {
	case r := <-pc.shown:
		t.Fatalf("fallback shown: %q", r)
	default:
	}
}

// TestConnectPartNoService: the pipe can't be reached and the service is
// not installed: nothing to show, the part exits.
func TestConnectPartNoService(t *testing.T) {
	pc := newPartCase("", false, context.DeadlineExceeded)
	if c := pc.run(t, "en"); c != nil {
		t.Fatal("connected")
	}
	select {
	case r := <-pc.shown:
		t.Fatalf("fallback shown: %q", r)
	default:
	}
}

// TestConnectPartFallback (I2): the server is not the service (a squatter)
// while the service is installed: the fallback tray shows, naming the
// problem, instead of the part exiting silently. Once the service answers
// on the published name (its new name), the fallback goes and the part
// runs with that connection.
func TestConnectPartFallback(t *testing.T) {
	wrong := fmt.Errorf("%w (process 7, not 42)", service.ErrWrongServer)
	pc := newPartCase(`\.\pipe\RemoteHelp.1.ffffffffffffffffffffffffffffffff`, true, wrong, wrong, wrong)
	got := make(chan transport.MsgConn, 1)
	go func() { got <- pc.run(t, "en") }()
	select {
	case r := <-pc.shown:
		if r != "another program answered instead of the service" {
			t.Errorf("reason %q", r)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("no fallback")
	}
	pc.setDials(nil)
	select {
	case c := <-got:
		if c == nil {
			t.Fatal("not connected after the service answered")
		}
	case <-time.After(10 * time.Second):
		t.Fatal("connectPart did not return")
	}
	select {
	case <-pc.stopped:
	default:
		t.Fatal("the fallback was not stopped")
	}
	if n := pc.names(); n[len(n)-1] != testPipeName {
		t.Fatalf("dialled %q; the retries should use the published name", n)
	}
}

// TestConnectPartFallbackUninstalled: while the fallback shows, the service
// is removed: the fallback goes and the part exits.
func TestConnectPartFallbackUninstalled(t *testing.T) {
	pc := newPartCase("", true, service.ErrNoPipe)
	pc.published = ""
	got := make(chan transport.MsgConn, 1)
	go func() { got <- pc.run(t, "de") }()
	select {
	case r := <-pc.shown:
		if r != "der Dienst hat für diese Sitzung keine Verbindung bereit" {
			t.Errorf("reason %q", r)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("no fallback")
	}
	pc.setInstalled(false)
	select {
	case c := <-got:
		if c != nil {
			t.Fatal("connected")
		}
	case <-time.After(10 * time.Second):
		t.Fatal("connectPart did not return")
	}
}
