package service

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/link"
)

const (
	summariesName = "summaries.json"
	maxSummaries  = 20  // pending sessions; the oldest is dropped
	maxLines      = 200 // lines per session; the oldest make way for a note
)

// summariesFile is summaries.json.
type summariesFile struct {
	V       int            `json:"v"`
	Pending []link.Summary `json:"pending"`
}

// keepSummary is the "wasn't there" rule: a session's summary is kept
// unless an unlocked session part in the console session was connected for
// at least 75 % of it and at its end (ps.mu held).
func (ps *psess) keepSummary() bool {
	dur := ps.end.Sub(ps.start)
	return !(ps.presentAtEnd && ps.presentFor*4 >= dur*3)
}

// sessionOver runs after Serve: it keeps the summary if the client may have
// missed the session and tells the parts the session is over.
func (s *Service) sessionOver(ps *psess) {
	ps.mu.Lock()
	connected := ps.connected
	if connected && !ps.ended {
		ps.ended, ps.end, ps.presentAtEnd = true, s.d.Now(), false
	}
	keep := connected && ps.keepSummary()
	sum := link.Summary{Start: ps.start, End: ps.end, Supporter: ps.supporter, Lines: append([]string(nil), ps.lines...)}
	if ps.dropped > 0 && len(sum.Lines) > 0 {
		sum.Lines[0] = fmt.Sprintf(i18n.T(ps.lang, "log_dropped"), ps.dropped+1)
	}
	ps.mu.Unlock()
	if keep {
		s.addSummary(sum)
	}
	if connected {
		s.broadcastStatus()
		s.offerSummary()
	}
}

func newSummaryID() string {
	var b [16]byte
	rand.Read(b[:])
	return hex.EncodeToString(b[:])
}

// loadSummaries reads summaries.json; none there is an empty list. Any
// other failure, or a version this service does not know, is an error: the
// file is then left as it is, never overwritten with less (storeMu held).
func (s *Service) loadSummaries() (summariesFile, error) {
	if s.d.Summaries == nil {
		return summariesFile{}, errors.New("service: no summary store")
	}
	var f summariesFile
	err := s.d.Summaries.LoadJSON(summariesName, &f)
	switch {
	case errors.Is(err, device.ErrNoState):
		return summariesFile{V: 1}, nil
	case err != nil:
		return summariesFile{}, err
	case f.V != 1:
		return summariesFile{}, fmt.Errorf("%s has version %d, want 1", summariesName, f.V)
	}
	return f, nil
}

// merged is the file's pending list with the changes not written yet: the
// unsaved summaries added, the removed ones taken out, at most maxSummaries
// (the oldest dropped) (storeMu held).
func (s *Service) merged(f summariesFile) []link.Summary {
	var out []link.Summary
	seen := map[string]bool{}
	for _, l := range [][]link.Summary{f.Pending, s.unsaved} {
		for _, sum := range l {
			if s.removed[sum.ID] || seen[sum.ID] {
				continue
			}
			seen[sum.ID] = true
			out = append(out, sum)
		}
	}
	if len(out) > maxSummaries {
		out = out[len(out)-maxSummaries:]
	}
	return out
}

// flushSummaries writes the changes not written yet, if there are any.
func (s *Service) flushSummaries() {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	s.flushLocked()
}

// flushLocked is flushSummaries with storeMu held. A failure keeps the
// changes in memory for the next try.
func (s *Service) flushLocked() {
	if len(s.unsaved) == 0 && len(s.removed) == 0 {
		return
	}
	f, err := s.loadSummaries()
	if err != nil {
		s.logf("service: not writing %s, keeping %d summaries in memory: %v", summariesName, len(s.unsaved), err)
		return
	}
	f.V, f.Pending = 1, s.merged(f)
	if err := s.d.Summaries.SaveJSON(summariesName, f); err != nil {
		s.logf("service: writing %s, keeping %d summaries in memory: %v", summariesName, len(s.unsaved), err)
		return
	}
	s.unsaved, s.removed = nil, map[string]bool{}
}

// addSummary keeps sum (at most maxSummaries, the oldest dropped).
func (s *Service) addSummary(sum link.Summary) {
	sum.ID = newSummaryID()
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	s.unsaved = append(s.unsaved, sum)
	if len(s.unsaved) > maxSummaries {
		s.unsaved = s.unsaved[len(s.unsaved)-maxSummaries:]
	}
	s.flushLocked()
}

// removeSummary drops the summary the client has read.
func (s *Service) removeSummary(id string) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	s.removed[id] = true
	s.flushLocked()
}

// oldestSummary is the oldest pending summary, from the file and memory.
func (s *Service) oldestSummary() (link.Summary, bool) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	f, err := s.loadSummaries()
	if err != nil {
		f = summariesFile{} // still show the ones in memory
	}
	p := s.merged(f)
	if len(p) == 0 {
		return link.Summary{}, false
	}
	return p[0], true
}

// offerSummary shows the oldest pending summary on the unlocked console's
// part, one at a time; once the client clicks OK it is removed and the next
// one shown.
func (s *Service) offerSummary() {
	p := s.unlockedConsolePart()
	if p == nil {
		return
	}
	s.mu.Lock()
	ctx := s.runCtx
	if s.showing || s.closed || ctx == nil {
		s.mu.Unlock()
		return
	}
	s.showing = true
	s.mu.Unlock()
	done := func() {
		s.mu.Lock()
		s.showing = false
		s.mu.Unlock()
	}
	sum, ok := s.oldestSummary()
	if !ok {
		done()
		return
	}
	go func() {
		env, err := p.request(ctx, link.TSummary, sum)
		acked := err == nil && env.Type == link.TAck
		if acked {
			s.removeSummary(sum.ID)
		}
		done()
		if acked {
			s.offerSummary()
		}
	}()
}
