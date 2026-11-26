package update

import (
	"testing"
	"time"
)

// TestWatchdogWithinCheckGuard: the longest a live watchdog can take,
// counted from Pending.Started (set just before the service exits), ends
// with a margin before Check treats the swap as abandoned
// (MaxBlameWait+unconfirmedGrace), so Check never starts another swap while
// a watchdog still works on this one.
func TestWatchdogWithinCheckGuard(t *testing.T) {
	beforeStart := stopWait + // the old service stops
		(replaceTries-1)*replaceRetry // Replace retried
	// The hard limit of the confirm wait, then at worst: a 30 s probe that
	// began just before it, a poll, the final probe (timing out too).
	wait := MaxBlameWait + probeTimeout + confirmPoll + probeTimeout
	rollback := stopTimeout + // stop the new version
		(replaceTries-1)*replaceRetry // Replace retried
	worst := beforeStart + wait + rollback
	const margin = 2 * time.Minute // file copies, SCM calls, a slow PC
	if guard := MaxBlameWait + unconfirmedGrace; worst+margin > guard {
		t.Fatalf("a watchdog may take %v (+%v margin), but Check gives up on it after %v", worst, margin, guard)
	}
	// The fresh window after an outage outlasts the service's longest
	// reconnect wait (1 minute) plus a connect.
	if relayBackWindow < time.Minute+30*time.Second {
		t.Fatalf("relayBackWindow %v", relayBackWindow)
	}
	if probeEvery >= ConfirmWindow/2 {
		t.Fatalf("probeEvery %v: too few probes in a %v window", probeEvery, ConfirmWindow)
	}
}
