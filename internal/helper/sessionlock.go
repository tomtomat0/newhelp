package helper

import "github.com/tomtomat0/newhelp/internal/device"

// SessionLock is the one-time helper's Deps.Lock: one session per PC, so it
// takes the PC's session lock if it is free, once, without waiting. If
// another session (a permanent one, most likely) holds it, the error is a
// *BusyError naming the supporter the PC is paired with (from load, the
// device state's Load; nobody if there is none), and the session is
// refused. If the lock can't be checked, the session is refused too.
func SessionLock(lock device.Lock, load func() (device.State, error)) func() (func(), error) {
	return func() (func(), error) {
		release, ok, err := lock.TryLock()
		if err != nil {
			return nil, err
		}
		if !ok {
			busy := &BusyError{}
			if st, err := load(); err == nil && st.Pairing != nil {
				busy.Supporter = st.Pairing.SupporterName
			}
			return nil, busy
		}
		return release, nil
	}
}
