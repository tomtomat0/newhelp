package helper

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
)

const (
	// handshakeTimeout bounds the key exchange once a supporter has claimed
	// the code, so a supporter that stalls can't leave the helper waiting.
	handshakeTimeout = time.Minute
	// minBackoff and maxBackoff bound the wait before the next attempt after
	// a failure; it doubles with each failure in a row.
	minBackoff = time.Second
	maxBackoff = 30 * time.Second
	// maxDialFailures is how many failed relay connections in a row RunClient
	// accepts before giving up.
	maxDialFailures = 10
	// maxHandshakeFailures is how many failed handshakes in a row RunClient
	// accepts before it asks the helpee (Deps.WaitRetry). Each one is a guess
	// at the code by whoever claimed it.
	maxHandshakeFailures = 5
)

// ErrRelayUnreachable is wrapped by RunClient's error when it gives up
// because the relay could not be reached.
var ErrRelayUnreachable = errors.New("helper: could not connect to the relay")

// RunClient connects to the relay at relayURL, shows a code through onCode,
// and serves the first supporter who proves they know it, returning Serve's
// result. Any failure before that while ctx is alive burns the code and a
// fresh code is shown through onCode:
//
//   - A code that expires unclaimed is no failure: the next code comes at once.
//   - After a failed handshake (a wrong code, or a supporter that drops or
//     stalls) or trouble with the relay, RunClient backs off before the next
//     code: 1s, doubling up to 30s for failures in a row. Only a successful
//     handshake starts the backoff over.
//   - After maxHandshakeFailures failed handshakes in a row, RunClient shows
//     no more codes until d.WaitRetry returns (and gives up if it returns an
//     error or is nil); the count and backoff then start over.
//   - After maxDialFailures failed relay connections in a row it gives up
//     with an error wrapping ErrRelayUnreachable.
//
// The backoff waits on d.After (time.After if nil).
func RunClient(ctx context.Context, relayURL string, d Deps, onCode func(code string)) error {
	after := d.After
	if after == nil {
		after = time.After
	}
	backoff := minBackoff
	var wait time.Duration // before the next attempt
	failed := func() {
		wait = backoff
		backoff = min(2*backoff, maxBackoff)
	}
	dialFailures, handshakeFailures := 0, 0
	for {
		if wait > 0 {
			select {
			case <-after(wait):
			case <-ctx.Done():
				return ctx.Err()
			}
			wait = 0
		}

		conn, channel, waitPaired, err := relay.DialHelper(ctx, relayURL)
		if err != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if dialFailures++; dialFailures >= maxDialFailures {
				return fmt.Errorf("%w: %w", ErrRelayUnreachable, err)
			}
			failed()
			continue
		}
		dialFailures = 0
		secret := proto.NewSecret()
		onCode(proto.FormatCode(channel, secret))

		supporter, err := waitPaired(ctx)
		if err != nil {
			conn.Close()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if !errors.Is(err, relay.ErrNoSuchChannel) {
				failed() // relay trouble; an expired code is no failure
			}
			continue
		}

		hctx, cancel := context.WithTimeout(ctx, handshakeTimeout)
		ch, err := secure.Handshake(hctx, conn, secure.RoleHelper, secret)
		cancel()
		if err != nil {
			conn.Close()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			// A wrong code, or the supporter dropped or stalled.
			if handshakeFailures++; handshakeFailures < maxHandshakeFailures {
				failed()
				continue
			}
			if d.WaitRetry == nil {
				return fmt.Errorf("helper: %d connection attempts in a row failed", handshakeFailures)
			}
			if err := d.WaitRetry(ctx); err != nil {
				if ctx.Err() != nil {
					return ctx.Err()
				}
				return fmt.Errorf("helper: %w", err)
			}
			handshakeFailures, backoff = 0, minBackoff
			continue
		}

		err = Serve(ctx, ch, supporter, d)
		ch.Close()
		return err
	}
}
