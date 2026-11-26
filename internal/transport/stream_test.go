package transport

import (
	"bytes"
	"context"
	"encoding/binary"
	"io"
	"net"
	"testing"
	"time"
)

func TestStreamRoundTrip(t *testing.T) {
	a, b := net.Pipe()
	ca, cb := FromStream(a, 1<<20), FromStream(b, 1<<20)
	defer ca.Close()
	defer cb.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	msgs := [][]byte{[]byte("hello"), {}, bytes.Repeat([]byte{7}, 70000)}
	go func() {
		for _, m := range msgs {
			if err := ca.WriteMessage(ctx, m); err != nil {
				t.Error(err)
				return
			}
		}
	}()
	for i, want := range msgs {
		got, err := cb.ReadMessage(ctx)
		if err != nil {
			t.Fatalf("read %d: %v", i, err)
		}
		if !bytes.Equal(got, want) {
			t.Fatalf("read %d: got %d bytes, want %d", i, len(got), len(want))
		}
	}

	// The other way, and EOF once the writer closes.
	go func() {
		cb.WriteMessage(ctx, []byte("back"))
		cb.Close()
	}()
	if got, err := ca.ReadMessage(ctx); err != nil || string(got) != "back" {
		t.Fatalf("read back = %q, %v", got, err)
	}
	if _, err := ca.ReadMessage(ctx); err != io.EOF {
		t.Fatalf("after close: err = %v, want io.EOF", err)
	}
}

func TestStreamTooLarge(t *testing.T) {
	a, b := net.Pipe()
	cb := FromStream(b, 16)
	defer a.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	go func() {
		var hdr [4]byte
		binary.BigEndian.PutUint32(hdr[:], 17)
		a.Write(hdr[:])
	}()
	if _, err := cb.ReadMessage(ctx); err == nil {
		t.Fatal("frame over the limit was accepted")
	}
	// The connection is closed: the writer side sees that.
	a.SetWriteDeadline(time.Now().Add(2 * time.Second))
	if _, err := a.Write(make([]byte, 17)); err == nil {
		t.Fatal("connection still open after a frame over the limit")
	}
	// Writing a frame over the limit fails too, without writing.
	ca := FromStream(a, 16)
	if err := ca.WriteMessage(ctx, make([]byte, 17)); err == nil {
		t.Fatal("WriteMessage sent a frame over the limit")
	}
}

func TestStreamContextCancel(t *testing.T) {
	a, b := net.Pipe()
	defer a.Close()
	cb := FromStream(b, 16)
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		time.Sleep(20 * time.Millisecond)
		cancel()
	}()
	if _, err := cb.ReadMessage(ctx); err != context.Canceled {
		t.Fatalf("err = %v, want context.Canceled", err)
	}
}
