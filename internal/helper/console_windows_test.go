package helper

import (
	"bytes"
	"context"
	"errors"
	"io"
	"regexp"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
)

func newTestConsole(lang, input string) (*ConsoleUI, *bytes.Buffer) {
	var out bytes.Buffer
	return newConsoleUI(lang, strings.NewReader(input), &out), &out
}

func TestConsoleAskAllow(t *testing.T) {
	tests := []struct {
		lang, input string
		want        bool
	}{
		{"de", "J\r\n", true},
		{"de", "j\n", true},
		{"de", "ja\n", true},
		{"de", " JA \r\n", true},
		{"de", "Ja\n", true},
		{"de", "y\n", true},
		{"de", " Y \n", true},
		{"de", "yes\n", true},
		{"de", "YES\n", true},
		{"de", "n\n", false},
		{"de", "N\r\n", false},
		{"de", "nein\n", false},
		{"de", "Nein\n", false},
		{"de", "no\n", false},
		{"de", "", false}, // EOF
		{"en", "y\n", true},
		{"en", "Y\r\n", true},
		{"en", "yes\n", true},
		{"en", " Yes \n", true},
		{"en", "n\n", false},
		{"en", "no\n", false},
		{"en", "NO\n", false},
		{"en", "", false}, // EOF
		// German answers mean nothing in English: asked again, then EOF.
		{"en", "j\n", false},
		{"en", "ja\n", false},
		{"en", "j\ny\n", true},
		{"en", "nein\nyes\n", true},
	}
	for _, tt := range tests {
		ui, _ := newTestConsole(tt.lang, tt.input)
		if got := ui.AskAllow(context.Background(), "Tom", proto.ModeSupervised); got != tt.want {
			t.Errorf("%s %q: AskAllow = %v, want %v", tt.lang, tt.input, got, tt.want)
		}
	}
}

func TestConsoleAskAllowAsksAgain(t *testing.T) {
	ui, out := newTestConsole("de", "\nvielleicht\n  \nja\n")
	if !ui.AskAllow(context.Background(), "Tom", proto.ModeSupervised) {
		t.Fatal("AskAllow = false, want true after the answer ja")
	}
	if n := strings.Count(out.String(), "Erlauben? [J/N]"); n != 4 {
		t.Fatalf("question asked %d times, want 4 (three unclear answers): %q", n, out)
	}

	ui, out = newTestConsole("en", "maybe\nn\n")
	if ui.AskAllow(context.Background(), "Tom", proto.ModeSupervised) {
		t.Fatal("AskAllow = true, want false after the answer n")
	}
	if n := strings.Count(out.String(), "Allow? [Y/N]"); n != 2 {
		t.Fatalf("question asked %d times, want 2: %q", n, out)
	}
}

// staleInput is a console input whose buffer holds stale keystrokes until it
// is flushed.
type staleInput struct {
	stale, fresh *strings.Reader
	flushed      bool
}

func (s *staleInput) Read(p []byte) (int, error) {
	if s.flushed {
		return s.fresh.Read(p)
	}
	return s.stale.Read(p)
}

func (s *staleInput) flush() { s.flushed = true }

func TestConsoleAskAllowIgnoresStaleInput(t *testing.T) {
	// Enter pressed while the code was shown, then "y" typed at the prompt.
	in := &staleInput{stale: strings.NewReader("\n\nn\n"), fresh: strings.NewReader("y\n")}
	var out bytes.Buffer
	ui := newConsoleUI("en", in, &out)
	ui.flushInput = in.flush
	if !ui.AskAllow(context.Background(), "Tom", proto.ModeSupervised) {
		t.Fatal("AskAllow used input typed before the question")
	}
	if !in.flushed {
		t.Fatal("input not flushed before asking")
	}
}

func TestConsoleAskAllowCancelled(t *testing.T) {
	pr, pw := io.Pipe() // nobody answers
	defer pw.Close()
	ui := newConsoleUI("en", pr, io.Discard)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan bool, 1)
	go func() { done <- ui.AskAllow(ctx, "Tom", proto.ModeSupervised) }()
	cancel()
	select {
	case allow := <-done:
		if allow {
			t.Fatal("AskAllow = true after ctx ended")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("AskAllow did not return when ctx ended")
	}
}

func TestConsoleNoScreenView(t *testing.T) {
	ui, _ := newTestConsole("en", "y\n")
	if ui.ScreenViewOn() {
		t.Fatal("ScreenViewOn = true")
	}
	if ui.AskScreenView(context.Background(), "Tom", "Bitte") {
		t.Fatal("AskScreenView = true")
	}
	if ui.ScreenViewOn() {
		t.Fatal("ScreenViewOn = true after AskScreenView")
	}
}

func TestConsoleWaitEnterIgnoresStaleInput(t *testing.T) {
	in := &staleInput{stale: strings.NewReader("\n"), fresh: strings.NewReader("")}
	var out bytes.Buffer
	ui := newConsoleUI("en", in, &out)
	ui.flushInput = in.flush
	ui.WaitEnter()
	if !in.flushed {
		t.Fatal("input not flushed before waiting for Enter")
	}
}

func TestConsoleAskAllowText(t *testing.T) {
	ui, out := newTestConsole("de", "j\n")
	ui.AskAllow(context.Background(), "Tom", proto.ModeAuto)
	if want := "Tom möchte sich mit diesem PC verbinden (automatisch – Änderungen ohne Rückfrage). Erlauben? [J/N]"; !strings.Contains(out.String(), want) {
		t.Fatalf("output %q lacks %q", out, want)
	}
	ui, out = newTestConsole("en", "y\n")
	ui.AskAllow(context.Background(), "Tom", proto.ModeSupervised)
	if want := "Tom wants to connect to this PC (changes need approval). Allow? [Y/N]"; !strings.Contains(out.String(), want) {
		t.Fatalf("output %q lacks %q", out, want)
	}
}

func TestConsoleShowCode(t *testing.T) {
	ui, out := newTestConsole("de", "")
	ui.ShowCode("4829 1355")
	first := out.String()
	for _, want := range []string{"Ihr Code:", "4829 1355", "Lesen Sie diesen Code Ihrem Helfer vor."} {
		if !strings.Contains(first, want) {
			t.Errorf("first code output %q lacks %q", first, want)
		}
	}
	if strings.Contains(first, "nicht funktioniert") {
		t.Errorf("first code output says the code failed: %q", first)
	}
	out.Reset()
	ui.ShowCode("1234 5678")
	second := out.String()
	for _, want := range []string{"Der Code hat nicht funktioniert. Neuer Code:", "1234 5678"} {
		if !strings.Contains(second, want) {
			t.Errorf("second code output %q lacks %q", second, want)
		}
	}
}

func TestConsoleActivityAndEnded(t *testing.T) {
	ui, out := newTestConsole("de", "")
	ui.Activity(ActConnected, "Tom")
	ui.Activity(ActRanReadOnly, "Get-Service")
	ui.Activity(ActRanChange, "Restart-Service Spooler")
	ui.Activity(ActApprovalAsked, "Remove-Item x")
	ui.Activity(ActEnded, "done")
	ui.Ended("done")
	got := out.String()
	for _, want := range []string{
		"Verbunden: Tom. Schließen Sie dieses Fenster, um die Sitzung zu beenden.",
		"Geprüft: Get-Service",
		"Geändert: Restart-Service Spooler",
		"Freigabe angefragt: Remove-Item x",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("output %q lacks %q", got, want)
		}
	}
	if n := strings.Count(got, "Sitzung beendet."); n != 1 {
		t.Errorf("ending printed %d times in %q", n, got)
	}
	if !ui.HasEnded() {
		t.Error("HasEnded = false after Ended")
	}
}

func TestHostInfo(t *testing.T) {
	info := HostInfo("de")
	if info.Computer == "" {
		t.Error("no computer name")
	}
	if !strings.Contains(info.User, `\`) {
		t.Errorf("User = %q, want DOMAIN\\user", info.User)
	}
	if !regexp.MustCompile(`^\d+\.\d+\.\d+$`).MatchString(info.OSVersion) {
		t.Errorf("OSVersion = %q", info.OSVersion)
	}
	if info.Lang != "de" {
		t.Errorf("Lang = %q", info.Lang)
	}
}

func TestConsoleWaitRetry(t *testing.T) {
	in := &staleInput{stale: strings.NewReader("\n"), fresh: strings.NewReader("\n")}
	var out bytes.Buffer
	ui := newConsoleUI("de", in, &out)
	ui.flushInput = in.flush
	if err := ui.WaitRetry(context.Background()); err != nil {
		t.Fatalf("WaitRetry = %v", err)
	}
	if !in.flushed {
		t.Fatal("input not flushed before waiting for Enter")
	}
	want := "Mehrere Verbindungsversuche sind fehlgeschlagen. Drücken Sie die Eingabetaste für einen neuen Code."
	if !strings.Contains(out.String(), want) {
		t.Fatalf("output %q lacks %q", out.String(), want)
	}

	ui, out2 := newTestConsole("en", "")
	if err := ui.WaitRetry(context.Background()); err == nil {
		t.Fatal("WaitRetry at end of input = nil, want an error")
	}
	if want := "Several connection attempts failed. Press Enter for a new code."; !strings.Contains(out2.String(), want) {
		t.Fatalf("output %q lacks %q", out2.String(), want)
	}

	pr, pw := io.Pipe() // nobody presses Enter
	defer pw.Close()
	ui = newConsoleUI("en", pr, io.Discard)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := ui.WaitRetry(ctx); !errors.Is(err, context.Canceled) {
		t.Fatalf("WaitRetry with a cancelled context = %v", err)
	}
}

func TestConsoleActivityRanInAutoMode(t *testing.T) {
	for _, tc := range []struct {
		lang      string
		mode      proto.Mode
		want, not string
	}{
		{"de", proto.ModeAuto, "Ausgeführt: Get-Service", "Geändert"},
		{"en", proto.ModeAuto, "Ran: Get-Service", "Changed"},
		{"de", proto.ModeSupervised, "Geändert: Get-Service", "Ausgeführt"},
		{"en", proto.ModeSupervised, "Changed: Get-Service", "Ran:"},
	} {
		ui, out := newTestConsole(tc.lang, "y\n")
		ui.AskAllow(context.Background(), "Tom", tc.mode)
		ui.Activity(ActRanChange, "Get-Service")
		if got := out.String(); !strings.Contains(got, tc.want) || strings.Contains(got, tc.not) {
			t.Errorf("%s %s: output %q, want %q and no %q", tc.lang, tc.mode, got, tc.want, tc.not)
		}
	}
}

func TestConsoleActivityNewKinds(t *testing.T) {
	ui, out := newTestConsole("de", "")
	ui.Activity(ActReadFile, `C:\Users\a.txt`)
	ui.Activity(ActListDir, `C:\Users`)
	ui.Activity(ActWroteFile, "Einstellungen speichern")
	ui.Activity(ActScreenshot, "")
	ui.Activity(ActSystemInfo, "Geräte prüfen")
	ui.Activity(ActScreenViewAsked, "")
	got := out.String()
	for _, want := range []string{
		`Datei gelesen: C:\Users\a.txt` + "\n",
		`Ordner angesehen: C:\Users` + "\n",
		"Datei geändert: Einstellungen speichern\n",
		"Bildschirmfoto aufgenommen\n",
		"Systeminformationen gelesen: Geräte prüfen\n",
		"Bitte um Bildschirmansicht\n",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("output %q lacks %q", got, want)
		}
	}
}

// TestConsoleAskAllowSupporterLeft: when the question is closed because the
// supporter left (or the helper is closing), the helpee is told the session
// is over instead of being left at the question.
func TestConsoleAskAllowSupporterLeft(t *testing.T) {
	pr, pw := io.Pipe() // nobody answers
	defer pw.Close()
	var out syncBuffer
	ui := newConsoleUI("en", pr, &out)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan bool, 1)
	go func() { done <- ui.AskAllow(ctx, "Tom", proto.ModeSupervised) }()
	cancel()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("AskAllow did not return when ctx ended")
	}
	if got := out.String(); !strings.Contains(got, "Session ended.") {
		t.Fatalf("output %q does not say the session ended", got)
	}
}

// TestConsoleSupporterNameCut: the supporter's name is made printable and
// cut to 80 characters in the question and the activity log.
func TestConsoleSupporterNameCut(t *testing.T) {
	name := "Tom\x1b[2J\u202e" + strings.Repeat("x", 200)
	ui, out := newTestConsole("en", "y\n")
	ui.AskAllow(context.Background(), name, proto.ModeSupervised)
	ui.Activity(ActConnected, name)
	got := out.String()
	if strings.ContainsAny(got, "\x1b\u202e") {
		t.Errorf("output has control characters: %q", got)
	}
	if strings.Contains(got, strings.Repeat("x", 78)) {
		t.Errorf("name not cut to 80 characters: %q", got)
	}
}

// syncBuffer is a bytes.Buffer safe for one writer and one reader.
type syncBuffer struct {
	mu sync.Mutex
	b  bytes.Buffer
}

func (s *syncBuffer) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.b.Write(p)
}

func (s *syncBuffer) String() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.b.String()
}

// TestConsoleUIModeChanged: after the switch to Supervised, the console
// prints the line saying so and a change is reported as a change.
func TestConsoleUIModeChanged(t *testing.T) {
	var out strings.Builder
	u := newConsoleUI("en", strings.NewReader("y\n"), &out)
	if !u.AskAllow(context.Background(), "Tom", proto.ModeAuto) {
		t.Fatal("not allowed")
	}
	u.Activity(ActStopped, "")
	u.Activity(ActModeSupervised, "")
	u.ModeChanged(proto.ModeSupervised)
	u.Activity(ActRanChange, "Restart-Service Spooler")
	for _, want := range []string{"  Stopped by the supporter\n", "  Changes now need the supporter's approval\n", "  Changed: Restart-Service Spooler\n"} {
		if !strings.Contains(out.String(), want) {
			t.Errorf("output %q lacks %q", out.String(), want)
		}
	}
}
