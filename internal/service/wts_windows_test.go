package service

import (
	"errors"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

func TestConsoleSession(t *testing.T) {
	own := ownSession(t)
	if windows.WTSGetActiveConsoleSessionId() != own {
		t.Skip("the test does not run in the console session (remote desktop or a server without a console user)")
	}
	s := WTSSessions()
	id, ok := s.Console()
	if !ok || id != own {
		t.Fatalf("Console() = %d, %v; want %d", id, ok, own)
	}
	if !slices.Contains(s.Interactive(), own) {
		t.Errorf("Interactive() = %v, want it to hold %d", s.Interactive(), own)
	}
	if slices.Contains(s.Interactive(), 0) {
		t.Error("session 0 (services) is interactive")
	}
}

func TestSessionInfoOwn(t *testing.T) {
	info, err := sessionInfo(ownSession(t))
	if err != nil {
		t.Fatal(err)
	}
	if info.state != windows.WTSActive {
		t.Skipf("own session state %d", info.state)
	}
	u, err := user.Current()
	if err != nil {
		t.Fatal(err)
	}
	if name := u.Username[strings.LastIndex(u.Username, `\`)+1:]; !strings.EqualFold(info.user, name) {
		t.Errorf("user %q, want %q", info.user, name)
	}
}

func TestUserInfoOwnToken(t *testing.T) {
	u, err := userFromToken(windows.GetCurrentProcessToken())
	if err != nil {
		t.Fatal(err)
	}
	if want := ownSID(t); u.SID != want {
		t.Errorf("SID %q, want %q", u.SID, want)
	}
	cur, err := user.Current()
	if err != nil {
		t.Fatal(err)
	}
	if !strings.EqualFold(u.Name, cur.Username) {
		t.Errorf("name %q, want %q", u.Name, cur.Username)
	}
	home, err := os.UserHomeDir()
	if err != nil {
		t.Fatal(err)
	}
	if !strings.EqualFold(filepath.Clean(u.Profile), filepath.Clean(home)) {
		t.Errorf("profile %q, want %q", u.Profile, home)
	}
}

func isSystem(t *testing.T) bool {
	return ownSID(t) == "S-1-5-18"
}

func TestUserNeedsSystem(t *testing.T) {
	if isSystem(t) {
		t.Skip("runs as SYSTEM")
	}
	if _, err := WTSSessions().User(ownSession(t)); err == nil {
		t.Fatal("User worked without SYSTEM (WTSQueryUserToken needs SeTcbPrivilege)")
	}
}

func TestLauncherNeedsSystem(t *testing.T) {
	if isSystem(t) {
		t.Skip("runs as SYSTEM: Launch would start a process")
	}
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	named := func(id uint32) (string, bool) { n, err := NewPipeName(id); return n, err == nil }
	p, err := UserLauncher(exe, named).Launch(ownSession(t))
	if err == nil {
		p.Kill()
		t.Fatal("Launch worked without SYSTEM")
	}
	if !errors.Is(err, windows.ERROR_PRIVILEGE_NOT_HELD) {
		t.Logf("Launch: %v", err)
	}
}

func TestPartCommandLine(t *testing.T) {
	const pipe = `\\.\pipe\RemoteHelp.1.0123456789abcdef0123456789abcdef`
	if got := partCommandLine(`C:\Program Files\RemoteHelp\helper.exe`, pipe); got != `"C:\Program Files\RemoteHelp\helper.exe" agent --pipe `+pipe {
		t.Errorf("command line %q", got)
	}
	// No pipe name for the session yet: Launch fails before doing anything.
	if _, err := UserLauncher(`C:\x.exe`, func(uint32) (string, bool) { return "", false }).Launch(1); err == nil {
		t.Error("Launch without a pipe name worked")
	}
	if _, err := UserLauncher(`C:\x.exe`, func(uint32) (string, bool) { return `\\.\pipe\RemoteHelp.1`, true }).Launch(1); err == nil {
		t.Error("Launch with an old-style pipe name worked")
	}
}

// userProc's Kill ends a process Wait waits for, and is harmless after.
func TestUserProcKillWait(t *testing.T) {
	cmd := exec.Command(os.Args[0], "-test.run=^TestSleeperProcess$")
	cmd.Env = append(os.Environ(), "REMOTEHELP_SLEEP=1")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer cmd.Process.Kill()
	h, err := windows.OpenProcess(windows.SYNCHRONIZE|windows.PROCESS_TERMINATE, false, uint32(cmd.Process.Pid))
	if err != nil {
		t.Fatal(err)
	}
	p := &userProc{h: h}
	done := make(chan error, 1)
	go func() { done <- p.Wait() }()
	time.Sleep(50 * time.Millisecond)
	if err := p.Kill(); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Wait did not return after Kill")
	}
	if err := p.Kill(); err != nil {
		t.Errorf("Kill after Wait: %v", err)
	}
	cmd.Wait()
}

func TestSleeperProcess(t *testing.T) {
	if os.Getenv("REMOTEHELP_SLEEP") == "" {
		t.Skip("helper process for TestUserProcKillWait")
	}
	time.Sleep(time.Minute)
}

func TestServicePIDOf(t *testing.T) {
	if _, err := servicePID("RemoteHelp-no-such-service-7f3a"); !errors.Is(err, ErrNoService) {
		t.Errorf("missing service: %v, want ErrNoService", err)
	}
	pid, err := servicePID("EventLog")
	if errors.Is(err, windows.ERROR_ACCESS_DENIED) {
		t.Skip("may not query the EventLog service")
	}
	if err != nil || pid == 0 {
		t.Fatalf("EventLog: %d, %v", pid, err)
	}
}
