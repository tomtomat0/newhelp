package helper

import (
	"bytes"
	"context"
	_ "embed"
	"encoding/json"
	"fmt"
	"strings"
	"time"
)

// sysinfoScript prints one JSON object describing this PC; see its comments.
//
//go:embed sysinfo.ps1
var sysinfoScript string

// sysinfoTimeout bounds one run of the script.
const sysinfoTimeout = 60 * time.Second

// sysinfoMaxErr is how much of the script's output goes into an error.
const sysinfoMaxErr = 500

// NewSystemInfo returns a function that runs the system information script
// with e and returns its JSON object. The script only reads, so it does not
// go through the classifier.
func NewSystemInfo(e Executor) func(ctx context.Context) (json.RawMessage, error) {
	return func(ctx context.Context) (json.RawMessage, error) {
		res, err := e.Run(ctx, sysinfoScript, sysinfoTimeout)
		if err != nil {
			return nil, err
		}
		out := bytes.TrimSpace(bytes.TrimPrefix([]byte(res.Stdout), []byte("\xef\xbb\xbf")))
		switch {
		case res.TimedOut:
			return nil, fmt.Errorf("no answer within %v%s", sysinfoTimeout, sysinfoDetail(res))
		case res.ExitCode != 0:
			return nil, fmt.Errorf("PowerShell exited with %d%s", res.ExitCode, sysinfoDetail(res))
		case len(out) == 0 || out[0] != '{' || !json.Valid(out):
			return nil, fmt.Errorf("unexpected output%s", sysinfoDetail(res))
		}
		return json.RawMessage(out), nil
	}
}

// sysinfoDetail is ": " plus the first 500 characters of stderr, or of
// stdout when stderr is empty; empty if both are.
func sysinfoDetail(res ExecResult) string {
	text := strings.TrimSpace(res.Stderr)
	if text == "" {
		text = strings.TrimSpace(res.Stdout)
	}
	if text == "" {
		return ""
	}
	if r := []rune(text); len(r) > sysinfoMaxErr {
		text = string(r[:sysinfoMaxErr])
	}
	return ": " + text
}
