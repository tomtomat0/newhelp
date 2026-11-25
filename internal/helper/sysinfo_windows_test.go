package helper

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"
)

// stubExec returns one fixed result.
type stubExec struct {
	res     ExecResult
	err     error
	timeout time.Duration
}

func (s *stubExec) Run(ctx context.Context, script string, timeout time.Duration) (ExecResult, error) {
	s.timeout = timeout
	return s.res, s.err
}

func TestSystemInfoRealPowerShell(t *testing.T) {
	start := time.Now()
	raw, err := NewSystemInfo(NewPowerShellExecutor(1 << 20))(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if d := time.Since(start); d > 60*time.Second {
		t.Fatalf("took %v", d)
	}
	var v struct {
		OS     map[string]any   `json:"os"`
		Memory map[string]any   `json:"memory"`
		Disks  []map[string]any `json:"disks"`
		Errors []string         `json:"errors"`
	}
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatalf("%v: %s", err, raw)
	}
	if b, _ := v.OS["build"].(string); b == "" {
		t.Fatalf("os.build empty: %s", raw)
	}
	if v.Memory == nil || len(v.Disks) == 0 {
		t.Fatalf("memory or disks missing: %s", raw)
	}
	var keys map[string]json.RawMessage
	json.Unmarshal(raw, &keys)
	for _, k := range []string{"os", "computer", "cpu", "memory", "disks", "gpus", "network", "audio", "problem_devices", "battery", "pending_reboot", "defender", "errors"} {
		if _, ok := keys[k]; !ok {
			t.Errorf("key %q missing", k)
		}
	}
	t.Logf("errors reported: %v", v.Errors)
}

func TestSystemInfoBadOutput(t *testing.T) {
	long := strings.Repeat("e", 700)
	cases := []struct {
		name string
		res  ExecResult
		err  error
		want string
	}{
		{"not json", ExecResult{Stdout: "oops"}, nil, "oops"},
		{"not an object", ExecResult{Stdout: "[1]"}, nil, "[1]"},
		{"exit code", ExecResult{Stdout: "{}", Stderr: "boom", ExitCode: 1}, nil, "boom"},
		{"timed out", ExecResult{Stdout: "{}", TimedOut: true}, nil, "no answer"},
		{"executor error", ExecResult{}, context.Canceled, "canceled"},
		{"stderr cut", ExecResult{Stdout: "x", Stderr: long}, nil, strings.Repeat("e", 500)},
	}
	for _, c := range cases {
		_, err := NewSystemInfo(&stubExec{res: c.res, err: c.err})(context.Background())
		if err == nil || !strings.Contains(err.Error(), c.want) {
			t.Errorf("%s: err = %v, want containing %q", c.name, err, c.want)
		}
		if c.name == "stderr cut" && strings.Contains(err.Error(), strings.Repeat("e", 501)) {
			t.Errorf("stderr not cut to 500")
		}
	}
}

func TestSystemInfoAcceptsBOM(t *testing.T) {
	e := &stubExec{res: ExecResult{Stdout: "\xef\xbb\xbf {\"a\":1}\r\n"}}
	raw, err := NewSystemInfo(e)(context.Background())
	if err != nil || string(raw) != `{"a":1}` {
		t.Fatalf("raw = %q, err = %v", raw, err)
	}
	if e.timeout != 60*time.Second {
		t.Fatalf("timeout = %v", e.timeout)
	}
}

// TestSystemInfoTimeBudget: the script's sections share a 40 s budget with
// 10 s per CIM query; with no budget left, every section is skipped and
// says so in errors, and the output is still one JSON object with every key.
func TestSystemInfoTimeBudget(t *testing.T) {
	script := strings.ReplaceAll(sysinfoScript, "\r\n", "\n")
	for _, want := range []string{"$cimTimeout = 10\n", "$budget = 40\n", "[math]::Min(8, (Get-Left))"} {
		if !strings.Contains(script, want) {
			t.Fatalf("script lacks %q", want)
		}
	}
	script = strings.Replace(script, "$budget = 40\n", "$budget = 0\n", 1)
	res, err := NewPowerShellExecutor(1<<20).Run(context.Background(), script, 60*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	var v struct {
		Errors []string `json:"errors"`
	}
	out := strings.TrimSpace(strings.TrimPrefix(res.Stdout, "\xef\xbb\xbf"))
	if err := json.Unmarshal([]byte(out), &v); err != nil {
		t.Fatalf("%v: %q (stderr %q)", err, res.Stdout, res.Stderr)
	}
	want := []string{"os", "computer", "cpu", "memory", "disks", "gpus", "network", "audio and problem_devices", "battery", "pending_reboot", "defender"}
	if len(v.Errors) != len(want) {
		t.Fatalf("errors %q, want one per section", v.Errors)
	}
	for i, s := range want {
		if v.Errors[i] != s+": skipped: time budget" {
			t.Errorf("errors[%d] = %q, want %q", i, v.Errors[i], s+": skipped: time budget")
		}
	}
}
