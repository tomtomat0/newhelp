package supporter

import (
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
)

// Errors of permanent access.
var (
	// ErrNotConfirmed means the human supporter did not confirm setting up
	// permanent access; the helpee was not asked.
	ErrNotConfirmed = errors.New("the supporter did not confirm permanent access")
	// ErrPermanentDenied means the helpee did not allow permanent access.
	ErrPermanentDenied = errors.New("the helpee did not allow permanent access")
	// ErrNotSupported means the helper is too old for permanent access.
	ErrNotSupported = errors.New("this helper cannot set up permanent access (it is too old)")
	// ErrPCBusy means someone else is connected to the PC.
	ErrPCBusy = errors.New(proto.ErrPCBusy)
	// ErrPCDataFolder means the PC refused the session because its data
	// folder (%ProgramData%\RemoteHelp) is not safe to use; nobody else is
	// connected.
	ErrPCDataFolder = errors.New(proto.ErrDataFolderUnsafe)
	// ErrPCSessionLock means the PC refused the session because it could
	// not check whether another session is running.
	ErrPCSessionLock = errors.New(proto.ErrSessionLock)
	// ErrPCRefused means the PC closed the connection before the session
	// started: its permanent access was turned off or replaced.
	ErrPCRefused = errors.New("the PC refused the connection")
)

// PermanentRequest is what the human supporter confirms before the helpee
// of session SessionID, on Computer, is asked to set up permanent access
// under the name PCName. Note is the agent's note. Replaces is the name of
// the paired PC this one replaces in the device list ("" for none): the
// name is taken.
type PermanentRequest struct {
	SessionID, Computer, PCName, Note string
	Replaces                          string
}

// UnknownDeviceError is ErrNoSuchDevice for a connect or remove target that
// is neither a code nor a paired PC's ID or name; Known are the names of
// the paired PCs.
type UnknownDeviceError struct {
	Target string
	Known  []string
}

func (e *UnknownDeviceError) Error() string {
	known := "none"
	if len(e.Known) > 0 {
		known = strings.Join(e.Known, ", ")
	}
	return fmt.Sprintf("%v %q (paired PCs: %s)", ErrNoSuchDevice, e.Target, known)
}

// Is makes errors.Is(err, ErrNoSuchDevice) true.
func (e *UnknownDeviceError) Is(target error) bool { return target == ErrNoSuchDevice }

// StaleRegistrationError says a pairing that replaced a PC under another
// ID could not remove that old ID at the relay: the relay still lists it
// (Manager.Devices shows it as RelayOnly) until it is removed by its ID
// ("supporter devices remove <ID>"). It comes with the paired device; on
// its own (not joined with another error) the pairing itself succeeded.
type StaleRegistrationError struct {
	ID  string
	Err error
}

func (e *StaleRegistrationError) Error() string {
	return fmt.Sprintf("the replaced PC's old registration %s could not be removed at the relay (remove it with \"supporter devices remove %s\"): %v", e.ID, e.ID, e.Err)
}

func (e *StaleRegistrationError) Unwrap() error { return e.Err }

// key is the supporter's key: c.Key, or else the one in its file.
func (c *Client) key() (ed25519.PrivateKey, error) {
	if c.Key != nil {
		return c.Key, nil
	}
	k, err := LoadOrCreateKey()
	if err != nil {
		return nil, fmt.Errorf("supporter key: %w", err)
	}
	return k, nil
}

// devices is the device list: c.Devices, or else the default file.
func (c *Client) devices() (*DeviceList, error) {
	if c.Devices != nil {
		return c.Devices, nil
	}
	l, err := LoadDevices()
	if err != nil {
		return nil, fmt.Errorf("device list: %w", err)
	}
	return l, nil
}

func (c *Client) api() relay.API {
	return relay.API{BaseURL: c.RelayURL, Token: c.Token, HTTP: c.rest}
}

// deviceID is the 16 bytes of a device ID: 32 lowercase hex characters, as
// the relay has them.
func deviceID(id string) ([16]byte, error) {
	var out [16]byte
	b, err := hex.DecodeString(id)
	if err != nil || len(b) != len(out) || hex.EncodeToString(b) != id {
		return out, fmt.Errorf("invalid device ID %q", id)
	}
	copy(out[:], b)
	return out, nil
}

// ConnectDevice connects to the paired PC d through the relay. Nothing is
// asked or sent before the PC has proved the key stored at pairing (and this
// supporter its own): a mismatch is secure.ErrPeerKey. Then it goes on as
// Connect: the supporter chooses the mode and the session is requested. It
// returns ErrPCBusy if someone else is connected to the PC, ErrPCRefused if
// the PC closes the connection before the session starts, ErrDenied if the
// person at the PC does not allow it, and the relay's errors
// (relay.ErrDeviceOffline, relay.ErrNoSuchDevice, …).
func (c *Client) ConnectDevice(ctx context.Context, d Device) (*Session, error) {
	id, err := deviceID(d.ID)
	if err != nil {
		return nil, err
	}
	if len(d.PublicKey) != ed25519.PublicKeySize {
		return nil, fmt.Errorf("the device list has no valid key for %q", d.Name)
	}
	key, err := c.key()
	if err != nil {
		return nil, err
	}
	conn, err := relay.DialSupporterDevice(ctx, c.RelayURL, c.Token, d.ID)
	if err != nil {
		if strings.HasPrefix(err.Error(), "relay: ") {
			return nil, err
		}
		return nil, fmt.Errorf("connect to relay: %w", err)
	}
	hctx, cancel := context.WithTimeout(ctx, handshakeTimeout)
	ch, err := secure.PinnedHandshake(hctx, conn, secure.RoleSupporter, id, key, d.PublicKey)
	cancel()
	if err != nil {
		conn.Close()
		return nil, fmt.Errorf("handshake with the PC: %w", err)
	}
	return c.start(ctx, c.newSession(ch), deviceHelloTimeout, true)
}

// RequestPermanent asks to set up permanent access to the session's PC
// under the name pcName (cleaned with CleanPCName; note is the agent's
// note). The human supporter confirms first (ErrNotConfirmed if not; with a
// name that is taken, as replacing that PC), then the helpee is asked
// (ErrPermanentDenied if they refuse). A helper too old for it, one without
// the permanent_setup capability, gets ErrNotSupported before anyone is
// asked. Once allowed, the PC is stored in the device list and registered
// at the relay; if the relay registration fails, the error says so and the
// device is returned with it. A replaced PC's old ID is removed at the
// relay; if that fails, the error includes a *StaleRegistrationError (with
// the device, and on its own when the pairing itself worked).
func (s *Session) RequestPermanent(ctx context.Context, pcName, note string) (Device, proto.PairResult, error) {
	name, err := CleanPCName(pcName)
	if err != nil {
		return Device{}, proto.PairResult{}, err
	}
	if s.ended() {
		return Device{}, proto.PairResult{}, s.endedErr()
	}
	if err := s.need(proto.CapPermanentSetup); err != nil {
		return Device{}, proto.PairResult{}, err // ErrNotSupported too
	}
	list, err := s.c.devices()
	if err != nil {
		return Device{}, proto.PairResult{}, err
	}
	devs, err := list.List()
	if err != nil {
		return Device{}, proto.PairResult{}, fmt.Errorf("device list: %w", err)
	}
	var replaces *Device
	for i := range devs {
		if strings.EqualFold(devs[i].Name, name) {
			replaces = &devs[i]
			break
		}
	}
	key, err := s.c.key()
	if err != nil {
		return Device{}, proto.PairResult{}, err
	}

	rec := auditRecord{Op: opPair, PCName: name}
	req := PermanentRequest{SessionID: s.id, Computer: s.Hello().Computer, PCName: name, Note: note}
	if replaces != nil {
		req.Replaces = replaces.Name
	}
	s.publish(s.Hello().Mode, opPair, name, outcomeWaiting, false)
	if !s.confirmPermanent(ctx, req) {
		rec.Approval = approvalDeclined
		err := ErrNotConfirmed
		if s.ended() {
			err = s.endedErr()
		}
		s.audit(rec, err)
		return Device{}, proto.PairResult{}, err
	}
	if err := ctx.Err(); err != nil {
		// Confirmed after the call was given up: the helpee is not asked.
		rec.Approval = approvalGiven
		s.audit(rec, err)
		return Device{}, proto.PairResult{}, err
	}

	res, err := exchange[proto.PairResult](ctx, s, request{
		typ:   proto.TPairRequest,
		body:  proto.PairRequest{PCName: name, SupporterKey: key.Public().(ed25519.PublicKey), Note: note},
		reply: proto.TPairResult,
	}, &rec)
	rec.Approval = approvalGiven
	switch {
	case errors.Is(err, errUnknownType):
		err = ErrNotSupported
	case err == nil && !res.Allowed:
		err = ErrPermanentDenied
	}
	var d Device
	if err == nil {
		d, err = s.savePairing(ctx, list, name, replaces, res)
	}
	s.audit(rec, err)
	return d, res, err
}

// confirmPermanent asks the human supporter to confirm r; no Approver, an
// error, or the session ending first is no.
func (s *Session) confirmPermanent(ctx context.Context, r PermanentRequest) bool {
	ap := s.c.Approver
	if ap == nil {
		return false
	}
	ctx, cancel := s.whileOpen(ctx)
	defer cancel()
	ok, err := ap.ConfirmPermanent(ctx, r)
	return ok && err == nil && !s.ended()
}

// savePairing stores the PC the helpee allowed under name, in place of
// replaces if that is set, and registers it at the relay. A PC it replaces
// under another ID is removed at the relay, also when the registration
// failed (a later run could no longer tell the old ID); if that removal
// fails, the error includes a *StaleRegistrationError.
func (s *Session) savePairing(ctx context.Context, list *DeviceList, name string, replaces *Device, res proto.PairResult) (Device, error) {
	if _, err := deviceID(res.DeviceID); err != nil || len(res.DeviceKey) != ed25519.PublicKeySize {
		return Device{}, errors.New("the PC answered with an invalid device ID or key; nothing was saved")
	}
	d := Device{ID: res.DeviceID, Name: name, PublicKey: ed25519.PublicKey(res.DeviceKey), Paired: time.Now().UTC()}
	var err error
	if replaces != nil {
		err = list.ReplaceByName(d)
	} else {
		err = list.Put(d)
	}
	if err != nil {
		return d, fmt.Errorf("the PC is set up, but it could not be saved in the device list: %w", err)
	}
	if err = s.c.api().RegisterDevice(ctx, d.ID, d.PublicKey, d.Name); err != nil {
		err = fmt.Errorf("the PC is set up, but the relay did not register it (run request_permanent_access again): %w", err)
	}
	if replaces != nil && replaces.ID != d.ID {
		if stale := s.unregisterOld(ctx, replaces.ID); stale != nil {
			if err == nil {
				err = stale
			} else {
				err = errors.Join(err, stale)
			}
		}
	}
	return d, err
}

// unregisterOld removes the old registration id of a PC a pairing replaced
// at the relay (one the relay does not know is fine) and writes the outcome
// to the audit log; a failure is a *StaleRegistrationError.
func (s *Session) unregisterOld(ctx context.Context, id string) error {
	rec := controlRecord{
		Time: time.Now().Format(time.RFC3339), Session: s.id, Computer: s.Hello().Computer,
		Mode: string(s.Hello().Mode), Op: opUnregisterOld, Device: id, Outcome: outcomeRemoved,
	}
	err := s.c.api().RemoveDevice(ctx, id)
	if err != nil && !errors.Is(err, relay.ErrNoSuchDevice) {
		rec.Outcome, rec.Error = "", err.Error()
		s.writeAudit(rec)
		return &StaleRegistrationError{ID: id, Err: err}
	}
	s.writeAudit(rec)
	return nil
}
