package i18n

import (
	"strings"
	"testing"
)

func TestT(t *testing.T) {
	tests := []struct{ lang, key, want string }{
		{"de", "code_title", "Ihr Code:"},
		{"en", "code_title", "Your code:"},
		{"fr", "code_title", "Your code:"},
		{"", "ended", "Session ended."},
		{"de", "ended", "Sitzung beendet."},
		{"de", "no_such_key", "no_such_key"},
		{"en", "no_such_key", "no_such_key"},
	}
	for _, tt := range tests {
		if got := T(tt.lang, tt.key); got != tt.want {
			t.Errorf("T(%q, %q) = %q, want %q", tt.lang, tt.key, got, tt.want)
		}
	}
}

func TestAllKeysTranslated(t *testing.T) {
	en, de := messages["en"], messages["de"]
	if len(en) == 0 {
		t.Fatal("no English messages")
	}
	for k := range en {
		if de[k] == "" {
			t.Errorf("key %q has no German text", k)
		}
	}
	for k := range de {
		if en[k] == "" {
			t.Errorf("key %q has no English text", k)
		}
	}
	// Placeholders must match so a translation can't break fmt.Sprintf.
	for k, e := range en {
		if strings.Count(e, "%") != strings.Count(de[k], "%") {
			t.Errorf("key %q: placeholders differ: %q vs %q", k, e, de[k])
		}
	}
}

func TestBriefStrings(t *testing.T) {
	want := map[string][2]string{
		"code_title":      {"Your code:", "Ihr Code:"},
		"code_hint":       {"Read this code to your supporter.", "Lesen Sie diesen Code Ihrem Helfer vor."},
		"allow_q":         {"%s wants to connect to this PC (%s). Allow? [Y/N]", "%s möchte sich mit diesem PC verbinden (%s). Erlauben? [J/N]"},
		"mode_supervised": {"changes need approval", "Änderungen nur mit Freigabe"},
		"mode_auto":       {"automatic – changes without asking", "automatisch – Änderungen ohne Rückfrage"},
		"banner_auto":     {"changes without asking", "Änderungen ohne Rückfrage"},
		"connected": {"Connected: %s. Click \"End session\" to end it.",
			"Verbunden: %s. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden."},
		"connected_console": {"Connected: %s. Close this window to end the session.",
			"Verbunden: %s. Schließen Sie dieses Fenster, um die Sitzung zu beenden."},
		"screen_prompt_note": {"%s asks to see your screen: %s. Allow?", "%s möchte Ihren Bildschirm sehen: %s. Erlauben?"},
		"log_started":        {"Session started with %s (%s).", "Sitzung mit %s begonnen (%s)."},
		"log_ended":          {"Session with %s ended.", "Sitzung mit %s beendet."},
		"log_dropped":        {"(%d lines were not recorded)", "(%d Zeilen wurden nicht aufgezeichnet)"},
		"act_readonly":       {"Checked: %s", "Geprüft: %s"},
		"act_change":         {"Changed: %s", "Geändert: %s"},
		"act_ran":            {"Ran: %s", "Ausgeführt: %s"},
		"ended":              {"Session ended.", "Sitzung beendet."},
		"wrong_code":         {"That code didn't work. New code:", "Der Code hat nicht funktioniert. Neuer Code:"},
		"admin_needed":       {"RemoteHelp needs administrator rights. Please click Yes.", "RemoteHelp benötigt Administratorrechte. Bitte klicken Sie auf Ja."},
		"retry_wait": {"Several connection attempts failed. Press Enter for a new code.",
			"Mehrere Verbindungsversuche sind fehlgeschlagen. Drücken Sie die Eingabetaste für einen neuen Code."},
		"act_read_file":    {"Read file: %s", "Datei gelesen: %s"},
		"act_list_dir":     {"Looked at folder: %s", "Ordner angesehen: %s"},
		"act_wrote_file":   {"Changed file: %s", "Datei geändert: %s"},
		"act_screenshot":   {"Took a screenshot", "Bildschirmfoto aufgenommen"},
		"act_system_info":  {"Read system information", "Systeminformationen gelesen"},
		"act_screen_asked": {"Asked to see your screen", "Bitte um Bildschirmansicht"},
		"banner_idle":      {"Not connected", "Nicht verbunden"},
		"banner_connected": {"Connected: %s – %s", "Verbunden: %s – %s"},
		"allow_prompt":     {"%s wants to connect to this PC (%s). Allow?", "%s möchte sich mit diesem PC verbinden (%s). Erlauben?"},
		"screen_prompt":    {"%s asks to see your screen. Allow?", "%s möchte Ihren Bildschirm sehen. Erlauben?"},
		"btn_allow":        {"Allow", "Erlauben"},
		"btn_deny":         {"Deny", "Ablehnen"},
		"screen_toggle":    {"Allow screen view", "Bildschirmansicht erlauben"},
		"activity":         {"Activity", "Aktivität"},
		"btn_end":          {"End session", "Sitzung beenden"},
		"btn_close":        {"Close", "Schließen"},
		"retry_click": {"Several connection attempts failed. Click \"New code\".",
			"Mehrere Verbindungsversuche sind fehlgeschlagen. Klicken Sie auf „Neuer Code“."},
		"btn_new_code": {"New code", "Neuer Code"},
		"tray_tip":     {"RemoteHelp – connected: %s", "RemoteHelp – verbunden: %s"},
		"relay_unreachable": {"RemoteHelp could not reach its server. Please check the internet connection and try again.",
			"RemoteHelp konnte seinen Server nicht erreichen. Bitte prüfen Sie die Internetverbindung und versuchen Sie es erneut."},
		"error_generic": {"Something went wrong. Please close RemoteHelp and start it again.",
			"Es ist ein Fehler aufgetreten. Bitte schließen Sie RemoteHelp und starten Sie es erneut."},
		"ending": {"Ending the session…", "Sitzung wird beendet…"},
		"installed": {"RemoteHelp is installed. You find it in the Start menu.",
			"RemoteHelp ist installiert. Sie finden es im Startmenü."},
		"uninstalled": {"RemoteHelp was removed. The activity log stays in %s.",
			"RemoteHelp wurde entfernt. Das Aktivitätsprotokoll bleibt in %s."},
		"install_failed":    {"RemoteHelp could not be installed: %v", "RemoteHelp konnte nicht installiert werden: %v"},
		"turn_off_shortcut": {"RemoteHelp – Turn off access", "RemoteHelp – Zugriff beenden"},
		"act_permanent_off": {"Permanent access turned off", "Dauerhafter Zugang ausgeschaltet"},
	}
	for k, w := range want {
		if got := T("en", k); got != w[0] {
			t.Errorf("en %s = %q, want %q", k, got, w[0])
		}
		if got := T("de", k); got != w[1] {
			t.Errorf("de %s = %q, want %q", k, got, w[1])
		}
	}
}

// TestSessionPartStrings: the session part's texts, as the M3a plan gives
// them.
func TestSessionPartStrings(t *testing.T) {
	want := map[string][2]string{
		"tray_permanent":      {"RemoteHelp: %s can connect to this PC.", "RemoteHelp: %s kann sich mit diesem PC verbinden."},
		"tray_connected_perm": {"RemoteHelp: %s is connected", "RemoteHelp: %s ist verbunden"},
		"menu_activity":       {"Show activity", "Aktivität anzeigen"},
		"menu_turn_off":       {"Turn off permanent access", "Dauerhaften Zugang ausschalten"},
		"menu_end":            {"End session", "Sitzung beenden"},
		"banner_permanent":    {"● %s is connected – %s", "● %s ist verbunden – %s"},
		"end_confirm":         {"End the session with %s?", "Sitzung mit %s beenden?"},
		"btn_end_turn_off":    {"End and turn off permanent access", "Beenden und dauerhaften Zugang ausschalten"},
		"btn_cancel":          {"Cancel", "Abbrechen"},
		"btn_ok":              {"OK", "OK"},
		"summary_title":       {"While you were away", "Während Sie nicht da waren"},
		"summary_head": {"%s was connected to this PC from %s to %s. This was done:",
			"%s war von %s bis %s mit diesem PC verbunden. Das wurde gemacht:"},
		"turn_off_q": {"Turn off permanent access for %s? %s will no longer be able to connect to this PC without you.",
			"Dauerhaften Zugang für %s ausschalten? %s kann sich dann nicht mehr ohne Sie mit diesem PC verbinden."},
		"turn_off_done": {"Permanent access is off.", "Der dauerhafte Zugang ist ausgeschaltet."},
		"turn_off_none": {"Permanent access is not on.", "Der dauerhafte Zugang ist nicht eingeschaltet."},
		"turn_off_failed": {"RemoteHelp is not responding. Try again in a minute.",
			"RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."},
		"end_failed": {"The session could not be ended: RemoteHelp is not responding. Try again in a minute.",
			"Die Sitzung konnte nicht beendet werden: RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."},
		"screen_failed": {"Screen view could not be switched: RemoteHelp is not responding. Try again in a minute.",
			"Die Bildschirmansicht konnte nicht umgeschaltet werden: RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."},
	}
	for k, w := range want {
		if got := T("en", k); got != w[0] {
			t.Errorf("en %s = %q, want %q", k, got, w[0])
		}
		if got := T("de", k); got != w[1] {
			t.Errorf("de %s = %q, want %q", k, got, w[1])
		}
	}
}

func TestTf(t *testing.T) {
	if got := Tf("de", "end_confirm", "Tom"); got != "Sitzung mit Tom beenden?" {
		t.Errorf("Tf = %q", got)
	}
	if got := Tf("en", "btn_ok"); got != "OK" {
		t.Errorf("Tf without args = %q", got)
	}
	if got := Tf("en", "act_screenshot"); got != T("en", "act_screenshot") {
		t.Errorf("Tf without args = %q", got)
	}
}

// TestServiceFailedStrings: the session part's fallback texts, for when it
// cannot reach the service although it is installed (wording for owner
// sign-off).
func TestServiceFailedStrings(t *testing.T) {
	for _, k := range []string{"tray_service_failed", "menu_details", "service_failed_info", "turn_off_unreachable",
		"conn_wrong_server", "conn_no_pipe", "conn_failed"} {
		for _, lang := range []string{"en", "de"} {
			if got := T(lang, k); got == "" || got == k {
				t.Errorf("%s %s missing", lang, k)
			}
		}
	}
	// The tray tooltip has room for 127 characters.
	for _, lang := range []string{"en", "de"} {
		if n := len([]rune(T(lang, "tray_service_failed"))); n > 127 {
			t.Errorf("%s tray_service_failed is %d characters", lang, n)
		}
	}
	if got := T("en", "tray_service_failed"); got != "RemoteHelp: permanent access may be on; the connection to the service failed." {
		t.Errorf("en tray_service_failed = %q", got)
	}
	if got := T("de", "tray_service_failed"); got != "RemoteHelp: Der dauerhafte Zugang ist vielleicht an; die Verbindung zum Dienst ist fehlgeschlagen." {
		t.Errorf("de tray_service_failed = %q", got)
	}
}
