//go:build windows

package main

import (
	"errors"
	"testing"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/service"
)

func TestServiceLang(t *testing.T) {
	load := func(st device.State, err error) func() (device.State, error) {
		return func() (device.State, error) { return st, err }
	}
	if got := serviceLang(load(device.State{Lang: "de"}, nil)); got != "de" {
		t.Errorf("lang %q, want the state's de", got)
	}
	if got := serviceLang(load(device.State{Lang: "en"}, nil)); got != "en" {
		t.Errorf("lang %q, want the state's en", got)
	}
	if got, want := serviceLang(load(device.State{}, device.ErrNoState)), i18n.Detect(); got != want {
		t.Errorf("lang %q without a state, want %q", got, want)
	}
	if got, want := serviceLang(load(device.State{}, errors.New("unreadable"))), i18n.Detect(); got != want {
		t.Errorf("lang %q, want %q", got, want)
	}
}

// The service's collaborators (R13): one store for device.json and the
// summaries, the real relay, hello as SYSTEM, the activity log and the
// diagnostic log wired.
func TestServiceDeps(t *testing.T) {
	store := device.NewFileStore()
	var lines []string
	var diag []string
	d := serviceDeps(store, service.NewPipeTable(nil), func(l string) { lines = append(lines, l) }, func(f string, a ...any) { diag = append(diag, f) })
	if d.Store != store || d.Summaries != store {
		t.Error("Store and Summaries must be the same FileStore")
	}
	if d.NewRelay == nil || d.Sessions == nil || d.Launcher == nil || d.Lock == nil {
		t.Errorf("missing deps: %+v", d)
	}
	if d.Exec == nil || d.Classify == nil || d.SystemInfo == nil || d.Remove == nil {
		t.Errorf("missing deps: %+v", d)
	}
	h := d.Info("de")
	if h.User != `NT AUTHORITY\SYSTEM` || h.Lang != "de" || h.Computer == "" {
		t.Errorf("hello %+v", h)
	}
	d.Log("a line")
	d.Logf("a problem %d", 1)
	if len(lines) != 1 || len(diag) != 1 {
		t.Errorf("log %q, diagnostic log %q", lines, diag)
	}
}
