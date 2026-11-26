package update

import (
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
)

// Watchdog timing.
const (
	stopWait     = 60 * time.Second // for the old service to stop after Check
	stopTimeout  = 30 * time.Second // to stop a new version that did not confirm
	confirmPoll  = 5 * time.Second  // update.json is read this often
	blameExtend  = 2 * time.Minute  // more time while the relay is down
	replaceTries = 3                // Replace is tried this often…
	replaceRetry = 5 * time.Second  // …this far apart
	probeTimeout = 30 * time.Second // the watchdog's own manifest request
	probeEvery   = 30 * time.Second // the relay is probed this often while a window runs
	// lateStopTries is how many more stopWait periods the watchdog waits
	// for an old service that did not stop in time, so it can start it
	// again once it has (30 minutes in all).
	lateStopTries = 30
	// relayBackWindow is the new version's time to confirm after the relay
	// answers the watchdog again following an outage: more than the
	// service's longest reconnect backoff (1 minute) plus its connect.
	relayBackWindow = ConfirmWindow
)

// Watchdog does the swap (Decision 5), running from helper.old.exe as
// `update-watch` after the service exited: it waits for the service to
// stop, checks helper.new.exe against update.json again, replaces
// helper.exe with it in one step and starts the service, then waits for the
// new version to confirm (update.json Confirmed). A version that does not
// confirm within ConfirmWindow while the relay answers the watchdog is
// stopped, kept as helper.bad.exe and replaced by the old one, which is
// started again and skips that version from now on (update.json Skip,
// Failed, Restored: the restored service writes the activity log line).
// While the relay doesn't answer the watchdog either, the new version is not
// blamed: the wait is extended up to MaxBlameWait, then the old version is
// restored without Skip; when the relay answers again, the new version gets
// a fresh window to reconnect before it can be blamed. A confirmation that
// arrives during the probe or just before the stop is honoured. Every failure leaves the old helper.exe in place
// (or puts it back) and the service started, except after a turn-off
// deleted the service.
type Watchdog struct {
	Client     Client // for the probe: does the relay answer?
	Files      Files
	SCM        SCM
	State      device.JSONStore // update.json
	ProgramDir string
	// Logf gets what the watchdog did and its problems (the Application
	// event log; never the client's activity log).
	Logf func(format string, args ...any)
	// Now and After are the clock (nil: time.Now and time.After).
	Now   func() time.Time
	After func(time.Duration) <-chan time.Time
}

// ErrNoSwap means update.json describes no swap under way.
var ErrNoSwap = errors.New("update: no update is under way")

func (w *Watchdog) now() time.Time {
	if w.Now == nil {
		return time.Now()
	}
	return w.Now()
}

func (w *Watchdog) wait(ctx context.Context, d time.Duration) bool {
	after := time.After
	if w.After != nil {
		after = w.After
	}
	select {
	case <-ctx.Done():
		return false
	case <-after(d):
		return true
	}
}

func (w *Watchdog) logf(format string, args ...any) {
	if w.Logf != nil {
		w.Logf(format, args...)
	}
}

func (w *Watchdog) path(name string) string { return filepath.Join(w.ProgramDir, name) }

func (w *Watchdog) load() (Pending, error) {
	var p Pending
	err := w.State.LoadJSON(StateFile, &p)
	return p, err
}

func (w *Watchdog) save(p Pending) {
	if err := w.State.SaveJSON(StateFile, p); err != nil {
		w.logf("update: write %s: %v", StateFile, err)
	}
}

// Run does the swap described in update.json. It returns nil when the new
// version confirmed or the old one was put back as planned, and an error
// when the swap could not be done (the old version is still in place and
// started) or something could not be undone.
func (w *Watchdog) Run(ctx context.Context) error {
	p, err := w.load()
	if errors.Is(err, device.ErrNoState) || err == nil && (p.To == "" || p.Confirmed) {
		return ErrNoSwap
	}
	if err != nil {
		return fmt.Errorf("update: read %s: %w", StateFile, err)
	}
	exe, newExe := w.path(ExeName), w.path(NewName)
	if err := w.SCM.WaitStopped(stopWait); err != nil {
		// Nothing is replaced: the old version stays in place, and
		// update.json is left (Check tries again once the swap is old
		// enough). An old service that is still stopping would stay down
		// after it stopped, so wait on and start it once it has.
		err = fmt.Errorf("update: the service did not stop within %v: %w", stopWait, err)
		w.logf("%v", err)
		w.startWhenStopped()
		return err
	}

	// Until the replace, the old helper.exe is in place: any failure ends
	// with it started again and the update forgotten (not skipped).
	abort := func(why error) error {
		w.Files.Remove(newExe)
		w.save(Pending{Skip: p.Skip})
		if err := w.SCM.Start(); err != nil {
			w.logf("update: start the service again: %v", err)
		}
		err := fmt.Errorf("update to %s not done: %w", p.To, why)
		w.logf("%v", err)
		return err
	}
	if !w.Files.Exists(w.path(OldName)) {
		return abort(errors.New("the old version was not kept"))
	}
	if err := FileMatches(newExe, p.SHA256, p.Size); err != nil {
		return abort(err)
	}
	if err := w.replace(ctx, newExe, exe); err != nil {
		return abort(fmt.Errorf("replace %s: %w", ExeName, err))
	}

	started := w.now()
	if err := w.SCM.Start(); err != nil {
		w.logf("update: the new version %s did not start: %v", p.To, err)
		return w.rollback(ctx, p, true)
	}
	confirmed, blame, err := w.waitConfirm(ctx, p, started)
	switch {
	case err != nil:
		return err
	case confirmed:
		w.logf("update: RemoteHelp %s runs (was %s)", p.To, p.From)
		return nil
	}
	return w.rollback(ctx, p, blame)
}

// startWhenStopped waits up to lateStopTries more stopWait periods for the
// service to stop and then starts it (the old version, still in place). A
// service that never stops is running, so Start is tried at the end anyway
// (running is not an error).
func (w *Watchdog) startWhenStopped() {
	for i := 0; i < lateStopTries; i++ {
		if w.SCM.WaitStopped(stopWait) == nil {
			break
		}
	}
	if err := w.SCM.Start(); err != nil {
		w.logf("update: start the service again: %v", err)
	}
}

// confirmed reports whether update.json says p's version confirmed.
func (w *Watchdog) confirmed(p Pending) bool {
	cur, err := w.load()
	return err == nil && cur.Confirmed && cur.To == p.To
}

// replace is Files.Replace, tried replaceTries times.
func (w *Watchdog) replace(ctx context.Context, from, to string) error {
	var err error
	for i := range replaceTries {
		if i > 0 && !w.wait(ctx, replaceRetry) {
			return ctx.Err()
		}
		if err = w.Files.Replace(from, to); err == nil {
			return nil
		}
	}
	return err
}

// waitConfirm waits for p's version to confirm (true). If it doesn't within
// ConfirmWindow of started, blame says whether the relay answers the
// watchdog; while it doesn't, the wait goes on in blameExtend steps up to
// MaxBlameWait. The new version is blamed only when the relay has answered
// the watchdog for a whole window: the watchdog probes the relay right
// after the start and every probeEvery while a window runs, and once any
// probe has failed, a relay that answers again gives the new version (which
// may be waiting out its reconnect backoff) a fresh relayBackWindow first.
// So an outage that ends before the window does still never blames it.
// A fresh window is given only before MaxBlameWait: the hard limit always
// wins, so a relay that fails probes inside every window but answers at
// each window's end ends the wait by MaxBlameWait + relayBackWindow (plus a
// probe and a poll), restoring the old version without blame.
func (w *Watchdog) waitConfirm(ctx context.Context, p Pending, started time.Time) (confirmed, blame bool, err error) {
	deadline, hard := started.Add(ConfirmWindow), started.Add(MaxBlameWait)
	relayDown := false
	var lastProbe time.Time // zero: probe at once
	for {
		if w.confirmed(p) {
			return true, false, nil
		}
		if now := w.now(); now.Before(deadline) {
			if lastProbe.IsZero() || now.Sub(lastProbe) >= probeEvery {
				lastProbe = now
				if !w.probe(ctx, relayDown) {
					relayDown = true
				}
				if w.confirmed(p) { // while the probe ran
					return true, false, nil
				}
			}
			if !w.wait(ctx, confirmPoll) {
				return false, false, ctx.Err()
			}
			continue
		}
		up := w.probe(ctx, relayDown)
		if w.confirmed(p) { // while the probe ran
			return true, false, nil
		}
		now := w.now()
		lastProbe = now
		switch {
		case up && !relayDown:
			// A whole window with the relay answering every probe.
			return false, true, nil
		case !now.Before(hard):
			// The hard limit always wins: the relay failed a probe in this
			// window (or answers not at all), so the new version had no fair
			// window; restore without blame. A fresh window is given only
			// before hard, so the wait ends by hard + relayBackWindow (plus
			// a probe and a poll).
			return false, false, nil
		case up:
			w.logf("update: the relay answers again; RemoteHelp %s gets %v more to reconnect", p.To, relayBackWindow)
			relayDown = false
			deadline = now.Add(relayBackWindow)
		default:
			relayDown = true
			deadline = earlier(now.Add(blameExtend), hard)
		}
		if !w.wait(ctx, confirmPoll) {
			return false, false, ctx.Err()
		}
	}
}

func earlier(a, b time.Time) time.Time {
	if a.Before(b) {
		return a
	}
	return b
}

// probe reports whether the relay answers the watchdog's manifest request.
// A failure is logged when the relay was answering (wasDown false), so a
// long outage probed every 30 s is not logged each time.
func (w *Watchdog) probe(ctx context.Context, wasDown bool) bool {
	pctx, cancel := context.WithTimeout(ctx, probeTimeout)
	defer cancel()
	_, err := w.Client.Manifest(pctx)
	if err != nil && !wasDown {
		w.logf("update: the relay does not answer either: %v", err)
	}
	return err == nil
}

// rollback stops the new version and puts helper.old.exe back as
// helper.exe. blame keeps the new one as helper.bad.exe and skips its
// version from now on. A service that is gone (turned off meanwhile) gets
// the old file back but is not started, and nothing is skipped.
func (w *Watchdog) rollback(ctx context.Context, p Pending, blame bool) error {
	exe, tmp := w.path(ExeName), w.path(TmpName)
	installed, ierr := w.SCM.Installed()
	if ierr != nil {
		w.logf("update: is the service there: %v", ierr)
		installed = true
	}
	if !installed {
		blame = false
	}
	if err := w.SCM.Stop(stopTimeout); err != nil {
		w.logf("update: stop the new version: %v", err)
	}
	if w.confirmed(p) {
		// It confirmed after all, just before it was stopped (its Confirm
		// has logged the update and set the Apps & features version): keep
		// it and start it again.
		w.logf("update: RemoteHelp %s confirmed just before it was stopped; it stays", p.To)
		if installed {
			if err := w.SCM.Start(); err != nil {
				w.logf("update: start the service again: %v", err)
			}
		}
		return nil
	}
	if blame {
		if err := w.Files.Copy(exe, w.path(BadName)); err != nil {
			w.logf("update: keep %s: %v", BadName, err)
		}
	}
	err := w.Files.Copy(w.path(OldName), tmp)
	if err == nil {
		if err = w.replace(ctx, tmp, exe); err != nil {
			w.Files.Remove(tmp)
		}
	}
	if err != nil {
		// The new version stays: started, it may still confirm (update.json
		// is left as it is for that).
		err = fmt.Errorf("update: RemoteHelp %s could not be restored: %w", p.From, err)
		w.logf("%v", err)
		if installed {
			if serr := w.SCM.Start(); serr != nil {
				w.logf("update: start the service: %v", serr)
			}
		}
		return err
	}
	next := Pending{Skip: p.Skip}
	if blame {
		next = Pending{Skip: p.To, Failed: p.To, Restored: p.From}
	}
	w.save(next)
	switch {
	case !installed:
		w.logf("update: the service was removed meanwhile; RemoteHelp %s is back in place, not started", p.From)
		return nil
	case blame:
		w.logf("update: RemoteHelp %s did not confirm within %v; %s was restored and %s will not be tried again", p.To, ConfirmWindow, p.From, p.To)
	default:
		w.logf("update: the relay did not answer for %v; RemoteHelp %s was restored, %s may be tried again", MaxBlameWait, p.From, p.To)
	}
	if err := w.SCM.Start(); err != nil {
		w.logf("update: start the restored version: %v", err)
	}
	return nil
}
