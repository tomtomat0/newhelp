package service

import (
	"context"
	"crypto/ed25519"
	"fmt"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// TurnOff turns permanent access off for good (plan Decision 13): it deletes
// device.json first, so nothing can reconnect even if a later step fails,
// then ends the running session ("permanent access turned off"), asks the
// relay to forget the device (10 s, best effort), writes the activity log,
// tells every session part off, and removes the turn-off shortcut and the
// service. Run then returns nil. If device.json can't be deleted, nothing
// else happens and the error is returned.
func (s *Service) TurnOff(ctx context.Context) error { return s.turnOff(ctx, nil) }

// turnOffFrom turns off for part p's turn_off request id, acknowledging it
// as soon as device.json is deleted.
func (s *Service) turnOffFrom(p *part, id string) {
	go func() {
		acked := false
		err := s.turnOff(context.Background(), func() {
			acked = true
			p.lc.Reply(id, link.TAck, nil)
		})
		if err != nil && !acked {
			p.lc.Reply(id, link.TError, proto.Error{Message: "permanent access could not be turned off"})
		}
	}()
}

// turnOff is TurnOff; deleted (if not nil) is called once device.json is
// gone (at once if turned off already).
func (s *Service) turnOff(ctx context.Context, deleted func()) error {
	s.offMu.Lock()
	defer s.offMu.Unlock()
	select {
	case <-s.offDone:
		if deleted != nil {
			deleted()
		}
		return nil
	default:
	}

	st, err := s.d.Store.Load()
	if err != nil {
		st, _ = s.state() // to forget the device and pick the language
	}
	s.storeMu.Lock()
	s.mu.Lock()
	s.off = true
	stopLoop := s.stopLoop
	s.mu.Unlock()
	err = s.d.Store.Delete()
	s.storeMu.Unlock()
	if err != nil {
		s.mu.Lock()
		s.off = false
		s.mu.Unlock()
		return fmt.Errorf("service: turn off: %w", err)
	}
	if deleted != nil {
		deleted()
	}
	if stopLoop != nil {
		stopLoop() // no new sessions; the device connection closes
	}

	if ps := s.current(); ps != nil {
		ps.cancel(helper.EndReason(proto.ReasonTurnedOff))
		select {
		case <-ps.done:
		case <-s.d.After(endWait):
		}
	}

	if st.DeviceID != "" && len(st.Key) == ed25519.PrivateKeySize {
		fctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), forgetWait)
		s.d.NewRelay(st).Forget(fctx) // best effort: a relay that missed it lists the device offline
		cancel()
	}
	s.log(i18n.T(st.Lang, "act_permanent_off"))
	s.broadcast(link.TOff, nil)
	if s.d.Remove != nil {
		err = s.d.Remove()
	}
	close(s.offDone)
	return err
}
