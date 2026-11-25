package relay

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/coder/websocket"
	"github.com/coder/websocket/wsjson"
)

// Close codes of the device endpoints. StatusUnknownDevice shares its number
// with StatusNoChannel; the device clients map it to their own errors.
const (
	StatusUnknownDevice websocket.StatusCode = 4404
	StatusBadDeviceKey  websocket.StatusCode = 4403
	StatusDeviceBusy    websocket.StatusCode = 4409
	StatusDeviceOffline websocket.StatusCode = 4410
)

const (
	maxDeviceBody       = 4 << 10
	maxDeviceNameRunes  = 40
	deviceAuthTimeout   = 10 * time.Second
	deviceWriteTimeout  = 5 * time.Second
	forgetMaxSkew       = 5 * time.Minute
	deviceAttemptsPerIP = 60 // device-side connects and forget requests per minute and IP
)

// deviceMsg is a control message on the device control socket and, for
// "paired", on the device session socket.
type deviceMsg struct {
	Type      string `json:"type"`
	Nonce     []byte `json:"nonce,omitempty"`
	Device    string `json:"device,omitempty"`
	Sig       []byte `json:"sig,omitempty"`
	Token     string `json:"token,omitempty"`
	Supporter string `json:"supporter,omitempty"`
}

// deviceAuthMessage is what a device signs to prove it holds its key.
func deviceAuthMessage(id string, nonce []byte) []byte {
	return append([]byte("rh-device-auth-v1\x00"+id+"\x00"), nonce...)
}

// forgetMessage is what a device signs to ask the relay to forget it. ts is
// the RFC 3339 UTC time as sent.
func forgetMessage(id, ts string) []byte {
	return []byte("rh-device-forget-v1\x00" + id + "\x00" + ts)
}

// deviceConn is the authenticated control socket of one online device.
type deviceConn struct {
	id  string
	c   *websocket.Conn
	wmu sync.Mutex // serialises writes (incoming messages, ready)
}

func (dc *deviceConn) send(m deviceMsg) error {
	dc.wmu.Lock()
	defer dc.wmu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), deviceWriteTimeout)
	defer cancel()
	return wsjson.Write(ctx, dc.c, m)
}

// devSession is one supporter waiting for, or joined to, a device.
type devSession struct {
	id, account string
	token       string
	sup         *websocket.Conn
	expires     time.Time

	ch      *channel      // set under Server.mu when the device opens its session socket
	arrived chan struct{} // closed once ch is set
	gone    chan struct{} // closed when the supporter's handler has ended
}

func (s *Server) deviceRoutes(mux *http.ServeMux) {
	mux.HandleFunc("POST /v1/devices", s.handleRegisterDevice)
	mux.HandleFunc("GET /v1/devices", s.handleListDevices)
	mux.HandleFunc("DELETE /v1/devices/{id}", s.handleRemoveDevice)
	mux.HandleFunc("POST /v1/device/forget", s.handleForgetDevice)
	mux.HandleFunc("GET /v1/device", s.handleDevice)
	mux.HandleFunc("GET /v1/device/session", s.handleDeviceSession)
}

// restAccount authenticates a REST request by supporter token, answering 429
// or 401 itself when it refuses.
func (s *Server) restAccount(w http.ResponseWriter, r *http.Request) (string, bool) {
	if !s.allowAttempt(clientIP(r)) {
		http.Error(w, "rate limited", http.StatusTooManyRequests)
		return "", false
	}
	name, ok := s.acc.Verify(bearerToken(r))
	if !ok {
		http.Error(w, "bad token", http.StatusUnauthorized)
		return "", false
	}
	return name, true
}

func validDeviceID(id string) bool {
	if len(id) != 32 {
		return false
	}
	for _, c := range id {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

func (s *Server) handleRegisterDevice(w http.ResponseWriter, r *http.Request) {
	account, ok := s.restAccount(w, r)
	if !ok {
		return
	}
	var body struct {
		ID        string `json:"id"`
		PublicKey []byte `json:"public_key"`
		Name      string `json:"name"`
	}
	dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxDeviceBody))
	if err := dec.Decode(&body); err != nil {
		http.Error(w, "bad body", http.StatusBadRequest)
		return
	}
	if !validDeviceID(body.ID) || len(body.PublicKey) != ed25519.PublicKeySize ||
		body.Name == "" || !utf8.ValidString(body.Name) || utf8.RuneCountInString(body.Name) > maxDeviceNameRunes {
		http.Error(w, "bad device", http.StatusBadRequest)
		return
	}
	rec := DeviceRecord{ID: body.ID, PublicKey: body.PublicKey, Account: account, Name: body.Name, Registered: s.opts.Now()}
	old, existed := s.opts.Devices.Get(body.ID)
	if existed && old.Account == account {
		rec.Registered, rec.LastSeen = old.Registered, old.LastSeen
	}
	switch err := s.opts.Devices.Put(rec); {
	case errors.Is(err, ErrDeviceTaken):
		http.Error(w, "device ID taken", http.StatusConflict)
		return
	case err != nil:
		http.Error(w, "cannot save", http.StatusInternalServerError)
		return
	}
	if existed && string(old.PublicKey) != string(body.PublicKey) {
		s.closeDevice(body.ID, StatusBadDeviceKey, "key replaced") // it must authenticate again
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) handleListDevices(w http.ResponseWriter, r *http.Request) {
	account, ok := s.restAccount(w, r)
	if !ok {
		return
	}
	type entry struct {
		ID       string    `json:"id"`
		Name     string    `json:"name"`
		Online   bool      `json:"online"`
		LastSeen time.Time `json:"last_seen"`
	}
	recs := s.opts.Devices.List(account)
	out := struct {
		Devices []entry `json:"devices"`
	}{Devices: make([]entry, 0, len(recs))}
	s.mu.Lock()
	for _, rec := range recs {
		_, online := s.devConns[rec.ID]
		out.Devices = append(out.Devices, entry{rec.ID, rec.Name, online, rec.LastSeen})
	}
	s.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(out)
}

func (s *Server) handleRemoveDevice(w http.ResponseWriter, r *http.Request) {
	account, ok := s.restAccount(w, r)
	if !ok {
		return
	}
	id := r.PathValue("id")
	switch err := s.opts.Devices.Delete(account, id); {
	case errors.Is(err, ErrNoSuchDevice):
		http.Error(w, "no such device", http.StatusNotFound)
		return
	case err != nil:
		http.Error(w, "cannot save", http.StatusInternalServerError)
		return
	}
	s.closeDevice(id, StatusUnknownDevice, "device removed")
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) handleForgetDevice(w http.ResponseWriter, r *http.Request) {
	if !s.allowIn(s.devAttempts, clientIP(r), deviceAttemptsPerIP) {
		http.Error(w, "rate limited", http.StatusTooManyRequests)
		return
	}
	var body struct {
		ID   string `json:"id"`
		Time string `json:"time"`
		Sig  []byte `json:"sig"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxDeviceBody)).Decode(&body); err != nil {
		http.Error(w, "bad body", http.StatusBadRequest)
		return
	}
	ts, err := time.Parse(time.RFC3339, body.Time)
	if d := s.opts.Now().Sub(ts); err != nil || d > forgetMaxSkew || d < -forgetMaxSkew {
		http.Error(w, "bad time", http.StatusUnauthorized)
		return
	}
	rec, ok := s.opts.Devices.Get(body.ID)
	if !ok {
		http.Error(w, "unknown device", http.StatusNotFound)
		return
	}
	if len(rec.PublicKey) != ed25519.PublicKeySize || !ed25519.Verify(rec.PublicKey, forgetMessage(body.ID, body.Time), body.Sig) {
		http.Error(w, "bad signature", http.StatusUnauthorized)
		return
	}
	switch err := s.opts.Devices.Forget(body.ID); {
	case errors.Is(err, ErrNoSuchDevice):
		http.Error(w, "unknown device", http.StatusNotFound)
		return
	case err != nil:
		http.Error(w, "cannot save", http.StatusInternalServerError)
		return
	}
	s.closeDevice(body.ID, StatusUnknownDevice, "device forgotten")
	w.WriteHeader(http.StatusNoContent)
}

// closeDevice closes the control socket of id, if it is online. The close
// handshake runs in the background so a stuck peer cannot hold the caller.
func (s *Server) closeDevice(id string, code websocket.StatusCode, reason string) {
	s.mu.Lock()
	dc := s.devConns[id]
	sess := s.devBusy[id]
	var ch *channel
	var sup *websocket.Conn
	if sess != nil {
		ch, sup = sess.ch, sess.sup
	}
	s.mu.Unlock()
	if ch != nil {
		go s.end(ch) // a joined session must not outlive the registration or key
	} else if sup != nil {
		go sup.Close(StatusDeviceOffline, reason)
	}
	if dc != nil {
		go dc.c.Close(code, reason)
	}
}

// deviceBusy reports whether id has a pending or joined session.
func (s *Server) deviceBusy(id string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.devBusy[id] != nil
}

// handleDevice is the device's control socket: challenge, auth, ready, then
// one "incoming" message per supporter.
func (s *Server) handleDevice(w http.ResponseWriter, r *http.Request) {
	c, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	c.SetReadLimit(maxDeviceBody)
	if !s.allowIn(s.devAttempts, clientIP(r), deviceAttemptsPerIP) {
		c.Close(StatusRateLimited, "rate limited")
		return
	}
	ctx := context.Background()
	nonce := make([]byte, 32)
	if _, err := rand.Read(nonce); err != nil {
		c.Close(websocket.StatusInternalError, "")
		return
	}
	if err := wsjson.Write(ctx, c, deviceMsg{Type: "challenge", Nonce: nonce}); err != nil {
		return
	}
	var m deviceMsg
	rctx, cancel := context.WithTimeout(ctx, deviceAuthTimeout)
	err = wsjson.Read(rctx, c, &m)
	cancel()
	if err != nil || m.Type != "auth" {
		c.CloseNow()
		return
	}
	rec, ok := s.opts.Devices.Get(m.Device)
	if !ok {
		c.Close(StatusUnknownDevice, "unknown device")
		return
	}
	if len(rec.PublicKey) != ed25519.PublicKeySize || !ed25519.Verify(rec.PublicKey, deviceAuthMessage(m.Device, nonce), m.Sig) {
		c.Close(StatusBadDeviceKey, "bad key")
		return
	}

	dc := &deviceConn{id: rec.ID, c: c}
	dc.wmu.Lock() // nothing may be sent before "ready"
	s.mu.Lock()
	old := s.devConns[rec.ID]
	s.devConns[rec.ID] = dc
	s.mu.Unlock()
	if old != nil {
		go old.c.Close(websocket.StatusPolicyViolation, "replaced by a newer connection")
	}
	err = wsjson.Write(ctx, c, deviceMsg{Type: "ready"})
	dc.wmu.Unlock()
	s.seen(rec.ID)

	done := make(chan struct{})
	defer func() {
		close(done)
		s.seen(rec.ID) // before going offline, so "offline" implies a saved LastSeen
		s.deviceGone(dc)
	}()
	if err != nil {
		return
	}
	go s.pingDevice(dc, done)
	for { // the device sends nothing after auth; reading notices it leaving and answers pings
		if _, _, err := c.Read(ctx); err != nil {
			return
		}
	}
}

// deviceGone forgets dc as the device's control socket. If dc was the current
// one and a supporter is still waiting for the device to answer, that
// supporter is told the device went offline.
func (s *Server) deviceGone(dc *deviceConn) {
	s.mu.Lock()
	var waiting *websocket.Conn
	if s.devConns[dc.id] == dc {
		delete(s.devConns, dc.id)
		if sess := s.devBusy[dc.id]; sess != nil && sess.ch == nil {
			waiting = sess.sup
		}
	}
	s.mu.Unlock()
	dc.c.CloseNow()
	if waiting != nil {
		waiting.Close(StatusDeviceOffline, "device went offline")
	}
}

// pingDevice drops a control socket whose peer stops answering pings.
func (s *Server) pingDevice(dc *deviceConn, done <-chan struct{}) {
	t := time.NewTicker(s.opts.PingInterval)
	defer t.Stop()
	for {
		select {
		case <-done:
			return
		case <-t.C:
		}
		ctx, cancel := context.WithTimeout(context.Background(), s.opts.PingTimeout)
		err := dc.c.Ping(ctx)
		cancel()
		if err != nil {
			dc.c.CloseNow()
			return
		}
	}
}

// handleSupporterDevice is GET /v1/supporter?device=ID: ask the device to open
// a session socket and join the supporter to it.
func (s *Server) handleSupporterDevice(w http.ResponseWriter, r *http.Request) {
	c, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	c.SetReadLimit(maxMessageSize)
	if !s.allowAttempt(clientIP(r)) {
		c.Close(StatusRateLimited, "rate limited")
		return
	}
	account, ok := s.acc.Verify(bearerToken(r))
	if !ok {
		c.Close(StatusBadToken, "bad token")
		return
	}
	id := r.URL.Query().Get("device")
	if rec, ok := s.opts.Devices.Get(id); !ok || rec.Account != account {
		c.Close(StatusUnknownDevice, "no such device")
		return
	}
	sess, dc, code := s.openSession(id, account, c)
	if sess == nil {
		c.Close(code, "device unavailable")
		return
	}
	defer s.releaseSession(sess)
	if err := dc.send(deviceMsg{Type: "incoming", Token: sess.token}); err != nil {
		dc.c.CloseNow()
		c.Close(StatusDeviceOffline, "device unreachable")
		return
	}

	go s.pairDeviceSession(sess, c)
	// Supporter -> device. Reading from the start notices a supporter that
	// leaves before the device answers.
	ctx := context.Background()
	for {
		typ, msg, err := c.Reader(ctx)
		if err != nil {
			return
		}
		s.mu.Lock()
		ch := sess.ch
		s.mu.Unlock()
		if ch == nil {
			c.Close(websocket.StatusPolicyViolation, "not paired yet")
			return
		}
		if typ != websocket.MessageBinary {
			c.Close(websocket.StatusUnsupportedData, "binary frames only")
			return
		}
		select {
		case <-ch.ready:
		case <-ch.done:
			return
		}
		if err := ch.forward(ctx, msg, ch.helper); err != nil {
			return
		}
	}
}

// openSession reserves the device for a supporter and registers a session
// token. On refusal it returns a nil session and the close code to use.
func (s *Server) openSession(id, account string, sup *websocket.Conn) (*devSession, *deviceConn, websocket.StatusCode) {
	var tok [16]byte
	if _, err := rand.Read(tok[:]); err != nil {
		return nil, nil, websocket.StatusInternalError
	}
	sess := &devSession{
		id: id, account: account, sup: sup,
		token:   base64.RawURLEncoding.EncodeToString(tok[:]),
		arrived: make(chan struct{}),
		gone:    make(chan struct{}),
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.devBusy[id] != nil {
		return nil, nil, StatusDeviceBusy
	}
	dc := s.devConns[id]
	if dc == nil {
		return nil, nil, StatusDeviceOffline
	}
	sess.expires = s.opts.Now().Add(s.opts.SessionTokenTTL)
	s.tokens[sess.token] = sess
	s.devBusy[id] = sess
	return sess, dc, 0
}

// releaseSession ends sess: the token dies, the device is free again and an
// already joined session is torn down. It runs when the supporter's handler
// returns, whatever the reason.
func (s *Server) releaseSession(sess *devSession) {
	s.mu.Lock()
	if s.tokens[sess.token] == sess {
		delete(s.tokens, sess.token)
	}
	if s.devBusy[sess.id] == sess {
		delete(s.devBusy, sess.id)
	}
	ch := sess.ch
	s.mu.Unlock()
	close(sess.gone)
	if ch != nil {
		s.end(ch)
	}
}

// pairDeviceSession waits for the device to open its session socket, then
// tells both sides they are paired (supporter first, as for code channels).
func (s *Server) pairDeviceSession(sess *devSession, c *websocket.Conn) {
	timer := time.NewTimer(s.opts.DeviceAnswerTimeout)
	defer timer.Stop()
	select {
	case <-sess.arrived:
	case <-sess.gone:
		return
	case <-timer.C:
		s.mu.Lock()
		_, pending := s.tokens[sess.token]
		delete(s.tokens, sess.token)
		s.mu.Unlock()
		if pending {
			c.Close(StatusDeviceOffline, "device did not answer")
			return
		}
		// The device took the token just now; its socket is being set up.
		select {
		case <-sess.arrived:
		case <-sess.gone:
			return
		}
	}
	s.mu.Lock()
	ch := sess.ch
	s.mu.Unlock()
	ctx := context.Background()
	if err := wsjson.Write(ctx, c, deviceMsg{Type: "paired", Supporter: sess.account}); err != nil {
		s.end(ch)
		return
	}
	if err := wsjson.Write(ctx, ch.helper, deviceMsg{Type: "paired", Supporter: sess.account}); err != nil {
		s.end(ch)
		return
	}
	close(ch.ready)
	go s.keepAlive(ch, c)
}

// handleDeviceSession is GET /v1/device/session?token=T: the device's end of a
// session, joined to the supporter that asked for it.
func (s *Server) handleDeviceSession(w http.ResponseWriter, r *http.Request) {
	c, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	c.SetReadLimit(maxMessageSize)
	tok := r.URL.Query().Get("token")
	now := s.opts.Now()
	s.mu.Lock()
	sess := s.tokens[tok]
	delete(s.tokens, tok) // single use, also when expired
	if sess == nil || !now.Before(sess.expires) {
		s.mu.Unlock()
		c.Close(StatusUnknownDevice, "unknown or expired token")
		return
	}
	ch := &channel{
		created:   now,
		helper:    c,
		claimed:   true,
		supporter: sess.sup,
		ready:     make(chan struct{}),
		done:      make(chan struct{}),
	}
	sess.ch = ch
	s.mu.Unlock()
	close(sess.arrived)
	defer s.end(ch)

	ctx := context.Background()
	go s.keepAlive(ch, c)
	// Device -> supporter.
	for {
		typ, msg, err := c.Reader(ctx)
		if err != nil {
			return
		}
		if typ != websocket.MessageBinary {
			c.Close(websocket.StatusUnsupportedData, "binary frames only")
			return
		}
		select {
		case <-ch.ready:
		case <-ch.done:
			return
		}
		if err := ch.forward(ctx, msg, sess.sup); err != nil {
			return
		}
	}
}

// seen records that id is connected now. A failure is logged, not fatal.
func (s *Server) seen(id string) {
	if err := s.opts.Devices.Seen(id, s.opts.Now()); err != nil {
		s.opts.Logf("relay: saving last seen of device %s: %v", id, err)
	}
}
