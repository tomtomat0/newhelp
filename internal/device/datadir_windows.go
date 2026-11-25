package device

import (
	"path/filepath"

	"golang.org/x/sys/windows"
)

// DataDir is where the service keeps its files:
// <system drive>\ProgramData\RemoteHelp. The system drive comes from
// GetSystemWindowsDirectory, not from the environment (the ProgramData and
// SystemDrive variables, which the ProgramData known folder also expands),
// since the client's account could point those at a folder it controls.
func DataDir() string {
	vol := `C:`
	if win, err := windows.GetSystemWindowsDirectory(); err == nil && filepath.VolumeName(win) != "" {
		vol = filepath.VolumeName(win)
	}
	return vol + `\ProgramData\RemoteHelp`
}
