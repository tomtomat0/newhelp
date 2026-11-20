package transport

import (
	"context"
	"io"
	"testing"
	"time"
)

func TestPipeRoundTrip(t *testing.T) {
	a, b := Pipe()
	defer a.Close()
	defer b.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()

	if err := a.WriteMessage(ctx, []byte("hi")); err != nil {
		t.Fatal(err)
	}
	got, err := b.ReadMessage(ctx)
	if err != nil || string(got) != "hi" {
		t.Fatalf("b read = %q, %v", got, err)
	}
	if err := b.WriteMessage(ctx, []byte("yo")); err != nil {
		t.Fatal(err)
	}
	got, err = a.ReadMessage(ctx)
	if err != nil || string(got) != "yo" {
		t.Fatalf("a read = %q, %v", got, err)
	}
}

func TestPipeCloseGivesEOF(t *testing.T) {
	a, b := Pipe()
	defer b.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()

	if err := a.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := b.ReadMessage(ctx); err != io.EOF {
		t.Fatalf("err = %v, want io.EOF", err)
	}
}
