package relay

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/coder/websocket"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// DeviceConn is a device's authenticated control connection to the relay.
type DeviceConn struct {
	c *websocket.Conn
}

// DialDevice connects as device deviceID and proves possession of key. It
// fails with ErrUnknownDevice if the relay does not know the device (also
// after the supporter removed it) and ErrBadDeviceKey if key does not match.
func DialDevice(ctx context.Context, baseURL, deviceID string, key ed25519.PrivateKey) (*DeviceConn, error) {
	c, _, err := websocket.Dial(ctx, endpoint(baseURL, "/v1/device", nil), nil)
	if err != nil {
		return nil, err
	}
	msg, err := readDeviceControl(ctx, c, ErrUnknownDevice)
	if err != nil {
		c.CloseNow()
		return nil, err
	}
	if msg.Type != "challenge" || len(msg.Nonce) == 0 {
		c.Close(websocket.StatusProtocolError, "expected challenge")
		return nil, fmt.Errorf("relay: unexpected %q message, want challenge", msg.Type)
	}
	auth, err := json.Marshal(deviceMsg{Type: "auth", Device: deviceID, Sig: ed25519.Sign(key, deviceAuthMessage(deviceID, msg.Nonce))})
	if err != nil {
		c.CloseNow()
		return nil, err
	}
	if err := c.Write(ctx, websocket.MessageText, auth); err != nil {
		c.CloseNow()
		return nil, err
	}
	msg, err = readDeviceControl(ctx, c, ErrUnknownDevice)
	if err != nil {
		c.CloseNow()
		return nil, err
	}
	if msg.Type != "ready" {
		c.Close(websocket.StatusProtocolError, "expected ready")
		return nil, fmt.Errorf("relay: unexpected %q message, want ready", msg.Type)
	}
	return &DeviceConn{c: c}, nil
}

// Next blocks until a supporter wants a session and returns the token to open
// it with DialDeviceSession. It returns ErrUnknownDevice when the relay drops
// the registration. Keep calling Next: the relay's pings are answered only
// while a read is pending.
func (d *DeviceConn) Next(ctx context.Context) (token string, err error) {
	for {
		msg, err := readDeviceControl(ctx, d.c, ErrUnknownDevice)
		if err != nil {
			return "", err
		}
		if msg.Type == "incoming" && msg.Token != "" {
			return msg.Token, nil
		}
	}
}

// Close ends the control connection.
func (d *DeviceConn) Close() error { return d.c.Close(websocket.StatusNormalClosure, "") }

// DialDeviceSession opens the device's end of a session with the token from
// Next. It waits for the relay's "paired" and returns the connection and the
// supporter's account name. An unknown, expired or used token gives
// ErrUnknownDevice.
func DialDeviceSession(ctx context.Context, baseURL, token string) (conn transport.MsgConn, supporterAccount string, err error) {
	c, _, err := websocket.Dial(ctx, endpoint(baseURL, "/v1/device/session", url.Values{"token": {token}}), nil)
	if err != nil {
		return nil, "", err
	}
	msg, err := readDeviceControl(ctx, c, ErrUnknownDevice)
	if err != nil {
		c.CloseNow()
		return nil, "", err
	}
	if msg.Type != "paired" {
		c.Close(websocket.StatusProtocolError, "expected paired")
		return nil, "", fmt.Errorf("relay: unexpected %q message, want paired", msg.Type)
	}
	return transport.FromWebSocket(c), msg.Supporter, nil
}

// DialSupporterDevice asks the relay to join the supporter to device deviceID
// and waits until the device has answered. Failures: ErrBadToken,
// ErrNoSuchDevice (unknown or not this account's), ErrDeviceOffline (also when
// the device does not answer in time), ErrDeviceBusy, ErrRateLimited.
func DialSupporterDevice(ctx context.Context, baseURL, apiToken, deviceID string) (transport.MsgConn, error) {
	c, _, err := websocket.Dial(ctx, endpoint(baseURL, "/v1/supporter", url.Values{"device": {deviceID}}), &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + apiToken}},
	})
	if err != nil {
		return nil, err
	}
	msg, err := readDeviceControl(ctx, c, ErrNoSuchDevice)
	if err != nil {
		c.CloseNow()
		return nil, err
	}
	if msg.Type != "paired" {
		c.Close(websocket.StatusProtocolError, "expected paired")
		return nil, fmt.Errorf("relay: unexpected %q message, want paired", msg.Type)
	}
	return transport.FromWebSocket(c), nil
}

// readDeviceControl reads one text JSON message, mapping the relay's close
// codes to errors; notFound is the error for close code 4404.
func readDeviceControl(ctx context.Context, c *websocket.Conn, notFound error) (deviceMsg, error) {
	typ, b, err := c.Read(ctx)
	if err != nil {
		switch websocket.CloseStatus(err) {
		case StatusBadToken:
			return deviceMsg{}, ErrBadToken
		case StatusUnknownDevice:
			return deviceMsg{}, notFound
		case StatusBadDeviceKey:
			return deviceMsg{}, ErrBadDeviceKey
		case StatusDeviceBusy:
			return deviceMsg{}, ErrDeviceBusy
		case StatusDeviceOffline:
			return deviceMsg{}, ErrDeviceOffline
		case StatusRateLimited:
			return deviceMsg{}, ErrRateLimited
		}
		return deviceMsg{}, err
	}
	if typ != websocket.MessageText {
		c.Close(websocket.StatusProtocolError, "expected control message")
		return deviceMsg{}, errors.New("relay: expected a text control message")
	}
	var msg deviceMsg
	if err := json.Unmarshal(b, &msg); err != nil {
		c.Close(websocket.StatusProtocolError, "bad control message")
		return deviceMsg{}, fmt.Errorf("relay: bad control message: %w", err)
	}
	return msg, nil
}

// API is the supporter's REST client for the relay's device registry.
type API struct {
	BaseURL string // http(s):// or ws(s)://
	Token   string // supporter account token
	HTTP    *http.Client
}

// DeviceStatus is one of the account's devices as the relay lists it.
type DeviceStatus struct {
	ID       string    `json:"id"`
	Name     string    `json:"name"`
	Online   bool      `json:"online"`
	LastSeen time.Time `json:"last_seen"`
}

func (a API) client() *http.Client {
	if a.HTTP != nil {
		return a.HTTP
	}
	return http.DefaultClient
}

// HTTPURL maps a ws(s):// base URL to http(s)://; http(s) URLs stay as they are.
func HTTPURL(base string) string {
	base = strings.TrimSuffix(base, "/")
	switch {
	case strings.HasPrefix(base, "ws://"):
		return "http://" + strings.TrimPrefix(base, "ws://")
	case strings.HasPrefix(base, "wss://"):
		return "https://" + strings.TrimPrefix(base, "wss://")
	}
	return base
}

// do sends a request and returns the status code and body. A non-2xx status
// is mapped to an error by statusError.
func do(ctx context.Context, hc *http.Client, method, base, path, token string, body any) ([]byte, error) {
	var rd io.Reader
	if body != nil {
		raw, err := json.Marshal(body)
		if err != nil {
			return nil, err
		}
		rd = bytes.NewReader(raw)
	}
	req, err := http.NewRequestWithContext(ctx, method, HTTPURL(base)+path, rd)
	if err != nil {
		return nil, err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, err := hc.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	b, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	if err != nil {
		return nil, err
	}
	if resp.StatusCode/100 != 2 {
		return nil, statusError(resp.StatusCode, b)
	}
	return b, nil
}

func statusError(code int, body []byte) error {
	switch code {
	case http.StatusUnauthorized:
		return ErrBadToken
	case http.StatusNotFound:
		return ErrNoSuchDevice
	case http.StatusConflict:
		return ErrDeviceTaken
	case http.StatusTooManyRequests:
		return ErrRateLimited
	}
	return fmt.Errorf("relay: HTTP %d: %s", code, strings.TrimSpace(string(body)))
}

// RegisterDevice registers (or, for the same account, replaces) a device. It
// returns ErrDeviceTaken if another account owns the ID.
func (a API) RegisterDevice(ctx context.Context, id string, pub ed25519.PublicKey, name string) error {
	_, err := do(ctx, a.client(), http.MethodPost, a.BaseURL, "/v1/devices", a.Token,
		map[string]any{"id": id, "public_key": []byte(pub), "name": name})
	return err
}

// ListDevices returns the account's devices.
func (a API) ListDevices(ctx context.Context) ([]DeviceStatus, error) {
	b, err := do(ctx, a.client(), http.MethodGet, a.BaseURL, "/v1/devices", a.Token, nil)
	if err != nil {
		return nil, err
	}
	var out struct {
		Devices []DeviceStatus `json:"devices"`
	}
	if err := json.Unmarshal(b, &out); err != nil {
		return nil, fmt.Errorf("relay: bad device list: %w", err)
	}
	return out.Devices, nil
}

// RemoveDevice removes one of the account's devices; ErrNoSuchDevice if it is
// not registered to this account.
func (a API) RemoveDevice(ctx context.Context, id string) error {
	_, err := do(ctx, a.client(), http.MethodDelete, a.BaseURL, "/v1/devices/"+url.PathEscape(id), a.Token, nil)
	return err
}

// ForgetDevice asks the relay to drop the device's registration, signed with
// the device's key. ErrUnknownDevice if the relay does not know it,
// ErrBadDeviceKey if the signature or clock is rejected.
func ForgetDevice(ctx context.Context, baseURL, id string, key ed25519.PrivateKey) error {
	ts := time.Now().UTC().Format(time.RFC3339)
	_, err := do(ctx, http.DefaultClient, http.MethodPost, baseURL, "/v1/device/forget", "",
		map[string]any{"id": id, "time": ts, "sig": ed25519.Sign(key, forgetMessage(id, ts))})
	switch {
	case errors.Is(err, ErrNoSuchDevice):
		return ErrUnknownDevice
	case errors.Is(err, ErrBadToken):
		return ErrBadDeviceKey
	}
	return err
}
