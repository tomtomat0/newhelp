package agent

import (
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

var (
	procGetLastInputInfo = windows.NewLazySystemDLL("user32.dll").NewProc("GetLastInputInfo")
	procGetTickCount     = windows.NewLazySystemDLL("kernel32.dll").NewProc("GetTickCount")
)

// lastInputInfo is LASTINPUTINFO.
type lastInputInfo struct {
	Size uint32
	Time uint32 // tick count of the last input
}

// Idle is how long the client has not touched this session's keyboard or
// mouse (Run's idle); 0 if Windows can't say.
func Idle() time.Duration {
	li := lastInputInfo{}
	li.Size = uint32(unsafe.Sizeof(li))
	if r, _, _ := procGetLastInputInfo.Call(uintptr(unsafe.Pointer(&li))); r == 0 {
		return 0
	}
	now, _, _ := procGetTickCount.Call()
	return time.Duration(uint32(now)-li.Time) * time.Millisecond // wraps every 49.7 days, as the ticks do
}
