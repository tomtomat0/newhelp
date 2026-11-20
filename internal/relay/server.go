// Package relay pairs a helpee's helper with a supporter by a 4-digit channel
// number and forwards binary frames between them without looking inside.
package relay

import (
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"math/big"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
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
}

// Server is the relay's HTTP handler state.
type Server struct {
	acc  *Accounts
	opts Options

	mu       sync.Mutex
	channels map[string]*channel
	attempts map[string][]time.Time // client IP -> supporter attempts in the last minute
}

// channel is one helper waiting for, or connected to, a supporter.
type channel struct {
	num     string
	created time.Time
	helper  *websocket.Conn

	// Guarded by Server.mu.
	claimed   bool
	supporter *websocket.Conn

	ready   chan struct{} // closed once both sides have been told they are paired
	done    chan struct{} // closed when the session ends
	endOnce sync.Once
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
	return &Server{
		acc:      acc,
		opts:     opts,
		channels: make(map[string]*channel),
		attempts: make(map[string][]time.Time),
	}
}

// Handler serves GET /v1/helper and GET /v1/supporter.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /v1/helper", s.handleHelper)
	mux.HandleFunc("GET /v1/supporter", s.handleSupporter)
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
	// Helper -> supporter. Reading from the start also notices a helper that
	// leaves before anyone claims its channel.
	for {
		typ, b, err := c.Read(ctx)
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
		if err := sup.Write(ctx, websocket.MessageBinary, b); err != nil {
			return
		}
	}
}

func (s *Server) handleSupporter(w http.ResponseWriter, r *http.Request) {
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
	// Supporter -> helper.
	for {
		typ, b, err := c.Read(ctx)
		if err != nil {
			return
		}
		if typ != websocket.MessageBinary {
			c.Close(websocket.StatusUnsupportedData, "binary frames only")
			return
		}
		if err := ch.helper.Write(ctx, websocket.MessageBinary, b); err != nil {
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
	now := s.opts.Now()
	cutoff := now.Add(-time.Minute)
	s.mu.Lock()
	defer s.mu.Unlock()
	for k, ts := range s.attempts { // drop stale entries so the map stays small
		if !ts[len(ts)-1].After(cutoff) {
			delete(s.attempts, k)
		}
	}
	recent := s.attempts[ip]
	for len(recent) > 0 && !recent[0].After(cutoff) {
		recent = recent[1:]
	}
	if len(recent) >= s.opts.SupporterAttemptsPerMinute {
		s.attempts[ip] = recent
		return false
	}
	s.attempts[ip] = append(recent, now)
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
