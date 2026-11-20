package helper

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
	"time"
	"unicode/utf8"
	"unsafe"

	"golang.org/x/sys/windows"
)

// scriptPrefix runs before every script: no progress records (they would
// reach stderr as CLIXML) and UTF-8 output whatever the system code page.
// Text piped to programs is UTF-8 without a byte order mark, which they would
// read as part of their input.
const scriptPrefix = "$ProgressPreference='SilentlyContinue';[Console]::OutputEncoding=[Text.Encoding]::UTF8;$OutputEncoding=New-Object Text.UTF8Encoding $false;"

// maxCommandLen is the longest -Command argument used; longer scripts go
// through a temporary file so the command line stays around 8 KB.
const maxCommandLen = 8000

const utf8BOM = "\xef\xbb\xbf"

// psArgs are the arguments every PowerShell run starts with.
var psArgs = []string{"-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"}

type psExecutor struct{ maxOutput int }

// NewPowerShellExecutor returns an Executor that runs scripts with Windows
// PowerShell, with the rights of this process and without a window. Stdout
// and stderr are each cut to maxOutput bytes (1<<20 if maxOutput <= 0).
// Every process the script starts is ended when the script ends.
func NewPowerShellExecutor(maxOutput int) Executor {
	if maxOutput <= 0 {
		maxOutput = 1 << 20
	}
	return &psExecutor{maxOutput: maxOutput}
}

// Run runs script. When timeout passes, the script and every process it
// started are ended and the result has TimedOut set. When ctx ends first,
// they are ended too and Run returns ctx's error.
func (e *psExecutor) Run(ctx context.Context, script string, timeout time.Duration) (ExecResult, error) {
	args := append([]string(nil), psArgs...)
	if c := psCommand(script); len(c) <= maxCommandLen {
		args = append(args, "-Command", c)
	} else {
		path, err := writeTempScript(scriptPrefix + script)
		if err != nil {
			return ExecResult{}, err
		}
		defer os.Remove(path)
		args = append(args, "-File", path)
	}
	return runPowerShell(ctx, args, nil, timeout, e.maxOutput)
}

// psCommand returns a -Command argument that runs script after scriptPrefix.
// The script travels as base64 of UTF-8, so no quoting can change it, and is
// dot-sourced like a script file. Not -EncodedCommand: with it, Windows
// PowerShell writes errors to stderr as CLIXML whatever -OutputFormat says.
func psCommand(script string) string {
	return scriptPrefix + ".([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('" +
		base64.StdEncoding.EncodeToString([]byte(script)) + "'))))"
}

// writeTempScript writes s to a new .ps1 file as UTF-8 with a byte order mark,
// so Windows PowerShell does not read it in the ANSI code page.
func writeTempScript(s string) (string, error) {
	f, err := os.CreateTemp("", "remotehelp-*.ps1")
	if err != nil {
		return "", fmt.Errorf("helper: temporary script: %w", err)
	}
	_, werr := f.WriteString(utf8BOM + s)
	cerr := f.Close()
	if err := errors.Join(werr, cerr); err != nil {
		os.Remove(f.Name())
		return "", fmt.Errorf("helper: temporary script: %w", err)
	}
	return f.Name(), nil
}

// powerShellPath is Windows PowerShell's full path, so PATH cannot replace it.
func powerShellPath() (string, error) {
	sys, err := windows.GetSystemDirectory()
	if err != nil {
		return "", fmt.Errorf("helper: system directory: %w", err)
	}
	return filepath.Join(sys, `WindowsPowerShell\v1.0\powershell.exe`), nil
}

// runPowerShell runs powershell.exe with args and stdin (empty if nil) in a
// job object that is closed, ending every process in it, when the run ends.
func runPowerShell(ctx context.Context, args []string, stdin []byte, timeout time.Duration, maxOutput int) (ExecResult, error) {
	if err := ctx.Err(); err != nil {
		return ExecResult{}, err
	}
	exe, err := powerShellPath()
	if err != nil {
		return ExecResult{}, err
	}
	job, err := newKillJob()
	if err != nil {
		return ExecResult{}, err
	}
	jobOpen := true
	closeJob := func() {
		if jobOpen {
			jobOpen = false
			windows.CloseHandle(job)
		}
	}
	defer closeJob()

	// Our own pipes, so the process's exit can be told apart from the end of
	// its output: processes it started may hold the pipes open until the
	// job is closed.
	outR, outW, err := os.Pipe()
	if err != nil {
		return ExecResult{}, err
	}
	errR, errW, err := os.Pipe()
	if err != nil {
		outR.Close()
		outW.Close()
		return ExecResult{}, err
	}
	var inR, inW *os.File
	if stdin != nil {
		if inR, inW, err = os.Pipe(); err != nil {
			outR.Close()
			outW.Close()
			errR.Close()
			errW.Close()
			return ExecResult{}, err
		}
	}

	cmd := exec.Command(exe, args...)
	cmd.Stdout, cmd.Stderr = outW, errW
	if inR != nil {
		cmd.Stdin = inR // otherwise the null device
	}
	// Suspended until it is in the job, so it cannot start a process outside it.
	cmd.SysProcAttr = &syscall.SysProcAttr{
		HideWindow:    true,
		CreationFlags: windows.CREATE_NO_WINDOW | windows.CREATE_SUSPENDED,
	}
	start := time.Now()
	startErr := cmd.Start()
	outW.Close()
	errW.Close()
	if inR != nil {
		inR.Close()
	}

	outC := make(chan cappedOutput, 1)
	errC := make(chan cappedOutput, 1)
	go func() { outC <- readCapped(outR, maxOutput) }()
	go func() { errC <- readCapped(errR, maxOutput) }()
	inDone := make(chan struct{})
	if inW != nil {
		go func() {
			defer close(inDone)
			inW.Write(stdin) // fails if the process exits without reading it
			inW.Close()
		}()
	} else {
		close(inDone)
	}
	// collect waits for the pipes; the job must be closed first.
	collect := func() (stdout, stderr cappedOutput) {
		closeJob()
		stdout, stderr = <-outC, <-errC
		outR.Close()
		errR.Close()
		<-inDone
		return stdout, stderr
	}

	if startErr != nil {
		collect()
		return ExecResult{}, fmt.Errorf("helper: start PowerShell: %w", startErr)
	}
	if err := assignAndResume(job, uint32(cmd.Process.Pid)); err != nil {
		cmd.Process.Kill()
		cmd.Wait()
		collect()
		return ExecResult{}, err
	}

	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	waitC := make(chan error, 1)
	go func() { waitC <- cmd.Wait() }()
	var waitErr error
	ended := false
	select {
	case waitErr = <-waitC:
	case <-runCtx.Done():
		ended = true
		closeJob()
		waitErr = <-waitC
	}
	duration := time.Since(start)
	stdout, stderr := collect()

	res := ExecResult{
		Stdout:    stdout.text,
		Stderr:    stderr.text,
		ExitCode:  -1,
		Truncated: stdout.truncated || stderr.truncated,
		Duration:  duration,
	}
	if cmd.ProcessState != nil {
		res.ExitCode = cmd.ProcessState.ExitCode()
	}
	if ended {
		if err := ctx.Err(); err != nil {
			return res, fmt.Errorf("helper: run stopped: %w", err)
		}
		res.TimedOut = true
		res.ExitCode = -1
		return res, nil
	}
	var exitErr *exec.ExitError
	if waitErr != nil && !errors.As(waitErr, &exitErr) {
		return res, fmt.Errorf("helper: wait for PowerShell: %w", waitErr)
	}
	return res, nil
}

// newKillJob creates a job object that ends its processes when it is closed.
func newKillJob() (windows.Handle, error) {
	job, err := windows.CreateJobObject(nil, nil)
	if err != nil {
		return 0, fmt.Errorf("helper: create job object: %w", err)
	}
	info := windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION{}
	info.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	if _, err := windows.SetInformationJobObject(job, windows.JobObjectExtendedLimitInformation,
		uintptr(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info))); err != nil {
		windows.CloseHandle(job)
		return 0, fmt.Errorf("helper: set up job object: %w", err)
	}
	return job, nil
}

// assignAndResume puts the suspended process pid in job and starts its thread.
func assignAndResume(job windows.Handle, pid uint32) error {
	proc, err := windows.OpenProcess(windows.PROCESS_SET_QUOTA|windows.PROCESS_TERMINATE, false, pid)
	if err != nil {
		return fmt.Errorf("helper: open PowerShell process: %w", err)
	}
	err = windows.AssignProcessToJobObject(job, proc)
	windows.CloseHandle(proc)
	if err != nil {
		return fmt.Errorf("helper: assign PowerShell to job: %w", err)
	}
	return resumeProcess(pid)
}

// resumeProcess resumes the threads of the suspended process pid (a new
// process has just one).
func resumeProcess(pid uint32) error {
	snap, err := windows.CreateToolhelp32Snapshot(windows.TH32CS_SNAPTHREAD, 0)
	if err != nil {
		return fmt.Errorf("helper: list threads: %w", err)
	}
	defer windows.CloseHandle(snap)
	te := windows.ThreadEntry32{Size: uint32(unsafe.Sizeof(windows.ThreadEntry32{}))}
	resumed := 0
	for err = windows.Thread32First(snap, &te); err == nil; err = windows.Thread32Next(snap, &te) {
		if te.OwnerProcessID != pid {
			continue
		}
		th, err := windows.OpenThread(windows.THREAD_SUSPEND_RESUME, false, te.ThreadID)
		if err != nil {
			return fmt.Errorf("helper: open PowerShell thread: %w", err)
		}
		_, err = windows.ResumeThread(th)
		windows.CloseHandle(th)
		if err != nil {
			return fmt.Errorf("helper: resume PowerShell: %w", err)
		}
		resumed++
	}
	if resumed == 0 {
		return errors.New("helper: resume PowerShell: no thread found")
	}
	return nil
}

type cappedOutput struct {
	text      string
	truncated bool
}

// readCapped reads r to the end, keeping at most max bytes (cut back to a
// whole UTF-8 character).
func readCapped(r io.Reader, max int) cappedOutput {
	var out []byte
	truncated := false
	buf := make([]byte, 32*1024)
	for {
		n, err := r.Read(buf)
		if room := max - len(out); n > room {
			out = append(out, buf[:room]...)
			truncated = true
		} else {
			out = append(out, buf[:n]...)
		}
		if err != nil {
			break
		}
	}
	if truncated {
		out = trimPartialRune(out)
	}
	return cappedOutput{string(out), truncated}
}

// trimPartialRune drops an incomplete UTF-8 sequence at the end of b.
func trimPartialRune(b []byte) []byte {
	for i := len(b) - 1; i >= 0 && i >= len(b)-utf8.UTFMax; i-- {
		if utf8.RuneStart(b[i]) {
			if !utf8.FullRune(b[i:]) {
				return b[:i]
			}
			break
		}
	}
	return b
}
