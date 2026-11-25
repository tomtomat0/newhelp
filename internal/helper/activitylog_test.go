package helper

import (
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// TestActivityLogDir: the log lives in %ProgramData%\RemoteHelp.
func TestActivityLogDir(t *testing.T) {
	t.Setenv("ProgramData", `D:\Data`)
	if got := ActivityLogDir(); got != filepath.Join(`D:\Data`, "RemoteHelp") {
		t.Fatalf("ActivityLogDir = %q", got)
	}
}

// TestActivityLogNil: a nil log writes nothing and does not panic.
func TestActivityLogNil(t *testing.T) {
	var l *ActivityLog
	l.Add("line")
}

// lineLog collects Deps.Log lines.
type lineLog struct {
	mu    sync.Mutex
	lines []string
}

func (l *lineLog) Add(s string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.lines = append(l.lines, s)
}

func (l *lineLog) Lines() []string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return append([]string(nil), l.lines...)
}

// TestServeWritesActivityLog: Serve logs the session's start and end with
// the supporter's name and every activity line, in the helpee's language
// (from Info.Lang), as the window shows them.
func TestServeWritesActivityLog(t *testing.T) {
	log := &lineLog{}
	h := startedDeps(t, proto.ModeAuto, func(d *Deps) { d.Log = log.Add })
	h.run("r1", "Get-Printer", 0, "")
	h.recvType(proto.TResult, "r1", nil)
	h.send(proto.TSetMode, "m1", proto.SetMode{Mode: proto.ModeSupervised})
	h.recvType(proto.TModeSet, "m1", nil)
	h.send(proto.TReadFile, "f1", proto.ReadFile{Path: `C:\nope\x.txt`, Note: "Logdatei lesen"})
	h.recvType(proto.TError, "f1", nil)
	h.send(proto.TEnd, "", proto.End{})
	if err := h.wait(); err != nil {
		t.Fatal(err)
	}
	want := []string{
		"Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).",
		"Ausgeführt: Get-Printer",
		"Änderungen brauchen jetzt die Freigabe des Helfers",
		"Datei gelesen: Logdatei lesen",
		"Sitzung mit Tom beendet.",
	}
	if got := log.Lines(); strings.Join(got, "\n") != strings.Join(want, "\n") {
		t.Fatalf("log lines\n%q\nwant\n%q", got, want)
	}
}
