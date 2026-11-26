package service

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"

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

// loadSummaries reads summaries.json (empty if there is none or it can't
// be read: it is rewritten then).
func (s *Service) loadSummaries() summariesFile {
	var f summariesFile
	if s.d.Summaries == nil {
		return f
	}
	if err := s.d.Summaries.LoadJSON(summariesName, &f); err != nil || f.V != 1 {
		return summariesFile{V: 1}
	}
	return f
}

func (s *Service) saveSummaries(f summariesFile) error {
	if s.d.Summaries == nil {
		return errors.New("service: no summary store")
	}
	f.V = 1
	return s.d.Summaries.SaveJSON(summariesName, f)
}

// addSummary keeps sum (at most maxSummaries, the oldest dropped).
func (s *Service) addSummary(sum link.Summary) {
	sum.ID = newSummaryID()
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	f := s.loadSummaries()
	f.Pending = append(f.Pending, sum)
	if len(f.Pending) > maxSummaries {
		f.Pending = f.Pending[len(f.Pending)-maxSummaries:]
	}
	s.saveSummaries(f)
}

// removeSummary drops the summary the client has read.
func (s *Service) removeSummary(id string) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	f := s.loadSummaries()
	kept := f.Pending[:0]
	for _, p := range f.Pending {
		if p.ID != id {
			kept = append(kept, p)
		}
	}
	f.Pending = kept
	s.saveSummaries(f)
}

func (s *Service) oldestSummary() (link.Summary, bool) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	f := s.loadSummaries()
	if len(f.Pending) == 0 {
		return link.Summary{}, false
	}
	return f.Pending[0], true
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
