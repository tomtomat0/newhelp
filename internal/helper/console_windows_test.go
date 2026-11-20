package helper

import (
	"bytes"
	"regexp"
	"strings"
	"testing"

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
		{"de", "y\n", true},
		{"de", " Y \n", true},
		{"de", "n\n", false},
		{"de", "ja\n", false},
		{"de", "", false}, // EOF
		{"en", "y\n", true},
		{"en", "Y\r\n", true},
		{"en", "j\n", false},
		{"en", "n\n", false},
	}
	for _, tt := range tests {
		ui, _ := newTestConsole(tt.lang, tt.input)
		if got := ui.AskAllow("Tom", proto.ModeSupervised); got != tt.want {
			t.Errorf("%s %q: AskAllow = %v, want %v", tt.lang, tt.input, got, tt.want)
		}
	}
}

func TestConsoleAskAllowText(t *testing.T) {
	ui, out := newTestConsole("de", "j\n")
	ui.AskAllow("Tom", proto.ModeAuto)
	if want := "Tom möchte sich mit diesem PC verbinden (automatisch). Erlauben? [J/N]"; !strings.Contains(out.String(), want) {
		t.Fatalf("output %q lacks %q", out, want)
	}
	ui, out = newTestConsole("en", "y\n")
	ui.AskAllow("Tom", proto.ModeSupervised)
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
