//go:build !windows

package i18n

// Detect returns "en": the helper runs only on Windows, so other platforms
// don't look up a display language.
func Detect() string { return "en" }
