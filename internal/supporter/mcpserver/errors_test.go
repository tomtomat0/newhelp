package mcpserver

import (
	"errors"
	"fmt"
	"testing"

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
		if got := connectErr(tc.err); got != tc.want {
			t.Errorf("connectErr(%v) = %q, want %q", tc.err, got, tc.want)
		}
	}
}
