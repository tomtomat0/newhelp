// Package i18n holds the German and English text the helpee sees.
package i18n

// messages maps language to key to text. Texts with placeholders are
// fmt.Sprintf formats; both languages use the same placeholders.
var messages = map[string]map[string]string{
	"en": {
		"code_title":        "Your code:",
		"code_hint":         "Read this code to your supporter.",
		"wrong_code":        "That code didn't work. New code:",
		"connecting":        "Connecting to RemoteHelp...",
		"allow_q":           "%s wants to connect to this PC (%s). Allow? [Y/N]",
		"mode_supervised":   "changes need approval",
		"mode_auto":         "automatic",
		"connected":         "Connected: %s. Close this window to end the session.",
		"act_readonly":      "Checked: %s",
		"act_change":        "Changed: %s",
		"act_ran":           "Ran: %s",
		"act_approval":      "Approval requested: %s",
		"act_read_file":     "Read file: %s",
		"act_list_dir":      "Looked at folder: %s",
		"act_wrote_file":    "Changed file: %s",
		"act_screenshot":    "Took a screenshot",
		"act_system_info":   "Read system information",
		"act_screen_asked":  "Asked to see your screen",
		"denied":            "You did not allow the connection.",
		"ended":             "Session ended.",
		"error":             "Something went wrong: %v",
		"press_enter":       "Press Enter to close this window.",
		"admin_needed":      "RemoteHelp needs administrator rights. Please click Yes.",
		"retry_wait":        "Several connection attempts failed. Press Enter for a new code.",
		"smartscreen_hint":  "If Windows shows \"Windows protected your PC\", click \"More info\" and then \"Run anyway\".",
		"banner_idle":       "Not connected",
		"banner_connected":  "Connected: %s – %s",
		"allow_prompt":      "%s wants to connect to this PC (%s). Allow?",
		"screen_prompt":     "%s asks to see your screen. Allow?",
		"btn_allow":         "Allow",
		"btn_deny":          "Deny",
		"screen_toggle":     "Allow screen view",
		"activity":          "Activity",
		"btn_end":           "End session",
		"btn_close":         "Close",
		"retry_click":       "Several connection attempts failed. Click \"New code\".",
		"btn_new_code":      "New code",
		"tray_tip":          "RemoteHelp – connected: %s",
		"admin_retry":       "Start RemoteHelp again and click Yes when Windows asks.",
		"title_no_admin":    "RemoteHelp (without administrator rights)",
		"relay_unreachable": "RemoteHelp could not reach its server. Please check the internet connection and try again.",
		"error_generic":     "Something went wrong. Please close RemoteHelp and start it again.",
		"ending":            "Ending the session…",
	},
	"de": {
		"code_title":        "Ihr Code:",
		"code_hint":         "Lesen Sie diesen Code Ihrem Helfer vor.",
		"wrong_code":        "Der Code hat nicht funktioniert. Neuer Code:",
		"connecting":        "Verbindung zu RemoteHelp wird hergestellt...",
		"allow_q":           "%s möchte sich mit diesem PC verbinden (%s). Erlauben? [J/N]",
		"mode_supervised":   "Änderungen nur mit Freigabe",
		"mode_auto":         "automatisch",
		"connected":         "Verbunden: %s. Schließen Sie dieses Fenster, um die Sitzung zu beenden.",
		"act_readonly":      "Geprüft: %s",
		"act_change":        "Geändert: %s",
		"act_ran":           "Ausgeführt: %s",
		"act_approval":      "Freigabe angefragt: %s",
		"act_read_file":     "Datei gelesen: %s",
		"act_list_dir":      "Ordner angesehen: %s",
		"act_wrote_file":    "Datei geändert: %s",
		"act_screenshot":    "Bildschirmfoto aufgenommen",
		"act_system_info":   "Systeminformationen gelesen",
		"act_screen_asked":  "Bitte um Bildschirmansicht",
		"denied":            "Sie haben die Verbindung nicht erlaubt.",
		"ended":             "Sitzung beendet.",
		"error":             "Es ist ein Fehler aufgetreten: %v",
		"press_enter":       "Drücken Sie die Eingabetaste, um dieses Fenster zu schließen.",
		"admin_needed":      "RemoteHelp benötigt Administratorrechte. Bitte klicken Sie auf Ja.",
		"retry_wait":        "Mehrere Verbindungsversuche sind fehlgeschlagen. Drücken Sie die Eingabetaste für einen neuen Code.",
		"smartscreen_hint":  "Falls Windows „Der Computer wurde durch Windows geschützt“ anzeigt, klicken Sie auf „Weitere Informationen“ und dann auf „Trotzdem ausführen“.",
		"banner_idle":       "Nicht verbunden",
		"banner_connected":  "Verbunden: %s – %s",
		"allow_prompt":      "%s möchte sich mit diesem PC verbinden (%s). Erlauben?",
		"screen_prompt":     "%s möchte Ihren Bildschirm sehen. Erlauben?",
		"btn_allow":         "Erlauben",
		"btn_deny":          "Ablehnen",
		"screen_toggle":     "Bildschirmansicht erlauben",
		"activity":          "Aktivität",
		"btn_end":           "Sitzung beenden",
		"btn_close":         "Schließen",
		"retry_click":       "Mehrere Verbindungsversuche sind fehlgeschlagen. Klicken Sie auf „Neuer Code“.",
		"btn_new_code":      "Neuer Code",
		"tray_tip":          "RemoteHelp – verbunden: %s",
		"admin_retry":       "Starten Sie RemoteHelp erneut und klicken Sie auf Ja, wenn Windows fragt.",
		"title_no_admin":    "RemoteHelp (ohne Administratorrechte)",
		"relay_unreachable": "RemoteHelp konnte seinen Server nicht erreichen. Bitte prüfen Sie die Internetverbindung und versuchen Sie es erneut.",
		"error_generic":     "Es ist ein Fehler aufgetreten. Bitte schließen Sie RemoteHelp und starten Sie es erneut.",
		"ending":            "Sitzung wird beendet…",
	},
}

// T returns the text for key in lang ("de" or "en"). A language or key
// without a text falls back to English, then to the key itself.
func T(lang, key string) string {
	if s, ok := messages[lang][key]; ok {
		return s
	}
	if s, ok := messages["en"][key]; ok {
		return s
	}
	return key
}
