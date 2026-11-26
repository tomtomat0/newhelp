//go:build windows

package main

import (
	"fmt"

	"golang.org/x/sys/windows/svc"
	"golang.org/x/sys/windows/svc/eventlog"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/install"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/service"
)

// diagEventID is the event ID of the service's own problems in the
// Application event log.
const diagEventID = 1

// runService is the `service` role: the RemoteHelp service, started by the
// service control manager as LocalSystem. Started any other way it does
// nothing (exit code 2).
//
// The client's activity log is activity.log in the data folder, in the
// language the PC was paired in. The service's own problems (a file in the
// data folder that could not be read or written, a pipe that could not be
// made) go to the Application event log under the source "RemoteHelp",
// which lies outside the data folder, so a folder that fails is still
// reported; the source is not registered, so Event Viewer shows each
// message after a note that its description is missing.
func runService() int {
	if ok, err := svc.IsWindowsService(); err != nil || !ok {
		return 2
	}
	logf := func(string, ...any) {}
	if el, err := eventlog.Open(install.ServiceName); err == nil {
		defer el.Close()
		logf = func(format string, args ...any) { el.Warning(diagEventID, fmt.Sprintf(format, args...)) }
	}
	store := device.NewFileStore()
	alog := helper.NewActivityLog(device.DataDir(), serviceLang(store.Load))
	pipes := service.NewPipeTable(service.PipeRegistry())
	d := serviceDeps(store, pipes, alog.Add, logf)
	if err := service.RunService(d, pipes, func() { alog.Close(logCloseWait) }); err != nil {
		logf("the service could not run: %v", err)
		return 1
	}
	return 0
}

// serviceLang is the activity log's language: the one the PC was paired in
// (from load), else the Windows display language.
func serviceLang(load func() (device.State, error)) string {
	if st, err := load(); err == nil && (st.Lang == "de" || st.Lang == "en") {
		return st.Lang
	}
	return i18n.Detect()
}

// serviceDeps are the service's collaborators: store keeps device.json and
// summaries.json, pipes names the session pipes (for the parts' command
// lines), log is the activity log's Add, logf the diagnostic log.
func serviceDeps(store *device.FileStore, pipes *service.PipeTable, log func(string), logf func(string, ...any)) service.Deps {
	sys := install.Windows()
	exec := helper.NewPowerShellExecutor(maxOutput)
	lock := device.NewFileLock(device.DataDir(), "")
	d := service.Deps{
		Store:      store,
		Lock:       lock,
		Summaries:  store,
		NewRelay:   service.NewRelay,
		Sessions:   service.WTSSessions(),
		Launcher:   service.UserLauncher(install.ExePath(sys), pipes.Name),
		Exec:       exec,
		Classify:   helper.NewPowerShellClassifier(),
		SystemInfo: helper.NewSystemInfo(exec),
		Info: func(lang string) proto.Hello {
			h := helper.HostInfo(lang)
			h.User = `NT AUTHORITY\SYSTEM` // scripts run as the service
			return h
		},
		Log:  log,
		Logf: logf,
		// Both turn-off entries and the service (Decision 13's last steps).
		Remove: func() error { return install.RemovePermanent(sys) },
	}
	// Updates (M3b): only with a release key built in. Not a nil pointer in
	// the interface.
	if u := newUpdater(releaseKey, store, sys, lock, serviceLang(store.Load), log, logf); u != nil {
		d.Updater = u
		d.OnRelayReady = u.Confirm
	}
	return d
}
