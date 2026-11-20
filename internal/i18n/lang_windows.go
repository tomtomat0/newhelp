package i18n

import "golang.org/x/sys/windows"

var procGetUserDefaultUILanguage = windows.NewLazySystemDLL("kernel32.dll").NewProc("GetUserDefaultUILanguage")

// Detect returns "de" if the Windows display language is German, else "en".
func Detect() string {
	if procGetUserDefaultUILanguage.Find() != nil {
		return "en"
	}
	id, _, _ := procGetUserDefaultUILanguage.Call()
	return langFromID(uint16(id))
}

// langFromID maps a Windows LANGID to "de" (primary language 0x07) or "en".
func langFromID(id uint16) string {
	if id&0x3ff == 0x07 { // LANG_GERMAN
		return "de"
	}
	return "en"
}
