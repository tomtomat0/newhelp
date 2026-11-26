package service

import (
	"errors"
	"fmt"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// WTS session facts (plan Decision 9). A session counts as interactive
// only while it is active (WTSActive) with a user logged on: a
// disconnected session (fast user switching, a closed remote desktop)
// shows its desktop nowhere, so nobody is at the PC through it and it is
// locked as far as the service is concerned. Its part, started while it
// was active, keeps running (the user is still logged on and sees the tray
// again on reconnecting); a session found disconnected at start gets its
// part when it connects (the service shell turns the connect into Logon).

var (
	wtsapi32                        = windows.NewLazySystemDLL("wtsapi32.dll")
	procWTSQuerySessionInformationW = wtsapi32.NewProc("WTSQuerySessionInformationW")
)

const (
	wtsSessionInfoEx = 25 // WTS_INFO_CLASS WTSSessionInfoEx

	wtsSessionStateLock   = 0 // WTSINFOEX_LEVEL1.SessionFlags
	wtsSessionStateUnlock = 1
)

// wtsInfoEx is the start of WTSINFOEXW with WTSINFOEX_LEVEL1_W (the union
// is 8-byte aligned: it holds LARGE_INTEGERs).
type wtsInfoEx struct {
	Level          uint32
	_              uint32
	SessionID      uint32
	SessionState   uint32
	SessionFlags   int32
	WinStationName [33]uint16
	UserName       [21]uint16
	DomainName     [18]uint16
}

// wtsInfo is what the service needs to know of a session.
type wtsInfo struct {
	state  uint32 // windows.WTSActive, WTSDisconnected, …
	locked bool   // SessionFlags is lock (or unknown)
	user   string // "" if nobody is logged on
}

// sessionInfo asks WTS about session id (any user may, for any session).
func sessionInfo(id uint32) (wtsInfo, error) {
	var buf *wtsInfoEx
	var n uint32
	r, _, err := procWTSQuerySessionInformationW.Call(0 /* WTS_CURRENT_SERVER_HANDLE */, uintptr(id), wtsSessionInfoEx,
		uintptr(unsafe.Pointer(&buf)), uintptr(unsafe.Pointer(&n)))
	if r == 0 {
		return wtsInfo{}, fmt.Errorf("service: session %d: %w", id, err)
	}
	defer windows.WTSFreeMemory(uintptr(unsafe.Pointer(buf)))
	if n < uint32(unsafe.Sizeof(*buf)) || buf.Level != 1 {
		return wtsInfo{}, fmt.Errorf("service: session %d: unexpected WTSINFOEX (level %d, %d bytes)", id, buf.Level, n)
	}
	return wtsInfo{
		state:  buf.SessionState,
		locked: buf.SessionFlags != wtsSessionStateUnlock, // lock, or unknown: not someone at the PC
		user:   windows.UTF16ToString(buf.UserName[:]),
	}, nil
}

// wtsSessions is the real Sessions.
type wtsSessions struct {
	mu    sync.Mutex
	users map[string]proto.ConsoleUser // by SID: name and profile looked up once
}

// WTSSessions returns the PC's sessions from WTS. User needs SYSTEM (it
// uses WTSQueryUserToken); the rest works for any user.
func WTSSessions() Sessions { return &wtsSessions{users: map[string]proto.ConsoleUser{}} }

func (s *wtsSessions) Interactive() []uint32 {
	var list *windows.WTS_SESSION_INFO
	var n uint32
	if err := windows.WTSEnumerateSessions(0, 0, 1, &list, &n); err != nil {
		return nil
	}
	defer windows.WTSFreeMemory(uintptr(unsafe.Pointer(list)))
	var ids []uint32
	for _, si := range unsafe.Slice(list, n) {
		if si.State != windows.WTSActive {
			continue
		}
		if info, err := sessionInfo(si.SessionID); err == nil && info.state == windows.WTSActive && info.user != "" {
			ids = append(ids, si.SessionID)
		}
	}
	return ids
}

func (s *wtsSessions) Console() (uint32, bool) {
	id := windows.WTSGetActiveConsoleSessionId()
	if id == 0xFFFFFFFF {
		return 0, false // the console is being attached or detached
	}
	info, err := sessionInfo(id)
	if err != nil || info.state != windows.WTSActive || info.user == "" {
		return 0, false
	}
	return id, true
}

func (s *wtsSessions) Locked(id uint32) bool {
	info, err := sessionInfo(id)
	return err != nil || info.state != windows.WTSActive || info.locked
}

func (s *wtsSessions) User(id uint32) (proto.ConsoleUser, error) {
	var t windows.Token
	if err := windows.WTSQueryUserToken(id, &t); err != nil {
		return proto.ConsoleUser{}, fmt.Errorf("service: user of session %d: %w", id, err)
	}
	defer t.Close()
	tu, err := t.GetTokenUser()
	if err != nil {
		return proto.ConsoleUser{}, fmt.Errorf("service: user of session %d: %w", id, err)
	}
	sid := tu.User.Sid.String()
	s.mu.Lock()
	u, ok := s.users[sid]
	s.mu.Unlock()
	if ok {
		return u, nil
	}
	// The account lookup may ask a domain controller: once per user.
	u, err = userFromToken(t)
	if err != nil {
		return proto.ConsoleUser{}, fmt.Errorf("service: user of session %d: %w", id, err)
	}
	s.mu.Lock()
	s.users[sid] = u
	s.mu.Unlock()
	return u, nil
}

// userFromToken is the user t belongs to: DOMAIN\name, SID and profile
// folder (from the ProfileList, so it is right also for a user whose
// profile isn't loaded in this process).
func userFromToken(t windows.Token) (proto.ConsoleUser, error) {
	tu, err := t.GetTokenUser()
	if err != nil {
		return proto.ConsoleUser{}, err
	}
	sid := tu.User.Sid
	u := proto.ConsoleUser{SID: sid.String()}
	if account, domain, _, err := sid.LookupAccount(""); err == nil {
		u.Name = account
		if domain != "" {
			u.Name = domain + `\` + account
		}
	}
	u.Profile, err = profilePath(u.SID)
	if err != nil && u.Name == "" {
		return proto.ConsoleUser{}, err
	}
	return u, nil
}

// profilePath is the profile folder of the user sid.
func profilePath(sid string) (string, error) {
	k, err := registry.OpenKey(registry.LOCAL_MACHINE, `SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\`+sid, registry.QUERY_VALUE)
	if err != nil {
		return "", fmt.Errorf("profile of %s: %w", sid, err)
	}
	defer k.Close()
	p, typ, err := k.GetStringValue("ProfileImagePath")
	if err != nil {
		return "", fmt.Errorf("profile of %s: %w", sid, err)
	}
	if typ == registry.EXPAND_SZ {
		if x, err := registry.ExpandString(p); err == nil {
			p = x
		}
	}
	if p == "" {
		return "", errors.New("profile of " + sid + ": empty")
	}
	return p, nil
}
