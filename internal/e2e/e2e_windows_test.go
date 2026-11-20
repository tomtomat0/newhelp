//go:build windows

package e2e

import (
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/helper"
)

// TestE2ETimeoutThenNextCommand uses the real PowerShell executor: a command
// that outlives its timeout is killed and the session keeps working.
func TestE2ETimeoutThenNextCommand(t *testing.T) {
	r := newRig(t)
	h := r.startHelper(helper.NewPowerShellExecutor(1 << 20))
	m := r.manager()
	id, _, err := m.Connect(ctx5(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	res, err := s.Run(ctx5(t), "Start-Sleep 30", time.Second)
	if err != nil {
		t.Fatalf("Run (timeout): %v", err)
	}
	if !res.TimedOut {
		t.Fatalf("result = %+v, want timed_out", res)
	}
	res, err = s.Run(ctx5(t), "Write-Output ok", 20*time.Second)
	if err != nil {
		t.Fatalf("Run (next): %v", err)
	}
	if got := res.Stdout; got != "ok\r\n" && got != "ok\n" && got != "ok" {
		t.Fatalf("stdout = %q, want ok", got)
	}
}
