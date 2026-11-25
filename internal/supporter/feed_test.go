package supporter

import (
	"errors"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestFeedBacklog(t *testing.T) {
	f := NewFeed()
	for i := range 600 {
		f.publish(FeedEvent{Detail: strconv.Itoa(i)})
	}
	events, unsubscribe := f.Subscribe()
	for i := 100; i < 600; i++ {
		if e := <-events; e.Detail != strconv.Itoa(i) {
			t.Fatalf("backlog event %q, want %d", e.Detail, i)
		}
	}
	f.publish(FeedEvent{Detail: "live"})
	if e := <-events; e.Detail != "live" {
		t.Fatalf("live event %q", e.Detail)
	}
	unsubscribe()
	if _, ok := <-events; ok {
		t.Fatal("channel still open after unsubscribe")
	}
	unsubscribe() // twice is fine
	f.publish(FeedEvent{Detail: "after"})
}

// TestFeedSlowSubscriber: a subscriber that does not read never blocks
// publishing; it loses the oldest events, keeps the newest, and the loss is
// counted.
func TestFeedSlowSubscriber(t *testing.T) {
	f := NewFeed()
	events, unsubscribe := f.Subscribe()
	defer unsubscribe()
	done := make(chan struct{})
	go func() {
		defer close(done)
		for i := range 5000 {
			f.publish(FeedEvent{Detail: strconv.Itoa(i)})
		}
	}()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("publish blocked on a slow subscriber")
	}
	if got := f.Dropped(); got != 5000-subscriberBuffer {
		t.Fatalf("Dropped() = %d, want %d", got, 5000-subscriberBuffer)
	}
	var first, last FeedEvent
	n := 0
	for len(events) > 0 {
		last = <-events
		if n == 0 {
			first = last
		}
		n++
	}
	if n != subscriberBuffer || last.Detail != "4999" || first.Detail != strconv.Itoa(5000-subscriberBuffer) {
		t.Fatalf("got %d events from %q to %q, want the newest %d", n, first.Detail, last.Detail, subscriberBuffer)
	}
}

func TestNilFeed(t *testing.T) {
	var f *Feed
	f.publish(FeedEvent{}) // no feed: nothing happens
}

func TestFeedEventLine(t *testing.T) {
	at := time.Date(2026, 11, 25, 9, 7, 3, 0, time.Local)
	long := strings.Repeat("x", 200)
	for _, c := range []struct {
		e    FeedEvent
		want string
	}{
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "run", Detail: "Get-Service", Outcome: "ok"},
			"09:07:03  s1  OMA-PC  run  Get-Service  → ok"},
		{FeedEvent{Time: at, SessionID: "s2", Computer: "PC\x1b[31m", Op: "run", Detail: "Get-Date\r\n\n  Stop-Service" + string(rune(0x202e)) + "X \t   y", Outcome: "running"},
			`09:07:03  s2  PC\x1b[31m  run  Get-Date ⏎ Stop-Service` + `\u` + `202eX y  → running`},
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "run", Detail: long, Outcome: "exit 1"},
			"09:07:03  s1  OMA-PC  run  " + strings.Repeat("x", 119) + "…  → exit 1"},
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "screenshot", Outcome: "ok"},
			"09:07:03  s1  OMA-PC  screenshot  → ok"},
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "connect", Outcome: "connected (auto)"},
			"09:07:03  s1  OMA-PC  → connected (auto)"},
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "end", Outcome: "ended (idle)", Ended: true},
			"09:07:03  s1  OMA-PC  → ended (idle)"},
		{FeedEvent{Time: at, SessionID: "s1", Computer: "OMA-PC", Op: "run", Detail: "x", Outcome: "error: bad\x07\nthing"},
			`09:07:03  s1  OMA-PC  run  x  → error: bad\x07 ⏎ thing`},
	} {
		if got := c.e.Line(); got != c.want {
			t.Errorf("Line() = %q\nwant      %q", got, c.want)
		}
	}
}

func TestFeedOutcome(t *testing.T) {
	exit := func(n int) auditRecord {
		return auditRecord{Op: opRun, run: &runAudit{ExitCode: &n}}
	}
	for _, c := range []struct {
		rec  auditRecord
		err  error
		want string
	}{
		{exit(0), nil, "ok"},
		{exit(1), nil, "exit 1"},
		{auditRecord{Op: opRun, run: &runAudit{}}, errors.New("helper: x"), "error: helper: x"},
		{auditRecord{Op: opReadFile}, nil, "ok"},
		{exit(0), ErrApprovalDeclined, "declined"},
		{exit(0), ErrStopped, "stopped"},
		{exit(0), errors.New("helper: access denied\nmore"), "error: helper: access denied"},
		{exit(0), errors.New(strings.Repeat("e", 300)), "error: " + strings.Repeat("e", 79) + "…"},
	} {
		if got := feedOutcome(c.rec, c.err); got != c.want {
			t.Errorf("feedOutcome(%+v, %v) = %q, want %q", c.rec, c.err, got, c.want)
		}
	}
}
