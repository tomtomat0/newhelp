package helper

import (
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// TestActivityLogFile: each line is appended with the date and time, the
// folder is made if needed, and the file is rotated to activity.log.1 once
// it would grow past its cap.
func TestActivityLogFile(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "RemoteHelp")
	l := NewActivityLog(dir)
	now := time.Date(2026, 11, 25, 9, 30, 5, 0, time.Local)
	l.now = func() time.Time { return now }
	l.Add("Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).")
	l.Add("Geprüft: Drucker")
	b, err := os.ReadFile(filepath.Join(dir, "activity.log"))
	if err != nil {
		t.Fatal(err)
	}
	want := "2026-11-25 09:30:05  Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).\r\n" +
		"2026-11-25 09:30:05  Geprüft: Drucker\r\n"
	if string(b) != want {
		t.Fatalf("log = %q, want %q", b, want)
	}

	// Rotation: the old file becomes activity.log.1 (replacing an older one).
	l.max = int64(len(want)) + 10
	l.Add("Datei gelesen: C:\\x")
	old, err := os.ReadFile(filepath.Join(dir, "activity.log.1"))
	if err != nil || string(old) != want {
		t.Fatalf("activity.log.1 = %q, %v; want the first two lines", old, err)
	}
	b, _ = os.ReadFile(filepath.Join(dir, "activity.log"))
	if string(b) != "2026-11-25 09:30:05  Datei gelesen: C:\\x\r\n" {
		t.Fatalf("log after rotation = %q", b)
	}
	l.max = 50
	l.Add(strings.Repeat("x", 20))
	if old, _ := os.ReadFile(filepath.Join(dir, "activity.log.1")); !strings.Contains(string(old), "Datei gelesen") || strings.Contains(string(old), "Drucker") {
		t.Fatalf("second rotation: activity.log.1 = %q, want only the line after the first rotation", old)
	}
}

// TestActivityLogFailureIsHarmless: a log that cannot be written (its
// folder is a file) does nothing, and a nil log too.
func TestActivityLogFailureIsHarmless(t *testing.T) {
	file := filepath.Join(t.TempDir(), "file")
	if err := os.WriteFile(file, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	NewActivityLog(file).Add("line") // must not panic
	var l *ActivityLog
	l.Add("line")
}

// TestActivityLogDir: the log lives in %ProgramData%\RemoteHelp.
func TestActivityLogDir(t *testing.T) {
	t.Setenv("ProgramData", `D:\Data`)
	if got := ActivityLogDir(); got != filepath.Join(`D:\Data`, "RemoteHelp") {
		t.Fatalf("ActivityLogDir = %q", got)
	}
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
