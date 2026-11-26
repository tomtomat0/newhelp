package supporter

import (
	"errors"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// Feed ops for what is not a request (requests use their audit op).
const (
	opConnect = "connect"
	opSetMode = "set_mode"
	opStop    = "stop"
	opCancel  = "cancel" // a call the agent gave up on: the helper is told to cancel it
	opEnd     = "end"
)

// Feed outcomes.
const (
	outcomeRunning           = "running"
	outcomeWaiting           = "waiting for approval"
	outcomeStopSent          = "stop sent"
	outcomeAlreadySupervised = "already supervised"
	outcomeOK                = "ok"
	outcomeDeclined          = "declined"
	outcomeStopped           = "stopped"
	outcomeSupervised        = "now supervised"
	outcomeNothingToStop     = "nothing to stop"
	outcomeCancelSent        = "cancel sent (call given up)"
)

const (
	// feedBacklog is how many events a Feed keeps for late subscribers.
	feedBacklog = 500
	// subscriberBuffer is how many events wait for a subscriber before the
	// oldest are dropped: the whole backlog and as many more.
	subscriberBuffer = 2 * feedBacklog
)

// FeedEvent is one line of the supporter's live feed: a request starting
// (Outcome "running"), waiting for the supporter's approval ("waiting for
// approval") or its outcome ("ok", "exit <n>", "declined", "stopped",
// "error: <message>"), a session connecting ("connected (<mode>)"), the
// supporter switching it to Supervised ("now supervised", "already
// supervised") or pressing Stop ("stop sent", "nothing to stop"), the
// helper being told to cancel a call the agent gave up on ("cancel sent
// (call given up)"), or the
// session ending ("ended (<reason>)", Ended set). Mode is the session's mode
// when the event happened, for a request the mode it started in.
// Detail is the script or path as the agent sent it, and Computer is the
// helper's: neither is escaped (Line does that).
type FeedEvent struct {
	Time                time.Time
	SessionID, Computer string
	Op, Detail, Outcome string
	Mode                proto.Mode // see above
	Ended               bool       // the session has ended
}

// Feed fans the supporter's live feed out to subscribers. It keeps the last
// 500 events for subscribers that come later. Publishing never waits for a
// subscriber: one that falls more than subscriberBuffer events behind loses
// the oldest of them (counted by Dropped).
type Feed struct {
	mu      sync.Mutex
	backlog []FeedEvent
	subs    map[chan FeedEvent]struct{}
	dropped int
}

// NewFeed returns an empty Feed.
func NewFeed() *Feed {
	return &Feed{subs: make(map[chan FeedEvent]struct{})}
}

// Subscribe returns a channel that gets the backlog, then every new event,
// and a function that ends the subscription and closes the channel.
func (f *Feed) Subscribe() (<-chan FeedEvent, func()) {
	ch := make(chan FeedEvent, subscriberBuffer)
	f.mu.Lock()
	for _, e := range f.backlog {
		ch <- e
	}
	f.subs[ch] = struct{}{}
	f.mu.Unlock()
	var once sync.Once
	return ch, func() {
		once.Do(func() {
			f.mu.Lock()
			delete(f.subs, ch)
			close(ch)
			f.mu.Unlock()
		})
	}
}

// Dropped returns how many events subscribers have lost by falling behind.
func (f *Feed) Dropped() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.dropped
}

// publish adds e to the backlog and sends it to every subscriber. A nil
// Feed does nothing.
func (f *Feed) publish(e FeedEvent) {
	if f == nil {
		return
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.backlog) == feedBacklog {
		f.backlog = append(f.backlog[:0], f.backlog[1:]...)
	}
	f.backlog = append(f.backlog, e)
	for ch := range f.subs {
		select {
		case ch <- e:
			continue
		default:
		}
		// Full: drop the oldest. Only publish sends, under f.mu, so the
		// slot freed here stays free for e.
		select {
		case <-ch:
			f.dropped++
		default:
		}
		ch <- e
	}
}

// Limits of a feed line's parts, in characters.
const (
	maxFeedDetail   = 120
	maxFeedComputer = 40
	maxFeedOutcome  = 100
	// maxFeedError is how much of an error message an outcome keeps.
	maxFeedError = 80
)

// sessionOps are the feed ops that are not requests; Line leaves their op
// out, as the outcome says it all.
var sessionOps = map[string]bool{opConnect: true, opSetMode: true, opStop: true, opCancel: true, opEnd: true}

// Line formats e as one line for the feed window, such as
// "15:04:05  s1  PC-NAME  run  Get-Service  → ok". Text from the helper or
// the agent is escaped with visible, put on one line and cut.
func (e FeedEvent) Line() string {
	parts := []string{e.Time.Format("15:04:05"), e.SessionID, feedText(e.Computer, maxFeedComputer)}
	if !sessionOps[e.Op] {
		parts = append(parts, e.Op)
		if d := feedText(e.Detail, maxFeedDetail); d != "" {
			parts = append(parts, d)
		}
	}
	return strings.Join(parts, "  ") + "  → " + feedText(e.Outcome, maxFeedOutcome)
}

// feedText escapes s with visible and puts it on one line: each line
// trimmed, blank ones left out, the rest joined with " ⏎ ", and runs of
// blanks made one space. It is cut to n characters, the last being "…".
func feedText(s string, n int) string {
	var lines []string
	for _, l := range strings.Split(visible(s), "\n") {
		if l = strings.Join(strings.Fields(l), " "); l != "" {
			lines = append(lines, l)
		}
	}
	return cut(strings.Join(lines, " ⏎ "), n)
}

// cut cuts s to n characters, the last being "…", if it is longer.
func cut(s string, n int) string {
	if r := []rune(s); len(r) > n {
		return string(r[:n-1]) + "…"
	}
	return s
}

// feedOutcome is the feed's outcome for a request recorded as rec that
// returned err.
func feedOutcome(rec auditRecord, err error) string {
	switch {
	case errors.Is(err, ErrStopped):
		return outcomeStopped
	case errors.Is(err, ErrApprovalDeclined), errors.Is(err, ErrNotConfirmed):
		return outcomeDeclined
	case err != nil:
		msg, _, _ := strings.Cut(err.Error(), "\n")
		return "error: " + cut(msg, maxFeedError)
	case rec.run != nil && rec.run.ExitCode != nil && *rec.run.ExitCode != 0:
		return "exit " + strconv.Itoa(*rec.run.ExitCode)
	}
	return outcomeOK
}

// feedDetail is the feed's detail for a request recorded as rec: the
// script, the path, or the name a pairing gives the PC.
func feedDetail(rec auditRecord) string {
	switch {
	case rec.run != nil:
		return rec.run.Script
	case rec.PCName != "":
		return rec.PCName
	}
	return rec.Path
}

// publish publishes an event of s, in mode, to its Client's feed (if any).
// Every feed event comes through here: from audit (with a request's audit
// line), exchange (running, waiting for approval), control (with the audit
// line of a switch to Supervised or a Stop), and event (connected, ended).
func (s *Session) publish(mode proto.Mode, op, detail, outcome string, ended bool) {
	s.c.feed.publish(FeedEvent{
		Time: time.Now(), SessionID: s.id, Computer: s.Hello().Computer,
		Op: op, Detail: detail, Outcome: outcome, Mode: mode, Ended: ended,
	})
}

// event publishes an event of s in its mode now.
func (s *Session) event(op, detail, outcome string, ended bool) {
	s.publish(s.Hello().Mode, op, detail, outcome, ended)
}
