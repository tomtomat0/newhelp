package update

import (
	"context"
	"crypto/ed25519"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/version"
)

// trialTimeout is how long a new program may take to say its version.
const trialTimeout = 30 * time.Second

// VersionArg is the argument that makes a program exit 0 at once, with no
// window (the supporter also prints its version): Self tries a new program
// with it before it takes its place.
const VersionArg = "version"

// Self updates the running program in place, for the supporter and for an
// installed helper with no service (the service has Updater and its
// watchdog). Windows lets a running program's file be renamed, so the new
// one takes its name and is used from the next start on.
type Self struct {
	Clients []Client
	Pub     ed25519.PublicKey // nil: no updates
	Product string
	Current version.V
	Exe     string // the full path of the running program
	Logf    func(format string, args ...any)
	// Try runs the new program once (nil: exe VersionArg must exit 0).
	Try func(ctx context.Context, exe string) error
	// Ready, if not nil, is asked right before the new program m takes its
	// place: the download may have taken minutes, and Exe may be newer by now
	// than this process. ErrNotNeeded ends Run without an error.
	Ready func(ctx context.Context, m Manifest) error
}

// ErrNotNeeded is Self.Ready's answer when the update is not wanted any more.
var ErrNotNeeded = errors.New("update: not needed any more")

// oldTags are the names previous programs are kept under. There are several
// because one that still runs keeps its file: a supporter started days ago
// must not block every later update.
var oldTags = [...]string{"old", "old2", "old3", "old4"}

// clearOld removes the previous programs that no longer run and returns a
// free name for the next one.
func (s Self) clearOld() (string, error) {
	free := ""
	for _, tag := range oldTags {
		p := s.name(tag)
		if err := os.Remove(p); (err == nil || errors.Is(err, os.ErrNotExist)) && free == "" {
			free = p
		}
	}
	if free == "" {
		return "", errors.New("update: several previous versions of this program still run")
	}
	return free, nil
}

// name is Exe with tag in front of its extension: supporter.new.exe.
func (s Self) name(tag string) string {
	ext := filepath.Ext(s.Exe)
	return strings.TrimSuffix(s.Exe, ext) + "." + tag + ext
}

// Run installs a newer version if there is one and returns it ("" if not).
// If anything fails, the program stays as it was.
func (s Self) Run(ctx context.Context) (string, error) {
	if s.Pub == nil {
		return "", nil
	}
	newExe := s.name("new")
	oldExe, err := s.clearOld()
	if err != nil {
		return "", err
	}
	found, err := Latest(ctx, s.Clients, s.Pub, s.Product, s.Logf)
	if err != nil {
		return "", err
	}
	m := found[0].Manifest
	if !Decide(m, s.Current, "") {
		return "", nil
	}
	if FileMatches(s.Exe, m.SHA256, m.Size) == nil {
		return "", nil // another process of this program has done it
	}
	// Left by an update that was cut short. It can't be trusted to be whole.
	if err := os.Remove(newExe); err != nil && !errors.Is(err, os.ErrNotExist) {
		return "", fmt.Errorf("update: %w", err)
	}
	if m, err = downloadAny(ctx, found, newExe); err != nil {
		return "", err
	}
	defer os.Remove(newExe) // nothing is there after a successful swap
	try := s.Try
	if try == nil {
		try = tryVersion
	}
	if err := try(ctx, newExe); err != nil {
		return "", fmt.Errorf("update: version %s does not start: %w", m.Version, err)
	}
	if s.Ready != nil {
		if err := s.Ready(ctx, m); errors.Is(err, ErrNotNeeded) {
			return "", nil
		} else if err != nil {
			return "", err
		}
	}
	if err := ctx.Err(); err != nil {
		return "", err
	}
	// Windows has no way to replace a running program's file in one step. If
	// the PC loses power between these two, the program is under its old name.
	if err := os.Rename(s.Exe, oldExe); err != nil {
		return "", fmt.Errorf("update: %w", err)
	}
	if err := os.Rename(newExe, s.Exe); err != nil {
		return "", errors.Join(fmt.Errorf("update: %w", err), os.Rename(oldExe, s.Exe))
	}
	return m.Version, nil
}

// Loop runs Run after first and then every CheckInterval until ctx ends or
// a version was installed, which it reports to done.
func (s Self) Loop(ctx context.Context, first time.Duration, done func(version string)) {
	for wait := first; ; wait = CheckInterval {
		select {
		case <-ctx.Done():
			return
		case <-time.After(wait):
		}
		v, err := s.Run(ctx)
		if err != nil && ctx.Err() == nil && s.Logf != nil {
			s.Logf("update check: %v", err)
		}
		if v != "" {
			done(v)
			return
		}
	}
}

func tryVersion(ctx context.Context, exe string) error {
	ctx, cancel := context.WithTimeout(ctx, trialTimeout)
	defer cancel()
	return exec.CommandContext(ctx, exe, VersionArg).Run()
}
