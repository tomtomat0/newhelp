package install_test

import (
	"context"
	"errors"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/install/installtest"
)

const self = `C:\Users\u\Downloads\helper.exe`

// memStore is a device.Store (with the data folder's Remove) that records
// its writes in the fake System's call log.
type memStore struct {
	sys     *installtest.System
	st      *device.State
	saveErr error
	loads   int
}

func (m *memStore) Load() (device.State, error) {
	m.loads++
	if m.st == nil {
		return device.State{}, device.ErrNoState
	}
	return *m.st, nil
}

func (m *memStore) Save(st device.State) error {
	m.sys.Record("Store.Save")
	if m.saveErr != nil {
		return m.saveErr
	}
	m.st = &st
	return nil
}

func (m *memStore) Delete() error {
	m.sys.Record("Store.Delete")
	m.st = nil
	return nil
}

func (m *memStore) Remove(name string) error {
	m.sys.Record("Store.Remove " + name)
	return nil
}

func exe(sys *installtest.System) string { return sys.Dir + `\helper.exe` }

func startMenu(sys *installtest.System, name string) string { return sys.StartMenu + `\` + name }

const (
	turnOffDE = "RemoteHelp – Zugriff beenden"
	turnOffEN = "RemoteHelp – Turn off access"
)

// installCalls are the calls of an Install that copies nothing.
func installTail(sys *installtest.System) []string {
	return []string{
		"FileSize " + exe(sys),
		"CreateShortcut " + startMenu(sys, "RemoteHelp.lnk") + " " + exe(sys) + "  RemoteHelp",
		"SetUninstallEntry",
	}
}

func checkCalls(t *testing.T, sys *installtest.System, want []string) {
	t.Helper()
	if got := sys.Calls(); !reflect.DeepEqual(got, want) {
		t.Errorf("calls:\n%s\nwant:\n%s", strings.Join(got, "\n"), strings.Join(want, "\n"))
	}
}

func TestExePathAndShortcutNames(t *testing.T) {
	sys := installtest.New()
	if got := install.ExePath(sys); got != exe(sys) {
		t.Errorf("ExePath = %q", got)
	}
	if got := install.TurnOffShortcut(sys, "de"); got != startMenu(sys, turnOffDE+".lnk") {
		t.Errorf("de shortcut = %q", got)
	}
	if got := install.TurnOffShortcut(sys, "en"); got != startMenu(sys, turnOffEN+".lnk") {
		t.Errorf("en shortcut = %q", got)
	}
	if got := install.TurnOffShortcut(sys, "fr"); got != startMenu(sys, turnOffEN+".lnk") {
		t.Errorf("fallback shortcut = %q", got)
	}
}

func TestInstallFresh(t *testing.T) {
	sys := installtest.New()
	sys.Size = 9 << 20
	if err := install.Install(sys, self, "1.2.3", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{
		"SameFile " + self + " " + exe(sys),
		"InstalledVersion",
		"Service",
		"CopyFile " + self + " " + exe(sys),
	}, installTail(sys)...))
	want := install.UninstallEntry{
		DisplayName:     "RemoteHelp",
		DisplayVersion:  "1.2.3",
		Publisher:       "RemoteHelp",
		InstallLocation: sys.Dir,
		DisplayIcon:     exe(sys),
		UninstallString: `"` + exe(sys) + `" uninstall`,
		EstimatedSizeKB: 9 << 10,
	}
	if e := sys.Entry(); e == nil || *e != want {
		t.Errorf("entry = %+v, want %+v", e, want)
	}
	if sc := sys.Shortcuts()[startMenu(sys, "RemoteHelp.lnk")]; sc != (installtest.Shortcut{Target: exe(sys), Desc: "RemoteHelp"}) {
		t.Errorf("shortcut = %+v", sc)
	}
}

func TestInstallSameFileNoCopy(t *testing.T) {
	sys := installtest.New()
	sys.Same = true
	sys.SetState(install.ServiceRunning)
	if err := install.Install(sys, exe(sys), "1.2.3", "de", "", nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{"SameFile " + exe(sys) + " " + exe(sys)}, installTail(sys)...))
	if sys.State() != install.ServiceRunning {
		t.Errorf("service %v", sys.State())
	}
}

func TestInstallReplacesStopsService(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	if err := install.Install(sys, self, "1.2.3", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{
		"SameFile " + self + " " + exe(sys),
		"InstalledVersion",
		"Service",
		"StopService",
		"CopyFile " + self + " " + exe(sys),
		"StartService",
	}, installTail(sys)...))
	if sys.State() != install.ServiceRunning {
		t.Errorf("service %v", sys.State())
	}
}

func TestInstallStoppedServiceStaysStopped(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceStopped)
	if err := install.Install(sys, self, "1.2.3", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{
		"SameFile " + self + " " + exe(sys),
		"InstalledVersion",
		"Service",
		"CopyFile " + self + " " + exe(sys),
	}, installTail(sys)...))
}

func TestInstallCopyFailsRestartsService(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	boom := errors.New("disk full")
	sys.Fail("CopyFile", boom)
	if err := install.Install(sys, self, "1.2.3", "en", "", nil); !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	checkCalls(t, sys, []string{
		"SameFile " + self + " " + exe(sys),
		"InstalledVersion",
		"Service",
		"StopService",
		"CopyFile " + self + " " + exe(sys),
		"StartService",
	})
	if sys.Entry() != nil {
		t.Error("entry written")
	}
}

func testState(t *testing.T, lang string) device.State {
	t.Helper()
	id, key, err := device.NewIdentity()
	if err != nil {
		t.Fatal(err)
	}
	return device.State{DeviceID: id, Key: key, RelayURL: "wss://relay.test", Lang: lang,
		Pairing: &device.Pairing{SupporterName: "Anna", SupporterKey: make([]byte, 32)}}
}

func TestEnablePermanentOrder(t *testing.T) {
	sys := installtest.New()
	store := &memStore{sys: sys}
	st := testState(t, "de")
	if err := install.EnablePermanent(sys, store, st); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, []string{
		"Store.Save",
		"CreateShortcut " + startMenu(sys, turnOffDE+".lnk") + " " + exe(sys) + " agent --turn-off " + turnOffDE,
		"RemoveFile " + startMenu(sys, turnOffEN+".lnk"),
		"Service",
		"CreateService " + exe(sys),
		"StartService",
	})
	if store.st == nil || store.st.DeviceID != st.DeviceID {
		t.Errorf("state not saved: %+v", store.st)
	}
	if sys.State() != install.ServiceRunning {
		t.Errorf("service %v", sys.State())
	}
}

func TestEnablePermanentRestartsRunning(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	store := &memStore{sys: sys}
	if err := install.EnablePermanent(sys, store, testState(t, "en")); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, []string{
		"Store.Save",
		"CreateShortcut " + startMenu(sys, turnOffEN+".lnk") + " " + exe(sys) + " agent --turn-off " + turnOffEN,
		"RemoveFile " + startMenu(sys, turnOffDE+".lnk"),
		"Service",
		"StopService",
		"StartService",
	})
}

func TestEnablePermanentStartsStopped(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceStopped)
	store := &memStore{sys: sys}
	if err := install.EnablePermanent(sys, store, testState(t, "en")); err != nil {
		t.Fatal(err)
	}
	calls := sys.Calls()
	if got := calls[len(calls)-2:]; !reflect.DeepEqual(got, []string{"Service", "StartService"}) {
		t.Errorf("calls end %q", got)
	}
}

func TestEnablePermanentSaveFails(t *testing.T) {
	sys := installtest.New()
	boom := errors.New("access denied")
	store := &memStore{sys: sys, saveErr: boom}
	if err := install.EnablePermanent(sys, store, testState(t, "en")); !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	checkCalls(t, sys, []string{"Store.Save"})
}

func uninstallTail(sys *installtest.System) []string {
	return []string{
		"Store.Delete",
		"Store.Remove summaries.json",
		"Store.Remove session.lock",
		"Store.Remove update.json",
		"RemoveFile " + startMenu(sys, "RemoteHelp.lnk"),
		"RemoveFile " + startMenu(sys, turnOffDE+".lnk"),
		"RemoveFile " + startMenu(sys, turnOffEN+".lnk"),
		"RemoveUninstallEntry",
	}
}

func TestUninstallOrder(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	st := testState(t, "de")
	store := &memStore{sys: sys, st: &st}
	var forgot []device.State
	forget := func(ctx context.Context, s device.State) error {
		if _, ok := ctx.Deadline(); !ok {
			t.Error("forget without a deadline")
		}
		sys.Record("Forget")
		forgot = append(forgot, s)
		return nil
	}
	if err := install.Uninstall(sys, store, forget, nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{"Service", "StopService", "DeleteService", "Forget"}, uninstallTail(sys)...))
	if len(forgot) != 1 || forgot[0].DeviceID != st.DeviceID {
		t.Errorf("forgot %+v", forgot)
	}
	if sys.State() != install.ServiceMissing || store.st != nil {
		t.Errorf("service %v, state %+v", sys.State(), store.st)
	}
}

func TestUninstallNotPaired(t *testing.T) {
	sys := installtest.New()
	store := &memStore{sys: sys}
	forget := func(context.Context, device.State) error {
		t.Error("forget called without a state")
		return nil
	}
	if err := install.Uninstall(sys, store, forget, nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{"Service"}, uninstallTail(sys)...))
}

func TestUninstallStoppedService(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceStopped)
	store := &memStore{sys: sys}
	if err := install.Uninstall(sys, store, nil, nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{"Service", "DeleteService"}, uninstallTail(sys)...))
}

func TestUninstallForgetFailsContinues(t *testing.T) {
	sys := installtest.New()
	st := testState(t, "en")
	store := &memStore{sys: sys, st: &st}
	forget := func(context.Context, device.State) error {
		sys.Record("Forget")
		return errors.New("relay down")
	}
	if err := install.Uninstall(sys, store, forget, nil); err != nil {
		t.Fatalf("forget is best effort, got %v", err)
	}
	checkCalls(t, sys, append([]string{"Service", "Forget"}, uninstallTail(sys)...))
}

func TestUninstallKeepsGoingAfterErrors(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	boom := errors.New("stop timed out")
	sys.Fail("StopService", boom)
	store := &memStore{sys: sys}
	err := install.Uninstall(sys, store, nil, nil)
	if !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	checkCalls(t, sys, append([]string{"Service", "StopService", "DeleteService"}, uninstallTail(sys)...))
}

func TestFinishUninstall(t *testing.T) {
	sys := installtest.New()
	me, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	if err := install.FinishUninstall(sys, sys.Dir, 4242); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, []string{
		"WaitProcess 4242 " + (30 * time.Second).String(),
		"RemoveAll " + sys.Dir,
		"DeleteAtReboot " + me,
	})
}

func TestFinishUninstallWaitTimesOut(t *testing.T) {
	sys := installtest.New()
	boom := errors.New("still running")
	sys.Fail("WaitProcess", boom)
	err := install.FinishUninstall(sys, sys.Dir, 4242)
	if !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	// It still removes what it can and its own file at the next restart.
	calls := sys.Calls()
	if len(calls) != 3 || !strings.HasPrefix(calls[1], "RemoveAll ") || !strings.HasPrefix(calls[2], "DeleteAtReboot ") {
		t.Errorf("calls %q", calls)
	}
}

func TestFinishUninstallOnlyProgramDir(t *testing.T) {
	sys := installtest.New()
	for _, dir := range []string{`C:\Windows`, `C:\Program Files`, sys.Dir + `\..`, ""} {
		if err := install.FinishUninstall(sys, dir, 4242); err == nil {
			t.Errorf("FinishUninstall(%q) succeeded", dir)
		}
	}
	checkCalls(t, sys, nil)
	// The same folder, written differently, is accepted.
	if err := install.FinishUninstall(sys, strings.ToLower(sys.Dir)+`\`, 4242); err != nil {
		t.Errorf("same folder: %v", err)
	}
}

// RemovePermanent is the service removing itself at turn-off: both turn-off
// entries and the service (marked for deletion; it is still running), and
// nothing else.
func TestRemovePermanent(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	if err := install.RemovePermanent(sys); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, []string{
		"RemoveFile " + startMenu(sys, turnOffDE+".lnk"),
		"RemoveFile " + startMenu(sys, turnOffEN+".lnk"),
		"DeleteService",
	})
}

func TestRemovePermanentGoesOn(t *testing.T) {
	sys := installtest.New()
	sys.Fail("RemoveFile", errors.New("locked"))
	err := install.RemovePermanent(sys)
	if err == nil || !strings.Contains(err.Error(), "locked") {
		t.Fatalf("err = %v", err)
	}
	if calls := sys.Calls(); len(calls) != 3 || calls[2] != "DeleteService" {
		t.Errorf("calls %q", calls)
	}
}

func TestInstallKeepsNewerProgram(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceRunning)
	if err := install.Install(sys, self, "1.4.0", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	sys.Reset()
	// An older one-time helper (installed 1.4.0 came from an update, say).
	if err := install.Install(sys, self, "1.3.9", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	checkCalls(t, sys, append([]string{
		"SameFile " + self + " " + exe(sys),
		"InstalledVersion",
		"FileSize " + exe(sys),
	}, installTail(sys)...))
	if e := sys.Entry(); e == nil || e.DisplayVersion != "1.4.0" {
		t.Fatalf("entry %+v, want version 1.4.0 kept", e)
	}
	if sys.State() != install.ServiceRunning {
		t.Fatal("service stopped")
	}
}

func TestInstallReplacesSameOrOlderVersion(t *testing.T) {
	for _, installed := range []string{"1.4.0", "1.3.0", "0.0.0", "not a version"} {
		sys := installtest.New()
		sys.SetUninstallEntry(install.UninstallEntry{DisplayVersion: installed})
		sys.Reset()
		if err := install.Install(sys, self, "1.4.0", "en", "", nil); err != nil {
			t.Fatal(err)
		}
		if !slices.Contains(sys.Calls(), "CopyFile "+self+" "+exe(sys)) {
			t.Errorf("installed %q: not replaced", installed)
		}
		if e := sys.Entry(); e.DisplayVersion != "1.4.0" {
			t.Errorf("installed %q: entry version %q", installed, e.DisplayVersion)
		}
	}
}

func TestInstallNewerEntryButNoProgram(t *testing.T) {
	sys := installtest.New()
	sys.SetUninstallEntry(install.UninstallEntry{DisplayVersion: "9.0.0"})
	sys.Fail("FileSize", errors.New("not found"))
	install.Install(sys, self, "1.4.0", "en", "", nil)
	if !slices.Contains(sys.Calls(), "CopyFile "+self+" "+exe(sys)) {
		t.Fatal("a missing program was not put back")
	}
}

func TestSetDisplayVersion(t *testing.T) {
	sys := installtest.New()
	if err := install.Install(sys, self, "1.0.0", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	if err := install.SetDisplayVersion(sys, "1.1.0"); err != nil {
		t.Fatal(err)
	}
	e := sys.Entry()
	if e.DisplayVersion != "1.1.0" || e.UninstallString != `"`+exe(sys)+`" uninstall` {
		t.Fatalf("entry %+v", e)
	}
}

// TestInstallShortcutRelay (M2): a helper that uses a relay that is not
// built in (its command line named it, as in the smoke test) puts it in the
// Start menu entry, so the installed one-time helper reaches it too; with
// the built-in relay the entry has no arguments.
func TestInstallShortcutRelay(t *testing.T) {
	if got := install.ShortcutRelay("ws://10.0.0.5:8080", ""); got != "ws://10.0.0.5:8080" {
		t.Errorf("ShortcutRelay without a built-in relay = %q", got)
	}
	if got := install.ShortcutRelay("wss://relay.example", "wss://relay.example"); got != "" {
		t.Errorf("ShortcutRelay of the built-in relay = %q", got)
	}
	if got := install.ShortcutRelay("wss://other.example", "wss://relay.example"); got != "wss://other.example" {
		t.Errorf("ShortcutRelay of another relay = %q", got)
	}

	sys := installtest.New()
	if err := install.Install(sys, self, "1.2.3", "en", "ws://10.0.0.5:8080", nil); err != nil {
		t.Fatal(err)
	}
	want := installtest.Shortcut{Target: exe(sys), Args: `--relay "ws://10.0.0.5:8080"`, Desc: "RemoteHelp"}
	if sc := sys.Shortcuts()[startMenu(sys, "RemoteHelp.lnk")]; sc != want {
		t.Errorf("shortcut = %+v, want %+v", sc, want)
	}
	// Installing again with the built-in relay drops the argument.
	if err := install.Install(sys, self, "1.2.3", "en", "", nil); err != nil {
		t.Fatal(err)
	}
	if sc := sys.Shortcuts()[startMenu(sys, "RemoteHelp.lnk")]; sc.Args != "" {
		t.Errorf("shortcut args %q, want none", sc.Args)
	}
	// An address that can't be quoted is refused before anything is done.
	sys = installtest.New()
	if err := install.Install(sys, self, "1.2.3", "en", `ws://x" --evil "`, nil); err == nil {
		t.Fatal("a relay with a quote was accepted")
	}
	if len(sys.Shortcuts()) != 0 || sys.Entry() != nil {
		t.Fatal("installed anyway")
	}
}

// stepRecorder collects the steps a progress callback is told about.
type stepRecorder struct{ got []install.Step }

func (r *stepRecorder) add(s install.Step) { r.got = append(r.got, s) }

func (r *stepRecorder) check(t *testing.T, want ...install.Step) {
	t.Helper()
	if !slices.Equal(r.got, want) {
		t.Errorf("progress = %v, want %v", r.got, want)
	}
}

func TestInstallProgressOrder(t *testing.T) {
	sys := installtest.New()
	var r stepRecorder
	if err := install.Install(sys, self, "1.2.3", "en", "", r.add); err != nil {
		t.Fatal(err)
	}
	r.check(t, install.StepCopy, install.StepShortcut, install.StepEntry)
}

func TestInstallProgressSameFile(t *testing.T) {
	sys := installtest.New()
	sys.Same = true
	var r stepRecorder
	if err := install.Install(sys, exe(sys), "1.2.3", "en", "", r.add); err != nil {
		t.Fatal(err)
	}
	r.check(t, install.StepCopy, install.StepShortcut, install.StepEntry)
}

func TestInstallTwiceSafe(t *testing.T) {
	sys := installtest.New()
	for i := 0; i < 2; i++ {
		if err := install.Install(sys, self, "1.2.3", "en", "", nil); err != nil {
			t.Fatalf("call %d: %v", i+1, err)
		}
	}
	copies := 0
	for _, c := range sys.Calls() {
		if strings.HasPrefix(c, "CopyFile ") {
			copies++
		}
	}
	if copies != 2 { // the fake always reports a different file: one copy per call
		t.Errorf("copies = %d, want 2", copies)
	}
	if n := len(sys.Shortcuts()); n != 1 {
		t.Errorf("shortcuts = %d, want 1", n)
	}
	if e := sys.Entry(); e == nil || e.DisplayVersion != "1.2.3" {
		t.Errorf("entry = %+v", e)
	}
	if _, err := sys.FileSize(exe(sys)); err != nil {
		t.Errorf("program missing: %v", err)
	}
}

func TestInstallFailStopsProgress(t *testing.T) {
	sys := installtest.New()
	boom := errors.New("no lnk")
	sys.Fail("CreateShortcut", boom)
	var r stepRecorder
	if err := install.Install(sys, self, "1.2.3", "en", "", r.add); !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	r.check(t, install.StepCopy)
}

func TestUninstallProgressOrder(t *testing.T) {
	sys := installtest.New()
	st := testState(t, "de")
	store := &memStore{sys: sys, st: &st}
	var r stepRecorder
	if err := install.Uninstall(sys, store, nil, r.add); err != nil {
		t.Fatal(err)
	}
	r.check(t, install.UStepService, install.UStepAccess, install.UStepShortcuts, install.UStepEntry)
}

func TestUninstallProgressOnFailure(t *testing.T) {
	sys := installtest.New()
	sys.SetState(install.ServiceStopped)
	boom := errors.New("scm says no")
	sys.Fail("DeleteService", boom)
	st := testState(t, "de")
	store := &memStore{sys: sys, st: &st}
	var r stepRecorder
	if err := install.Uninstall(sys, store, nil, r.add); !errors.Is(err, boom) {
		t.Fatalf("err = %v", err)
	}
	r.check(t, install.UStepService, install.UStepAccess, install.UStepShortcuts, install.UStepEntry)
}
