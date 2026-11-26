package service

import (
	"context"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// netRelay is the Relay at st.RelayURL.
type netRelay struct{ st device.State }

// NewRelay returns the relay for st: relay.DialDevice, DialDeviceSession and
// ForgetDevice with the device's ID and key.
func NewRelay(st device.State) Relay { return netRelay{st} }

func (r netRelay) Connect(ctx context.Context) (Incoming, error) {
	// The dial and the key proof are bounded; the connection outlives them.
	dctx, cancel := context.WithTimeout(ctx, dialTimeout)
	defer cancel()
	c, err := relay.DialDevice(dctx, r.st.RelayURL, r.st.DeviceID, r.st.Key)
	if err != nil {
		return nil, err
	}
	return c, nil
}

func (r netRelay) Session(ctx context.Context, token string) (transport.MsgConn, error) {
	// The supporter's account name from the relay is not used: the name
	// shown is the one stored at setup.
	c, _, err := relay.DialDeviceSession(ctx, r.st.RelayURL, token)
	return c, err
}

func (r netRelay) Forget(ctx context.Context) error {
	return relay.ForgetDevice(ctx, r.st.RelayURL, r.st.DeviceID, r.st.Key)
}
