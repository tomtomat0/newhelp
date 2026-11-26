//go:build windows

package main

import (
	"context"
	"os"
	"sync"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/version"
)

// installing is held while the install link or permanent access setup
// installs the program, so the two never copy it at once.
var installing sync.Mutex

// sessionLock is the one-time helper's Deps.Lock: one session per PC, so it
// takes the PC's session lock if it is free, once, without waiting. If
// another session (a permanent one, most likely) holds it, the error is a
// *helper.BusyError naming the supporter the PC is paired with (from load,
// the device state's Load; nobody if there is none), and the session is
// refused. If the lock can't be checked, the session is refused too.
func sessionLock(lock device.Lock, load func() (device.State, error)) func() (func(), error) {
	return func() (func(), error) {
		release, ok, err := lock.TryLock()
		if err != nil {
			return nil, err
		}
		if !ok {
			busy := &helper.BusyError{}
			if st, err := load(); err == nil && st.Pairing != nil {
				busy.Supporter = st.Pairing.SupporterName
			}
			return nil, busy
		}
		return release, nil
	}
}

// pairer is the one-time helper's Deps.Pair: install.Pair, asking the
// helpee with ask (the window's setup panel). The device connects to
// relayURL, the relay this helper uses.
func pairer(relayURL, lang string, ask func(context.Context, install.Question) (bool, bool)) func(context.Context, string, proto.PairRequest) (proto.PairResult, error) {
	return func(ctx context.Context, supporter string, r proto.PairRequest) (proto.PairResult, error) {
		self, err := os.Executable()
		if err != nil {
			return proto.PairResult{}, err
		}
		installing.Lock()
		defer installing.Unlock()
		return install.Pair(ctx, install.PairDeps{
			Sys:      install.Windows(),
			Store:    device.NewFileStore(),
			Self:     self,
			Version:  version.Version,
			RelayURL: relayURL,
			Lang:     lang,
			Ask:      ask,
			Forget:   forgetDevice,
		}, supporter, r)
	}
}

// installer is the window's install link: it installs this program as
// `helper.exe install` does. It is nil (no link) when this program is
// already installed (Program Files has the same file).
func installer(lang string) func() error {
	sys := install.Windows()
	self, err := os.Executable()
	if err != nil {
		return nil
	}
	if same, err := sys.SameFile(self, install.ExePath(sys)); err == nil && same {
		return nil
	}
	return func() error {
		installing.Lock()
		defer installing.Unlock()
		return install.Install(sys, self, version.Version, lang)
	}
}
