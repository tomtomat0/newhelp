// Package secure sets up an end-to-end encrypted channel between helper and
// supporter over an untrusted relay.
//
// The two sides run a PAKE keyed by the short secret from the pairing code, so
// a passive relay learns nothing that lets it test guesses offline, and an
// active relay gets one online guess per session. Each side then proves it
// holds the same session key with an HMAC, and traffic is sealed with
// ChaCha20-Poly1305 under a separate key per direction.
//
// PinnedHandshake is the alternative for permanent access: both sides already
// hold each other's Ed25519 public key from an earlier pairing and
// authenticate an ephemeral X25519 exchange with signatures instead of a PAKE.
// Both handshakes end in the same Channel.
package secure

import (
	"bytes"
	"context"
	"crypto/cipher"
	"crypto/hkdf"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"net"
	"sync"

	"github.com/schollz/pake/v3"
	"golang.org/x/crypto/chacha20poly1305"

	"github.com/tomtomat0/newhelp/internal/transport"
)

// Role says which end of the session this side is.
type Role int

const (
	RoleHelper    Role = iota // PAKE role 0
	RoleSupporter             // PAKE role 1
)

func (r Role) String() string {
	switch r {
	case RoleHelper:
		return "helper"
	case RoleSupporter:
		return "supporter"
	}
	return fmt.Sprintf("Role(%d)", int(r))
}

// MaxPlaintext is the largest message Send accepts.
const MaxPlaintext = 4 << 20

var (
	// ErrWrongCode means the peer used a different secret (or the relay
	// interfered with the handshake).
	ErrWrongCode = errors.New("wrong code")
	// ErrTooLarge is returned by Send for messages over MaxPlaintext.
	ErrTooLarge = errors.New("secure: message too large")
)

const (
	pakeCurve        = "siec"
	maxHandshakeMsg  = 4096
	nonceSize        = chacha20poly1305.NonceSize
	infoHelperToSupp = "rh helper->supporter"
	infoSuppToHelper = "rh supporter->helper"
)

// Channel is an authenticated, encrypted message channel. Send and Recv may
// be called concurrently with each other. After any receive failure
// (authentication, counter, or transport) the channel is dead: the underlying
// connection is closed and every later call returns an error.
type Channel struct {
	c         transport.MsgConn
	closeOnce sync.Once
	closeErr  error

	mu   sync.Mutex
	dead error // first fatal error; non-nil once the channel is unusable

	sendMu  sync.Mutex
	send    cipher.AEAD
	sendCtr uint64

	recvMu  sync.Mutex
	recv    cipher.AEAD
	recvCtr uint64
}

// Handshake runs the PAKE over c with the given secret and returns the
// encrypted channel. A secret mismatch yields ErrWrongCode on both sides.
// On error the caller still owns c.
func Handshake(ctx context.Context, c transport.MsgConn, role Role, secret string) (*Channel, error) {
	if role != RoleHelper && role != RoleSupporter {
		return nil, fmt.Errorf("secure: invalid role %v", role)
	}
	p, err := pake.InitCurve([]byte(secret), int(role), pakeCurve)
	if err != nil {
		return nil, fmt.Errorf("secure: pake init: %w", err)
	}

	// PAKE exchange: helper (role 0) speaks first.
	if role == RoleHelper {
		if err := c.WriteMessage(ctx, p.Bytes()); err != nil {
			return nil, err
		}
	}
	peer, err := readHandshake(ctx, c)
	if err != nil {
		return nil, err
	}
	if err := p.Update(peer); err != nil {
		return nil, fmt.Errorf("secure: pake: %w", err)
	}
	if role == RoleSupporter {
		if err := c.WriteMessage(ctx, p.Bytes()); err != nil {
			return nil, err
		}
	}
	key, err := p.SessionKey()
	if err != nil {
		return nil, fmt.Errorf("secure: pake: %w", err)
	}

	// Key confirmation, only once the PAKE exchange is complete.
	peerRole := RoleSupporter
	if role == RoleSupporter {
		peerRole = RoleHelper
	}
	if err := c.WriteMessage(ctx, confirmMAC(key, role)); err != nil {
		return nil, err
	}
	got, err := readHandshake(ctx, c)
	if err != nil {
		return nil, err
	}
	if !hmac.Equal(got, confirmMAC(key, peerRole)) {
		return nil, ErrWrongCode
	}

	return newChannel(c, role, key, nil)
}

// newChannel derives one ChaCha20-Poly1305 key per direction from secret with
// HKDF-SHA256 (salt may be nil) and returns the channel for the given role.
// Both handshakes use it.
func newChannel(c transport.MsgConn, role Role, secret, salt []byte) (*Channel, error) {
	h2s, err := deriveAEAD(secret, salt, infoHelperToSupp)
	if err != nil {
		return nil, err
	}
	s2h, err := deriveAEAD(secret, salt, infoSuppToHelper)
	if err != nil {
		return nil, err
	}
	ch := &Channel{c: c, send: h2s, recv: s2h}
	if role == RoleSupporter {
		ch.send, ch.recv = s2h, h2s
	}
	return ch, nil
}

func readHandshake(ctx context.Context, c transport.MsgConn) ([]byte, error) {
	b, err := c.ReadMessage(ctx)
	if err != nil {
		return nil, err
	}
	if len(b) > maxHandshakeMsg {
		return nil, errors.New("secure: handshake message too large")
	}
	return b, nil
}

func confirmMAC(key []byte, r Role) []byte {
	m := hmac.New(sha256.New, key)
	m.Write([]byte("rh-confirm-" + r.String()))
	return m.Sum(nil)
}

func deriveAEAD(key, salt []byte, info string) (cipher.AEAD, error) {
	k, err := hkdf.Key(sha256.New, key, salt, info, chacha20poly1305.KeySize)
	if err != nil {
		return nil, err
	}
	return chacha20poly1305.New(k)
}

// nonce encodes ctr as a 96-bit big-endian counter.
func nonce(ctr uint64) []byte {
	n := make([]byte, nonceSize)
	binary.BigEndian.PutUint64(n[nonceSize-8:], ctr)
	return n
}

// Send encrypts and writes one message. Frames are nonce || ciphertext.
func (ch *Channel) Send(ctx context.Context, plaintext []byte) error {
	if len(plaintext) > MaxPlaintext {
		return ErrTooLarge
	}
	ch.sendMu.Lock()
	defer ch.sendMu.Unlock()
	if err := ch.deadErr(); err != nil {
		return err
	}
	if ch.sendCtr == math.MaxUint64 {
		return ch.fail(errors.New("secure: send counter exhausted"))
	}
	n := nonce(ch.sendCtr)
	frame := ch.send.Seal(n, n, plaintext, nil)
	if err := ch.c.WriteMessage(ctx, frame); err != nil {
		// The peer may or may not have the frame; counters can't be trusted.
		return ch.fail(err)
	}
	ch.sendCtr++
	return nil
}

// Recv reads and decrypts one message.
func (ch *Channel) Recv(ctx context.Context) ([]byte, error) {
	ch.recvMu.Lock()
	defer ch.recvMu.Unlock()
	if err := ch.deadErr(); err != nil {
		return nil, err
	}
	frame, err := ch.c.ReadMessage(ctx)
	if err != nil {
		return nil, ch.fail(err)
	}
	if len(frame) < nonceSize+ch.recv.Overhead() || len(frame) > nonceSize+MaxPlaintext+ch.recv.Overhead() {
		return nil, ch.fail(errors.New("secure: bad frame length"))
	}
	if ch.recvCtr == math.MaxUint64 || !bytes.Equal(frame[:nonceSize], nonce(ch.recvCtr)) {
		return nil, ch.fail(errors.New("secure: unexpected frame counter"))
	}
	pt, err := ch.recv.Open(frame[nonceSize:nonceSize], frame[:nonceSize], frame[nonceSize:], nil)
	if err != nil {
		return nil, ch.fail(errors.New("secure: frame authentication failed"))
	}
	ch.recvCtr++
	return pt, nil
}

// Close closes the channel and the underlying connection.
func (ch *Channel) Close() error {
	ch.fail(net.ErrClosed)
	return ch.closeErr
}

func (ch *Channel) deadErr() error {
	ch.mu.Lock()
	defer ch.mu.Unlock()
	return ch.dead
}

// fail marks the channel dead with err (keeping the first error), closes the
// underlying connection, and returns err.
func (ch *Channel) fail(err error) error {
	ch.mu.Lock()
	if ch.dead == nil {
		ch.dead = err
	}
	ch.mu.Unlock()
	ch.closeOnce.Do(func() { ch.closeErr = ch.c.Close() })
	return err
}
