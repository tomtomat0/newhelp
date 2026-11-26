// Package relay pairs a helpee's helper with a supporter by a 4-digit channel
// number and forwards binary frames between them without looking inside.
package relay

import (
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"math/big"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
	"github.com/coder/websocket/wsjson"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// Close codes the relay uses to refuse a supporter (and to end an expired
// helper channel).
const (
	StatusBadToken    websocket.StatusCode = 4401
	StatusNoChannel   websocket.StatusCode = 4404
	StatusRateLimited websocket.StatusCode = 4429
)

// Errors returned by DialSupporter (and by DialHelper's waitPaired for an
// expired channel).
var (
	ErrBadToken      = errors.New("relay: invalid supporter token")
	ErrNoSuchChannel = errors.New("relay: unknown, expired or already used channel")
	ErrRateLimited   = errors.New("relay: too many attempts, try again in a minute")
)

const (
	maxMessageSize = 8 << 20 // matches transport.FromWebSocket
	numChannels    = 10000   // 4 digits
)

// Options configures a Server. Zero values select the defaults.
type Options struct {
	CodeTTL                    time.Duration    // how long an unclaimed channel lives; default 10m
	SupporterAttemptsPerMinute int              // per client IP; default 20
	Now                        func() time.Time // default time.Now
	// The relay pings each connected helper and supporter every PingInterval
	// (default 15s) and ends the channel if a ping is not answered within
	// PingTimeout (default 10s), so a peer whose network silently went away
	// does not keep the session open.
	PingInterval, PingTimeout time.Duration

	// Devices is the registry of permanent-access devices. Nil: the device
	// endpoints answer 404.
	Devices *Devices
	// DeviceAnswerTimeout is how long a supporter waits for the device to open
	// its session socket; SessionTokenTTL is how long that session token is
	// valid. Both default to 30s.
	DeviceAnswerTimeout, SessionTokenTTL time.Duration
	// Logf reports non-fatal problems (default log.Printf).
	Logf func(format string, args ...any)
	// UpdatesDir is the folder with manifest.json and helper.exe that
	// GET /v1/update/manifest and /v1/update/helper.exe serve. "": both answer 404.
	UpdatesDir string
}

// Server is the relay's HTTP handler state.
type Server struct {
	acc  *Accounts
	opts Options

	mu       sync.Mutex
	channels map[string]*channel
	attempts map[string][]time.Time // client IP -> supporter attempts in the last minute

	// Device state, all guarded by mu.
	devAttempts map[string][]time.Time // client IP -> device-side attempts in the last minute
	devConns    map[string]*deviceConn // online devices by ID
	tokens      map[string]*devSession // session tokens not yet used
	devBusy     map[string]*devSession // device ID -> its pending or joined session
}

// channel is one helper waiting for, or connected to, a supporter.
type channel struct {
	num     string
	created time.Time
	helper  *websocket.Conn

	// Guarded by Server.mu.
	claimed   bool
	supporter *websocket.Conn

	ready    chan struct{} // closed once both sides have been told they are paired
	done     chan struct{} // closed when the session ends
	endOnce  sync.Once
	progress atomic.Int64 // when data last moved through, in Unix nanoseconds
}

// NewServer returns a relay that authenticates supporters against acc.
func NewServer(acc *Accounts, opts Options) *Server {
	if opts.CodeTTL <= 0 {
		opts.CodeTTL = 10 * time.Minute
	}
	if opts.SupporterAttemptsPerMinute <= 0 {
		opts.SupporterAttemptsPerMinute = 20
	}
	if opts.Now == nil {
		opts.Now = time.Now
	}
	if opts.PingInterval <= 0 {
		opts.PingInterval = 15 * time.Second
	}
	if opts.PingTimeout <= 0 {
		opts.PingTimeout = 10 * time.Second
	}
	if opts.Logf == nil {
		opts.Logf = log.Printf
	}
	if opts.DeviceAnswerTimeout <= 0 {
		opts.DeviceAnswerTimeout = 30 * time.Second
	}
	if opts.SessionTokenTTL <= 0 {
		opts.SessionTokenTTL = 30 * time.Second
	}
	return &Server{
		acc:         acc,
		opts:        opts,
		channels:    make(map[string]*channel),
		attempts:    make(map[string][]time.Time),
		devAttempts: make(map[string][]time.Time),
		devConns:    make(map[string]*deviceConn),
		tokens:      make(map[string]*devSession),
		devBusy:     make(map[string]*devSession),
	}
}

// Handler serves GET /v1/helper and GET /v1/supporter, and, if a device
// registry or an update folder is configured, the device and update endpoints.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /v1/helper", s.handleHelper)
	mux.HandleFunc("GET /v1/supporter", s.handleSupporter)
	if s.opts.Devices != nil {
		s.deviceRoutes(mux)
	}
	if s.opts.UpdatesDir != "" {
		s.updateRoutes(mux)
	}
	return mux
}

type controlMsg struct {
	Type      string `json:"type"`
	Channel   string `json:"channel,omitempty"`
	Supporter string `json:"supporter,omitempty"`
}

func (s *Server) handleHelper(w http.ResponseWriter, r *http.Request) {
	c, err := websocket.Accept(w, r, nil)
	if err != nil {
		return // Accept has already written the HTTP error
	}
	c.SetReadLimit(maxMessageSize)
	ch, err := s.allocate(c)
	if err != nil {
		c.Close(websocket.StatusTryAgainLater, "no free channel")
		return
	}
	defer s.end(ch)
	// Wall-clock timer that closes an unclaimed helper; claim also checks
	// opts.Now, so a channel is never claimable past CodeTTL either way.
	expiry := time.AfterFunc(s.opts.CodeTTL, func() { s.expire(ch) })
	defer expiry.Stop()

	ctx := context.Background() // connections are ended by Close, never by cancellation
	if err := wsjson.Write(ctx, c, controlMsg{Type: "channel", Channel: ch.num}); err != nil {
		return
	}
	go s.keepAlive(ch, c)
	// Helper -> supporter. Reading from the start also notices a helper that
	// leaves before anyone claims its channel.
	for {
		typ, msg, err := c.Reader(ctx)
		if err != nil {
			return
		}
		s.mu.Lock()
		claimed, sup := ch.claimed, ch.supporter
		s.mu.Unlock()
		if !claimed {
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
		if err := ch.forward(ctx, msg, sup); err != nil {
			return
		}
	}
}

func (s *Server) handleSupporter(w http.ResponseWriter, r *http.Request) {
	if r.URL.Query().Has("device") {
		if s.opts.Devices == nil {
			http.NotFound(w, r)
			return
		}
		s.handleSupporterDevice(w, r)
		return
	}
	c, err := websocket.Accept(w, r, nil)
	if err != nil {
		return
	}
	c.SetReadLimit(maxMessageSize)
	if !s.allowAttempt(clientIP(r)) {
		c.Close(StatusRateLimited, "rate limited")
		return
	}
	name, ok := s.acc.Verify(bearerToken(r))
	if !ok {
		c.Close(StatusBadToken, "bad token")
		return
	}
	ch, expired := s.claim(r.URL.Query().Get("channel"), c)
	if ch == nil {
		c.Close(StatusNoChannel, "no such channel")
		if expired != nil {
			s.expire(expired)
		}
		return
	}
	defer s.end(ch)

	ctx := context.Background()
	// Tell the supporter first: once the helper hears "paired" it may send
	// frames, and those must reach the supporter after its own "paired".
	if err := wsjson.Write(ctx, c, controlMsg{Type: "paired"}); err != nil {
		return
	}
	if err := wsjson.Write(ctx, ch.helper, controlMsg{Type: "paired", Supporter: name}); err != nil {
		return
	}
	close(ch.ready)
	go s.keepAlive(ch, c)
	// Supporter -> helper.
	for {
		typ, msg, err := c.Reader(ctx)
		if err != nil {
			return
		}
		if typ != websocket.MessageBinary {
			c.Close(websocket.StatusUnsupportedData, "binary frames only")
			return
		}
		if err := ch.forward(ctx, msg, ch.helper); err != nil {
			return
		}
	}
}

// forwardChunk is the most forward reads or writes at a time.
const forwardChunk = 32 << 10

// forward reads one binary message from msg and writes it to dst in frames of
// at most forwardChunk bytes, so pings to dst can pass in between. Each chunk
// read or written counts as progress, so a large message on a slow link is
// not taken for a dead connection.
func (ch *channel) forward(ctx context.Context, msg io.Reader, dst *websocket.Conn) error {
	var b []byte
	buf := make([]byte, forwardChunk)
	for {
		n, err := msg.Read(buf)
		if n > 0 {
			ch.progressed()
			b = append(b, buf[:n]...)
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
	}
	w, err := dst.Writer(ctx, websocket.MessageBinary)
	if err != nil {
		return err
	}
	for len(b) > 0 {
		n := min(len(b), forwardChunk)
		if _, err := w.Write(b[:n]); err != nil {
			return err
		}
		ch.progressed()
		b = b[n:]
	}
	return w.Close()
}

// progressed records that data moved through ch just now.
func (ch *channel) progressed() { ch.progress.Store(time.Now().UnixNano()) }

// keepAlive pings c every PingInterval until ch ends. If a ping is not
// answered within PingTimeout and no data moved through ch meanwhile, c is
// dropped and ch ended. A peer answers pings only while it reads (helper and
// supporter always have a read pending), and its pong may wait behind a large
// message on a slow link, so data still arriving counts as alive too.
func (s *Server) keepAlive(ch *channel, c *websocket.Conn) {
	t := time.NewTicker(s.opts.PingInterval)
	defer t.Stop()
	for {
		select {
		case <-ch.done:
			return
		case <-t.C:
		}
		start := time.Now().UnixNano()
		ctx, cancel := context.WithTimeout(context.Background(), s.opts.PingTimeout)
		err := c.Ping(ctx)
		cancel()
		if err != nil && ch.progress.Load() < start {
			c.CloseNow() // no close handshake with a peer that does not answer
			s.end(ch)
			return
		}
	}
}

// allocate registers helper under a random unused channel number.
func (s *Server) allocate(helper *websocket.Conn) (*channel, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.channels) >= numChannels {
		return nil, errors.New("all channels in use")
	}
	for {
		n, err := rand.Int(rand.Reader, big.NewInt(numChannels))
		if err != nil {
			return nil, err
		}
		num := fmt.Sprintf("%04d", n.Int64())
		if _, used := s.channels[num]; used {
			continue
		}
		ch := &channel{
			num:     num,
			created: s.opts.Now(),
			helper:  helper,
			ready:   make(chan struct{}),
			done:    make(chan struct{}),
		}
		s.channels[num] = ch
		return ch, nil
	}
}

// claim marks channel num as taken by supporter. It returns nil if the
// channel is unknown, already claimed or expired; in the last case it also
// returns the expired channel so the caller can end it.
func (s *Server) claim(num string, supporter *websocket.Conn) (ch, expired *channel) {
	s.mu.Lock()
	defer s.mu.Unlock()
	ch = s.channels[num]
	if ch == nil || ch.claimed {
		return nil, nil
	}
	if s.opts.Now().Sub(ch.created) >= s.opts.CodeTTL {
		delete(s.channels, num)
		return nil, ch
	}
	ch.claimed = true
	ch.supporter = supporter
	return ch, nil
}

// expire ends ch with StatusNoChannel unless a supporter has claimed it.
func (s *Server) expire(ch *channel) {
	s.mu.Lock()
	if ch.claimed {
		s.mu.Unlock()
		return
	}
	if s.channels[ch.num] == ch {
		delete(s.channels, ch.num)
	}
	s.mu.Unlock()
	ch.helper.Close(StatusNoChannel, "channel expired")
}

// end frees ch and closes both connections with a normal closure. Closing a
// connection that is already closed is a no-op.
func (s *Server) end(ch *channel) {
	ch.endOnce.Do(func() {
		close(ch.done)
		s.mu.Lock()
		if s.channels[ch.num] == ch {
			delete(s.channels, ch.num)
		}
		sup := ch.supporter
		s.mu.Unlock()
		ch.helper.Close(websocket.StatusNormalClosure, "")
		if sup != nil {
			sup.Close(websocket.StatusNormalClosure, "")
		}
	})
}

func (s *Server) channelCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.channels)
}

// allowAttempt records a supporter attempt from ip and reports whether it is
// within the per-minute limit.
func (s *Server) allowAttempt(ip string) bool {
	return s.allowIn(s.attempts, ip, s.opts.SupporterAttemptsPerMinute)
}

// allowIn is allowAttempt over the attempt map m with its own limit.
func (s *Server) allowIn(m map[string][]time.Time, ip string, limit int) bool {
	now := s.opts.Now()
	cutoff := now.Add(-time.Minute)
	s.mu.Lock()
	defer s.mu.Unlock()
	for k, ts := range m { // drop stale entries so the map stays small
		if !ts[len(ts)-1].After(cutoff) {
			delete(m, k)
		}
	}
	recent := m[ip]
	for len(recent) > 0 && !recent[0].After(cutoff) {
		recent = recent[1:]
	}
	if len(recent) >= limit {
		m[ip] = recent
		return false
	}
	m[ip] = append(recent, now)
	return true
}

// clientIP is the TCP peer address. X-Forwarded-For is deliberately ignored.
func clientIP(r *http.Request) string {
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

func bearerToken(r *http.Request) string {
	scheme, token, ok := strings.Cut(r.Header.Get("Authorization"), " ")
	if !ok || !strings.EqualFold(scheme, "Bearer") {
		return ""
	}
	return strings.TrimSpace(token)
}

// DialHelper connects to the relay as a helper. It returns the connection,
// the channel number to show the helpee, and waitPaired, which blocks until a
// supporter claims the channel and returns the supporter's account name.
// waitPaired must return before conn is used; it returns ErrNoSuchChannel if
// the channel expires unclaimed.
func DialHelper(ctx context.Context, baseURL string) (conn transport.MsgConn, channel string, waitPaired func(context.Context) (string, error), err error) {
	c, _, err := websocket.Dial(ctx, endpoint(baseURL, "/v1/helper", nil), nil)
	if err != nil {
		return nil, "", nil, err
	}
	msg, err := readControl(ctx, c)
	if err != nil {
		c.CloseNow()
		return nil, "", nil, err
	}
	if msg.Type != "channel" || msg.Channel == "" {
		c.Close(websocket.StatusProtocolError, "expected channel")
		return nil, "", nil, fmt.Errorf("relay: unexpected %q message, want channel", msg.Type)
	}
	waitPaired = func(ctx context.Context) (string, error) {
		msg, err := readControl(ctx, c)
		if err != nil {
			return "", err
		}
		if msg.Type != "paired" {
			c.Close(websocket.StatusProtocolError, "expected paired")
			return "", fmt.Errorf("relay: unexpected %q message, want paired", msg.Type)
		}
		return msg.Supporter, nil
	}
	return transport.FromWebSocket(c), msg.Channel, waitPaired, nil
}

// DialSupporter claims channel on the relay with the supporter's account
// token. It fails with ErrBadToken, ErrNoSuchChannel or ErrRateLimited when
// the relay refuses.
func DialSupporter(ctx context.Context, baseURL, token, channel string) (transport.MsgConn, error) {
	c, _, err := websocket.Dial(ctx, endpoint(baseURL, "/v1/supporter", url.Values{"channel": {channel}}), &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + token}},
	})
	if err != nil {
		return nil, err
	}
	msg, err := readControl(ctx, c)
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

func endpoint(baseURL, path string, q url.Values) string {
	u := strings.TrimSuffix(baseURL, "/") + path
	if len(q) > 0 {
		u += "?" + q.Encode()
	}
	return u
}

// readControl reads one text JSON control message, mapping the relay's
// refusal close codes to errors.
func readControl(ctx context.Context, c *websocket.Conn) (controlMsg, error) {
	typ, b, err := c.Read(ctx)
	if err != nil {
		switch websocket.CloseStatus(err) {
		case StatusBadToken:
			return controlMsg{}, ErrBadToken
		case StatusNoChannel:
			return controlMsg{}, ErrNoSuchChannel
		case StatusRateLimited:
			return controlMsg{}, ErrRateLimited
		}
		return controlMsg{}, err
	}
	if typ != websocket.MessageText {
		c.Close(websocket.StatusProtocolError, "expected control message")
		return controlMsg{}, errors.New("relay: expected a text control message")
	}
	var msg controlMsg
	if err := json.Unmarshal(b, &msg); err != nil {
		c.Close(websocket.StatusProtocolError, "bad control message")
		return controlMsg{}, fmt.Errorf("relay: bad control message: %w", err)
	}
	return msg, nil
}
