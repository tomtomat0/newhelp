package install

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"errors"
	"strings"
	"sync"
	"time"
	"unicode"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// AskTimeout is how long the helpee has to answer the setup question; no
// answer is a No.
const AskTimeout = 2 * time.Minute

// Most characters of text from the supporter the helpee is shown.
const (
	maxName   = 80
	maxPCName = 40
	maxNote   = 80
)

// Question is what the setup dialog asks the helpee. Every field is
// printable (no control or bidirectional characters), trimmed and cut.
type Question struct {
	Supporter string // who asks: at most 80 characters, "?" if nothing is left
	PCName    string // the supporter's name for this PC: at most 40 characters
	Note      string // why, from the supporter: at most 80 characters, may be ""
	Replaces  string // the supporter whose access this replaces, "" if none
}

// PairDeps are Pair's collaborators.
type PairDeps struct {
	Sys   System
	Store device.Store
	// Self is this program's file, Version its version, both for Install.
	Self, Version string
	// RelayURL is the relay the device connects to; Lang the helpee's
	// language, kept in the state for the service and the Start menu entry.
	RelayURL, Lang string
	// Ask is the setup dialog: it asks the helpee q and returns whether they
	// allowed it and also allowed screen view when they are not there. When
	// ctx ends it returns (false, false).
	Ask func(ctx context.Context, q Question) (allow, screenAway bool)
	// Forget asks the relay to forget a device the PC no longer is (st is
	// the old state, signed with its key). nil: nothing is forgotten.
	Forget func(ctx context.Context, st device.State) error
	// Now is the clock (nil: time.Now).
	Now func() time.Time
}

// pairing is held while Pair sets permanent access up, so two requests
// can't ask or set up at once.
var pairing sync.Mutex

// Pair answers a supporter's pair_request (helper.Deps.Pair): it asks the
// helpee (AskTimeout; no answer, or ctx ending, is a No, and nothing
// changes) and, if they allow it, installs the program and turns permanent
// access on for the supporter. A PC already paired with the same supporter
// key keeps its device ID and key; one paired with another supporter gets
// new ones, and the relay is asked to forget the old ID (best effort).
func Pair(ctx context.Context, d PairDeps, supporter string, r proto.PairRequest) (proto.PairResult, error) {
	if len(r.SupporterKey) != ed25519.PublicKeySize {
		return proto.PairResult{}, errors.New("install: invalid supporter key")
	}
	if !pairing.TryLock() {
		return proto.PairResult{}, errors.New("install: permanent access is already being set up")
	}
	defer pairing.Unlock()

	old, err := d.Store.Load()
	switch {
	case errors.Is(err, device.ErrUnsafe):
		return proto.PairResult{}, err
	case err != nil:
		// Nothing usable there (none, or unreadable): a new identity
		// replaces it.
		old = device.State{}
	}
	sameKey := old.Pairing != nil && bytes.Equal(old.Pairing.SupporterKey, r.SupporterKey) && old.Key != nil
	q := Question{
		Supporter: cleanOr(supporter, maxName, "?"),
		PCName:    clean(r.PCName, maxPCName),
		Note:      clean(r.Note, maxNote),
	}
	if old.Pairing != nil && !sameKey {
		q.Replaces = cleanOr(old.Pairing.SupporterName, maxName, "?")
	}

	askCtx, cancel := context.WithTimeout(ctx, AskTimeout)
	allow, screenAway := d.Ask(askCtx, q)
	asked := askCtx.Err() // an answer after the end of ctx doesn't count
	cancel()
	if !allow || asked != nil {
		return proto.PairResult{Allowed: false}, nil
	}

	st := device.State{DeviceID: old.DeviceID, Key: old.Key, RelayURL: d.RelayURL, Lang: d.Lang}
	if !sameKey {
		if st.DeviceID, st.Key, err = device.NewIdentity(); err != nil {
			return proto.PairResult{}, err
		}
	}
	now := time.Now
	if d.Now != nil {
		now = d.Now
	}
	st.Pairing = &device.Pairing{
		SupporterName: q.Supporter,
		SupporterKey:  append(ed25519.PublicKey(nil), r.SupporterKey...),
		ScreenAway:    screenAway,
		Paired:        now(),
	}
	if err := Install(d.Sys, d.Self, d.Version, d.Lang); err != nil {
		return proto.PairResult{}, err
	}
	if err := EnablePermanent(d.Sys, d.Store, st); err != nil {
		return proto.PairResult{}, err
	}
	if old.DeviceID != "" && old.Key != nil && old.DeviceID != st.DeviceID && d.Forget != nil {
		// The PC is no longer the old device: have the relay drop it. The
		// supporter stopping now must not cut this short.
		fctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), forgetTimeout)
		d.Forget(fctx, old) // best effort: the old supporter can remove it
		cancel()
	}
	return proto.PairResult{
		Allowed:    true,
		DeviceID:   st.DeviceID,
		DeviceKey:  st.Key.Public().(ed25519.PublicKey),
		ScreenAway: screenAway,
	}, nil
}

// clean makes text from the supporter fit for the helpee: printable,
// trimmed and cut to max characters.
func clean(s string, max int) string {
	s = strings.TrimSpace(printable(s))
	if r := []rune(s); len(r) > max {
		s = strings.TrimSpace(string(r[:max]))
	}
	return s
}

// cleanOr is clean, or fallback if nothing is left.
func cleanOr(s string, max int, fallback string) string {
	if s = clean(s, max); s == "" {
		return fallback
	}
	return s
}

// printable drops control characters and bidirectional controls, as the
// helper does for everything the supporter sends (internal/helper).
func printable(s string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case unicode.IsControl(r),
			r >= 0x202A && r <= 0x202E,
			r >= 0x2066 && r <= 0x2069,
			r == 0x200E, r == 0x200F, r == 0x061C:
			return -1
		}
		return r
	}, s)
}
