package helper

import (
	"context"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/windows"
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
	res, err := runClassifierPowerShell(ctx, classifyBootstrap, []byte(stdin), c.timeout, 1<<16)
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

// runClassifierPowerShell runs script as the classifier runs its bootstrap:
// with PowerShell's modules loaded only from the system folders, which only
// administrators can change. The helper runs elevated, and a module the
// user could plant (in Documents, or a folder in the user's PSModulePath)
// would run with its rights as soon as the classifier uses a command. So
// the environment's PSModulePath is replaced by systemModulePath, and the
// command sets it again first thing, before any command can load a module:
// Windows PowerShell may add the user's Documents folder at start-up.
func runClassifierPowerShell(ctx context.Context, script string, stdin []byte, timeout time.Duration, maxOutput int) (ExecResult, error) {
	modules, err := systemModulePath()
	if err != nil {
		return ExecResult{}, err
	}
	command := "$env:PSModulePath='" + strings.ReplaceAll(modules, "'", "''") + "';" + psCommand(script)
	args := append(append([]string(nil), psArgs...), "-Command", command)
	return runPowerShell(ctx, args, withModulePath(os.Environ(), modules), stdin, timeout, maxOutput)
}

// systemModulePath is the PSModulePath of the classifier's PowerShell: its
// own modules in the system directory and the ones installed for every user
// in Program Files.
func systemModulePath() (string, error) {
	sys, err := windows.GetSystemDirectory()
	if err != nil {
		return "", fmt.Errorf("helper: system directory: %w", err)
	}
	pf, err := windows.KnownFolderPath(windows.FOLDERID_ProgramFiles, 0)
	if err != nil {
		return "", fmt.Errorf("helper: Program Files folder: %w", err)
	}
	return filepath.Join(sys, `WindowsPowerShell\v1.0\Modules`) + ";" + filepath.Join(pf, `WindowsPowerShell\Modules`), nil
}

// withModulePath returns environ (KEY=value entries) without any PSModulePath,
// whatever its case, and with PSModulePath=path at the end.
func withModulePath(environ []string, path string) []string {
	env := make([]string, 0, len(environ)+1)
	for _, e := range environ {
		// Entries such as "=C:=C:\dir" have an empty key here: kept.
		if key, _, _ := strings.Cut(e, "="); strings.EqualFold(key, "PSModulePath") {
			continue
		}
		env = append(env, e)
	}
	return append(env, "PSModulePath="+path)
}
