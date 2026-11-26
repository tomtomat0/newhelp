package service

import (
	"context"
	"errors"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
)

// deviceLoop keeps the device connection to the relay until loopCtx ends
// (nil) or device.json is gone (ErrNotPaired; nil after a turn-off).
// Sessions run with runCtx, so stopping the loop does not end them.
//
// A relay that does not know the device (relay.ErrUnknownDevice) gets a
// backoff of its own, from unknownMin doubling to unknownMax. Right after a
// pairing that is the normal case: setup starts the service before the
// supporter has registered the device, so while the pairing is recent
// (recentPair), or the state loaded is not the one before (a new identity or
// pairing), it starts again at unknownMin: a new PC is reachable within
// seconds of its registration, not after minutes.
func (s *Service) deviceLoop(loopCtx, runCtx context.Context) error {
	backoff, unknown := connectMin, unknownMin
	var last device.State // the state the loop last loaded
	// next waits before the next attempt after err and moves the backoff on.
	next := func(err error) bool {
		if errors.Is(err, relay.ErrUnknownDevice) {
			d := unknown
			unknown = min(unknown*2, unknownMax)
			return s.wait(loopCtx, d)
		}
		d := backoff
		backoff = min(backoff*2, connectMax)
		return s.wait(loopCtx, d)
	}
	for {
		if loopCtx.Err() != nil {
			return nil
		}
		st, err := s.d.Store.Load()
		switch {
		case errors.Is(err, device.ErrNoState), err == nil && st.Pairing == nil:
			if s.isOff() {
				return nil
			}
			s.relayAnswered()
			return ErrNotPaired
		case err != nil:
			// Never removes itself over a file it can't read now.
			if !s.wait(loopCtx, storeRetry) {
				return nil
			}
			continue
		}
		if !samePairing(last, st) || s.recentlyPaired(st) {
			unknown = unknownMin
		}
		last = st
		s.setState(st)
		s.retryDirty()
		r := s.d.NewRelay(st)
		in, err := r.Connect(loopCtx)
		if err == nil || errors.Is(err, relay.ErrUnknownDevice) || errors.Is(err, relay.ErrBadDeviceKey) {
			s.relayAnswered() // the relay answered: this version works
		}
		if err != nil {
			if !next(err) {
				return nil
			}
			continue
		}
		unknown = unknownMin // the relay knows the device now
		up := s.d.Now()
		err = s.accept(loopCtx, runCtx, r, st, in)
		in.Close()
		if loopCtx.Err() != nil {
			return nil
		}
		if s.d.Now().Sub(up) >= stableAfter {
			backoff = connectMin
		}
		if !next(err) {
			return nil
		}
	}
}

// samePairing reports whether a and b are the same identity and pairing.
func samePairing(a, b device.State) bool {
	if a.DeviceID != b.DeviceID || (a.Pairing == nil) != (b.Pairing == nil) {
		return false
	}
	return a.Pairing == nil || (a.Pairing.SupporterKey.Equal(b.Pairing.SupporterKey) && a.Pairing.Paired.Equal(b.Pairing.Paired))
}

// recentlyPaired reports whether st was paired less than recentPair ago (by
// the service's clock; a pairing time ahead of it by less than that counts
// too), when the supporter may not have registered the device yet.
func (s *Service) recentlyPaired(st device.State) bool {
	if st.Pairing == nil || st.Pairing.Paired.IsZero() {
		return false
	}
	age := s.d.Now().Sub(st.Pairing.Paired)
	return age > -recentPair && age < recentPair
}

// accept starts a session for each supporter the relay announces, until
// the connection fails.
func (s *Service) accept(loopCtx, runCtx context.Context, r Relay, st device.State, in Incoming) error {
	for {
		token, err := in.Next(loopCtx)
		if err != nil {
			return err
		}
		s.mu.Lock()
		if s.closed || s.off {
			s.mu.Unlock()
			return nil
		}
		s.sessWG.Add(1)
		s.mu.Unlock()
		go func() {
			defer s.sessWG.Done()
			s.incoming(runCtx, r, st, token)
		}()
	}
}

// incoming opens the session for token, checks the supporter's pinned key
// and runs the session. A failed handshake is closed without a word: the
// client is told nothing about a stranger.
func (s *Service) incoming(ctx context.Context, r Relay, st device.State, token string) {
	id, err := device.ParseID(st.DeviceID)
	if err != nil || st.Pairing == nil {
		return
	}
	dctx, cancel := context.WithTimeout(ctx, dialTimeout)
	defer cancel()
	conn, err := r.Session(dctx, token)
	if err != nil {
		return
	}
	ch, err := secure.PinnedHandshake(dctx, conn, secure.RoleHelper, id, st.Key, st.Pairing.SupporterKey)
	if err != nil {
		conn.Close()
		return
	}
	defer ch.Close()
	if s.isOff() {
		return
	}
	s.serveSession(ctx, ch, st)
}
