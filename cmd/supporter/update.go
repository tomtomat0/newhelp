package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"runtime"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/update"
	"github.com/tomtomat0/newhelp/internal/version"
)

// releaseKey is the owner's public release key (base64), set at build time
// like the helper's. Empty (developer builds): this program never updates.
var releaseKey string

// firstUpdateCheck is how long after `supporter mcp` starts it looks for a
// new version: not while Claude Code is still connecting.
const firstUpdateCheck = 15 * time.Second

var errNoUpdates = errors.New("this build does not update itself (no release key built in)")

// selfUpdate is the updater of this program (see update.Self).
func selfUpdate(key string) (update.Self, error) {
	if key == "" || runtime.GOOS != "windows" {
		return update.Self{}, errNoUpdates
	}
	pub, err := update.ParsePublicKey(key)
	if err != nil {
		return update.Self{}, fmt.Errorf("the built-in release key is not valid: %w", err)
	}
	exe, err := os.Executable()
	if err != nil {
		return update.Self{}, err
	}
	return update.Self{
		Clients: []update.Client{update.GitHub(update.Supporter)},
		Pub:     pub, Product: update.Supporter, Current: version.Current(), Exe: exe,
		Logf:  logUpdate,
		Ready: func(ctx context.Context, m update.Manifest) error { return olderThan(ctx, exe, m) },
	}, nil
}

// olderThan returns update.ErrNotNeeded if the program at exe is as new as
// m: this process may have been started from an older one. A program that
// does not say its version may be replaced.
func olderThan(ctx context.Context, exe string, m update.Manifest) error {
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	out, err := exec.CommandContext(ctx, exe, update.VersionArg).Output()
	if err != nil {
		return nil
	}
	if v, err := version.Parse(strings.TrimSpace(string(out))); err == nil && !update.Decide(m, v, "") {
		return update.ErrNotNeeded
	}
	return nil
}

// logUpdate writes to stderr: stdout is the MCP connection.
func logUpdate(format string, args ...any) {
	fmt.Fprintf(os.Stderr, "supporter: "+format+"\n", args...)
}

// startUpdates looks for new versions in the background until ctx ends.
func startUpdates(ctx context.Context) {
	s, err := selfUpdate(releaseKey)
	if err != nil {
		if !errors.Is(err, errNoUpdates) {
			logUpdate("%v", err)
		}
		return
	}
	go s.Loop(ctx, firstUpdateCheck, func(v string) {
		logUpdate("version %s is installed and is used from the next start on", v)
	})
}

func updateCmd(args []string, out io.Writer) error {
	if len(args) != 0 {
		return errors.New("usage: supporter update")
	}
	s, err := selfUpdate(releaseKey)
	if err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	v, err := s.Run(ctx)
	if err != nil {
		return err
	}
	if v == "" {
		fmt.Fprintf(out, "Version %s is the newest one.\n", version.Version)
		return nil
	}
	fmt.Fprintf(out, "Installed version %s. Restart Claude Code to use it.\n", v)
	return nil
}
