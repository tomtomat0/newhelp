//go:build windows

package e2e

import (
	"context"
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
	id, _, err := m.Connect(waitCtx(t), h.code(t))
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	s, _ := m.Get(id)

	// Real PowerShell can take a few seconds to start on a busy PC.
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	res, err := s.Run(ctx, "Start-Sleep 30", time.Second, "")
	if err != nil {
		t.Fatalf("Run (timeout): %v", err)
	}
	if !res.TimedOut {
		t.Fatalf("result = %+v, want timed_out", res)
	}
	res, err = s.Run(ctx, "Write-Output ok", 20*time.Second, "")
	if err != nil {
		t.Fatalf("Run (next): %v", err)
	}
	if got := res.Stdout; got != "ok\r\n" && got != "ok\n" && got != "ok" {
		t.Fatalf("stdout = %q, want ok", got)
	}
}
