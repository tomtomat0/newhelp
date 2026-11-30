package i18n

import "testing"

// TestI18nNewKeys: the setup window's texts, exactly as the plan lists them.
func TestI18nNewKeys(t *testing.T) {
	rows := []struct{ key, en, de string }{
		{"start_sub", "What would you like to do?", "Was möchten Sie tun?"},
		{"start_help", "Get help now", "Jetzt Hilfe bekommen"},
		{"start_help_desc", "Your supporter connects to this PC once.", "Ihr Helfer verbindet sich einmalig mit diesem PC."},
		{"start_install", "Install on this PC", "Auf diesem PC installieren"},
		{"start_install_desc", "For ongoing support.", "Für dauerhafte Betreuung."},
		{"version", "Version %s", "Version %s"},
		{"cancel", "Cancel", "Abbrechen"},
		{"close", "Close", "Schließen"},
		{"try_again", "Try again", "Erneut versuchen"},
		{"inst_title", "Install RemoteHelp", "RemoteHelp installieren"},
		{"inst_text", "RemoteHelp will be installed in Program Files and added to the Start menu. Installing alone gives nobody access to this PC.", "RemoteHelp wird unter „Programme“ installiert und im Startmenü eingetragen. Die Installation allein gibt niemandem Zugriff auf diesen PC."},
		{"inst_location", "Location: %s", "Ort: %s"},
		{"inst_button", "Install", "Installieren"},
		{"inst_running", "Installing…", "Wird installiert …"},
		{"inst_step_copy", "Copy the program", "Programm kopieren"},
		{"inst_step_shortcut", "Add to the Start menu", "Im Startmenü eintragen"},
		{"inst_step_entry", "Register in Apps & features", "In „Apps & Features“ eintragen"},
		{"inst_done_title", "RemoteHelp is installed", "RemoteHelp ist installiert"},
		{"open_app", "Open RemoteHelp", "RemoteHelp öffnen"},
		{"inst_failed_title", "Installation failed", "Installation fehlgeschlagen"},
		{"uninst_title", "Remove RemoteHelp", "RemoteHelp entfernen"},
		{"uninst_text", "RemoteHelp and permanent access will be removed from this PC. The activity log stays.", "RemoteHelp und der dauerhafte Zugang werden von diesem PC entfernt. Das Aktivitätsprotokoll bleibt erhalten."},
		{"uninst_button", "Remove", "Entfernen"},
		{"uninst_running", "Removing…", "Wird entfernt …"},
		{"uninst_step_service", "Stop the background service", "Hintergrunddienst beenden"},
		{"uninst_step_access", "Turn off permanent access", "Dauerhaften Zugang ausschalten"},
		{"uninst_step_shortcuts", "Remove Start menu entries", "Startmenü-Einträge entfernen"},
		{"uninst_step_entry", "Remove from Apps & features", "Aus „Apps & Features“ entfernen"},
		{"uninst_done_title", "RemoteHelp was removed", "RemoteHelp wurde entfernt"},
		{"uninst_failed_title", "Removal incomplete", "Entfernen unvollständig"},
	}
	for _, r := range rows {
		for lang, want := range map[string]string{"en": r.en, "de": r.de} {
			got, ok := messages[lang][r.key]
			if !ok {
				t.Errorf("%s: key %q missing", lang, r.key)
			} else if got != want {
				t.Errorf("%s %q = %q, want %q", lang, r.key, got, want)
			}
		}
	}
}
