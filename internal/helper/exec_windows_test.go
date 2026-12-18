package helper

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

func runPS(t *testing.T, maxOutput int, script string, timeout time.Duration) ExecResult {
	t.Helper()
	res, err := NewPowerShellExecutor(maxOutput).Run(context.Background(), script, timeout)
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	return res
}

func TestExecutorUTF8(t *testing.T) {
	t.Parallel()
	res := runPS(t, 1<<20, "Write-Output 'Gerät für Größe'", 30*time.Second)
	if res.Stdout != "Gerät für Größe\r\n" {
		t.Fatalf("stdout = %q", res.Stdout)
	}
	if res.ExitCode != 0 || res.TimedOut || res.Truncated || res.Stderr != "" {
		t.Fatalf("unexpected result %+v", res)
	}
}

func TestExecutorNativeStdinHasNoBOM(t *testing.T) {
	t.Parallel()
	// findstr /n numbers the lines it reads from stdin, byte for byte.
	res := runPS(t, 1<<20, `'hi' | findstr /n "^"`, 30*time.Second)
	if res.Stdout != "1:hi\r\n" {
		t.Fatalf("stdout = %q", res.Stdout)
	}
}

func TestExecutorExitCode(t *testing.T) {
	t.Parallel()
	if res := runPS(t, 1<<20, "exit 3", 30*time.Second); res.ExitCode != 3 {
		t.Fatalf("exit code = %d, want 3", res.ExitCode)
	}
}

func TestExecutorStderr(t *testing.T) {
	t.Parallel()
	res := runPS(t, 1<<20, "Write-Error x", 30*time.Second)
	if !strings.Contains(res.Stderr, "x") {
		t.Fatalf("stderr = %q", res.Stderr)
	}
	if strings.Contains(res.Stderr, "CLIXML") {
		t.Fatalf("stderr is CLIXML: %q", res.Stderr)
	}
}

// pingChildScript starts a long ping as a child process, prints its process
// id as "pid=N", then waits.
const pingChildScript = "$p = Start-Process ping -ArgumentList '-n','60','127.0.0.1' -NoNewWindow -PassThru; Write-Output \"pid=$($p.Id)\"; Start-Sleep 60"

var pidLine = regexp.MustCompile(`(?m)^pid=(\d+)\r?$`)

// childPID returns the process id pingChildScript printed.
func childPID(t *testing.T, stdout string) uint32 {
	t.Helper()
	m := pidLine.FindStringSubmatch(stdout)
	if m == nil {
		t.Fatalf("no pid line in stdout %q", stdout)
	}
	pid, err := strconv.ParseUint(m[1], 10, 32)
	if err != nil {
		t.Fatal(err)
	}
	return uint32(pid)
}

// assertExited fails if the process pid is still running.
func assertExited(t *testing.T, pid uint32) {
	t.Helper()
	h, err := windows.OpenProcess(windows.SYNCHRONIZE, false, pid)
	if err != nil {
		return // no such process any more
	}
	defer windows.CloseHandle(h)
	ev, err := windows.WaitForSingleObject(h, 1000)
	if err != nil || ev != windows.WAIT_OBJECT_0 {
		t.Fatalf("child process %d is still running", pid)
	}
}

func TestExecutorTimeoutKillsTree(t *testing.T) {
	t.Parallel()
	// Long enough for a cold powershell.exe on a busy PC to start the child
	// before the timeout; the script itself runs far longer.
	start := time.Now()
	res := runPS(t, 1<<20, pingChildScript, 12*time.Second)
	if elapsed := time.Since(start); elapsed > 20*time.Second {
		t.Fatalf("Run took %v", elapsed)
	}
	if !res.TimedOut {
		t.Fatalf("TimedOut = false, result %+v", res)
	}
	assertExited(t, childPID(t, res.Stdout))
}

func TestExecutorCancelKillsTree(t *testing.T) {
	t.Parallel()
	// Cancel only once the script has started its child (it writes the pid
	// file then): a cold powershell.exe start can take seconds, and a fixed
	// timeout would cancel before there is a tree to kill.
	pidFile := filepath.Join(t.TempDir(), "pid.txt")
	script := pingChildScript[:strings.LastIndex(pingChildScript, "; Start-Sleep")] +
		"; Set-Content -LiteralPath '" + pidFile + "' -Value $p.Id; Start-Sleep 60"
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	type out struct {
		res ExecResult
		err error
	}
	done := make(chan out, 1)
	go func() {
		res, err := NewPowerShellExecutor(1<<20).Run(ctx, script, time.Minute)
		done <- out{res, err}
	}()
	deadline := time.Now().Add(30 * time.Second)
	for {
		if b, err := os.ReadFile(pidFile); err == nil && len(strings.TrimSpace(string(b))) > 0 {
			break
		}
		if time.Now().After(deadline) {
			cancel()
			t.Fatal("the script never started its child")
		}
		time.Sleep(20 * time.Millisecond)
	}
	start := time.Now()
	cancel()
	var o out
	select {
	case o = <-done:
	case <-time.After(10 * time.Second):
		t.Fatal("Run did not return after the cancel")
	}
	if elapsed := time.Since(start); elapsed > 5*time.Second {
		t.Fatalf("Run took %v after the cancel", elapsed)
	}
	if !errors.Is(o.err, context.Canceled) {
		t.Fatalf("err = %v, want the context's error", o.err)
	}
	if o.res.TimedOut {
		t.Fatal("a cancelled run must not report TimedOut")
	}
	assertExited(t, childPID(t, o.res.Stdout))
}

func TestExecutorTruncates(t *testing.T) {
	t.Parallel()
	res := runPS(t, 1000, "'x'*5000", 30*time.Second)
	if len(res.Stdout) != 1000 || !res.Truncated {
		t.Fatalf("len(stdout) = %d, truncated = %v", len(res.Stdout), res.Truncated)
	}
	if res.ExitCode != 0 {
		t.Fatalf("exit code = %d", res.ExitCode)
	}
}

func TestExecutorTruncatesOnRuneBoundary(t *testing.T) {
	t.Parallel()
	// 'x' then 'ä' (2 bytes in UTF-8): a 1000-byte cut would split a rune.
	res := runPS(t, 1000, "'x' + 'ä'*5000", 30*time.Second)
	if len(res.Stdout) != 999 || !res.Truncated {
		t.Fatalf("len(stdout) = %d, truncated = %v", len(res.Stdout), res.Truncated)
	}
}

// padding is a comment line that makes a script longer than any command line.
var padding = "# " + strings.Repeat("a", 12000) + "\n"

func TestExecutorLongScript(t *testing.T) {
	t.Parallel()
	// While it runs, the script looks for a temporary copy of itself.
	script := padding + "$n = @(Get-ChildItem $env:TEMP -Filter 'remotehelp-*.ps1').Count\n" +
		"Write-Output \"ok temp=$n path=$PSCommandPath\""
	if len(script) < 12000 {
		t.Fatal("script too short")
	}
	before, err := filepath.Glob(filepath.Join(os.TempDir(), "remotehelp-*.ps1"))
	if err != nil {
		t.Fatal(err)
	}
	res := runPS(t, 1<<20, script, 30*time.Second)
	if want := fmt.Sprintf("ok temp=%d path=\r\n", len(before)); res.Stdout != want || res.ExitCode != 0 {
		t.Fatalf("stdout = %q, stderr = %q, exit %d", res.Stdout, res.Stderr, res.ExitCode)
	}
}

// TestExecutorShortAndLongScriptsRunAlike runs each script as written and
// with a long comment in front: both must behave the same.
func TestExecutorShortAndLongScriptsRunAlike(t *testing.T) {
	t.Parallel()
	umlauts := strings.Repeat("Größe ä ö ü ß € ", 400) // about 9 KB of UTF-8
	for _, tc := range []struct{ name, script, want string }{
		{"param block", "param([string]$Name = 'Welt')\nWrite-Output \"Hallo $Name\"", "Hallo Welt\r\n"},
		{"script path", "Write-Output \"[$PSCommandPath][$PSScriptRoot]\"", "[][]\r\n"},
		{"stdin at end", "$in = [Console]::In.ReadToEnd(); Write-Output \"stdin=$($in.Length)\"", "stdin=0\r\n"},
		{"non-ASCII text", "Write-Output '" + umlauts + "'", umlauts + "\r\n"},
		{"script scope", "$x = 5; function f { $x }; Write-Output (f)", "5\r\n"},
	} {
		for _, long := range []bool{false, true} {
			name, script := tc.name, tc.script
			if long {
				name += "/long"
				if strings.HasPrefix(script, "param") {
					script = strings.Replace(script, "\n", "\n"+padding, 1) // comments may follow param
				} else {
					script = padding + script
				}
			}
			t.Run(name, func(t *testing.T) {
				t.Parallel()
				res := runPS(t, 1<<20, script, 30*time.Second)
				if res.Stdout != tc.want || res.ExitCode != 0 || res.Stderr != "" {
					t.Fatalf("stdout = %q, stderr = %q, exit %d; want stdout %q", res.Stdout, res.Stderr, res.ExitCode, tc.want)
				}
			})
		}
	}
}

func TestExecutorScriptErrors(t *testing.T) {
	t.Parallel()
	// A parse error is reported on stderr with a non-zero exit code.
	res := runPS(t, 1<<20, "Write-Output (", 30*time.Second)
	if res.ExitCode == 0 || res.Stderr == "" || res.Stdout != "" {
		t.Fatalf("parse error: %+v", res)
	}
	res = runPS(t, 1<<20, padding+"exit 7", 30*time.Second)
	if res.ExitCode != 7 {
		t.Fatalf("long script exit code = %d, want 7", res.ExitCode)
	}
}
