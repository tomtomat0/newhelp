package install

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// These tests touch the real system only as a standard user may: files in
// a temp folder, PowerShell, the service's status. Creating the service,
// the HKLM entry and delete-at-reboot need administrator rights and are
// covered by the README smoke test.

// TestHelperProcess is not a test: started by the tests below with
// INSTALL_TEST_SLEEP set, it is a process that runs for a while.
func TestHelperProcess(t *testing.T) {
	if os.Getenv("INSTALL_TEST_SLEEP") != "1" {
		return
	}
	time.Sleep(time.Minute)
	os.Exit(0)
}

// sleeper starts a copy of the test binary at exe that sleeps.
func sleeper(t *testing.T, exe string) *exec.Cmd {
	t.Helper()
	cmd := exec.Command(exe, "-test.run=^TestHelperProcess$")
	cmd.Env = append(os.Environ(), "INSTALL_TEST_SLEEP=1")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cmd.Process.Kill()
		cmd.Wait()
	})
	return cmd
}

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

// readShortcut reads lnk back with WScript.Shell: target, arguments and
// description, one per line.
func readShortcut(t *testing.T, lnk string) []string {
	t.Helper()
	out, err := runPowerShell(`$sh=[Activator]::CreateInstance([Type]::GetTypeFromProgID('WScript.Shell'));` +
		`$l=$sh.CreateShortcut([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('` + b64(lnk) + `')));` +
		`[Console]::OutputEncoding=[Text.Encoding]::UTF8;` +
		`[Console]::Out.Write($l.TargetPath+"` + "`n" + `"+$l.Arguments+"` + "`n" + `"+$l.Description+"` + "`n" + `"+$l.WorkingDirectory)`)
	if err != nil {
		t.Fatal(err)
	}
	return strings.Split(strings.TrimRight(string(out), "\r\n"), "\n")
}

func TestCreateShortcutReal(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "Prog Files", "helper.exe")
	if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
		t.Fatal(err)
	}
	writeFile(t, target, "MZ")
	// The German turn-off name: an en dash and an umlaut in the description.
	lnk := filepath.Join(dir, "RemoteHelp – Zugriff beenden.lnk")
	sys := Windows()
	if err := sys.CreateShortcut(lnk, target, TurnOffArgs, "RemoteHelp – Zugriff beenden (für 'Anna')"); err != nil {
		t.Fatal(err)
	}
	got := readShortcut(t, lnk)
	want := []string{target, TurnOffArgs, "RemoteHelp – Zugriff beenden (für 'Anna')", filepath.Dir(target)}
	if len(got) != len(want) {
		t.Fatalf("shortcut reads %q, want %q", got, want)
	}
	for i := range want {
		if !strings.EqualFold(got[i], want[i]) {
			t.Errorf("field %d = %q, want %q", i, got[i], want[i])
		}
	}

	// Made again with no arguments, it replaces the old one.
	if err := sys.CreateShortcut(lnk, target, "", "RemoteHelp"); err != nil {
		t.Fatal(err)
	}
	if got := readShortcut(t, lnk); len(got) != 4 || got[1] != "" || got[2] != "RemoteHelp" {
		t.Errorf("replaced shortcut reads %q", got)
	}
	if err := sys.RemoveFile(lnk); err != nil {
		t.Fatal(err)
	}
	if err := sys.RemoveFile(lnk); err != nil {
		t.Errorf("removing a missing shortcut: %v", err)
	}
}

func TestSameFileReal(t *testing.T) {
	dir := t.TempDir()
	a, b, c := filepath.Join(dir, "a"), filepath.Join(dir, "b"), filepath.Join(dir, "c")
	writeFile(t, a, "same content")
	writeFile(t, b, "same content")
	writeFile(t, c, "other content")
	sys := Windows()
	for _, tc := range []struct {
		x, y string
		want bool
	}{{a, b, true}, {a, a, true}, {a, c, false}, {a, filepath.Join(dir, "missing"), false}} {
		got, err := sys.SameFile(tc.x, tc.y)
		if err != nil || got != tc.want {
			t.Errorf("SameFile(%s, %s) = %v, %v; want %v", filepath.Base(tc.x), filepath.Base(tc.y), got, err, tc.want)
		}
	}
	if _, err := sys.SameFile(filepath.Join(dir, "missing"), a); err == nil {
		t.Error("missing source: no error")
	}
}

func TestCopyFileReal(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "src.exe")
	writeFile(t, src, "new program")
	dst := filepath.Join(dir, "Program Files", "RemoteHelp", "helper.exe")
	sys := Windows()
	if err := sys.CopyFile(src, dst); err != nil {
		t.Fatal(err)
	}
	writeFile(t, src, "newer program")
	if err := sys.CopyFile(src, dst); err != nil {
		t.Fatal(err)
	}
	if b, err := os.ReadFile(dst); err != nil || string(b) != "newer program" {
		t.Fatalf("dst = %q, %v", b, err)
	}
	if n, err := sys.FileSize(dst); err != nil || n != int64(len("newer program")) {
		t.Errorf("FileSize = %d, %v", n, err)
	}
	entries, _ := os.ReadDir(filepath.Dir(dst))
	if len(entries) != 1 {
		t.Errorf("folder holds %d entries, want only helper.exe", len(entries))
	}
}

// TestCopyFileReplacesRunning: a program that runs can't be overwritten,
// but Install must still replace it (the one-time helper started from the
// Start menu while a newer one installs).
func TestCopyFileReplacesRunning(t *testing.T) {
	me, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	running := filepath.Join(dir, "helper.exe")
	sys := Windows()
	if err := sys.CopyFile(me, running); err != nil {
		t.Fatal(err)
	}
	sleeper(t, running)
	src := filepath.Join(dir, "new.exe")
	writeFile(t, src, "new program")
	if err := sys.CopyFile(src, running); err != nil {
		t.Fatalf("replacing a running program: %v", err)
	}
	if b, err := os.ReadFile(running); err != nil || string(b) != "new program" {
		t.Errorf("dst = %.20q, %v", b, err)
	}
	// The running program was moved aside (deleted at the next restart,
	// with administrator rights).
	old, _ := filepath.Glob(filepath.Join(dir, "helper.exe.*.old"))
	if len(old) != 1 {
		t.Errorf("moved-aside files %q, want one", old)
	}
}

func TestWaitProcessReal(t *testing.T) {
	me, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := sleeper(t, me)
	sys := Windows()
	pid := uint32(cmd.Process.Pid)
	if err := sys.WaitProcess(pid, 100*time.Millisecond); err == nil {
		t.Fatal("WaitProcess returned while the process runs")
	}
	cmd.Process.Kill()
	if err := sys.WaitProcess(pid, 10*time.Second); err != nil {
		t.Errorf("after kill: %v", err)
	}
}

func TestRemoveAllReal(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "RemoteHelp")
	if err := os.MkdirAll(filepath.Join(dir, "sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	writeFile(t, filepath.Join(dir, "sub", "x"), "x")
	sys := Windows()
	if err := sys.RemoveAll(dir); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(dir); !os.IsNotExist(err) {
		t.Errorf("still there: %v", err)
	}
	if err := sys.RemoveAll(dir); err != nil {
		t.Errorf("missing: %v", err)
	}
}

// TestServiceQueryNoAdmin: asking whether the service exists works as a
// standard user (the uninstaller asks before anything else).
func TestServiceQueryNoAdmin(t *testing.T) {
	st, err := Windows().Service()
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("service %s: %v", ServiceName, st)
}

func TestFoldersReal(t *testing.T) {
	sys := Windows()
	pd := sys.ProgramDir()
	if !filepath.IsAbs(pd) || filepath.Base(pd) != "RemoteHelp" {
		t.Errorf("ProgramDir = %q", pd)
	}
	if pf := os.Getenv("ProgramFiles"); pf != "" && !strings.EqualFold(filepath.Dir(pd), pf) {
		t.Errorf("ProgramDir = %q, ProgramFiles is %q", pd, pf)
	}
	sm := sys.StartMenuDir()
	if !filepath.IsAbs(sm) || !strings.HasSuffix(strings.ToLower(sm), `\start menu\programs`) {
		t.Errorf("StartMenuDir = %q", sm)
	}
	if ExePath(sys) != filepath.Join(pd, "helper.exe") {
		t.Errorf("ExePath = %q", ExePath(sys))
	}
}

// TestHoldSameReal: the uninstaller's copy in %TEMP% is held so that no
// one can change, replace or delete it until it has been started, and a
// copy whose content differs from the program is refused.
func TestHoldSameReal(t *testing.T) {
	me, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	cp := filepath.Join(dir, "RemoteHelp-uninstall-0123abcd.exe")
	if err := Windows().CopyFile(me, cp); err != nil {
		t.Fatal(err)
	}
	release, err := HoldSame(me, cp)
	if err != nil {
		t.Fatal(err)
	}
	if f, err := os.OpenFile(cp, os.O_WRONLY, 0); err == nil {
		f.Close()
		t.Error("the held copy could be opened for writing")
	}
	if err := os.Remove(cp); err == nil {
		t.Fatal("the held copy could be deleted")
	}
	if err := os.Rename(cp, cp+".x"); err == nil {
		t.Fatal("the held copy could be renamed")
	}
	other := filepath.Join(dir, "other")
	writeFile(t, other, "MZ planted")
	if err := os.Rename(other, cp); err == nil {
		t.Fatal("the held copy could be replaced")
	}
	sleeper(t, cp) // starting it works while it is held
	release()
	release() // twice is harmless

	// A copy that was changed is refused, and not held.
	bad := filepath.Join(dir, "changed.exe")
	writeFile(t, bad, "MZ not the program")
	if release, err := HoldSame(me, bad); err == nil {
		release()
		t.Fatal("a changed copy was accepted")
	}
	if err := os.Remove(bad); err != nil {
		t.Errorf("refused copy still held: %v", err)
	}
	if _, err := HoldSame(me, filepath.Join(dir, "missing.exe")); err == nil {
		t.Error("a missing copy was accepted")
	}
}

// TestHoldSameRefusesLink: a symbolic link in place of the copy is refused
// (CreateProcess would follow it to a file the hold doesn't cover).
func TestHoldSameRefusesLink(t *testing.T) {
	me, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	target := filepath.Join(dir, "target.exe")
	if err := Windows().CopyFile(me, target); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "link.exe")
	if err := os.Symlink(target, link); err != nil {
		t.Skipf("symbolic links need developer mode or administrator rights: %v", err)
	}
	if release, err := HoldSame(me, link); err == nil {
		release()
		t.Fatal("a link was accepted")
	}
}
