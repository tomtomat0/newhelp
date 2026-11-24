package main

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

// session is what the shell needs of a supporter.Session.
type session interface {
	Run(ctx context.Context, script string, timeout time.Duration, note string) (proto.Result, error)
	End(ctx context.Context) error
}

// repl reads scripts from in and runs them on s. A script ends with a line
// holding only "." or, once it has content, an empty line; a script still
// pending at end of input is run. "exit" ends the session. An interrupt
// cancels the run in progress; an interrupt at an idle prompt, or a second one
// while a cancelled run is still stopping, ends the session. The session is
// always ended on return.
func repl(in io.Reader, out io.Writer, s session, interrupts <-chan struct{}) error {
	defer func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		s.End(ctx)
	}()

	lines := make(chan string)
	go func() { // exits when in ends; after an interrupt the process is about to exit
		defer close(lines)
		sc := bufio.NewScanner(in)
		sc.Buffer(make([]byte, 64*1024), 16*1024*1024)
		for sc.Scan() {
			lines <- sc.Text()
		}
	}()

	const prompt = "PS> "
	fmt.Fprintln(out, `Type PowerShell. End a script with a line containing only "." or an empty line. "exit" ends the session.`)
	fmt.Fprint(out, prompt)
	var script []string
	for {
		var line string
		select {
		case l, ok := <-lines:
			if !ok {
				if len(script) > 0 {
					runScript(out, s, script, interrupts)
				}
				return nil
			}
			line = l
		case <-interrupts:
			fmt.Fprintln(out)
			return nil
		}
		trimmed := strings.TrimSpace(line)
		if len(script) == 0 && strings.EqualFold(trimmed, "exit") {
			return nil
		}
		if trimmed != "." && !(trimmed == "" && len(script) > 0) {
			if trimmed != "" || len(script) > 0 {
				script = append(script, line)
			}
			if len(script) == 0 {
				fmt.Fprint(out, prompt)
			} else {
				fmt.Fprint(out, "... ")
			}
			continue
		}
		if len(script) > 0 {
			if runScript(out, s, script, interrupts) {
				return nil
			}
			script = nil
		}
		fmt.Fprint(out, prompt)
	}
}

// runScript runs script and prints the outcome. It reports whether the
// session is over.
func runScript(out io.Writer, s session, script []string, interrupts <-chan struct{}) (end bool) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	type outcome struct {
		res proto.Result
		err error
	}
	done := make(chan outcome, 1)
	go func() {
		res, err := s.Run(ctx, strings.Join(script, "\n"), 120*time.Second, "")
		done <- outcome{res, err}
	}()

	var o outcome
	select {
	case o = <-done:
	case <-interrupts:
		cancel()
		select {
		case o = <-done:
		case <-interrupts:
			fmt.Fprintln(out, "Interrupted; ending the session.")
			return true
		}
	}
	res, err := o.res, o.err
	switch {
	case errors.Is(err, supporter.ErrApprovalDeclined):
		fmt.Fprintln(out, "The supporter declined this change.")
	case errors.Is(err, supporter.ErrSessionEnded):
		fmt.Fprintln(out, "Session ended.")
		return true
	case errors.Is(err, context.Canceled):
		fmt.Fprintln(out, "Interrupted.")
	case err != nil:
		fmt.Fprintln(out, "error:", err)
	default:
		if res.Stdout != "" {
			fmt.Fprintln(out, strings.TrimRight(res.Stdout, "\r\n"))
		}
		if res.Stderr != "" {
			for _, l := range strings.Split(strings.TrimRight(res.Stderr, "\r\n"), "\n") {
				fmt.Fprintln(out, "stderr: "+strings.TrimRight(l, "\r"))
			}
		}
		if res.Truncated {
			fmt.Fprintln(out, "(output truncated)")
		}
		if res.TimedOut {
			fmt.Fprintln(out, "(timed out)")
		}
		fmt.Fprintf(out, "exit code %d\n", res.ExitCode)
	}
	return false
}
