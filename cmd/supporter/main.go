// Command supporter is the supporter side of NewHelp.
//
//	supporter init --relay URL --token TOKEN
//	supporter mcp [--no-window] [--no-update]
//	supporter shell CODE|NAME
//	supporter devices [remove NAME|ID]
//	supporter key export FILE | import FILE [--force]
//	supporter update
//	supporter version
package main

import (
	"context"
	"crypto/ed25519"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/tomtomat0/newhelp/internal/supporter"
	"github.com/tomtomat0/newhelp/internal/supporter/mcpserver"
	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

const usage = `NewHelp supporter

Usage:
  supporter init --relay URL --token TOKEN
      Save the relay address and your account token, create your supporter
      key if you have none, and show its fingerprint.
  supporter mcp [--no-window] [--no-update]
      Run the MCP server on stdin/stdout (for Claude Code:
      claude mcp add newhelp -- supporter mcp). When a session connects,
      a window shows what the AI agent does, live, with buttons to stop the
      current command, require approval (Supervised) or end the session;
      --no-window leaves it out. It also looks for a new version of this
      program and installs it for the next start, unless --no-update is
      given.
  supporter shell CODE|NAME
      Connect with the helpee's code, or by the name or ID of a PC with
      permanent access, and run PowerShell interactively.
  supporter devices
      List the PCs with permanent access: name, online or offline, ID.
  supporter devices remove NAME|ID
      Remove permanent access to a PC (asks first). The PC keeps NewHelp
      installed, but you can no longer connect. Only you can do this; the
      AI agent has no tool for it.
  supporter key export FILE
      Write your supporter key and paired PCs to FILE, encrypted with a
      passphrase (at least 10 characters), to move to another PC. Does not
      overwrite FILE.
  supporter key import FILE [--force]
      Read such a file. A different key already here is replaced only with
      --force.
  supporter update
      Look for a new version of this program now and install it.
  supporter version
      Print the version.
`

func main() {
	if len(os.Args) < 2 {
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "init":
		err = initCmd(os.Args[2:], os.Stdout)
	case "devices":
		err = devicesCmd(os.Args[2:], os.Stdin, os.Stdout)
	case "key":
		err = keyCmd(os.Args[2:], os.Stdin, os.Stdout)
	case "mcp":
		err = mcpCmd(os.Args[2:])
	case "shell":
		err = shellCmd(os.Args[2:], os.Stdin, os.Stdout)
	case "update":
		err = updateCmd(os.Args[2:], os.Stdout)
	case update.VersionArg:
		fmt.Println(version.Version)
		return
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

func initCmd(args []string, out io.Writer) error {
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
	fmt.Fprintln(out, "Saved", supporter.ConfigPath())
	key, err := supporter.LoadOrCreateKey()
	if err != nil {
		return fmt.Errorf("supporter key: %w", err)
	}
	fmt.Fprintln(out, "Supporter key fingerprint:", supporter.Fingerprint(key.Public().(ed25519.PublicKey)))
	return nil
}

// newManager loads the config, the supporter key and the device list, and
// opens the audit log. The key is created if there is none; the Client does
// not keep it (a key imported meanwhile is used) and every operation on the
// device list reads its file again.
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
	if _, err := supporter.LoadOrCreateKey(); err != nil {
		audit.Close()
		return nil, nil, fmt.Errorf("supporter key: %w", err)
	}
	devices, err := supporter.LoadDevices()
	if err != nil {
		audit.Close()
		return nil, nil, fmt.Errorf("device list: %w", err)
	}
	c := &supporter.Client{RelayURL: cfg.RelayURL, Token: cfg.Token, Approver: supporter.DialogApprover{}, Audit: audit, Devices: devices}
	return supporter.NewManager(c), func() { audit.Close() }, nil
}

func openAudit() (*os.File, error) {
	path := supporter.AuditPath()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, err
	}
	return os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
}

func mcpCmd(args []string) error {
	fs := flag.NewFlagSet("mcp", flag.ContinueOnError)
	noWindow := fs.Bool("no-window", false, "do not show the live feed window")
	noUpdate := fs.Bool("no-update", false, "do not look for a new version of this program")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: supporter mcp [--no-window] [--no-update]")
	}
	m, closeAudit, err := newManager()
	if err != nil {
		return err
	}
	defer closeAudit()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	defer endAll(m)
	if !*noUpdate {
		startUpdates(ctx)
	}
	if !*noWindow {
		// The window is the human's: the agent has no tool for what its
		// buttons do. It goes when the MCP server stops.
		wctx, closeWindow := context.WithCancel(ctx)
		windowDone := make(chan struct{})
		go func() {
			defer close(windowDone)
			if err := supporter.RunFeedWindow(wctx, m); err != nil {
				fmt.Fprintln(os.Stderr, "supporter: feed window:", err)
			}
		}()
		defer func() {
			closeWindow()
			<-windowDone
		}()
	}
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
		return errors.New("usage: supporter shell CODE|NAME")
	}
	m, closeAudit, err := newManager()
	if err != nil {
		return err
	}
	defer closeAudit()
	defer endAll(m)

	// Ctrl-C while connecting abandons the connection attempt.
	cctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	fmt.Fprintln(out, "Connecting (the helpee must allow it in the helper window)...")
	id, h, err := m.Connect(cctx, args[0])
	stop()
	if err != nil {
		return err
	}
	sess, err := m.Get(id)
	if err != nil {
		return err
	}
	fmt.Fprintf(out, "Connected to %s (user %s) in %s mode.\n", h.Computer, h.User, h.Mode)

	sigs := make(chan os.Signal, 1)
	signal.Notify(sigs, os.Interrupt)
	defer signal.Stop(sigs)
	interrupts := make(chan struct{}, 1)
	go func() {
		for range sigs {
			select {
			case interrupts <- struct{}{}:
			default:
			}
		}
	}()
	return repl(in, out, sess, interrupts)
}
