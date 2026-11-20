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

// handshakeTimeout bounds the key exchange once a supporter has claimed the
// code, so a supporter that stalls can't leave the helper waiting forever.
const handshakeTimeout = time.Minute

// RunClient connects to the relay at relayURL, shows a code through onCode,
// and serves the first supporter who proves they know it. A wrong code or a
// code that expires unclaimed gets a fresh code (onCode is called again);
// any other failure is returned. Once paired, it returns Serve's result.
func RunClient(ctx context.Context, relayURL string, d Deps, onCode func(code string)) error {
	for {
		conn, channel, waitPaired, err := relay.DialHelper(ctx, relayURL)
		if err != nil {
			return fmt.Errorf("helper: connect to relay: %w", err)
		}
		secret := proto.NewSecret()
		onCode(proto.FormatCode(channel, secret))

		supporter, err := waitPaired(ctx)
		if err != nil {
			conn.Close()
			if errors.Is(err, relay.ErrNoSuchChannel) && ctx.Err() == nil {
				continue // code expired unclaimed
			}
			return fmt.Errorf("helper: waiting for supporter: %w", err)
		}

		hctx, cancel := context.WithTimeout(ctx, handshakeTimeout)
		ch, err := secure.Handshake(hctx, conn, secure.RoleHelper, secret)
		cancel()
		if err != nil {
			conn.Close()
			if errors.Is(err, secure.ErrWrongCode) && ctx.Err() == nil {
				continue
			}
			return fmt.Errorf("helper: handshake: %w", err)
		}

		err = Serve(ctx, ch, supporter, d)
		ch.Close()
		return err
	}
}
