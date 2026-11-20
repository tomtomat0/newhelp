package helper

import (
	"context"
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
)

// RunClient connects to the relay at relayURL, shows a code through onCode,
// and serves the first supporter who proves they know it, returning Serve's
// result. Any failure before that while ctx is alive (the code expires, a
// supporter uses a wrong code, drops or stalls during the handshake) burns
// the code: after a backoff a fresh code is shown through onCode. The
// backoff starts at 1s and doubles up to 30s for failures in a row; it
// starts over once a supporter claims a code. RunClient gives up after
// maxDialFailures failed relay connections in a row. The backoff waits on
// d.After (time.After if nil).
func RunClient(ctx context.Context, relayURL string, d Deps, onCode func(code string)) error {
	after := d.After
	if after == nil {
		after = time.After
	}
	backoff := minBackoff
	dialFailures := 0
	for attempt := 0; ; attempt++ {
		if attempt > 0 {
			select {
			case <-after(backoff):
			case <-ctx.Done():
				return ctx.Err()
			}
			backoff = min(2*backoff, maxBackoff)
		}

		conn, channel, waitPaired, err := relay.DialHelper(ctx, relayURL)
		if err != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if dialFailures++; dialFailures >= maxDialFailures {
				return fmt.Errorf("helper: connect to relay: %w", err)
			}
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
			continue // expired or relay trouble: new code
		}
		backoff = minBackoff // a supporter claimed the code

		hctx, cancel := context.WithTimeout(ctx, handshakeTimeout)
		ch, err := secure.Handshake(hctx, conn, secure.RoleHelper, secret)
		cancel()
		if err != nil {
			conn.Close()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			continue // wrong code, or the supporter dropped or stalled
		}

		err = Serve(ctx, ch, supporter, d)
		ch.Close()
		return err
	}
}
