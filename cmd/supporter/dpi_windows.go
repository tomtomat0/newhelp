package main

import "github.com/tomtomat0/newhelp/internal/winui"

// The approval dialog and message boxes are drawn sharp at every display
// scaling; this has to happen before the first window is made.
func init() {
	winui.InitDPI()
	winui.SetLanguage("en")
}
