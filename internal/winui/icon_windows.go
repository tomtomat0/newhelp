package winui

var procLoadImageW = user32.NewProc("LoadImageW")

const (
	imageIcon = 1
	lrShared  = 0x8000
)

// appIcon returns the icon of resource group (1 app, 2 connected) from the
// exe, scaled to size x size. The handle is shared: the system caches it and
// it must not be destroyed. Without the resource (a test binary, a build
// without the .syso) it falls back to the stock IDI_APPLICATION (group 1) or
// IDI_INFORMATION (group 2) icon.
func appIcon(group uint16, size int) uintptr {
	inst, _, _ := procGetModuleHandleW.Call(0)
	if h, _, _ := procLoadImageW.Call(inst, uintptr(group), imageIcon, uintptr(size), uintptr(size), lrShared); h != 0 {
		return h
	}
	id := uintptr(idiApplication)
	if group == 2 {
		id = idiInformation
	}
	h, _, _ := procLoadIconW.Call(0, id)
	return h
}

// smallIconSize is the small-icon edge in pixels for dpi.
func smallIconSize(dpi uint32) int {
	if procGetSystemMetricsForDpi.Find() == nil && dpi != 0 {
		if s, _, _ := procGetSystemMetricsForDpi.Call(smCxSmIcon, uintptr(dpi)); s != 0 {
			return int(s)
		}
	}
	return 16
}
