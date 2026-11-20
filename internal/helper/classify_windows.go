package helper

import (
	"context"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
)

// classifyScript decides whether a script only reads; see its comments.
//
//go:embed classify.ps1
var classifyScript string

// classifyTimeout bounds one classification.
const classifyTimeout = 15 * time.Second

// classifyBootstrap reads two base64 lines from stdin, classify.ps1 and the
// script to classify, and runs the first with the second as -Script. Both go
// through stdin so neither is limited by the command line's length.
const classifyBootstrap = "$i=[Console]::In.ReadToEnd().Split(\"`n\");" +
	"$d={param($b)[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b.Trim()))};" +
	"& ([ScriptBlock]::Create((& $d $i[0]))) -Script (& $d $i[1])"

type psClassifier struct{ timeout time.Duration }

// NewPowerShellClassifier returns a Classifier that parses scripts with
// Windows PowerShell's parser, without running them, and accepts only an
// allowlist of read-only commands and constructs.
func NewPowerShellClassifier() Classifier { return psClassifier{timeout: classifyTimeout} }

func (c psClassifier) ReadOnly(ctx context.Context, script string) (bool, string, error) {
	stdin := base64.StdEncoding.EncodeToString([]byte(classifyScript)) + "\n" +
		base64.StdEncoding.EncodeToString([]byte(script)) + "\n"
	args := append(append([]string(nil), psArgs...), "-Command", psCommand(classifyBootstrap))
	res, err := runPowerShell(ctx, args, []byte(stdin), c.timeout, 1<<16)
	switch {
	case err != nil:
		return false, "", fmt.Errorf("helper: classify: %w", err)
	case res.TimedOut:
		return false, "", fmt.Errorf("helper: classify: no answer within %v", c.timeout)
	case res.ExitCode != 0:
		return false, "", fmt.Errorf("helper: classify: PowerShell exited with %d: %s", res.ExitCode, strings.TrimSpace(res.Stderr))
	}
	var v struct {
		ReadOnly *bool  `json:"readonly"`
		Reason   string `json:"reason"`
	}
	if err := json.Unmarshal([]byte(strings.TrimSpace(res.Stdout)), &v); err != nil || v.ReadOnly == nil {
		return false, "", errors.New("helper: classify: unexpected output: " + strings.TrimSpace(res.Stdout+" "+res.Stderr))
	}
	if *v.ReadOnly {
		return true, "", nil
	}
	return false, v.Reason, nil
}
