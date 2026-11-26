//go:build windows

package main

import (
	"context"
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/service"
	"github.com/tomtomat0/newhelp/internal/transport"
	"github.com/tomtomat0/newhelp/internal/winui"
)

// turnOffCase is one run of turnOffFlow with fakes.
type turnOffCase struct {
	pidErr    error
	dialErr   error
	supporter string
	confirm   bool
	result    error // agent.TurnOff's error
	done      bool

	told    []string
	asked   []string
	dialled bool
	sent    bool
}

func (tc *turnOffCase) run(t *testing.T, lang string) int {
	t.Helper()
	return turnOffFlow(lang, turnOffDeps{
		servicePID: func() (uint32, error) { return 42, tc.pidErr },
		dial: func(ctx context.Context) (transport.MsgConn, error) {
			tc.dialled = true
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
	if len(tc.told) != 1 || tc.told[0] != "Permanent access is not on." || tc.dialled {
		t.Errorf("told %q, dialled %v; want turn_off_none only", tc.told, tc.dialled)
	}
	// Installed but not running: RemoteHelp is not responding.
	tc = &turnOffCase{pidErr: errors.New("service: RemoteHelp is not running")}
	if code := tc.run(t, "de"); code != 1 || len(tc.told) != 1 ||
		tc.told[0] != "RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal." || tc.dialled {
		t.Errorf("stopped service: exit %d, told %q, dialled %v", code, tc.told, tc.dialled)
	}
}

func TestTurnOffPipeFails(t *testing.T) {
	tc := &turnOffCase{dialErr: context.DeadlineExceeded}
	if code := tc.run(t, "en"); code != 1 {
		t.Errorf("exit %d, want 1", code)
	}
	if len(tc.told) != 1 || tc.told[0] != "RemoteHelp is not responding. Try again in a minute." {
		t.Errorf("told %q, want turn_off_failed", tc.told)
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
