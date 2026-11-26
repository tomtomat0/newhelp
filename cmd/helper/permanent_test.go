//go:build windows

package main

import (
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
)

type fakeLock struct {
	ok       bool
	err      error
	calls    int
	released int
}

func (l *fakeLock) TryLock() (func(), bool, error) {
	l.calls++
	if l.err != nil || !l.ok {
		return nil, false, l.err
	}
	return func() { l.released++ }, true, nil
}

func loadPaired(name string) func() (device.State, error) {
	return func() (device.State, error) {
		return device.State{Pairing: &device.Pairing{SupporterName: name}}, nil
	}
}

// TestSessionLock: the one-time helper takes the session lock once, without
// waiting; when it is taken, the error names the paired supporter.
func TestSessionLock(t *testing.T) {
	// Free: taken, and released by the session.
	fl := &fakeLock{ok: true}
	release, err := sessionLock(fl, loadPaired("Anna"))()
	if err != nil || release == nil {
		t.Fatalf("free lock: release %v, err %v", release != nil, err)
	}
	release()
	if fl.calls != 1 || fl.released != 1 {
		t.Fatalf("free lock: %d TryLock calls, %d releases", fl.calls, fl.released)
	}

	// Taken: refused once (no waiting), naming whom the PC is paired with.
	fl = &fakeLock{}
	_, err = sessionLock(fl, loadPaired("Anna"))()
	var be *helper.BusyError
	if !errors.As(err, &be) || be.Supporter != "Anna" {
		t.Fatalf("taken lock: err %v, want BusyError{Anna}", err)
	}
	if fl.calls != 1 {
		t.Fatalf("taken lock: %d TryLock calls, want 1", fl.calls)
	}

	// Taken, and no pairing (or none readable): nobody named.
	for _, load := range []func() (device.State, error){
		func() (device.State, error) { return device.State{}, nil },
		func() (device.State, error) { return device.State{}, device.ErrNoState },
	} {
		_, err = sessionLock(&fakeLock{}, load)()
		if !errors.As(err, &be) || be.Supporter != "" {
			t.Fatalf("taken lock, not paired: err %v, want an empty BusyError", err)
		}
	}

	// The lock can't be checked: refused with that error.
	boom := errors.New("unsafe folder")
	if _, err = sessionLock(&fakeLock{err: boom}, loadPaired("Anna"))(); !errors.Is(err, boom) {
		t.Fatalf("broken lock: err %v, want %v", err, boom)
	}
}
