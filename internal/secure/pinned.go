package secure

import (
	"context"
	"crypto/ecdh"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"errors"
	"fmt"

	"github.com/tomtomat0/newhelp/internal/transport"
)

// Pinned-key handshake (permanent access). The device (RoleHelper) and the
// supporter (RoleSupporter) each know the other's Ed25519 public key from the
// pairing, and the supporter knows the device ID. Messages:
//
//	M1 supporter->device  37 B:  "RHP1" | 0x01 | eS[32]                  (X25519 ephemeral)
//	M2 device->supporter 101 B:  "RHP1" | 0x02 | eD[32] | sigD[64]
//	M3 supporter->device  69 B:  "RHP1" | 0x03 | sigS[64]
//
//	TH   = SHA-256("rh-pinned-v1\x00" | deviceID[16] | supporterPub[32] | devicePub[32] | eS | eD)
//	sigD = Ed25519(deviceKey,    "rh-pinned-v1 device\x00"    | TH)   checked by the supporter before it sends M3
//	sigS = Ed25519(supporterKey, "rh-pinned-v1 supporter\x00" | TH)   checked by the device before it returns
//	keys = HKDF-SHA256(secret = X25519(own e, peer e), salt = TH, info per direction, 32 B)
//
// Each side puts its pinned view of both public keys into TH, so a relay that
// substitutes keys, replays an old M2, reflects a signature, or talks to a
// device under another ID makes a signature fail with ErrPeerKey.

// ErrPeerKey means the other side did not prove the pinned key.
var ErrPeerKey = errors.New("the other side's key does not match the pairing")

var errBadHandshake = errors.New("secure: bad handshake message")

const (
	pinnedMagic   = "RHP1"
	pinnedM1      = 1
	pinnedM2      = 2
	pinnedM3      = 3
	pinnedM1Len   = 4 + 1 + 32
	pinnedM2Len   = 4 + 1 + 32 + ed25519.SignatureSize
	pinnedM3Len   = 4 + 1 + ed25519.SignatureSize
	pinnedTHLabel = "rh-pinned-v1\x00"
	pinnedDevSig  = "rh-pinned-v1 device\x00"
	pinnedSupSig  = "rh-pinned-v1 supporter\x00"
)

// PinnedHandshake authenticates with pinned Ed25519 keys and returns the
// encrypted channel. The device is RoleHelper, the supporter RoleSupporter.
// own is this side's private key, peer the pinned public key of the other
// side. On error the caller still owns c.
func PinnedHandshake(ctx context.Context, c transport.MsgConn, role Role, deviceID [16]byte, own ed25519.PrivateKey, peer ed25519.PublicKey) (*Channel, error) {
	if role != RoleHelper && role != RoleSupporter {
		return nil, fmt.Errorf("secure: invalid role %v", role)
	}
	if len(own) != ed25519.PrivateKeySize || len(peer) != ed25519.PublicKeySize {
		return nil, errors.New("secure: invalid Ed25519 key length")
	}
	ownPub, ok := own.Public().(ed25519.PublicKey)
	if !ok {
		return nil, errors.New("secure: invalid Ed25519 key")
	}
	eph, err := ecdh.X25519().GenerateKey(rand.Reader)
	if err != nil {
		return nil, fmt.Errorf("secure: ephemeral key: %w", err)
	}
	if role == RoleSupporter {
		return pinnedSupporter(ctx, c, deviceID, own, ownPub, peer, eph)
	}
	return pinnedDevice(ctx, c, deviceID, own, ownPub, peer, eph)
}

func pinnedSupporter(ctx context.Context, c transport.MsgConn, id [16]byte, own ed25519.PrivateKey, ownPub, devPub ed25519.PublicKey, eph *ecdh.PrivateKey) (*Channel, error) {
	eS := eph.PublicKey().Bytes()
	if err := c.WriteMessage(ctx, pinnedMsg(pinnedM1, eS)); err != nil {
		return nil, err
	}
	m2, err := readPinned(ctx, c, pinnedM2, pinnedM2Len)
	if err != nil {
		return nil, err
	}
	eD, sigD := m2[:32], m2[32:]
	secret, err := pinnedSecret(eph, eD)
	if err != nil {
		return nil, err
	}
	th := pinnedTranscript(id, ownPub, devPub, eS, eD)
	if !ed25519.Verify(devPub, signedPinned(pinnedDevSig, th), sigD) {
		return nil, ErrPeerKey
	}
	sigS := ed25519.Sign(own, signedPinned(pinnedSupSig, th))
	if err := c.WriteMessage(ctx, pinnedMsg(pinnedM3, sigS)); err != nil {
		return nil, err
	}
	return newChannel(c, RoleSupporter, secret, th)
}

func pinnedDevice(ctx context.Context, c transport.MsgConn, id [16]byte, own ed25519.PrivateKey, ownPub, supPub ed25519.PublicKey, eph *ecdh.PrivateKey) (*Channel, error) {
	eS, err := readPinned(ctx, c, pinnedM1, pinnedM1Len)
	if err != nil {
		return nil, err
	}
	eD := eph.PublicKey().Bytes()
	secret, err := pinnedSecret(eph, eS)
	if err != nil {
		return nil, err
	}
	th := pinnedTranscript(id, supPub, ownPub, eS, eD)
	sigD := ed25519.Sign(own, signedPinned(pinnedDevSig, th))
	if err := c.WriteMessage(ctx, pinnedMsg(pinnedM2, append(append([]byte{}, eD...), sigD...))); err != nil {
		return nil, err
	}
	sigS, err := readPinned(ctx, c, pinnedM3, pinnedM3Len)
	if err != nil {
		return nil, err
	}
	if !ed25519.Verify(supPub, signedPinned(pinnedSupSig, th), sigS) {
		return nil, ErrPeerKey
	}
	return newChannel(c, RoleHelper, secret, th)
}

// pinnedSecret is X25519(eph, peerEph). A low-order peer value (all-zero
// result) is reported as ErrPeerKey.
func pinnedSecret(eph *ecdh.PrivateKey, peerEph []byte) ([]byte, error) {
	pk, err := ecdh.X25519().NewPublicKey(peerEph)
	if err != nil {
		return nil, errBadHandshake
	}
	secret, err := eph.ECDH(pk)
	if err != nil {
		return nil, ErrPeerKey
	}
	return secret, nil
}

func pinnedTranscript(id [16]byte, supPub, devPub ed25519.PublicKey, eS, eD []byte) []byte {
	h := sha256.New()
	h.Write([]byte(pinnedTHLabel))
	h.Write(id[:])
	h.Write(supPub)
	h.Write(devPub)
	h.Write(eS)
	h.Write(eD)
	return h.Sum(nil)
}

func signedPinned(label string, th []byte) []byte {
	return append([]byte(label), th...)
}

func pinnedMsg(typ byte, body []byte) []byte {
	b := make([]byte, 0, 5+len(body))
	b = append(b, pinnedMagic...)
	b = append(b, typ)
	return append(b, body...)
}

// readPinned reads one handshake message and returns its body after checking
// magic, type and exact length.
func readPinned(ctx context.Context, c transport.MsgConn, typ byte, length int) ([]byte, error) {
	b, err := readHandshake(ctx, c)
	if err != nil {
		return nil, err
	}
	if len(b) != length || string(b[:4]) != pinnedMagic || b[4] != typ {
		return nil, errBadHandshake
	}
	return b[5:], nil
}
