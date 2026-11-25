package relay

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// newDeviceRelay is newTestRelay with a device registry.
func newDeviceRelay(t *testing.T, opts Options) *testRelay {
	t.Helper()
	devs, err := LoadDevices(filepath.Join(t.TempDir(), "devices.json"))
	if err != nil {
		t.Fatal(err)
	}
	opts.Devices = devs
	tr := newTestRelay(t, opts)
	// Cleanups run last-in first-out: this one runs after the test's device
	// connections are closed and before the temp dir goes, so the relay's final
	// LastSeen writes do not race with the removal.
	t.Cleanup(func() {
		deadline := time.Now().Add(5 * time.Second)
		for time.Now().Before(deadline) {
			tr.srv.mu.Lock()
			n := len(tr.srv.devConns)
			tr.srv.mu.Unlock()
			if n == 0 {
				return
			}
			time.Sleep(10 * time.Millisecond)
		}
	})
	return tr
}

func (tr *testRelay) api() API { return API{BaseURL: tr.url, Token: tr.token} }

type testDevice struct {
	id  string
	key ed25519.PrivateKey
}

func registerDevice(t *testing.T, ctx context.Context, tr *testRelay, name string) testDevice {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	var b [16]byte
	rand.Read(b[:])
	id := hex.EncodeToString(b[:])
	if err := tr.api().RegisterDevice(ctx, id, pub, name); err != nil {
		t.Fatal(err)
	}
	return testDevice{id: id, key: priv}
}

func dialDevice(t *testing.T, ctx context.Context, tr *testRelay, d testDevice) *DeviceConn {
	t.Helper()
	dc, err := DialDevice(ctx, tr.url, d.id, d.key)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { dc.Close() })
	return dc
}

func rawRequest(t *testing.T, method, url, token string, body any) *http.Response {
	t.Helper()
	var rd *bytes.Reader
	if body != nil {
		raw, _ := json.Marshal(body)
		rd = bytes.NewReader(raw)
	} else {
		rd = bytes.NewReader(nil)
	}
	req, _ := http.NewRequest(method, url, rd)
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { resp.Body.Close() })
	return resp
}

func TestRegisterListRemove(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "Mum PC")
	list, err := tr.api().ListDevices(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if len(list) != 1 || list[0].ID != d.id || list[0].Name != "Mum PC" || list[0].Online {
		t.Fatalf("list = %+v", list)
	}
	if err := tr.api().RemoveDevice(ctx, d.id); err != nil {
		t.Fatal(err)
	}
	if list, _ := tr.api().ListDevices(ctx); len(list) != 0 {
		t.Fatalf("list after remove = %+v", list)
	}
	if err := tr.api().RemoveDevice(ctx, d.id); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("second remove = %v, want ErrNoSuchDevice", err)
	}
}

func TestRegisterBadRequests(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	pub, _, _ := ed25519.GenerateKey(rand.Reader)
	goodID := strings.Repeat("ab", 16)
	good := map[string]any{"id": goodID, "public_key": []byte(pub), "name": "PC"}
	with := func(k string, v any) map[string]any {
		m := map[string]any{}
		for kk, vv := range good {
			m[kk] = vv
		}
		m[k] = v
		return m
	}
	url := tr.url + "/v1/devices"
	for name, body := range map[string]map[string]any{
		"short id":  with("id", "abcd"),
		"non-hex":   with("id", strings.Repeat("zz", 16)),
		"upper hex": with("id", strings.Repeat("AB", 16)),
		"short key": with("public_key", []byte{1, 2}),
		"no name":   with("name", ""),
		"long name": with("name", strings.Repeat("ä", 41)),
	} {
		if got := rawRequest(t, "POST", url, tr.token, body).StatusCode; got != 400 {
			t.Errorf("%s: status %d, want 400", name, got)
		}
	}
	if got := rawRequest(t, "POST", url, tr.token, with("name", strings.Repeat("ä", 40))).StatusCode; got != 204 {
		t.Errorf("40-rune name: status %d, want 204", got)
	}
	if got := rawRequest(t, "POST", url, "", good).StatusCode; got != 401 {
		t.Errorf("no token: %d, want 401", got)
	}
	if got := rawRequest(t, "POST", url, "wrong", good).StatusCode; got != 401 {
		t.Errorf("bad token: %d, want 401", got)
	}
	if got := rawRequest(t, "GET", url, "", nil).StatusCode; got != 401 {
		t.Errorf("list without token: %d, want 401", got)
	}
	if got := rawRequest(t, "DELETE", url+"/"+goodID, "", nil).StatusCode; got != 401 {
		t.Errorf("delete without token: %d, want 401", got)
	}
	// Another account cannot take over the ID, nor remove the device.
	evTok, _ := tr.srv.acc.Add("Eve")
	if got := rawRequest(t, "POST", url, evTok, good).StatusCode; got != 409 {
		t.Errorf("taken: %d, want 409", got)
	}
	if got := rawRequest(t, "DELETE", url+"/"+goodID, evTok, nil).StatusCode; got != 404 {
		t.Errorf("delete by other account: %d, want 404", got)
	}
	if err := (API{BaseURL: tr.url, Token: evTok}).RegisterDevice(ctx, goodID, pub, "x"); !errors.Is(err, ErrDeviceTaken) {
		t.Errorf("RegisterDevice taken = %v, want ErrDeviceTaken", err)
	}
	if err := (API{BaseURL: tr.url, Token: "wrong"}).RegisterDevice(ctx, goodID, pub, "x"); !errors.Is(err, ErrBadToken) {
		t.Errorf("RegisterDevice bad token = %v, want ErrBadToken", err)
	}
}

func TestDeviceEndpointsDisabledWithoutRegistry(t *testing.T) {
	tr := newTestRelay(t, Options{})
	ctx := testCtx(t)
	if got := rawRequest(t, "GET", tr.url+"/v1/devices", tr.token, nil).StatusCode; got != 404 {
		t.Errorf("GET /v1/devices: %d, want 404", got)
	}
	if got := rawRequest(t, "GET", tr.url+"/v1/device", "", nil).StatusCode; got != 404 {
		t.Errorf("GET /v1/device: %d, want 404", got)
	}
	if got := rawRequest(t, "GET", tr.url+"/v1/supporter?device=aa", tr.token, nil).StatusCode; got != 404 {
		t.Errorf("GET /v1/supporter?device: %d, want 404", got)
	}
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, "aa"); err == nil {
		t.Error("DialSupporterDevice succeeded without a registry")
	}
}

func TestDeviceAuth(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dialDevice(t, ctx, tr, d)
	list, _ := tr.api().ListDevices(ctx)
	if len(list) != 1 || !list[0].Online {
		t.Fatalf("list = %+v, want online", list)
	}

	_, otherKey, _ := ed25519.GenerateKey(rand.Reader)
	if _, err := DialDevice(ctx, tr.url, d.id, otherKey); !errors.Is(err, ErrBadDeviceKey) {
		t.Fatalf("wrong key = %v, want ErrBadDeviceKey", err)
	}
	unknown := strings.Repeat("cd", 16)
	if _, err := DialDevice(ctx, tr.url, unknown, d.key); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("unregistered = %v, want ErrUnknownDevice", err)
	}
	// A failed attempt must not have displaced the good connection.
	if list, _ := tr.api().ListDevices(ctx); !list[0].Online {
		t.Fatal("device went offline after a failed attempt")
	}
}

func TestDeviceAuthSignatureIsBoundToNonce(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	c, _, err := websocket.Dial(ctx, tr.url+"/v1/device", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer c.CloseNow()
	if _, _, err := c.Read(ctx); err != nil { // challenge
		t.Fatal(err)
	}
	wrong := make([]byte, 32) // not the nonce the relay sent
	sig := ed25519.Sign(d.key, deviceAuthMessage(d.id, wrong))
	raw, _ := json.Marshal(deviceMsg{Type: "auth", Device: d.id, Sig: sig})
	if err := c.Write(ctx, websocket.MessageText, raw); err != nil {
		t.Fatal(err)
	}
	_, _, err = c.Read(ctx)
	if websocket.CloseStatus(err) != StatusBadDeviceKey {
		t.Fatalf("close = %v, want 4403", err)
	}
}

type paired struct {
	conn transport.MsgConn
	err  error
}

// startSession has the "Tom" supporter dial the device and the device answer.
func startSession(t *testing.T, ctx context.Context, tr *testRelay, d testDevice, dc *DeviceConn) (sup, dev transport.MsgConn, supporterAccount string) {
	t.Helper()
	supCh := make(chan paired, 1)
	go func() {
		c, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id)
		supCh <- paired{conn: c, err: err}
	}()
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	dev, acct, err := DialDeviceSession(ctx, tr.url, token)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { dev.Close() })
	r := <-supCh
	if r.err != nil {
		t.Fatal(r.err)
	}
	t.Cleanup(func() { r.conn.Close() })
	return r.conn, dev, acct
}

func TestSupporterDeviceSession(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	sup, dev, acct := startSession(t, ctx, tr, d, dc)
	if acct != "Tom" {
		t.Fatalf("device sees supporter %q, want Tom", acct)
	}
	if err := sup.WriteMessage(ctx, []byte("to device")); err != nil {
		t.Fatal(err)
	}
	if got, err := dev.ReadMessage(ctx); err != nil || string(got) != "to device" {
		t.Fatalf("device got %q, %v", got, err)
	}
	if err := dev.WriteMessage(ctx, []byte("to supporter")); err != nil {
		t.Fatal(err)
	}
	if got, err := sup.ReadMessage(ctx); err != nil || string(got) != "to supporter" {
		t.Fatalf("supporter got %q, %v", got, err)
	}
	// Closing one end closes the other, and the device is free again.
	sup.Close()
	if _, err := dev.ReadMessage(ctx); err == nil {
		t.Fatal("device end still open after the supporter left")
	}
	waitFor(t, func() bool { return !tr.srv.deviceBusy(d.id) })
	startSession(t, ctx, tr, d, dc)
}

func waitFor(t *testing.T, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatal("condition not met in time")
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestSupporterDeviceNotOwned(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dialDevice(t, ctx, tr, d)
	evTok, _ := tr.srv.acc.Add("Eve")
	if _, err := DialSupporterDevice(ctx, tr.url, evTok, d.id); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("other account = %v, want ErrNoSuchDevice", err)
	}
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, strings.Repeat("ee", 16)); !errors.Is(err, ErrNoSuchDevice) {
		t.Fatalf("unknown device = %v, want ErrNoSuchDevice", err)
	}
	if _, err := DialSupporterDevice(ctx, tr.url, "wrong", d.id); !errors.Is(err, ErrBadToken) {
		t.Fatalf("bad token = %v, want ErrBadToken", err)
	}
}

func TestDeviceOffline(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id); !errors.Is(err, ErrDeviceOffline) {
		t.Fatalf("offline = %v, want ErrDeviceOffline", err)
	}
}

func TestDeviceSecondSupporterBusy(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	// Pending: first supporter dialled, device has not answered yet.
	firstDone := make(chan paired, 1)
	go func() {
		c, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id)
		firstDone <- paired{conn: c, err: err}
	}()
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id); !errors.Is(err, ErrDeviceBusy) {
		t.Fatalf("second while pending = %v, want ErrDeviceBusy", err)
	}
	dev, _, err := DialDeviceSession(ctx, tr.url, token)
	if err != nil {
		t.Fatal(err)
	}
	defer dev.Close()
	r := <-firstDone
	if r.err != nil {
		t.Fatal(r.err)
	}
	defer r.conn.Close()
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id); !errors.Is(err, ErrDeviceBusy) {
		t.Fatalf("second while joined = %v, want ErrDeviceBusy", err)
	}
}

func TestDeviceNoAnswer(t *testing.T) {
	tr := newDeviceRelay(t, Options{DeviceAnswerTimeout: 100 * time.Millisecond})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dialDevice(t, ctx, tr, d)
	if _, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id); !errors.Is(err, ErrDeviceOffline) {
		t.Fatalf("no answer = %v, want ErrDeviceOffline", err)
	}
	waitFor(t, func() bool { return !tr.srv.deviceBusy(d.id) })
}

func TestSessionTokenSingleUse(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	supCh := make(chan paired, 1)
	go func() {
		c, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id)
		supCh <- paired{conn: c, err: err}
	}()
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	dev, _, err := DialDeviceSession(ctx, tr.url, token)
	if err != nil {
		t.Fatal(err)
	}
	defer dev.Close()
	r := <-supCh
	if r.err != nil {
		t.Fatal(r.err)
	}
	defer r.conn.Close()
	if _, _, err := DialDeviceSession(ctx, tr.url, token); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("reused token = %v, want ErrUnknownDevice", err)
	}
	if _, _, err := DialDeviceSession(ctx, tr.url, "nonsense"); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("bad token = %v, want ErrUnknownDevice", err)
	}
	// The original session is untouched.
	if err := r.conn.WriteMessage(ctx, []byte("still here")); err != nil {
		t.Fatal(err)
	}
	if got, err := dev.ReadMessage(ctx); err != nil || string(got) != "still here" {
		t.Fatalf("got %q, %v", got, err)
	}
}

func TestSessionTokenExpires(t *testing.T) {
	tr := newDeviceRelay(t, Options{DeviceAnswerTimeout: time.Minute})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	go DialSupporterDevice(ctx, tr.url, tr.token, d.id)
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	tr.clock.Advance(time.Minute) // past SessionTokenTTL (30s)
	if _, _, err := DialDeviceSession(ctx, tr.url, token); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("expired token = %v, want ErrUnknownDevice", err)
	}
}

func TestRemoveClosesDeviceSocket(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	if err := tr.api().RemoveDevice(ctx, d.id); err != nil {
		t.Fatal(err)
	}
	if _, err := dc.Next(ctx); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("Next after remove = %v, want ErrUnknownDevice", err)
	}
}

func TestDeviceReconnectReplacesOld(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	old := dialDevice(t, ctx, tr, d)
	nu := dialDevice(t, ctx, tr, d)
	if _, err := old.Next(ctx); err == nil {
		t.Fatal("old connection still delivers")
	}
	if list, _ := tr.api().ListDevices(ctx); !list[0].Online {
		t.Fatal("device offline after the old socket closed")
	}
	startSession(t, ctx, tr, d, nu)
}

func TestDeviceGoneWhilePending(t *testing.T) {
	tr := newDeviceRelay(t, Options{DeviceAnswerTimeout: time.Minute})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	errCh := make(chan error, 1)
	go func() {
		_, err := DialSupporterDevice(ctx, tr.url, tr.token, d.id)
		errCh <- err
	}()
	if _, err := dc.Next(ctx); err != nil {
		t.Fatal(err)
	}
	dc.Close()
	if err := <-errCh; !errors.Is(err, ErrDeviceOffline) {
		t.Fatalf("device left mid-handshake: %v, want ErrDeviceOffline", err)
	}
	waitFor(t, func() bool { return !tr.srv.deviceBusy(d.id) })
}

func TestSupporterGoneWhilePending(t *testing.T) {
	tr := newDeviceRelay(t, Options{DeviceAnswerTimeout: time.Minute})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	// Dial raw so the supporter socket can be dropped without a close handshake.
	c, _, err := websocket.Dial(ctx, tr.url+"/v1/supporter?device="+d.id, &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + tr.token}},
	})
	if err != nil {
		t.Fatal(err)
	}
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	c.CloseNow() // supporter vanishes before the device answers
	waitFor(t, func() bool { return !tr.srv.deviceBusy(d.id) })
	if _, _, err := DialDeviceSession(ctx, tr.url, token); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("token of vanished supporter = %v, want ErrUnknownDevice", err)
	}
}

func TestForgetSigned(t *testing.T) {
	tr := newDeviceRelay(t, Options{Now: time.Now})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)

	post := func(id string, key ed25519.PrivateKey, ts time.Time) int {
		tstr := ts.UTC().Format(time.RFC3339)
		sig := ed25519.Sign(key, forgetMessage(id, tstr))
		return rawRequest(t, "POST", tr.url+"/v1/device/forget", "", map[string]any{"id": id, "time": tstr, "sig": sig}).StatusCode
	}
	_, other, _ := ed25519.GenerateKey(rand.Reader)
	if got := post(d.id, d.key, time.Now().Add(-6*time.Minute)); got != 401 {
		t.Errorf("6 min old: %d, want 401", got)
	}
	if got := post(d.id, d.key, time.Now().Add(6*time.Minute)); got != 401 {
		t.Errorf("6 min ahead: %d, want 401", got)
	}
	if got := post(d.id, other, time.Now()); got != 401 {
		t.Errorf("other key: %d, want 401", got)
	}
	if _, ok := tr.srv.opts.Devices.Get(d.id); !ok {
		t.Fatal("device gone after rejected requests")
	}
	if got := post(strings.Repeat("ee", 16), d.key, time.Now()); got != 404 {
		t.Errorf("unknown: %d, want 404", got)
	}
	if err := ForgetDevice(ctx, tr.url, d.id, d.key); err != nil {
		t.Fatal(err)
	}
	if _, ok := tr.srv.opts.Devices.Get(d.id); ok {
		t.Fatal("device still registered after forget")
	}
	if _, err := dc.Next(ctx); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("Next after forget = %v, want ErrUnknownDevice", err)
	}
	if err := ForgetDevice(ctx, tr.url, d.id, d.key); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("second forget = %v, want ErrUnknownDevice", err)
	}
}

func TestLastSeenPersisted(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	rec, _ := tr.srv.opts.Devices.Get(d.id)
	if !rec.LastSeen.Equal(tr.clock.Now()) {
		t.Fatalf("LastSeen at auth = %v, want %v", rec.LastSeen, tr.clock.Now())
	}
	tr.clock.Advance(time.Hour)
	dc.Close()
	waitFor(t, func() bool {
		rec, _ := tr.srv.opts.Devices.Get(d.id)
		return rec.LastSeen.Equal(tr.clock.Now())
	})
	waitFor(t, func() bool {
		l, _ := tr.api().ListDevices(ctx)
		return !l[0].Online && l[0].LastSeen.Equal(tr.clock.Now())
	})
}

func TestDeviceControlRateLimited(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	limited := false
	for i := 0; i < 200 && !limited; i++ {
		c, _, err := websocket.Dial(ctx, tr.url+"/v1/device", nil)
		if err != nil {
			t.Fatal(err)
		}
		_, _, err = c.Read(ctx) // challenge, or the refusal
		limited = websocket.CloseStatus(err) == StatusRateLimited
		c.CloseNow()
	}
	if !limited {
		t.Fatal("device endpoint never rate limited")
	}
}

// joinedSession returns the open ends of a session on a fresh device.
func joinedSession(t *testing.T, ctx context.Context, tr *testRelay) (testDevice, *DeviceConn, transport.MsgConn, transport.MsgConn) {
	t.Helper()
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	sup, dev, _ := startSession(t, ctx, tr, d, dc)
	return d, dc, sup, dev
}

func bothEndsClosed(t *testing.T, ctx context.Context, sup, dev transport.MsgConn) {
	t.Helper()
	devErr := make(chan error, 1)
	go func() { _, err := dev.ReadMessage(ctx); devErr <- err }()
	if _, err := sup.ReadMessage(ctx); err == nil {
		t.Error("supporter end still open")
	}
	if err := <-devErr; err == nil {
		t.Error("device end still open")
	}
}

func TestRemoveEndsJoinedSession(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d, dc, sup, dev := joinedSession(t, ctx, tr)
	if err := tr.api().RemoveDevice(ctx, d.id); err != nil {
		t.Fatal(err)
	}
	bothEndsClosed(t, ctx, sup, dev)
	if _, err := dc.Next(ctx); !errors.Is(err, ErrUnknownDevice) {
		t.Fatalf("Next after remove = %v, want ErrUnknownDevice", err)
	}
}

func TestForgetEndsJoinedSession(t *testing.T) {
	tr := newDeviceRelay(t, Options{Now: time.Now})
	ctx := testCtx(t)
	d, _, sup, dev := joinedSession(t, ctx, tr)
	if err := ForgetDevice(ctx, tr.url, d.id, d.key); err != nil {
		t.Fatal(err)
	}
	bothEndsClosed(t, ctx, sup, dev)
}

func TestReRegisterWithNewKeyEndsJoinedSession(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d, dc, sup, dev := joinedSession(t, ctx, tr)
	newPub, _, _ := ed25519.GenerateKey(rand.Reader)
	if err := tr.api().RegisterDevice(ctx, d.id, newPub, "PC"); err != nil {
		t.Fatal(err)
	}
	bothEndsClosed(t, ctx, sup, dev)
	if _, err := dc.Next(ctx); !errors.Is(err, ErrBadDeviceKey) {
		t.Fatalf("Next after key change = %v, want ErrBadDeviceKey (4403)", err)
	}
	if _, err := DialDevice(ctx, tr.url, d.id, d.key); !errors.Is(err, ErrBadDeviceKey) {
		t.Fatalf("old key = %v, want ErrBadDeviceKey", err)
	}
}

func TestReRegisterSameKeyKeepsSession(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d, _, sup, dev := joinedSession(t, ctx, tr)
	if err := tr.api().RegisterDevice(ctx, d.id, d.key.Public().(ed25519.PublicKey), "Renamed"); err != nil {
		t.Fatal(err)
	}
	if err := sup.WriteMessage(ctx, []byte("x")); err != nil {
		t.Fatal(err)
	}
	if got, err := dev.ReadMessage(ctx); err != nil || string(got) != "x" {
		t.Fatalf("got %q, %v", got, err)
	}
}

func TestSupporterSeesPairedName(t *testing.T) {
	tr := newDeviceRelay(t, Options{})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	dc := dialDevice(t, ctx, tr, d)
	c, _, err := websocket.Dial(ctx, tr.url+"/v1/supporter?device="+d.id, &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + tr.token}},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer c.CloseNow()
	token, err := dc.Next(ctx)
	if err != nil {
		t.Fatal(err)
	}
	dev, _, err := DialDeviceSession(ctx, tr.url, token)
	if err != nil {
		t.Fatal(err)
	}
	defer dev.Close()
	_, raw, err := c.Read(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var m deviceMsg
	json.Unmarshal(raw, &m)
	if m.Type != "paired" || m.Supporter != "Tom" {
		t.Fatalf("supporter got %s, want paired with supporter Tom", raw)
	}
}

func TestSeenFailureIsLoggedNotFatal(t *testing.T) {
	var mu sync.Mutex
	var logs []string
	logf := func(f string, a ...any) { mu.Lock(); logs = append(logs, fmt.Sprintf(f, a...)); mu.Unlock() }
	tr := newDeviceRelay(t, Options{Logf: logf})
	ctx := testCtx(t)
	d := registerDevice(t, ctx, tr, "PC")
	// Make saving fail: the registry's temp file path is taken by a directory.
	tr.srv.opts.Devices.mu.Lock()
	tmp := tr.srv.opts.Devices.path + ".tmp"
	tr.srv.opts.Devices.mu.Unlock()
	if err := os.Mkdir(tmp, 0o700); err != nil {
		t.Fatal(err)
	}
	dc := dialDevice(t, ctx, tr, d) // must still succeed
	if _, err := tr.api().ListDevices(ctx); err != nil {
		t.Fatal(err)
	}
	_ = dc
	mu.Lock()
	defer mu.Unlock()
	if len(logs) == 0 {
		t.Fatal("Seen failure was not logged")
	}
}
