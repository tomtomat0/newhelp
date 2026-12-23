//! The German and English text the helpee sees.
//!
//! Texts with placeholders use `%s`, `%d` or `%v`, filled in order by [`tf`];
//! both languages have the same placeholders.

use std::fmt::Display;

/// The text for `key` in `lang` ("de" or "en"). A language or key without a
/// text falls back to English, then to the key itself. On Linux the texts that
/// name something of Windows are other ones.
pub fn t<'a>(lang: &str, key: &'a str) -> &'a str {
    text(lang, key, cfg!(not(windows)))
}

fn text<'a>(lang: &str, key: &'a str, linux: bool) -> &'a str {
    let find = |m: Texts| m.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let find = |ours: Texts, all| find(ours).filter(|_| linux).or_else(|| find(all));
    if lang == "de" {
        if let Some(s) = find(LINUX_DE, DE) {
            return s;
        }
    }
    find(LINUX_EN, EN).unwrap_or(key)
}

/// [`t`] with its placeholders (`%s`, `%d`, `%v`) replaced by `args` in order.
pub fn tf(lang: &str, key: &str, args: &[&dyn Display]) -> String {
    let mut out = String::new();
    let mut rest = t(lang, key);
    let mut args = args.iter();
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match rest.as_bytes().get(1) {
            Some(b's' | b'd' | b'v') => {
                if let Some(a) = args.next() {
                    out.push_str(&a.to_string());
                }
                rest = &rest[2..];
            }
            _ => {
                out.push('%');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// "de" if the Windows display language is German, else "en".
#[cfg(windows)]
pub fn detect() -> &'static str {
    // SAFETY: no arguments, always succeeds.
    lang_from_id(unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() })
}

/// "de" if the locale's language is German, else "en".
#[cfg(not(windows))]
pub fn detect() -> &'static str {
    lang_from_locale(|name| std::env::var(name).ok())
}

/// Reads the variables of a locale as gettext does: the first set one of
/// LC_ALL, LC_MESSAGES and LANG is the locale, and unless that is "C",
/// LANGUAGE lists languages that come before it.
#[cfg_attr(windows, allow(dead_code))]
fn lang_from_locale(var: impl Fn(&str) -> Option<String>) -> &'static str {
    let set = |name: &&str| var(name).filter(|v| !v.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(set).unwrap_or_default();
    let language = |l: &str| l.split(['_', '.', '@']).next().unwrap_or_default().to_ascii_lowercase();
    if matches!(&*language(&locale), "" | "c" | "posix") {
        return "en";
    }
    let list = set(&"LANGUAGE").unwrap_or_default();
    let ours = |l: &str| ["de", "en"].into_iter().find(|ours| *ours == language(l));
    list.split(':').find_map(ours).or_else(|| ours(&locale)).unwrap_or("en")
}

/// Maps a Windows LANGID to "de" (primary language 0x07) or "en".
#[cfg_attr(not(windows), allow(dead_code))]
fn lang_from_id(id: u16) -> &'static str {
    if id & 0x3ff == 0x07 {
        "de"
    } else {
        "en"
    }
}

type Texts = &'static [(&'static str, &'static str)];

/// Replace those of [`EN`] on Linux.
const LINUX_EN: Texts = &[
    ("admin_needed", "NewHelp needs administrator rights. Please enter the password when Linux asks for it."),
    ("admin_retry", "Start NewHelp again and enter the password when Linux asks for it."),
    ("connected_console", "Connected: %s. Press Ctrl+C to end the session."),
    ("press_enter", "Press Enter to close NewHelp."),
    ("installed", "NewHelp is installed. You find it among the programs of this PC."),
    ("perm_body", "%s will be able to fix problems on this PC without you, also with changes made without asking first. You'll see a NewHelp icon on the screen while this is on, and a summary of what was done. You can turn it off at any time."),
    ("service_failed_info", "NewHelp cannot reach its service on this PC (%s), so it cannot show you here when someone connects. Permanent access may still be on: your supporter may be able to connect to this PC without you seeing it.\n\nRestart the PC. If this message comes back, an administrator can remove NewHelp with this command:\n/opt/newhelp/bin/helper uninstall"),
    ("turn_off_unreachable", "Permanent access could not be turned off: the connection to the NewHelp service failed (%s). Another program may be in the way. Restart the PC and try again; if that does not help, an administrator can remove NewHelp with this command:\n/opt/newhelp/bin/helper uninstall"),
    ("inst_text", "NewHelp will be installed on this PC and added to its program menu. Installing alone gives nobody access to this PC."),
    ("inst_step_shortcut", "Add to the program menu"),
    ("inst_step_entry", "Finish the installation"),
    ("uninst_step_shortcuts", "Remove from the program menu"),
    ("uninst_step_entry", "Remove the program"),
];

/// Replace those of [`DE`] on Linux.
const LINUX_DE: Texts = &[
    ("admin_needed", "NewHelp benötigt Administratorrechte. Bitte geben Sie das Passwort ein, wenn Linux danach fragt."),
    ("admin_retry", "Starten Sie NewHelp erneut und geben Sie das Passwort ein, wenn Linux danach fragt."),
    ("connected_console", "Verbunden: %s. Drücken Sie Strg+C, um die Sitzung zu beenden."),
    ("press_enter", "Drücken Sie die Eingabetaste, um NewHelp zu schließen."),
    ("installed", "NewHelp ist installiert. Sie finden es bei den Programmen dieses PCs."),
    ("perm_body", "%s kann dann Probleme auf diesem PC ohne Sie beheben, auch mit Änderungen ohne vorherige Rückfrage. Solange das eingeschaltet ist, sehen Sie ein NewHelp-Symbol auf dem Bildschirm und eine Zusammenfassung dessen, was gemacht wurde. Sie können es jederzeit ausschalten."),
    ("service_failed_info", "NewHelp erreicht seinen Dienst auf diesem PC nicht (%s) und kann Ihnen deshalb hier nicht zeigen, wenn sich jemand verbindet. Der dauerhafte Zugang ist vielleicht noch an: Ihr Helfer kann sich dann möglicherweise mit diesem PC verbinden, ohne dass Sie es sehen.\n\nStarten Sie den PC neu. Wenn diese Meldung wiederkommt, kann ein Administrator NewHelp mit diesem Befehl entfernen:\n/opt/newhelp/bin/helper uninstall"),
    ("turn_off_unreachable", "Der dauerhafte Zugang konnte nicht ausgeschaltet werden: Die Verbindung zum NewHelp-Dienst ist fehlgeschlagen (%s). Möglicherweise ist ein anderes Programm im Weg. Starten Sie den PC neu und versuchen Sie es noch einmal; wenn das nicht hilft, kann ein Administrator NewHelp mit diesem Befehl entfernen:\n/opt/newhelp/bin/helper uninstall"),
    ("inst_text", "NewHelp wird auf diesem PC installiert und im Programmmenü eingetragen. Die Installation allein gibt niemandem Zugriff auf diesen PC."),
    ("inst_step_shortcut", "Im Programmmenü eintragen"),
    ("inst_step_entry", "Installation abschließen"),
    ("uninst_step_shortcuts", "Aus dem Programmmenü entfernen"),
    ("uninst_step_entry", "Programm entfernen"),
];

const EN: Texts = &[
    ("code_title", "Your code:"),
    ("code_hint", "Read this code to your supporter."),
    ("wrong_code", "That code didn't work. New code:"),
    ("connecting", "Connecting to NewHelp..."),
    ("allow_q", "%s wants to connect to this PC (%s). Allow? [Y/N]"),
    ("mode_supervised", "changes need approval"),
    ("mode_auto", "automatic – changes without asking"),
    ("banner_auto", "changes without asking"),
    ("connected", "Connected: %s. Click \"End session\" to end it."),
    ("connected_console", "Connected: %s. Close this window to end the session."),
    ("log_started", "Session started with %s (%s)."),
    ("log_ended", "Session with %s ended."),
    ("log_dropped", "(%d lines were not recorded)"),
    ("act_readonly", "Checked: %s"),
    ("act_change", "Changed: %s"),
    ("act_ran", "Ran: %s"),
    ("act_approval", "Approval requested: %s"),
    ("act_read_file", "Read file: %s"),
    ("act_list_dir", "Looked at folder: %s"),
    ("act_wrote_file", "Changed file: %s"),
    ("act_screenshot", "Took a screenshot"),
    ("act_system_info", "Read system information"),
    ("act_screen_asked", "Asked to see your screen"),
    ("act_stopped", "Stopped by the supporter"),
    ("act_mode_supervised", "Changes now need the supporter's approval"),
    ("act_permanent_on", "Permanent access set up for %s"),
    ("act_permanent_off", "Permanent access turned off"),
    ("act_updated", "Updated NewHelp to %s"),
    ("act_update_failed", "Update to %s failed; NewHelp %s was restored"),
    ("denied", "You did not allow the connection."),
    ("ended", "Session ended."),
    ("error", "Something went wrong: %v"),
    ("press_enter", "Press Enter to close this window."),
    ("admin_needed", "NewHelp needs administrator rights. Please click Yes."),
    ("retry_wait", "Several connection attempts failed. Press Enter for a new code."),
    ("smartscreen_hint", "If Windows shows \"Windows protected your PC\", click \"More info\" and then \"Run anyway\"."),
    ("banner_idle", "Not connected"),
    ("banner_connected", "Connected: %s – %s"),
    ("allow_prompt", "%s wants to connect to this PC (%s). Allow?"),
    ("screen_prompt", "%s asks to see your screen. Allow?"),
    ("screen_prompt_note", "%s asks to see your screen: %s. Allow?"),
    ("btn_allow", "Allow"),
    ("btn_deny", "Deny"),
    ("screen_toggle", "Allow screen view"),
    ("activity", "Activity"),
    ("btn_end", "End session"),
    ("btn_close", "Close"),
    ("ok", "OK"),
    ("yes", "Yes"),
    ("no", "No"),
    ("retry_click", "Several connection attempts failed. Click \"New code\"."),
    ("btn_new_code", "New code"),
    ("tray_tip", "NewHelp – connected: %s"),
    ("admin_retry", "Start NewHelp again and click Yes when Windows asks."),
    ("title_no_admin", "NewHelp (without administrator rights)"),
    ("relay_unreachable", "NewHelp could not reach its server. Please check the internet connection and try again."),
    ("error_generic", "Something went wrong. Please close NewHelp and start it again."),
    ("ending", "Ending the session…"),
    ("installed", "NewHelp is installed. You find it in the Start menu."),
    ("uninstalled", "NewHelp was removed. The activity log stays in %s."),
    ("install_failed", "NewHelp could not be installed: %v"),
    ("turn_off_shortcut", "NewHelp – Turn off access"),
    ("no_systemd", "Permanent access is not possible on this PC: it needs systemd, which this Linux does not use. Help with a one-time code works."),
    ("perm_q", "Let %s connect to this PC later, even when you're not here?"),
    ("perm_body", "%s will be able to fix problems on this PC without you, also with changes made without asking first. You'll see an icon in the taskbar while this is on, and a summary of what was done. You can turn it off at any time."),
    ("perm_honest", "Screen view only governs screenshots: with administrator rights, %s can do anything on this PC. Only allow this for someone you trust."),
    ("perm_screen", "Also allow screen view when I'm not there"),
    ("perm_replaces", "This replaces access for %s."),
    ("perm_note", "Note from %s: %s"),
    ("install_link", "Install NewHelp on this PC"),
    ("busy_permanent", "%s is connected right now. Close NewHelp and start it again when that session has ended."),
    ("your_supporter", "Your supporter"),
    ("tray_permanent", "NewHelp: %s can connect to this PC."),
    ("tray_connected_perm", "NewHelp: %s is connected"),
    ("menu_activity", "Show activity"),
    ("menu_turn_off", "Turn off permanent access"),
    ("menu_end", "End session"),
    ("banner_permanent", "● %s is connected – %s"),
    ("end_confirm", "End the session with %s?"),
    ("btn_end_turn_off", "End and turn off permanent access"),
    ("btn_cancel", "Cancel"),
    ("btn_ok", "OK"),
    ("summary_title", "While you were away"),
    ("summary_head", "%s was connected to this PC from %s to %s. This was done:"),
    ("turn_off_q", "Turn off permanent access for %s? %s will no longer be able to connect to this PC without you."),
    ("turn_off_done", "Permanent access is off."),
    ("turn_off_none", "Permanent access is not on."),
    ("turn_off_failed", "NewHelp is not responding. Try again in a minute."),
    ("turn_off_error", "Permanent access could not be turned off. Try again in a minute."),
    ("end_failed", "The session could not be ended: NewHelp is not responding. Try again in a minute."),
    ("screen_failed", "Screen view could not be switched: NewHelp is not responding. Try again in a minute."),
    ("tray_service_failed", "NewHelp: permanent access may be on; the connection to the service failed."),
    ("menu_details", "What does this mean?"),
    ("service_failed_info", "NewHelp cannot reach its service on this PC (%s), so it cannot show you here when someone connects. Permanent access may still be on: your supporter may be able to connect to this PC without you seeing it.\n\nRestart the PC. If this message comes back, an administrator can remove NewHelp in Settings > Apps."),
    ("turn_off_unreachable", "Permanent access could not be turned off: the connection to the NewHelp service failed (%s). Another program may be in the way. Restart the PC and try again; if that does not help, an administrator can remove NewHelp in Settings > Apps."),
    ("conn_wrong_server", "another program answered instead of the service"),
    ("conn_no_pipe", "the service has no connection ready for this session"),
    ("conn_failed", "the service did not answer"),
    ("start_sub", "What would you like to do?"),
    ("start_help", "Get help now"),
    ("start_help_desc", "Your supporter connects to this PC once."),
    ("start_install", "Install on this PC"),
    ("start_install_desc", "For ongoing support."),
    ("version", "Version %s"),
    ("cancel", "Cancel"),
    ("close", "Close"),
    ("try_again", "Try again"),
    ("inst_title", "Install NewHelp"),
    ("inst_text", "NewHelp will be installed in Program Files and added to the Start menu. Installing alone gives nobody access to this PC."),
    ("inst_location", "Location: %s"),
    ("inst_button", "Install"),
    ("inst_running", "Installing…"),
    ("inst_step_copy", "Copy the program"),
    ("inst_step_shortcut", "Add to the Start menu"),
    ("inst_step_entry", "Register in Apps & features"),
    ("inst_done_title", "NewHelp is installed"),
    ("open_app", "Open NewHelp"),
    ("inst_failed_title", "Installation failed"),
    ("uninst_title", "Remove NewHelp"),
    ("uninst_text", "NewHelp and permanent access will be removed from this PC. The activity log stays."),
    ("uninst_button", "Remove"),
    ("uninst_running", "Removing…"),
    ("uninst_step_service", "Stop the background service"),
    ("uninst_step_access", "Turn off permanent access"),
    ("uninst_step_shortcuts", "Remove Start menu entries"),
    ("uninst_step_entry", "Remove from Apps & features"),
    ("uninst_done_title", "NewHelp was removed"),
    ("uninst_failed_title", "Removal incomplete"),
    ("code_hint_lan", "No connection to the server: this code works only for someone in the same network."),
    ("code_hint_lan_only", "Read this code to your supporter. It works for someone in the same network."),
    ("via_lan", "%s (same network, name not verified)"),
    ("someone_lan", "Someone in your network"),
    ("lan_failed", "NewHelp could not connect to a network. Please check the network connection and try again."),
];

const DE: Texts = &[
    ("code_title", "Ihr Code:"),
    ("code_hint", "Lesen Sie diesen Code Ihrem Helfer vor."),
    ("wrong_code", "Der Code hat nicht funktioniert. Neuer Code:"),
    ("connecting", "Verbindung zu NewHelp wird hergestellt..."),
    ("allow_q", "%s möchte sich mit diesem PC verbinden (%s). Erlauben? [J/N]"),
    ("mode_supervised", "Änderungen nur mit Freigabe"),
    ("mode_auto", "automatisch – Änderungen ohne Rückfrage"),
    ("banner_auto", "Änderungen ohne Rückfrage"),
    ("connected", "Verbunden: %s. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden."),
    ("connected_console", "Verbunden: %s. Schließen Sie dieses Fenster, um die Sitzung zu beenden."),
    ("log_started", "Sitzung mit %s begonnen (%s)."),
    ("log_ended", "Sitzung mit %s beendet."),
    ("log_dropped", "(%d Zeilen wurden nicht aufgezeichnet)"),
    ("act_readonly", "Geprüft: %s"),
    ("act_change", "Geändert: %s"),
    ("act_ran", "Ausgeführt: %s"),
    ("act_approval", "Freigabe angefragt: %s"),
    ("act_read_file", "Datei gelesen: %s"),
    ("act_list_dir", "Ordner angesehen: %s"),
    ("act_wrote_file", "Datei geändert: %s"),
    ("act_screenshot", "Bildschirmfoto aufgenommen"),
    ("act_system_info", "Systeminformationen gelesen"),
    ("act_screen_asked", "Bitte um Bildschirmansicht"),
    ("act_stopped", "Vom Helfer gestoppt"),
    ("act_mode_supervised", "Änderungen brauchen jetzt die Freigabe des Helfers"),
    ("act_permanent_on", "Dauerhafter Zugang für %s eingerichtet"),
    ("act_permanent_off", "Dauerhafter Zugang ausgeschaltet"),
    ("act_updated", "NewHelp auf %s aktualisiert"),
    ("act_update_failed", "Update auf %s fehlgeschlagen; NewHelp %s wurde wiederhergestellt"),
    ("denied", "Sie haben die Verbindung nicht erlaubt."),
    ("ended", "Sitzung beendet."),
    ("error", "Es ist ein Fehler aufgetreten: %v"),
    ("press_enter", "Drücken Sie die Eingabetaste, um dieses Fenster zu schließen."),
    ("admin_needed", "NewHelp benötigt Administratorrechte. Bitte klicken Sie auf Ja."),
    ("retry_wait", "Mehrere Verbindungsversuche sind fehlgeschlagen. Drücken Sie die Eingabetaste für einen neuen Code."),
    ("smartscreen_hint", "Falls Windows „Der Computer wurde durch Windows geschützt“ anzeigt, klicken Sie auf „Weitere Informationen“ und dann auf „Trotzdem ausführen“."),
    ("banner_idle", "Nicht verbunden"),
    ("banner_connected", "Verbunden: %s – %s"),
    ("allow_prompt", "%s möchte sich mit diesem PC verbinden (%s). Erlauben?"),
    ("screen_prompt", "%s möchte Ihren Bildschirm sehen. Erlauben?"),
    ("screen_prompt_note", "%s möchte Ihren Bildschirm sehen: %s. Erlauben?"),
    ("btn_allow", "Erlauben"),
    ("btn_deny", "Ablehnen"),
    ("screen_toggle", "Bildschirmansicht erlauben"),
    ("activity", "Aktivität"),
    ("btn_end", "Sitzung beenden"),
    ("btn_close", "Schließen"),
    ("ok", "OK"),
    ("yes", "Ja"),
    ("no", "Nein"),
    ("retry_click", "Mehrere Verbindungsversuche sind fehlgeschlagen. Klicken Sie auf „Neuer Code“."),
    ("btn_new_code", "Neuer Code"),
    ("tray_tip", "NewHelp – verbunden: %s"),
    ("admin_retry", "Starten Sie NewHelp erneut und klicken Sie auf Ja, wenn Windows fragt."),
    ("title_no_admin", "NewHelp (ohne Administratorrechte)"),
    ("relay_unreachable", "NewHelp konnte seinen Server nicht erreichen. Bitte prüfen Sie die Internetverbindung und versuchen Sie es erneut."),
    ("error_generic", "Es ist ein Fehler aufgetreten. Bitte schließen Sie NewHelp und starten Sie es erneut."),
    ("ending", "Sitzung wird beendet…"),
    ("installed", "NewHelp ist installiert. Sie finden es im Startmenü."),
    ("uninstalled", "NewHelp wurde entfernt. Das Aktivitätsprotokoll bleibt in %s."),
    ("install_failed", "NewHelp konnte nicht installiert werden: %v"),
    ("turn_off_shortcut", "NewHelp – Zugriff beenden"),
    ("no_systemd", "Dauerhafter Zugang ist auf diesem PC nicht möglich: Er braucht systemd, das dieses Linux nicht verwendet. Hilfe mit einem einmaligen Code funktioniert."),
    ("perm_q", "Darf %s sich später mit diesem PC verbinden, auch wenn Sie nicht da sind?"),
    ("perm_body", "%s kann dann Probleme auf diesem PC ohne Sie beheben, auch mit Änderungen ohne vorherige Rückfrage. Solange das eingeschaltet ist, sehen Sie ein Symbol in der Taskleiste und eine Zusammenfassung dessen, was gemacht wurde. Sie können es jederzeit ausschalten."),
    ("perm_honest", "Die Bildschirmansicht regelt nur Bildschirmfotos: Mit Administratorrechten kann %s auf diesem PC alles tun. Erlauben Sie das nur jemandem, dem Sie vertrauen."),
    ("perm_screen", "Bildschirmansicht auch erlauben, wenn ich nicht da bin"),
    ("perm_replaces", "Das ersetzt den Zugang für %s."),
    ("perm_note", "Hinweis von %s: %s"),
    ("install_link", "NewHelp auf diesem PC installieren"),
    ("busy_permanent", "%s ist gerade verbunden. Schließen Sie NewHelp und starten Sie es neu, wenn diese Sitzung beendet ist."),
    ("your_supporter", "Ihr Helfer"),
    ("tray_permanent", "NewHelp: %s kann sich mit diesem PC verbinden."),
    ("tray_connected_perm", "NewHelp: %s ist verbunden"),
    ("menu_activity", "Aktivität anzeigen"),
    ("menu_turn_off", "Dauerhaften Zugang ausschalten"),
    ("menu_end", "Sitzung beenden"),
    ("banner_permanent", "● %s ist verbunden – %s"),
    ("end_confirm", "Sitzung mit %s beenden?"),
    ("btn_end_turn_off", "Beenden und dauerhaften Zugang ausschalten"),
    ("btn_cancel", "Abbrechen"),
    ("btn_ok", "OK"),
    ("summary_title", "Während Sie nicht da waren"),
    ("summary_head", "%s war von %s bis %s mit diesem PC verbunden. Das wurde gemacht:"),
    ("turn_off_q", "Dauerhaften Zugang für %s ausschalten? %s kann sich dann nicht mehr ohne Sie mit diesem PC verbinden."),
    ("turn_off_done", "Der dauerhafte Zugang ist ausgeschaltet."),
    ("turn_off_none", "Der dauerhafte Zugang ist nicht eingeschaltet."),
    ("turn_off_failed", "NewHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."),
    ("turn_off_error", "Der dauerhafte Zugang konnte nicht ausgeschaltet werden. Versuchen Sie es in einer Minute noch einmal."),
    ("end_failed", "Die Sitzung konnte nicht beendet werden: NewHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."),
    ("screen_failed", "Die Bildschirmansicht konnte nicht umgeschaltet werden: NewHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."),
    ("tray_service_failed", "NewHelp: Der dauerhafte Zugang ist vielleicht an; die Verbindung zum Dienst ist fehlgeschlagen."),
    ("menu_details", "Was bedeutet das?"),
    ("service_failed_info", "NewHelp erreicht seinen Dienst auf diesem PC nicht (%s) und kann Ihnen deshalb hier nicht zeigen, wenn sich jemand verbindet. Der dauerhafte Zugang ist vielleicht noch an: Ihr Helfer kann sich dann möglicherweise mit diesem PC verbinden, ohne dass Sie es sehen.\n\nStarten Sie den PC neu. Wenn diese Meldung wiederkommt, kann ein Administrator NewHelp unter Einstellungen > Apps entfernen."),
    ("turn_off_unreachable", "Der dauerhafte Zugang konnte nicht ausgeschaltet werden: Die Verbindung zum NewHelp-Dienst ist fehlgeschlagen (%s). Möglicherweise ist ein anderes Programm im Weg. Starten Sie den PC neu und versuchen Sie es noch einmal; wenn das nicht hilft, kann ein Administrator NewHelp unter Einstellungen > Apps entfernen."),
    ("conn_wrong_server", "ein anderes Programm hat statt des Dienstes geantwortet"),
    ("conn_no_pipe", "der Dienst hat für diese Sitzung keine Verbindung bereit"),
    ("conn_failed", "der Dienst hat nicht geantwortet"),
    ("start_sub", "Was möchten Sie tun?"),
    ("start_help", "Jetzt Hilfe bekommen"),
    ("start_help_desc", "Ihr Helfer verbindet sich einmalig mit diesem PC."),
    ("start_install", "Auf diesem PC installieren"),
    ("start_install_desc", "Für dauerhafte Betreuung."),
    ("version", "Version %s"),
    ("cancel", "Abbrechen"),
    ("close", "Schließen"),
    ("try_again", "Erneut versuchen"),
    ("inst_title", "NewHelp installieren"),
    ("inst_text", "NewHelp wird unter „Programme“ installiert und im Startmenü eingetragen. Die Installation allein gibt niemandem Zugriff auf diesen PC."),
    ("inst_location", "Ort: %s"),
    ("inst_button", "Installieren"),
    ("inst_running", "Wird installiert …"),
    ("inst_step_copy", "Programm kopieren"),
    ("inst_step_shortcut", "Im Startmenü eintragen"),
    ("inst_step_entry", "In „Apps & Features“ eintragen"),
    ("inst_done_title", "NewHelp ist installiert"),
    ("open_app", "NewHelp öffnen"),
    ("inst_failed_title", "Installation fehlgeschlagen"),
    ("uninst_title", "NewHelp entfernen"),
    ("uninst_text", "NewHelp und der dauerhafte Zugang werden von diesem PC entfernt. Das Aktivitätsprotokoll bleibt erhalten."),
    ("uninst_button", "Entfernen"),
    ("uninst_running", "Wird entfernt …"),
    ("uninst_step_service", "Hintergrunddienst beenden"),
    ("uninst_step_access", "Dauerhaften Zugang ausschalten"),
    ("uninst_step_shortcuts", "Startmenü-Einträge entfernen"),
    ("uninst_step_entry", "Aus „Apps & Features“ entfernen"),
    ("uninst_done_title", "NewHelp wurde entfernt"),
    ("uninst_failed_title", "Entfernen unvollständig"),
    ("code_hint_lan", "Keine Verbindung zum Server: Dieser Code funktioniert nur für jemanden im selben Netzwerk."),
    ("code_hint_lan_only", "Lesen Sie diesen Code Ihrem Helfer vor. Er funktioniert für jemanden im selben Netzwerk."),
    ("via_lan", "%s (selbes Netzwerk, Name nicht geprüft)"),
    ("someone_lan", "Jemand in Ihrem Netzwerk"),
    ("lan_failed", "NewHelp konnte sich mit keinem Netzwerk verbinden. Bitte prüfen Sie die Netzwerkverbindung und versuchen Sie es erneut."),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(s: &str) -> usize {
        s.matches("%s").count() + s.matches("%d").count() + s.matches("%v").count()
    }

    #[test]
    fn both_languages_have_the_same_keys_and_placeholders() {
        assert_eq!(EN.len(), DE.len());
        for (k, en) in EN {
            let (_, de) = DE.iter().find(|(d, _)| d == k).unwrap_or_else(|| panic!("{k} has no German text"));
            assert_eq!(placeholders(en), placeholders(de), "{k}");
            assert_eq!(EN.iter().filter(|(x, _)| x == k).count(), 1, "{k} twice");
        }
    }

    #[test]
    fn linux_has_its_own_words() {
        assert_eq!(LINUX_EN.len(), LINUX_DE.len());
        for (k, _) in EN {
            for (lang, ours, all) in [("en", LINUX_EN, EN), ("de", LINUX_DE, DE)] {
                let (windows, linux) = (text(lang, k, false), text(lang, k, true));
                assert_eq!(placeholders(windows), placeholders(linux), "{k}");
                assert_eq!(windows, all.iter().find(|(x, _)| x == k).unwrap().1);
                assert_eq!(ours.iter().filter(|(x, _)| x == k).count(), usize::from(windows != linux), "{k}");
                let foreign = ["Windows", "Start menu", "Startmenü", "Apps", "Program Files", "taskbar", "Taskleiste"];
                if *k != "smartscreen_hint" {
                    assert!(!foreign.iter().any(|word| linux.contains(word)), "{k}: {linux}");
                }
            }
        }
    }

    #[test]
    fn locales() {
        for (language, all, messages, lang, want) in [
            ("", "", "", "de_DE.UTF-8", "de"),
            ("", "", "", "de", "de"),
            ("", "", "", "", "en"),
            ("", "", "", "fr_FR.UTF-8", "en"),
            ("", "", "de_AT@euro", "en_US.UTF-8", "de"),
            ("", "en_GB.UTF-8", "de_DE", "de_DE", "en"),
            ("de:en", "", "", "en_US.UTF-8", "de"),
            ("fr:de_CH:en", "", "", "en_US.UTF-8", "de"),
            ("en", "", "", "de_DE.UTF-8", "en"),
            ("fr", "", "", "de_DE.UTF-8", "de"),
            ("de", "C", "", "de_DE.UTF-8", "en"),
            ("de", "", "", "C.UTF-8", "en"),
            ("de", "", "", "", "en"),
            ("", "POSIX", "", "de_DE", "en"),
        ] {
            let vars = [("LANGUAGE", language), ("LC_ALL", all), ("LC_MESSAGES", messages), ("LANG", lang)];
            let var = |name: &str| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string());
            assert_eq!(lang_from_locale(var), want, "{vars:?}");
        }
    }

    #[test]
    fn format_and_fallback() {
        assert_eq!(
            tf("de", "allow_prompt", &[&"Tom 100%s", &"x"]),
            "Tom 100%s möchte sich mit diesem PC verbinden (x). Erlauben?"
        );
        assert_eq!(t("fr", "yes"), "Yes");
        assert_eq!(t("de", "no such key"), "no such key");
    }

    #[test]
    fn lang_ids() {
        for (id, want) in [(0x0407, "de"), (0x0807, "de"), (0x0c07, "de"), (0x0409, "en"), (0x040c, "en"), (0, "en")] {
            assert_eq!(lang_from_id(id), want);
        }
    }
}
