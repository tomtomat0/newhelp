// Command supporter is the supporter side of RemoteHelp.
//
//	supporter init --relay URL --token TOKEN
//	supporter mcp
//	supporter shell CODE
package main

import (
	"bufio"
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/tomtomat0/newhelp/internal/supporter"
	"github.com/tomtomat0/newhelp/internal/supporter/mcpserver"
)

const usage = `RemoteHelp supporter

Usage:
  supporter init --relay URL --token TOKEN
      Save the relay address and your account token.
  supporter mcp
      Run the MCP server on stdin/stdout (for Claude Code:
      claude mcp add remotehelp -- supporter mcp).
  supporter shell CODE
      Connect with the helpee's code and run PowerShell interactively.
`

func main() {
	if len(os.Args) < 2 {
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "init":
		err = initCmd(os.Args[2:])
	case "mcp":
		err = mcpCmd()
	case "shell":
		err = shellCmd(os.Args[2:], os.Stdin, os.Stdout)
	case "-h", "--help", "help":
		fmt.Print(usage)
		return
	default:
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	if errors.Is(err, flag.ErrHelp) {
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "supporter:", err)
		os.Exit(1)
	}
}

func initCmd(args []string) error {
	fs := flag.NewFlagSet("init", flag.ContinueOnError)
	relayURL := fs.String("relay", "", "relay URL")
	token := fs.String("token", "", "account token")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *relayURL == "" || *token == "" {
		return errors.New("init: --relay and --token are required")
	}
	if err := supporter.SaveConfig(supporter.Config{RelayURL: *relayURL, Token: *token}); err != nil {
		return err
	}
	fmt.Println("Saved", supporter.ConfigPath())
	return nil
}

// newManager loads the config and opens the audit log.
func newManager() (*supporter.Manager, func(), error) {
	cfg, err := supporter.LoadConfig()
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil, errors.New("not configured: run `supporter init --relay URL --token TOKEN` first")
	}
	if err != nil {
		return nil, nil, err
	}
	audit, err := openAudit()
	if err != nil {
		return nil, nil, err
	}
	c := &supporter.Client{RelayURL: cfg.RelayURL, Token: cfg.Token, Approver: supporter.DialogApprover{}, Audit: audit}
	return supporter.NewManager(c), func() { audit.Close() }, nil
}

func openAudit() (*os.File, error) {
	path := supporter.AuditPath()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, err
	}
	return os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
}

func mcpCmd() error {
	m, closeAudit, err := newManager()
	if err != nil {
		return err
	}
	defer closeAudit()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	defer endAll(m)
	return mcpserver.New(m).Run(ctx, &mcp.StdioTransport{})
}

func endAll(m *supporter.Manager) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	for _, s := range m.List() {
		m.End(ctx, s.ID)
	}
}

func shellCmd(args []string, in io.Reader, out io.Writer) error {
	if len(args) != 1 {
		return errors.New("usage: supporter shell CODE")
	}
	m, closeAudit, err := newManager()
	if err != nil {
		return err
	}
	defer closeAudit()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	defer endAll(m)

	fmt.Fprintln(out, "Connecting (the helpee must click Allow)...")
	id, h, err := m.Connect(ctx, args[0])
	if err != nil {
		return err
	}
	sess, err := m.Get(id)
	if err != nil {
		return err
	}
	fmt.Fprintf(out, "Connected to %s (user %s) in %s mode.\n", h.Computer, h.User, h.Mode)
	return repl(ctx, sess, in, out)
}

// repl reads scripts from in and runs them. A script ends with a line holding
// only "." or, once it has content, an empty line. "exit" ends the session.
func repl(ctx context.Context, sess *supporter.Session, in io.Reader, out io.Writer) error {
	sc := bufio.NewScanner(in)
	sc.Buffer(make([]byte, 64*1024), 16*1024*1024)
	const prompt = "PS> "
	fmt.Fprintln(out, `Type PowerShell. End a script with a line containing only "." or an empty line. "exit" ends the session.`)
	fmt.Fprint(out, prompt)
	var script []string
	for sc.Scan() {
		line := sc.Text()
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
			res, err := sess.Run(ctx, strings.Join(script, "\n"), 120*time.Second)
			script = nil
			switch {
			case errors.Is(err, supporter.ErrApprovalDeclined):
				fmt.Fprintln(out, "The supporter declined this change.")
			case errors.Is(err, supporter.ErrSessionEnded):
				fmt.Fprintln(out, "Session ended.")
				return nil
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
		}
		fmt.Fprint(out, prompt)
	}
	return sc.Err()
}
