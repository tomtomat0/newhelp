package secure

import (
	"context"
	"crypto/ecdh"
	"crypto/ed25519"
	"crypto/rand"
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/transport"
)

type pinnedKeys struct {
	devPub, supPub ed25519.PublicKey
	devKey, supKey ed25519.PrivateKey
}

func newPinnedKeys(t *testing.T) pinnedKeys {
	t.Helper()
	var k pinnedKeys
	var err error
	if k.devPub, k.devKey, err = ed25519.GenerateKey(rand.Reader); err != nil {
		t.Fatal(err)
	}
	if k.supPub, k.supKey, err = ed25519.GenerateKey(rand.Reader); err != nil {
		t.Fatal(err)
	}
	return k
}

func newEd(t *testing.T) (ed25519.PublicKey, ed25519.PrivateKey) {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return pub, priv
}

var testDeviceID = [16]byte{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16}

// runPinned runs a device and a supporter handshake over a and b. A side that
// fails closes its connection so the other side cannot hang.
func runPinned(ctx context.Context, a, b transport.MsgConn, devID, supID [16]byte,
	devOwn ed25519.PrivateKey, devPeer ed25519.PublicKey,
	supOwn ed25519.PrivateKey, supPeer ed25519.PublicKey) (dev, sup handshakeResult) {
	dc := make(chan handshakeResult, 1)
	go func() {
		ch, err := PinnedHandshake(ctx, a, RoleHelper, devID, devOwn, devPeer)
		if err != nil {
			a.Close()
		}
		dc <- handshakeResult{ch, err}
	}()
	ch, err := PinnedHandshake(ctx, b, RoleSupporter, supID, supOwn, supPeer)
	if err != nil {
		b.Close()
	}
	return <-dc, handshakeResult{ch, err}
}

func TestPinnedHandshake(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	a, b := transport.Pipe()
	dev, sup := runPinned(ctx, a, b, testDeviceID, testDeviceID, k.devKey, k.supPub, k.supKey, k.devPub)
	if dev.err != nil || sup.err != nil {
		t.Fatalf("handshake: device %v, supporter %v", dev.err, sup.err)
	}
	defer dev.ch.Close()
	defer sup.ch.Close()
	for i, dir := range []struct{ from, to *Channel }{{dev.ch, sup.ch}, {sup.ch, dev.ch}, {dev.ch, sup.ch}} {
		if err := dir.from.Send(ctx, []byte("Gerät")); err != nil {
			t.Fatalf("send %d: %v", i, err)
		}
		got, err := dir.to.Recv(ctx)
		if err != nil || string(got) != "Gerät" {
			t.Fatalf("recv %d = %q, %v", i, got, err)
		}
	}
}

func TestPinnedWrongDeviceKey(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	otherPub, _ := newEd(t)
	a, b := transport.Pipe()
	// The supporter pins another device key. The device never sees M3.
	dev, sup := runPinned(ctx, a, b, testDeviceID, testDeviceID, k.devKey, k.supPub, k.supKey, otherPub)
	if !errors.Is(sup.err, ErrPeerKey) {
		t.Fatalf("supporter err = %v, want ErrPeerKey", sup.err)
	}
	if dev.err == nil || errors.Is(dev.err, ErrPeerKey) {
		t.Fatalf("device err = %v, want a closed connection (M3 never sent)", dev.err)
	}
}

func TestPinnedWrongSupporterKey(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	_, otherKey := newEd(t)
	a, b := transport.Pipe()
	defer b.Close()
	dc := make(chan handshakeResult, 1)
	go func() {
		ch, err := PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub)
		dc <- handshakeResult{ch, err}
	}()
	// A supporter without the pinned key can only sign M3 with its own key.
	// (A real PinnedHandshake supporter with the wrong key would already stop
	// at sigD, because its transcript differs from the device's.)
	_, eS := ephemeral(t)
	if err := b.WriteMessage(ctx, pinnedMsg(pinnedM1, eS)); err != nil {
		t.Fatal(err)
	}
	m2, err := readPinned(ctx, b, pinnedM2, pinnedM2Len)
	if err != nil {
		t.Fatal(err)
	}
	th := pinnedTranscript(testDeviceID, k.supPub, k.devPub, eS, m2[:32])
	sig := ed25519.Sign(otherKey, signedPinned(pinnedSupSig, th))
	if err := b.WriteMessage(ctx, pinnedMsg(pinnedM3, sig)); err != nil {
		t.Fatal(err)
	}
	if dev := <-dc; !errors.Is(dev.err, ErrPeerKey) {
		t.Fatalf("device err = %v, want ErrPeerKey", dev.err)
	}
}

// A device that pins another supporter key and a supporter with the right
// one disagree on the transcript: the supporter rejects sigD.
func TestPinnedDevicePinsOtherSupporter(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	otherPub, _ := newEd(t)
	a, b := transport.Pipe()
	dev, sup := runPinned(ctx, a, b, testDeviceID, testDeviceID, k.devKey, otherPub, k.supKey, k.devPub)
	// The device never gets M3: its error is the closed connection.
	if !errors.Is(sup.err, ErrPeerKey) || dev.err == nil || errors.Is(dev.err, ErrPeerKey) {
		t.Fatalf("device %v, supporter %v", dev.err, sup.err)
	}
}

// ephemeral is a fresh X25519 key and its public bytes, for hand-driven
// messages.
func ephemeral(t *testing.T) (*ecdh.PrivateKey, []byte) {
	t.Helper()
	e, err := ecdh.X25519().GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return e, e.PublicKey().Bytes()
}

func TestPinnedRelaySwapsKeys(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	mPubA, mKeyA := newEd(t) // middle's identity towards the device
	mPubB, mKeyB := newEd(t) // middle's identity towards the supporter

	devA, midA := transport.Pipe() // device <-> middle
	midB, supB := transport.Pipe() // middle <-> supporter
	for _, c := range []transport.MsgConn{devA, midA, midB, supB} {
		defer c.Close()
	}
	// The middle's ephemerals, made here: t.Fatal only on the test goroutine.
	_, eS := ephemeral(t)
	_, eD := ephemeral(t)

	// The middle acts as the supporter towards the device ...
	midDevDone := make(chan struct{})
	go func() {
		defer close(midDevDone)
		if err := midA.WriteMessage(ctx, pinnedMsg(pinnedM1, eS)); err != nil {
			return
		}
		m2, err := readPinned(ctx, midA, pinnedM2, pinnedM2Len)
		if err != nil {
			return
		}
		th := pinnedTranscript(testDeviceID, mPubA, k.devPub, eS, m2[:32])
		sig := ed25519.Sign(mKeyA, signedPinned(pinnedSupSig, th))
		midA.WriteMessage(ctx, pinnedMsg(pinnedM3, sig))
	}()
	// ... and as the device towards the supporter.
	midSupDone := make(chan struct{})
	go func() {
		defer close(midSupDone)
		supES, err := readPinned(ctx, midB, pinnedM1, pinnedM1Len)
		if err != nil {
			return
		}
		th := pinnedTranscript(testDeviceID, k.supPub, mPubB, supES, eD)
		sig := ed25519.Sign(mKeyB, signedPinned(pinnedDevSig, th))
		midB.WriteMessage(ctx, pinnedMsg(pinnedM2, append(append([]byte{}, eD...), sig...)))
	}()

	dc := make(chan handshakeResult, 1)
	go func() {
		ch, err := PinnedHandshake(ctx, devA, RoleHelper, testDeviceID, k.devKey, k.supPub)
		dc <- handshakeResult{ch, err}
	}()
	_, supErr := PinnedHandshake(ctx, supB, RoleSupporter, testDeviceID, k.supKey, k.devPub)
	dev := <-dc
	<-midDevDone
	<-midSupDone
	if !errors.Is(dev.err, ErrPeerKey) {
		t.Errorf("device err = %v, want ErrPeerKey", dev.err)
	}
	if !errors.Is(supErr, ErrPeerKey) {
		t.Errorf("supporter err = %v, want ErrPeerKey", supErr)
	}
}

func TestPinnedReplay(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)

	// Run 1: a real device against a hand-driven supporter that records M2.
	a, b := transport.Pipe()
	dc := make(chan handshakeResult, 1)
	go func() {
		ch, err := PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub)
		dc <- handshakeResult{ch, err}
	}()
	_, eS := ephemeral(t)
	if err := b.WriteMessage(ctx, pinnedMsg(pinnedM1, eS)); err != nil {
		t.Fatal(err)
	}
	recorded, err := b.ReadMessage(ctx)
	if err != nil {
		t.Fatal(err)
	}
	b.Close() // the device stops at M3
	<-dc
	a.Close()

	// Run 2: the replayed M2 answers a fresh supporter.
	c, d := transport.Pipe()
	go func() {
		if _, err := c.ReadMessage(ctx); err == nil {
			c.WriteMessage(ctx, recorded)
		}
	}()
	_, err = PinnedHandshake(ctx, d, RoleSupporter, testDeviceID, k.supKey, k.devPub)
	if !errors.Is(err, ErrPeerKey) {
		t.Fatalf("supporter err = %v, want ErrPeerKey", err)
	}
	c.Close()
	d.Close()
}

func TestPinnedReflection(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	a, b := transport.Pipe()
	dc := make(chan handshakeResult, 1)
	go func() {
		ch, err := PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub)
		dc <- handshakeResult{ch, err}
	}()
	_, eS := ephemeral(t)
	if err := b.WriteMessage(ctx, pinnedMsg(pinnedM1, eS)); err != nil {
		t.Fatal(err)
	}
	m2, err := readPinned(ctx, b, pinnedM2, pinnedM2Len)
	if err != nil {
		t.Fatal(err)
	}
	// Send the device's own signature back as M3.
	if err := b.WriteMessage(ctx, pinnedMsg(pinnedM3, m2[32:])); err != nil {
		t.Fatal(err)
	}
	dev := <-dc
	if !errors.Is(dev.err, ErrPeerKey) {
		t.Fatalf("device err = %v, want ErrPeerKey", dev.err)
	}
}

func TestPinnedDeviceIDBound(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	other := testDeviceID
	other[0] ^= 0xff
	a, b := transport.Pipe()
	dev, sup := runPinned(ctx, a, b, testDeviceID, other, k.devKey, k.supPub, k.supKey, k.devPub)
	if !errors.Is(sup.err, ErrPeerKey) {
		t.Fatalf("supporter err = %v, want ErrPeerKey", sup.err)
	}
	if dev.err == nil || errors.Is(dev.err, ErrPeerKey) {
		t.Fatalf("device err = %v, want a closed connection (M3 never sent)", dev.err)
	}
}

func TestPinnedMalformed(t *testing.T) {
	zero := make([]byte, 32)
	sig := make([]byte, 64)
	_, eph := ephemeral(t)

	good := map[string][]byte{
		"M1": pinnedMsg(pinnedM1, eph),
		"M2": pinnedMsg(pinnedM2, append(append([]byte{}, eph...), sig...)),
		"M3": pinnedMsg(pinnedM3, sig),
	}
	mutations := map[string]func([]byte) []byte{
		"wrong magic": func(b []byte) []byte { b = append([]byte{}, b...); b[0] ^= 1; return b },
		"wrong type":  func(b []byte) []byte { b = append([]byte{}, b...); b[4] = 9; return b },
		"too short":   func(b []byte) []byte { return append([]byte{}, b[:len(b)-1]...) },
		"too long":    func(b []byte) []byte { return append(append([]byte{}, b...), 0) },
		"empty":       func(b []byte) []byte { return nil },
	}

	run := func(t *testing.T, which string, msg []byte, want error) {
		t.Helper()
		ctx := testCtx(t)
		k := newPinnedKeys(t)
		a, b := transport.Pipe()
		defer a.Close()
		defer b.Close()
		var err error
		switch which {
		case "M1": // device receives a bad M1
			go b.WriteMessage(ctx, msg)
			_, err = PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub)
		case "M2": // supporter receives a bad M2
			go func() {
				if _, e := b.ReadMessage(ctx); e == nil {
					b.WriteMessage(ctx, msg)
				}
			}()
			_, err = PinnedHandshake(ctx, a, RoleSupporter, testDeviceID, k.supKey, k.devPub)
		case "M3": // device receives a bad M3 after a valid M1
			go func() {
				b.WriteMessage(ctx, good["M1"])
				if _, e := b.ReadMessage(ctx); e == nil {
					b.WriteMessage(ctx, msg)
				}
			}()
			_, err = PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub)
		}
		if err == nil {
			t.Fatalf("%s: handshake accepted a malformed message", which)
		}
		if want != nil && !errors.Is(err, want) {
			t.Fatalf("%s: err = %v, want %v", which, err, want)
		}
	}

	for which, msg := range good {
		for name, mut := range mutations {
			t.Run(which+" "+name, func(t *testing.T) {
				run(t, which, mut(msg), errBadHandshake)
			})
		}
	}
	t.Run("M1 all-zero eS", func(t *testing.T) {
		run(t, "M1", pinnedMsg(pinnedM1, zero), ErrPeerKey)
	})
	t.Run("M2 all-zero eD", func(t *testing.T) {
		run(t, "M2", pinnedMsg(pinnedM2, append(append([]byte{}, zero...), sig...)), ErrPeerKey)
	})
}

func TestPinnedInvalidArguments(t *testing.T) {
	ctx := testCtx(t)
	k := newPinnedKeys(t)
	a, b := transport.Pipe()
	defer a.Close()
	defer b.Close()
	if _, err := PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey[:10], k.supPub); err == nil {
		t.Error("short private key accepted")
	}
	if _, err := PinnedHandshake(ctx, a, RoleHelper, testDeviceID, k.devKey, k.supPub[:10]); err == nil {
		t.Error("short public key accepted")
	}
	if _, err := PinnedHandshake(ctx, a, Role(7), testDeviceID, k.devKey, k.supPub); err == nil {
		t.Error("invalid role accepted")
	}
}
