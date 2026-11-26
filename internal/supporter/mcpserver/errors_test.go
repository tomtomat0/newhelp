package mcpserver

import (
	"errors"
	"fmt"
	"strings"
	"testing"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

func TestSessionErrText(t *testing.T) {
	ended := func(reason string) error {
		return fmt.Errorf("session s1: %w", &supporter.SessionEndedError{Reason: reason})
	}
	for _, tc := range []struct {
		err  error
		want string
	}{
		{ended("idle"), "Session ended (idle)."},
		{ended("time limit"), "Session ended (time limit)."},
		{ended("helper closed"), "Session ended (the helpee closed RemoteHelp)."},
		{ended("connection lost"), "Session ended (connection lost)."},
		{ended("ended by supporter"), "Session ended (ended by the supporter)."},
		{ended("something the helper made up"), "Session ended."},
		{supporter.ErrSessionEnded, "Session ended."},
		{supporter.ErrApprovalDeclined, "The supporter declined this change."},
		{supporter.ErrScreenViewOff, "Screen view is off. Ask the helpee with request_screen_view."},
		{fmt.Errorf("screenshot: %w", supporter.ErrScreenViewOff), "Screen view is off. Ask the helpee with request_screen_view."},
		{supporter.ErrStopped, "The supporter stopped this command."},
		{fmt.Errorf("run: %w", supporter.ErrStopped), "The supporter stopped this command."},
		{errors.New("helper: busy"), "helper: busy"},
		{&supporter.TooOldError{Cap: proto.CapFiles}, "This helper is too old for file access; ask the helpee to download the current helper.exe."},
		{fmt.Errorf("x: %w", &supporter.TooOldError{Cap: proto.CapScreenshot}), "This helper is too old for screenshots; ask the helpee to download the current helper.exe."},
		{&supporter.TooOldError{Cap: proto.CapSystemInfo}, "This helper is too old for system info; ask the helpee to download the current helper.exe."},
	} {
		if got := sessionErr(tc.err); got != tc.want {
			t.Errorf("sessionErr(%v) = %q, want %q", tc.err, got, tc.want)
		}
	}
}

func TestConnectErrText(t *testing.T) {
	for _, tc := range []struct {
		err  error
		want string
	}{
		{fmt.Errorf("pairing: %w", secure.ErrWrongCode), "Wrong code. Ask the helpee to read the new code shown on their screen."},
		{relay.ErrNoSuchChannel, "Code not found or expired. Ask the helpee for the current code."},
		{relay.ErrBadToken, "The relay rejected the supporter token. Run `supporter init` again."},
		{relay.ErrRateLimited, "Too many attempts. Wait a minute and try again."},
		{supporter.ErrNoAnswer, "The helpee did not answer the Allow prompt."},
		{supporter.ErrDenied, "The helpee did not allow the session."},
		{&supporter.SessionEndedError{Reason: "connection lost"}, "Session ended (connection lost)."},
		{errors.New("connect to relay: dial tcp: refused"), "connect to relay: dial tcp: refused"},
	} {
		if got := connectErr(tc.err, ""); got != tc.want {
			t.Errorf("connectErr(%v) = %q, want %q", tc.err, got, tc.want)
		}
	}
}

func TestDeviceErrText(t *testing.T) {
	for _, tc := range []struct {
		err  error
		want string
	}{
		{supporter.ErrPCBusy, "Someone else is connected to this PC. Try again later."},
		{fmt.Errorf("start: %w", supporter.ErrPCBusy), "Someone else is connected to this PC. Try again later."},
		{relay.ErrDeviceOffline, "Müller is offline. The PC must be switched on and connected to the internet."},
		{relay.ErrDeviceBusy, "Another connection to this PC is being set up. Try again in a minute."},
		{relay.ErrNoSuchDevice, "The relay does not know this PC any more: permanent access was turned off on the PC or removed. Set it up again in a live session."},
		{fmt.Errorf("handshake with the PC: %w", secure.ErrPeerKey), "The PC's key does not match the pairing. Do not trust this connection; tell the human supporter."},
		{supporter.ErrPCRefused, "The connection to the PC ended before the session started: its permanent access may have been turned off or replaced, or the connection dropped. Try again; if it keeps failing, set permanent access up again in a live session."},
		{supporter.ErrDenied, "The person at the PC did not allow the session (they ended a session less than an hour ago)."},
		{&supporter.UnknownDeviceError{Target: "X", Known: []string{"A", "B"}}, `Unknown PC "X". Known: A, B.`},
		{&supporter.UnknownDeviceError{Target: "X"}, `Unknown PC "X". Known: none.`},
		{&supporter.SessionEndedError{Reason: proto.ReasonEndedAtPC}, "Session ended (the person at the PC ended the session)."},
		{&supporter.SessionEndedError{Reason: proto.ReasonTurnedOff}, "Session ended (the person at the PC turned permanent access off; set it up again in a live session)."},
	} {
		if got := connectErr(tc.err, "Müller"); got != tc.want {
			t.Errorf("connectErr(%v) = %q, want %q", tc.err, got, tc.want)
		}
	}
	// A lock that failed on the PC is not "busy", for a PC or a code session.
	for _, dev := range []string{"Müller", ""} {
		got := connectErr(fmt.Errorf("start: %w", supporter.ErrPCDataFolder), dev)
		if !strings.Contains(got, `%ProgramData%\RemoteHelp`) || !strings.Contains(got, "not safe to use") ||
			!strings.Contains(got, "Nobody else is connected") || strings.Contains(got, "Someone else") {
			t.Errorf("data folder (%q) = %q", dev, got)
		}
		got = connectErr(supporter.ErrPCSessionLock, dev)
		if !strings.Contains(got, "could not check whether another session is running") || strings.Contains(got, "Someone else") {
			t.Errorf("session lock (%q) = %q", dev, got)
		}
	}
	if got := connectErr(supporter.ErrDenied, ""); got != "The helpee did not allow the session." {
		t.Errorf("code session denial = %q", got)
	}
	for err, want := range map[error]string{
		supporter.ErrNotConfirmed:                            "The supporter did not confirm permanent access.",
		supporter.ErrPermanentDenied:                         "The helpee did not allow permanent access.",
		supporter.ErrNotSupported:                            "This helper is too old for permanent access; ask the helpee to download the current helper.exe.",
		&supporter.TooOldError{Cap: proto.CapPermanentSetup}: "This helper is too old for permanent access; ask the helpee to download the current helper.exe.",
	} {
		if got := permanentErr(err); got != want {
			t.Errorf("permanentErr(%v) = %q, want %q", err, got, want)
		}
	}
}
