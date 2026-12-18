package update

import (
	"context"
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/version"
)

// Timing (Decisions 6 and 8).
const (
	// FirstCheck is how long after the service starts it checks first.
	FirstCheck = 2 * time.Minute
	// CheckInterval is the time between checks after that.
	CheckInterval = 6 * time.Hour
	// BusyRetry is the next check after one that found a session running.
	BusyRetry = 10 * time.Minute
	// ConfirmWindow is how long the new version has to confirm.
	ConfirmWindow = 2 * time.Minute
	// MaxBlameWait is the longest the watchdog waits while the relay is
	// down, before it restores the old version without blaming the new one.
	MaxBlameWait = 30 * time.Minute

	// manifestTimeout and downloadTimeout bound the requests (Client has no
	// timeout of its own).
	manifestTimeout = time.Minute
	downloadTimeout = 15 * time.Minute
	// unconfirmedGrace is added to MaxBlameWait: a swap started this long ago
	// that never confirmed or ended has a dead watchdog. A live one is done
	// well before (TestWatchdogWithinCheckGuard: about 35 minutes at worst).
	unconfirmedGrace = 10 * time.Minute
)

// File names. The exe files are in the program folder (Program Files,
// whose access a standard user can't change); update.json is in the
// protected data folder.
const (
	StateFile = "update.json"
	ExeName   = "helper.exe"
	NewName   = "helper.new.exe"
	OldName   = "helper.old.exe"
	BadName   = "helper.bad.exe"
	TmpName   = "helper.exe.tmp"
)

// Files are the file operations of a swap, on full paths.
type Files interface {
	// Copy copies from to to (through a temp file renamed over to).
	Copy(from, to string) error
	// Replace moves from over to in one step (MoveFileEx with
	// REPLACE_EXISTING|WRITE_THROUGH): to is the whole old or the whole new
	// file, also after a power loss.
	Replace(from, to string) error
	// Remove removes p; missing is not an error.
	Remove(p string) error
	// Exists reports whether p is there.
	Exists(p string) bool
}

// SCM is the NewHelp service, as the watchdog sees it.
type SCM interface {
	// Stop stops the service and waits up to timeout until it has
	// stopped; not running is not an error.
	Stop(timeout time.Duration) error
	// Start starts the service.
	Start() error
	// WaitStopped waits up to timeout until the service has stopped (or is
	// missing).
	WaitStopped(timeout time.Duration) error
	// Installed reports whether the service exists (false after a turn-off
	// deleted it).
	Installed() (bool, error)
}

// Pending is update.json: the swap under way, and the version not to try
// again.
type Pending struct {
	From    string    `json:"from,omitempty"`
	To      string    `json:"to,omitempty"`
	Started time.Time `json:"started,omitzero"`
	// SHA256 and Size are the new file's, from the verified manifest; the
	// watchdog checks helper.new.exe against them again before the swap.
	SHA256    string `json:"sha256,omitempty"`
	Size      int64  `json:"size,omitempty"`
	Confirmed bool   `json:"confirmed,omitempty"`
	// Skip is the version that failed last: it and everything older is not
	// installed (Decide).
	Skip string `json:"skip,omitempty"`
	// Failed and Restored are set by the watchdog when it put the old
	// version back because the new one did not confirm; the restored
	// service writes the activity log line and clears them.
	Failed   string `json:"failed,omitempty"`
	Restored string `json:"restored,omitempty"`
}

// active reports whether p is a swap still under way at now: started, not
// confirmed, not ended by the watchdog, and recent enough that its watchdog
// may still be waiting.
func (p Pending) active(now time.Time) bool {
	return p.To != "" && !p.Confirmed && now.Sub(p.Started) < MaxBlameWait+unconfirmedGrace
}

// Outcome is what Check did.
type Outcome int

const (
	NoUpdate Outcome = iota // nothing newer (or no key)
	Busy                    // newer one downloaded, but a session runs
	Applied                 // the watchdog runs; the service must exit now
)

func (o Outcome) String() string {
	switch o {
	case NoUpdate:
		return "no update"
	case Busy:
		return "busy"
	case Applied:
		return "applied"
	}
	return "unknown"
}

// Updater is the service's side of updates: it checks GitHub and the relay
// on a schedule, downloads and verifies a newer version and hands the swap to
// the watchdog (StartWatchdog), then the service exits.
type Updater struct {
	// GitHub is asked first, then Client, the relay; the newer version
	// wins. The zero GitHub is not asked.
	GitHub  Client
	Client  Client
	Pub     ed25519.PublicKey // the built-in release key; nil: no updates
	Current version.V
	// ProgramDir holds helper.exe and gets helper.new.exe and helper.old.exe.
	ProgramDir string
	Files      Files
	State      device.JSONStore // update.json
	Lock       device.Lock      // the session lock
	// StartWatchdog starts "<oldExe> update-watch" detached.
	StartWatchdog func(oldExe string) error
	// SetDisplayVersion, if not nil, writes the Apps & features version
	// after the new version confirmed.
	SetDisplayVersion func(v string) error

	// Log gets the client's activity log lines, in Lang; Logf the
	// updater's own problems (never the client's log).
	Log  func(line string)
	Logf func(format string, args ...any)
	Lang string

	// Now and After are the clock (nil: time.Now and time.After).
	Now   func() time.Time
	After func(time.Duration) <-chan time.Time

	mu       sync.Mutex // update.json
	reported bool       // nothing more for Confirm to do in this process
}

func (u *Updater) now() time.Time {
	if u.Now == nil {
		return time.Now()
	}
	return u.Now()
}

func (u *Updater) after(d time.Duration) <-chan time.Time {
	if u.After == nil {
		return time.After(d)
	}
	return u.After(d)
}

func (u *Updater) logf(format string, args ...any) {
	if u.Logf != nil {
		u.Logf(format, args...)
	}
}

func (u *Updater) log(key string, args ...any) {
	if u.Log != nil {
		u.Log(fmt.Sprintf(i18n.T(u.Lang, key), args...))
	}
}

func (u *Updater) path(name string) string { return filepath.Join(u.ProgramDir, name) }

// Loop checks FirstCheck after it starts and then every CheckInterval
// (BusyRetry after a busy one) until ctx ends. After an applied update it
// calls exit (the service stops) and returns. It returns at once if there
// is no release key.
func (u *Updater) Loop(ctx context.Context, exit func()) {
	u.report()
	if u.Pub == nil {
		return
	}
	wait := FirstCheck
	for {
		select {
		case <-ctx.Done():
			return
		case <-u.after(wait):
		}
		out, err := u.Check(ctx)
		if err != nil && ctx.Err() == nil {
			u.logf("update check: %v", err)
		}
		switch out {
		case Applied:
			exit()
			return
		case Busy:
			wait = BusyRetry
		default:
			wait = CheckInterval
		}
	}
}

// loadPending reads update.json; missing is the zero Pending.
func (u *Updater) loadPending() (Pending, error) {
	var p Pending
	err := u.State.LoadJSON(StateFile, &p)
	if errors.Is(err, device.ErrNoState) {
		return Pending{}, nil
	}
	return p, err
}

// Check looks for a newer version once: manifest, signature, Decide (with
// the skipped version), download to helper.new.exe (kept from a busy check
// if it still matches), then, holding the session lock, it copies
// helper.exe to helper.old.exe, saves update.json and starts the watchdog
// (Applied: the lock stays held until the process ends). Busy if a session
// runs (the downloaded file is kept). On any other error before the
// watchdog runs, helper.new.exe is removed and the lock released.
func (u *Updater) Check(ctx context.Context) (Outcome, error) {
	if u.Pub == nil {
		return NoUpdate, nil
	}
	var sources []Client
	if u.GitHub.ManifestURL != "" {
		sources = append(sources, u.GitHub)
	}
	found, err := Latest(ctx, append(sources, u.Client), u.Pub, Product, u.logf)
	if err != nil {
		return NoUpdate, err
	}
	m := found[0].Manifest
	u.mu.Lock()
	p, err := u.loadPending()
	u.mu.Unlock()
	if err != nil {
		return NoUpdate, fmt.Errorf("read %s: %w", StateFile, err)
	}
	if p.active(u.now()) {
		return NoUpdate, nil // a swap is under way: its watchdog decides
	}
	if !Decide(m, u.Current, p.Skip) {
		return NoUpdate, nil
	}

	newExe := u.path(NewName)
	if m, err = u.fetch(ctx, found, newExe); err != nil {
		return NoUpdate, err
	}
	release, ok, err := u.Lock.TryLock()
	if err != nil {
		u.Files.Remove(newExe)
		return NoUpdate, fmt.Errorf("session lock: %w", err)
	}
	if !ok {
		return Busy, nil // keep the verified file for the retry
	}
	fail := func(err error) (Outcome, error) {
		u.Files.Remove(newExe)
		release()
		return NoUpdate, err
	}
	oldExe := u.path(OldName)
	if err := u.Files.Copy(u.path(ExeName), oldExe); err != nil {
		return fail(fmt.Errorf("keep the old version: %w", err))
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if cur, err := u.loadPending(); err == nil {
		p = cur // a Confirm may have written since
	}
	next := Pending{From: u.Current.String(), To: m.Version, Started: u.now(),
		SHA256: m.SHA256, Size: m.Size, Skip: p.Skip}
	if err := u.State.SaveJSON(StateFile, next); err != nil {
		return fail(fmt.Errorf("write %s: %w", StateFile, err))
	}
	if err := u.StartWatchdog(oldExe); err != nil {
		if serr := u.State.SaveJSON(StateFile, Pending{Skip: p.Skip}); serr != nil {
			u.logf("update: %s could not be reset: %v", StateFile, serr)
		}
		return fail(fmt.Errorf("start the watchdog: %w", err))
	}
	return Applied, nil
}

// fetch puts the newest found version's file at dst and returns its
// manifest: a file there already that matches (from a busy check) is kept,
// anything else there is removed and the file downloaded.
func (u *Updater) fetch(ctx context.Context, found []Found, dst string) (Manifest, error) {
	m := found[0].Manifest
	if u.Files.Exists(dst) {
		if FileMatches(dst, m.SHA256, m.Size) == nil {
			return m, nil
		}
		if err := u.Files.Remove(dst); err != nil {
			return Manifest{}, fmt.Errorf("remove the old %s: %w", NewName, err)
		}
	}
	return downloadAny(ctx, found, dst)
}

// FileMatches checks that the file p is size bytes with SHA-256 sum (64
// lowercase hex digits).
func FileMatches(p, sum string, size int64) error {
	f, err := os.Open(p)
	if err != nil {
		return err
	}
	defer f.Close()
	h := sha256.New()
	n, err := io.Copy(h, io.LimitReader(f, size+1))
	if err != nil {
		return err
	}
	if n != size {
		return fmt.Errorf("update: %s is not %d bytes", filepath.Base(p), size)
	}
	if hex.EncodeToString(h.Sum(nil)) != sum {
		return fmt.Errorf("update: %s does not match its SHA-256", filepath.Base(p))
	}
	return nil
}

// Confirm is the service's Deps.OnRelayReady: the relay answered, so this
// version works. If it is the version a swap was waiting for, update.json
// says so (the watchdog stops waiting), the activity log gets "Updated
// NewHelp to X" once, and the Apps & features version is brought up to
// date.
func (u *Updater) Confirm() {
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.reported {
		return
	}
	p, err := u.loadPending()
	if err != nil {
		u.logf("update: read %s: %v", StateFile, err)
		return
	}
	if p, err = u.reportLocked(p); err != nil {
		return
	}
	to, perr := version.Parse(p.To)
	if p.To == "" || p.Confirmed || perr != nil || to != u.Current {
		u.reported = true // nothing for this process to confirm
		return
	}
	p.Confirmed = true
	if err := u.State.SaveJSON(StateFile, p); err != nil {
		u.logf("update: write %s: %v", StateFile, err)
		return // tried again at the next answer
	}
	u.reported = true
	u.log("act_updated", u.Current.String())
	if u.SetDisplayVersion != nil {
		if err := u.SetDisplayVersion(u.Current.String()); err != nil {
			u.logf("update: Apps & features version: %v", err)
		}
	}
}

// report writes the activity log line for a version the watchdog took
// back, if this is the restored version (see reportLocked).
func (u *Updater) report() {
	u.mu.Lock()
	defer u.mu.Unlock()
	if p, err := u.loadPending(); err == nil {
		u.reportLocked(p)
	}
}

// reportLocked logs "Update to X failed; NewHelp Y was restored" once if
// p says the watchdog restored this version, clearing Failed and Restored,
// and returns p as saved (an error if it could not be saved). u.mu is held.
func (u *Updater) reportLocked(p Pending) (Pending, error) {
	if p.Failed == "" {
		return p, nil
	}
	if r, err := version.Parse(p.Restored); err != nil || r != u.Current {
		return p, nil
	}
	failed := p.Failed
	p.Failed, p.Restored = "", ""
	if err := u.State.SaveJSON(StateFile, p); err != nil {
		u.logf("update: write %s: %v", StateFile, err)
		return p, err
	}
	u.log("act_update_failed", failed, u.Current.String())
	return p, nil
}
