package winui

import (
	"errors"
	"runtime"
	"strings"
	"sync"
	"unsafe"

	"golang.org/x/sys/windows"
)

var (
	user32   = windows.NewLazySystemDLL("user32.dll")
	gdi32    = windows.NewLazySystemDLL("gdi32.dll")
	shell32  = windows.NewLazySystemDLL("shell32.dll")
	kernel32 = windows.NewLazySystemDLL("kernel32.dll")
	comctl32 = windows.NewLazySystemDLL("comctl32.dll")

	procRegisterClassExW              = user32.NewProc("RegisterClassExW")
	procCreateWindowExW               = user32.NewProc("CreateWindowExW")
	procDefWindowProcW                = user32.NewProc("DefWindowProcW")
	procDestroyWindow                 = user32.NewProc("DestroyWindow")
	procShowWindow                    = user32.NewProc("ShowWindow")
	procIsWindowVisible               = user32.NewProc("IsWindowVisible")
	procIsIconic                      = user32.NewProc("IsIconic")
	procGetMessageW                   = user32.NewProc("GetMessageW")
	procTranslateMessage              = user32.NewProc("TranslateMessage")
	procDispatchMessageW              = user32.NewProc("DispatchMessageW")
	procIsDialogMessageW              = user32.NewProc("IsDialogMessageW")
	procPostMessageW                  = user32.NewProc("PostMessageW")
	procSendMessageW                  = user32.NewProc("SendMessageW")
	procPostQuitMessage               = user32.NewProc("PostQuitMessage")
	procSetWindowTextW                = user32.NewProc("SetWindowTextW")
	procGetWindowTextW                = user32.NewProc("GetWindowTextW")
	procGetWindowTextLengthW          = user32.NewProc("GetWindowTextLengthW")
	procSetWindowPos                  = user32.NewProc("SetWindowPos")
	procMoveWindow                    = user32.NewProc("MoveWindow")
	procGetClientRect                 = user32.NewProc("GetClientRect")
	procGetWindowRect                 = user32.NewProc("GetWindowRect")
	procMonitorFromWindow             = user32.NewProc("MonitorFromWindow")
	procGetMonitorInfoW               = user32.NewProc("GetMonitorInfoW")
	procDrawTextW                     = user32.NewProc("DrawTextW")
	procMapWindowPoints               = user32.NewProc("MapWindowPoints")
	procAdjustWindowRectEx            = user32.NewProc("AdjustWindowRectEx")
	procAdjustWindowRectExForDpi      = user32.NewProc("AdjustWindowRectExForDpi")
	procGetDpiForWindow               = user32.NewProc("GetDpiForWindow")
	procSetProcessDpiAwarenessContext = user32.NewProc("SetProcessDpiAwarenessContext")
	procSystemParametersInfoW         = user32.NewProc("SystemParametersInfoW")
	procSystemParametersInfoForDpi    = user32.NewProc("SystemParametersInfoForDpi")
	procFlashWindowEx                 = user32.NewProc("FlashWindowEx")
	procSetForegroundWindow           = user32.NewProc("SetForegroundWindow")
	procLoadIconW                     = user32.NewProc("LoadIconW")
	procLoadCursorW                   = user32.NewProc("LoadCursorW")
	procMessageBoxW                   = user32.NewProc("MessageBoxW")
	procEnableWindow                  = user32.NewProc("EnableWindow")
	procIsWindowEnabled               = user32.NewProc("IsWindowEnabled")
	procGetWindowLongPtrW             = user32.NewProc("GetWindowLongPtrW")
	procSetWindowLongPtrW             = user32.NewProc("SetWindowLongPtrW")
	procSetFocus                      = user32.NewProc("SetFocus")
	procGetFocus                      = user32.NewProc("GetFocus")
	procGetSysColor                   = user32.NewProc("GetSysColor")
	procGetSysColorBrush              = user32.NewProc("GetSysColorBrush")
	procInvalidateRect                = user32.NewProc("InvalidateRect")
	procRegisterWindowMessageW        = user32.NewProc("RegisterWindowMessageW")
	procChangeWindowMessageFilterEx   = user32.NewProc("ChangeWindowMessageFilterEx")
	procGetDC                         = user32.NewProc("GetDC")
	procReleaseDC                     = user32.NewProc("ReleaseDC")

	procCreateFontIndirectW   = gdi32.NewProc("CreateFontIndirectW")
	procCreateSolidBrush      = gdi32.NewProc("CreateSolidBrush")
	procDeleteObject          = gdi32.NewProc("DeleteObject")
	procSelectObject          = gdi32.NewProc("SelectObject")
	procSetTextColor          = gdi32.NewProc("SetTextColor")
	procSetBkColor            = gdi32.NewProc("SetBkColor")
	procGetTextExtentPoint32W = gdi32.NewProc("GetTextExtentPoint32W")

	procShellNotifyIconW = shell32.NewProc("Shell_NotifyIconW")

	procGetModuleHandleW = kernel32.NewProc("GetModuleHandleW")
	procCreateActCtxW    = kernel32.NewProc("CreateActCtxW")

	procInitCommonControlsEx = comctl32.NewProc("InitCommonControlsEx")
)

const (
	wsOverlapped   = 0x00000000
	wsPopup        = 0x80000000
	wsBorder       = 0x00800000
	wsCaption      = 0x00C00000
	wsSysMenu      = 0x00080000
	wsMinimizeBox  = 0x00020000
	wsChild        = 0x40000000
	wsVisible      = 0x10000000
	wsTabStop      = 0x00010000
	wsVScroll      = 0x00200000
	wsHScroll      = 0x00100000
	wsClipChildren = 0x02000000
	wsClipSiblings = 0x04000000

	monitorDefaultToNearest = 2

	wsExTopmost    = 0x00000008
	wsExClientEdge = 0x00000200
	wsExToolWindow = 0x00000080

	cwUseDefault = 0x80000000

	wmSetText         = 0x000C
	wmClose           = 0x0010
	wmNCDestroy       = 0x0082
	wmKeyDown         = 0x0100
	wmKeyUp           = 0x0101
	wmCommand         = 0x0111
	wmSetFont         = 0x0030
	wmCtlColorStatic  = 0x0138
	wmCtlColorEdit    = 0x0133
	wmCtlColorListBox = 0x0134
	wmMeasureItem     = 0x002C
	wmLButtonUp       = 0x0202
	wmLButtonDblClk   = 0x0203
	wmRButtonUp       = 0x0205
	wmDPIChanged      = 0x02E0
	wmApp             = 0x8000
	wmRun             = wmApp + 1 // run the functions queued by Post
	wmTray            = wmApp + 2 // a mouse event on the tray icon
	dmGetDefID        = 0x0400
	dcHasDefID        = 0x534B
	idOK              = 1
	idCancel          = 2
	firstControlID    = 100
	swHide            = 0
	swShowNormal      = 1
	swShowNoActivate  = 4
	swShow            = 5
	swMinimize        = 6
	swRestore         = 9
	msgfltAllow       = 1
	swpNoSize         = 0x0001
	swpNoMove         = 0x0002
	swpNoZOrder       = 0x0004
	swpNoActivate     = 0x0010
	spiGetNonClientMt = 0x0029
	flashwAll         = 0x00000003
	flashwTimerNoFG   = 0x0000000C
	idiInformation    = 32516
	idiApplication    = 32512
	spiGetWorkArea    = 0x0030
	idcArrow          = 32512
	colorWindow       = 5
	colorWindowText   = 8
	vkReturn          = 0x0D
	vkEscape          = 0x1B

	// dpiAwarenessPerMonitorV2 is DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 (-4).
	dpiAwarenessPerMonitorV2 = ^uintptr(3)
	// gwlStyle is GWL_STYLE (-16).
	gwlStyle = ^uintptr(15)
	// gwlExStyle is GWL_EXSTYLE (-20).
	gwlExStyle = ^uintptr(19)
)

// Message box flags for MessageBox.
const (
	MBOK              = 0x00000000
	MBYesNo           = 0x00000004
	MBIconError       = 0x00000010
	MBIconWarning     = 0x00000030
	MBIconInformation = 0x00000040
	MBSetForeground   = 0x00010000
	MBDefButton2      = 0x00000100
	MBTopMost         = 0x00040000
)

// MessageBox results.
const (
	IDOK  = 1
	IDYes = 6
	IDNo  = 7
)

type rect struct{ Left, Top, Right, Bottom int32 }

type msg struct {
	Hwnd    uintptr
	Message uint32
	WParam  uintptr
	LParam  uintptr
	Time    uint32
	Pt      struct{ X, Y int32 }
	Private uint32
}

type wndClassEx struct {
	Size       uint32
	Style      uint32
	WndProc    uintptr
	ClsExtra   int32
	WndExtra   int32
	Instance   uintptr
	Icon       uintptr
	Cursor     uintptr
	Background uintptr
	MenuName   *uint16
	ClassName  *uint16
	IconSm     uintptr
}

type flashWInfo struct {
	Size    uint32
	Hwnd    uintptr
	Flags   uint32
	Count   uint32
	Timeout uint32
}

// InitDPI makes the process per-monitor DPI aware (version 2), so windows
// are drawn sharp at every scaling and follow a move to another monitor.
// Call it before creating any window. Errors (older Windows, or awareness
// already set) are ignored.
func InitDPI() {
	if procSetProcessDpiAwarenessContext.Find() == nil {
		procSetProcessDpiAwarenessContext.Call(dpiAwarenessPerMonitorV2)
	}
}

// Options describe a new window.
type Options struct {
	Title string
	// Width and Height are the size of the client area in DIPs (pixels at
	// 100 % scaling).
	Width, Height int
	// TopMost keeps the window above other windows.
	TopMost bool
	// OnClose is called on the UI thread when the user closes the window
	// (the close box, Alt+F4, or Esc if EscCloses). The window stays until
	// Destroy. If nil, closing destroys the window.
	OnClose func()
	// EscCloses makes Esc act like the close box.
	EscCloses bool
	// Hidden keeps the window hidden when Loop starts (for tests).
	Hidden bool
	// OnResize is called on the UI thread with the new client size in DIPs
	// when it changes after NewWindow (a DPI change). The client area can
	// be smaller than Width x Height when the screen's work area is (see
	// ClientSize), so lay out from ClientSize.
	OnResize func(cx, cy int)
	// Popup makes a window without title bar, close box or taskbar button,
	// with a thin border: a banner. Alt+F4 still calls OnClose.
	Popup bool
	// NoMinimize leaves out the minimize box (a dialog).
	NoMinimize bool
}

// Window is a top-level window and its controls. Its methods, except Post,
// Destroy and Destroyed, must be called on the UI thread: the locked OS
// thread that created it.
type Window struct {
	hwnd   uintptr
	opts   Options
	thread uint32
	dpi    uint32
	font   uintptr // the message font at dpi, for controls without their own

	pal     Palette // the current palette (guarded by mu)
	bgBrush uintptr // a brush in pal.Background (guarded by mu)

	controls []*Control
	byID     map[uint16]*Control
	nextID   uint16

	cards       []*Card
	cardBrushes map[uint32]uintptr // brushes for controls on a card (UI thread)
	timers      map[uintptr]func() // WM_TIMER handlers by timer ID
	nextTimer   uintptr
	defID       uint16 // the default button's ID, 0 for none

	trayOn  bool
	trayTip string
	// trayWanted: AddTray was called and RemoveTray not since, so the icon
	// is added again (or at last) when Explorer's taskbar starts.
	trayWanted bool
	trayIcon   TrayIcon
	trayMenu   []MenuItem
	// taskbarFilterErr is why TaskbarCreated could not be let through
	// UIPI, if it could not (see allowTaskbarCreated).
	taskbarFilterErr error

	mu        sync.Mutex
	queue     []func()
	destroyed bool
	gone      chan struct{} // closed once the window is destroyed
}

const className = "RemoteHelpWindow"

var (
	classOnce sync.Once
	classErr  error

	// windowsByHwnd finds the Window for a window procedure call.
	windowsMu     sync.Mutex
	windowsByHwnd = map[uintptr]*Window{}

	// taskbarCreated is the message Explorer broadcasts when the taskbar
	// is (re)created, so tray icons can be added again.
	taskbarCreated uintptr
)

func registerClass() error {
	classOnce.Do(func() {
		enableVisualStyles()
		inst, _, _ := procGetModuleHandleW.Call(0)
		icon := appIcon(1, 32)
		smallIcon := appIcon(1, smallIconSize(96))
		cursor, _, _ := procLoadCursorW.Call(0, idcArrow)
		bg, _, _ := procGetSysColorBrush.Call(colorWindow)
		wc := wndClassEx{
			WndProc:    windows.NewCallback(wndProc),
			Instance:   inst,
			Icon:       icon,
			Cursor:     cursor,
			Background: bg,
			ClassName:  utf16Ptr(className),
			IconSm:     smallIcon,
		}
		wc.Size = uint32(unsafe.Sizeof(wc))
		if r, _, err := procRegisterClassExW.Call(uintptr(unsafe.Pointer(&wc))); r == 0 {
			classErr = err
		}
		taskbarCreated, _, _ = procRegisterWindowMessageW.Call(uintptr(unsafe.Pointer(utf16Ptr("TaskbarCreated"))))
	})
	return classErr
}

// actCtx is ACTCTXW.
type actCtx struct {
	Size                  uint32
	Flags                 uint32
	Source                *uint16
	ProcessorArchitecture uint16
	LangID                uint16
	AssemblyDirectory     *uint16
	ResourceName          uintptr
	ApplicationName       *uint16
	Module                uintptr
}

const (
	actctxFlagAssemblyDirectoryValid = 0x004
	actctxFlagResourceNameValid      = 0x008
	actctxFlagSetProcessDefault      = 0x010
)

var stylesOnce sync.Once

// enableVisualStyles makes controls use the current Windows look (common
// controls version 6) without a manifest in the program: it makes the
// manifest Windows keeps in shell32.dll (resource 124) the process's default
// activation context. If that fails, controls keep the classic look.
func enableVisualStyles() {
	stylesOnce.Do(func() {
		dir, err := windows.GetSystemDirectory()
		if err != nil {
			return
		}
		ctx := actCtx{
			Flags:             actctxFlagAssemblyDirectoryValid | actctxFlagResourceNameValid | actctxFlagSetProcessDefault,
			Source:            utf16Ptr(dir + `\shell32.dll`),
			AssemblyDirectory: utf16Ptr(dir),
			ResourceName:      124,
		}
		ctx.Size = uint32(unsafe.Sizeof(ctx))
		procCreateActCtxW.Call(uintptr(unsafe.Pointer(&ctx)))
		// INITCOMMONCONTROLSEX{size, ICC_STANDARD_CLASSES | ICC_WIN95_CLASSES}
		icc := [2]uint32{8, 0x4000 | 0xFF}
		if procInitCommonControlsEx.Find() == nil {
			procInitCommonControlsEx.Call(uintptr(unsafe.Pointer(&icc)))
		}
	})
}

// NewWindow creates a hidden window; Loop shows it. The calling goroutine
// must have called runtime.LockOSThread, create the controls, and then call
// Loop.
func NewWindow(o Options) (*Window, error) {
	if err := registerClass(); err != nil {
		return nil, err
	}
	w := &Window{
		opts:   o,
		thread: windows.GetCurrentThreadId(),
		byID:   map[uint16]*Control{},
		nextID: firstControlID,
		gone:   make(chan struct{}),
		// M2 shows the tray only while connected.
		trayIcon: TrayConnected,
	}
	inst, _, _ := procGetModuleHandleW.Call(0)
	hwnd, _, err := procCreateWindowExW.Call(w.exStyle(),
		uintptr(unsafe.Pointer(utf16Ptr(className))),
		uintptr(unsafe.Pointer(utf16Ptr(o.Title))),
		w.style(),
		cwUseDefault, cwUseDefault, cwUseDefault, cwUseDefault,
		0, 0, inst, 0)
	if hwnd == 0 {
		if err == nil || errors.Is(err, windows.ERROR_SUCCESS) {
			err = errors.New("CreateWindowEx failed")
		}
		return nil, err
	}
	w.hwnd = hwnd
	windowsMu.Lock()
	windowsByHwnd[hwnd] = w
	windowsMu.Unlock()

	w.dpi = windowDPI(hwnd)
	// Focus rings and access-key underlines start hidden, as for a dialog
	// opened with the mouse; IsDialogMessage shows them once the keyboard
	// is used (Tab, arrows, Alt).
	procSendMessageW.Call(hwnd, wmUpdateUIState, uisSet|(uisfHideFocus|uisfHideAccel)<<16, 0)
	w.loadTheme()
	w.font = createFont(messageFont(w.dpi))
	w.resize()
	w.taskbarFilterErr = allowTaskbarCreated(hwnd)
	return w, nil
}

// allowTaskbarCreated lets Explorer's TaskbarCreated message through to
// hwnd. UIPI drops it for an elevated window (Explorer runs at a lower
// integrity level), and without it the tray icon would not come back after
// Explorer restarts.
func allowTaskbarCreated(hwnd uintptr) error {
	if taskbarCreated == 0 {
		return nil
	}
	if r, _, err := procChangeWindowMessageFilterEx.Call(hwnd, taskbarCreated, msgfltAllow, 0); r == 0 {
		if err == nil || errors.Is(err, windows.ERROR_SUCCESS) {
			err = errors.New("ChangeWindowMessageFilterEx failed")
		}
		return err
	}
	return nil
}

func (w *Window) style() uintptr {
	if w.opts.Popup {
		return wsPopup | wsBorder | wsClipChildren
	}
	if w.opts.NoMinimize {
		return wsOverlapped | wsCaption | wsSysMenu | wsClipChildren
	}
	return wsOverlapped | wsCaption | wsSysMenu | wsMinimizeBox | wsClipChildren
}

func (w *Window) exStyle() uintptr {
	var ex uintptr
	if w.opts.TopMost {
		ex |= wsExTopmost
	}
	if w.opts.Popup {
		ex |= wsExToolWindow
	}
	return ex
}

// resize sets the window's size so its client area is Width x Height DIPs
// at the current DPI, shrunk if needed so the window fits in its monitor's
// work area (the screen less the taskbar), and moves it inside that area.
func (w *Window) resize() {
	r := rect{Right: int32(w.px(w.opts.Width)), Bottom: int32(w.px(w.opts.Height))}
	if procAdjustWindowRectExForDpi.Find() == nil {
		// The frame is drawn at the monitor's DPI.
		procAdjustWindowRectExForDpi.Call(uintptr(unsafe.Pointer(&r)), w.style(), 0, w.exStyle(), uintptr(dpiForWindow(w.hwnd)))
	} else {
		procAdjustWindowRectEx.Call(uintptr(unsafe.Pointer(&r)), w.style(), 0, w.exStyle())
	}
	cx, cy := r.Right-r.Left, r.Bottom-r.Top
	var at rect
	procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&at)))
	x, y := at.Left, at.Top
	if work, ok := workAreaOf(w.hwnd); ok {
		cx = min(cx, work.Right-work.Left)
		cy = min(cy, work.Bottom-work.Top)
		x = max(work.Left, min(x, work.Right-cx))
		y = max(work.Top, min(y, work.Bottom-cy))
	}
	procSetWindowPos.Call(w.hwnd, 0, uintptr(x), uintptr(y), uintptr(cx), uintptr(cy),
		swpNoZOrder|swpNoActivate)
}

// monitorInfo is MONITORINFO.
type monitorInfo struct {
	Size    uint32
	Monitor rect
	Work    rect
	Flags   uint32
}

// workAreaOf returns the work area of the monitor nearest to the window, in
// pixels. Tests replace it.
var workAreaOf = func(hwnd uintptr) (rect, bool) {
	mon, _, _ := procMonitorFromWindow.Call(hwnd, monitorDefaultToNearest)
	if mon == 0 {
		return rect{}, false
	}
	mi := monitorInfo{}
	mi.Size = uint32(unsafe.Sizeof(mi))
	if r, _, _ := procGetMonitorInfoW.Call(mon, uintptr(unsafe.Pointer(&mi))); r == 0 {
		return rect{}, false
	}
	return mi.Work, true
}

// primaryWorkArea returns the primary monitor's work area (the screen less
// the taskbar) in pixels. Tests replace it.
var primaryWorkArea = func() (rect, bool) {
	var r rect
	if ok, _, _ := procSystemParametersInfoW.Call(spiGetWorkArea, 0, uintptr(unsafe.Pointer(&r)), 0); ok == 0 {
		return rect{}, false
	}
	return r, true
}

// MoveTopCentre moves the window to the top centre of the primary monitor's
// work area, keeping its size.
func (w *Window) MoveTopCentre() {
	work, ok := primaryWorkArea()
	if !ok {
		return
	}
	var r rect
	procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	cx := r.Right - r.Left
	x := work.Left + (work.Right-work.Left-cx)/2
	procSetWindowPos.Call(w.hwnd, 0, uintptr(x), uintptr(work.Top), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
}

// MoveTo moves the window's top-left corner to x, y pixels (screen
// coordinates, negative on a monitor left of or above the primary one),
// keeping its size.
func (w *Window) MoveTo(x, y int) {
	procSetWindowPos.Call(w.hwnd, 0, uintptr(x), uintptr(y), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
}

// MoveCentre moves the window to the centre of the primary monitor's work
// area, keeping its size.
func (w *Window) MoveCentre() {
	work, ok := primaryWorkArea()
	if !ok {
		return
	}
	var r rect
	procGetWindowRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	x := work.Left + (work.Right-work.Left-(r.Right-r.Left))/2
	y := work.Top + max(0, (work.Bottom-work.Top-(r.Bottom-r.Top))/2)
	procSetWindowPos.Call(w.hwnd, 0, uintptr(x), uintptr(y), 0, 0, swpNoSize|swpNoZOrder|swpNoActivate)
}

// SetClientSize makes the client area cx x cy DIPs (shrunk to fit the work
// area, as at creation). It does not move the controls.
func (w *Window) SetClientSize(cx, cy int) {
	w.opts.Width, w.opts.Height = cx, cy
	w.resize()
}

// Start makes a window on a new goroutine locked to its own OS thread: it
// calls NewWindow(o), then setup (on that thread, to add the controls), then
// Loop. It returns once setup has run, or NewWindow's error.
func Start(o Options, setup func(w *Window)) (*Window, error) {
	type made struct {
		w   *Window
		err error
	}
	ready := make(chan made, 1)
	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		w, err := NewWindow(o)
		if err != nil {
			ready <- made{nil, err}
			return
		}
		if setup != nil {
			setup(w)
		}
		ready <- made{w, nil}
		w.Loop()
	}()
	m := <-ready
	return m.w, m.err
}

// ClientSize returns the size of the client area in DIPs. It is Width x
// Height unless the window had to be made smaller to fit the screen.
func (w *Window) ClientSize() (cx, cy int) {
	px, py := w.clientSizePx()
	return w.dips(px), w.dips(py)
}

// dips converts pixels to DIPs at the window's DPI, rounding down.
func (w *Window) dips(px int) int { return px * 96 / int(w.dpi) }

// clientSizePx returns the client area's size in pixels.
func (w *Window) clientSizePx() (int, int) {
	var r rect
	procGetClientRect.Call(w.hwnd, uintptr(unsafe.Pointer(&r)))
	return int(r.Right - r.Left), int(r.Bottom - r.Top)
}

// px converts DIPs to pixels at the window's DPI.
func (w *Window) px(dips int) int { return scale(dips, w.dpi) }

// scale converts v DIPs to pixels at dpi, rounding like MulDiv.
func scale(v int, dpi uint32) int {
	n := v * int(dpi)
	if n >= 0 {
		return (n + 48) / 96
	}
	return (n - 48) / 96
}

func dpiForWindow(hwnd uintptr) uint32 {
	if procGetDpiForWindow.Find() == nil {
		if d, _, _ := procGetDpiForWindow.Call(hwnd); d != 0 {
			return uint32(d)
		}
	}
	return 96
}

// setDPI lays the window out again for dpi: it moves the window to
// suggested (the rectangle Windows proposes with WM_DPICHANGED) or, if nil,
// resizes it in place, then moves and resizes every control and gives it a
// font for the new DPI.
func (w *Window) setDPI(dpi uint32, suggested *rect) {
	w.dpi = dpi
	if suggested != nil {
		// Move to where Windows suggests (the new monitor), then size from
		// Width and Height and fit that monitor's work area.
		procSetWindowPos.Call(w.hwnd, 0, uintptr(suggested.Left), uintptr(suggested.Top),
			uintptr(suggested.Right-suggested.Left), uintptr(suggested.Bottom-suggested.Top),
			swpNoZOrder|swpNoActivate)
	}
	w.resize()
	old := w.font
	w.font = createFont(messageFont(dpi))
	for _, c := range w.controls {
		c.layout()
	}
	if old != 0 {
		procDeleteObject.Call(old)
	}
	w.repaintAll()
	if w.opts.OnResize != nil {
		w.opts.OnResize(w.ClientSize())
	}
}

// Loop shows the window (unless Options.Hidden) and handles its messages
// until it is destroyed. Call it on the goroutine that created the window.
func (w *Window) Loop() {
	if !w.opts.Hidden && !w.isDestroyed() {
		procShowWindow.Call(w.hwnd, swShowNormal)
		procSetForegroundWindow.Call(w.hwnd)
	}
	var m msg
	for {
		r, _, _ := procGetMessageW.Call(uintptr(unsafe.Pointer(&m)), 0, 0, 0)
		if int32(r) <= 0 { // WM_QUIT, or an error
			return
		}
		// IsDialogMessage gives Tab between controls, Enter for the default
		// button (if any) and Esc as IDCANCEL.
		if !w.isDestroyed() {
			if r, _, _ := procIsDialogMessageW.Call(w.hwnd, uintptr(unsafe.Pointer(&m))); r != 0 {
				continue
			}
		}
		procTranslateMessage.Call(uintptr(unsafe.Pointer(&m)))
		procDispatchMessageW.Call(uintptr(unsafe.Pointer(&m)))
	}
}

// Post runs f on the UI thread. It may be called from any goroutine;
// functions posted from one goroutine run in order. After Destroy it does
// nothing, and functions still waiting when the window is destroyed are
// dropped (Destroyed tells a waiter so).
func (w *Window) Post(f func()) {
	w.mu.Lock()
	if w.destroyed {
		w.mu.Unlock()
		return
	}
	w.queue = append(w.queue, f)
	w.mu.Unlock()
	procPostMessageW.Call(w.hwnd, wmRun, 0, 0)
}

// runQueue runs the functions posted so far.
func (w *Window) runQueue() {
	w.mu.Lock()
	q := w.queue
	w.queue = nil
	w.mu.Unlock()
	for _, f := range q {
		if w.isDestroyed() {
			return
		}
		f()
	}
}

func (w *Window) isDestroyed() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.destroyed
}

// Destroy closes the window for good; Loop then returns. It may be called
// from any goroutine, and more than once.
func (w *Window) Destroy() {
	if windows.GetCurrentThreadId() != w.thread {
		w.Post(w.Destroy)
		return
	}
	if !w.isDestroyed() {
		procDestroyWindow.Call(w.hwnd)
	}
}

// Destroyed returns a channel that is closed once the window is destroyed.
// It may be used from any goroutine.
func (w *Window) Destroyed() <-chan struct{} { return w.gone }

// Handle returns the window's HWND, for Win32 calls winui does not wrap
// (and for tests that send it messages).
func (w *Window) Handle() uintptr { return w.hwnd }

// SetTitle sets the window's title.
func (w *Window) SetTitle(s string) {
	procSetWindowTextW.Call(w.hwnd, uintptr(unsafe.Pointer(utf16Ptr(s))))
}

// Flash draws the helpee's attention: it restores the window if it is
// minimised, tries to bring it to the front and flashes its taskbar button
// until it is in front. A hidden window is left alone.
func (w *Window) Flash() {
	if v, _, _ := procIsWindowVisible.Call(w.hwnd); v == 0 {
		return
	}
	if ic, _, _ := procIsIconic.Call(w.hwnd); ic != 0 {
		procShowWindow.Call(w.hwnd, swShowNoActivate)
	}
	procSetForegroundWindow.Call(w.hwnd)
	fi := flashWInfo{Hwnd: w.hwnd, Flags: flashwAll | flashwTimerNoFG}
	fi.Size = uint32(unsafe.Sizeof(fi))
	procFlashWindowEx.Call(uintptr(unsafe.Pointer(&fi)))
}

// Show shows the window, restoring it if it is minimised, without taking
// the keyboard focus from the window that has it.
func (w *Window) Show() {
	procShowWindow.Call(w.hwnd, swShowNoActivate)
}

// Hide hides the window; it stays until Destroy, and Show shows it again.
func (w *Window) Hide() {
	procShowWindow.Call(w.hwnd, swHide)
}

// Minimize minimises the window (it stays on the taskbar) and activates the
// next one; Show restores it.
func (w *Window) Minimize() {
	procShowWindow.Call(w.hwnd, swMinimize)
}

// Minimized reports whether the window is minimised.
func (w *Window) Minimized() bool {
	ic, _, _ := procIsIconic.Call(w.hwnd)
	return ic != 0
}

// Visible reports whether the window is shown (even if minimised).
func (w *Window) Visible() bool {
	v, _, _ := procIsWindowVisible.Call(w.hwnd)
	return v != 0
}

// restore shows the window in front again, for a click on the tray icon.
func (w *Window) restore() {
	if ic, _, _ := procIsIconic.Call(w.hwnd); ic != 0 {
		procShowWindow.Call(w.hwnd, swRestore)
	} else {
		procShowWindow.Call(w.hwnd, swShow)
	}
	procSetForegroundWindow.Call(w.hwnd)
}

// close handles the user closing the window.
func (w *Window) close() {
	if w.opts.OnClose != nil {
		w.opts.OnClose()
		return
	}
	w.Destroy()
}

// cleanup runs when the window is gone: it stops Post, closes Destroyed,
// removes the tray icon and frees fonts and brushes.
func (w *Window) cleanup() {
	w.mu.Lock()
	w.destroyed = true
	w.queue = nil
	w.mu.Unlock()
	w.RemoveTray()
	for _, c := range w.controls {
		c.free()
	}
	for _, b := range w.cardBrushes {
		procDeleteObject.Call(b)
	}
	w.cardBrushes = nil
	if w.font != 0 {
		procDeleteObject.Call(w.font)
		w.font = 0
	}
	if w.bgBrush != 0 {
		procDeleteObject.Call(w.bgBrush)
		w.bgBrush = 0
	}
	windowsMu.Lock()
	delete(windowsByHwnd, w.hwnd)
	windowsMu.Unlock()
	close(w.gone)
}

func wndProc(hwnd, m, wp, lp uintptr) uintptr {
	windowsMu.Lock()
	w := windowsByHwnd[hwnd]
	windowsMu.Unlock()
	if w == nil {
		r, _, _ := procDefWindowProcW.Call(hwnd, m, wp, lp)
		return r
	}
	switch m {
	case wmRun:
		w.runQueue()
		return 0
	case wmCommand:
		id := uint16(wp)
		if lp == 0 && runMenuItem(w.trayMenu, id) {
			return 0 // a tray menu command
		}
		switch id {
		case idCancel: // Esc
			if w.opts.EscCloses {
				w.close()
			}
			return 0
		case idOK: // Enter with no default button
			return 0
		}
		if c := w.byID[id]; c != nil && uint16(wp>>16) == bnClicked {
			c.clicked()
		}
		return 0
	case dmGetDefID:
		if w.defID != 0 {
			return dcHasDefID<<16 | uintptr(w.defID)
		}
		return 0
	case wmCtlColorStatic, wmCtlColorEdit, wmCtlColorListBox:
		if r, ok := w.ctlColor(wp, lp); ok {
			return r
		}
	case wmDrawItem:
		if w.drawItem(lp) {
			return 1
		}
	case wmMeasureItem:
		if w.measureItem(lp) {
			return 1
		}
	case wmTimer:
		w.timer(wp)
		return 0
	case wmNotify:
		if r, ok := w.customDraw(lp); ok {
			return r
		}
	case wmEraseBkgnd:
		w.eraseBackground(wp)
		return 1
	case wmSettingChange:
		w.settingChange(wp, lp)
	case wmSysColorChg, wmThemeChanged:
		w.themeChanged()
	case wmClose:
		w.close()
		return 0
	case wmDPIChanged:
		suggested := *(**rect)(unsafe.Pointer(&lp))
		w.setDPI(uint32(uint16(wp)), suggested)
		return 0
	case wmTray:
		switch uint16(lp) {
		case wmLButtonUp, wmRButtonUp:
			if len(w.trayMenu) > 0 {
				w.showTrayMenu()
			} else if uint16(lp) == wmLButtonUp {
				w.restore()
			}
		case wmLButtonDblClk:
			if len(w.trayMenu) == 0 {
				w.restore()
			}
		}
		return 0
	case wmNCDestroy:
		w.cleanup()
		procPostQuitMessage.Call(0)
	}
	if m == taskbarCreated && taskbarCreated != 0 && (w.trayOn || w.trayWanted) {
		w.trayOn = false
		w.AddTray(w.trayTip)
	}
	r, _, _ := procDefWindowProcW.Call(hwnd, m, wp, lp)
	return r
}

// ctlColor answers WM_CTLCOLORSTATIC, ...EDIT and ...LISTBOX: labels, check
// boxes and text boxes get the control's own colours if it has them
// (SetColors), else the palette's text (or muted text) on its background (the
// colour of the card it lies in, if any), so they don't show grey boxes on
// the window.
func (w *Window) ctlColor(hdc, child uintptr) (uintptr, bool) {
	w.mu.Lock()
	p, bg := w.pal, w.bgBrush
	w.mu.Unlock()
	fg, back := p.Text, p.Background
	for _, c := range w.controls {
		if c.hwnd != child {
			continue
		}
		if c.brush != 0 {
			procSetTextColor.Call(hdc, uintptr(c.fg))
			procSetBkColor.Call(hdc, uintptr(c.bg))
			return c.brush, true
		}
		if c.muted {
			fg = p.Muted
		}
		if c.danger {
			fg = p.Danger
		}
		if fill, ok := w.cardColorAt(c.x, c.y, c.cx, c.cy, p); ok {
			back, bg = fill, w.cardBrush(fill)
		}
		break
	}
	procSetTextColor.Call(hdc, uintptr(fg))
	procSetBkColor.Call(hdc, uintptr(back))
	return bg, true
}

// MessageBox shows a modal message box over owner (nil for none) and
// returns the button the user chose (IDOK, IDYes, IDNo). flags are the
// MB... constants.
func MessageBox(owner *Window, title, text string, flags uint32) int {
	s := DialogSpec{Title: title, Text: text, TopMost: flags&MBTopMost != 0}
	switch flags & 0xF0 {
	case MBIconError:
		s.Icon = DialogError
	case MBIconWarning:
		s.Icon = DialogWarning
	case MBIconInformation:
		s.Icon = DialogInfo
	case 0x20:
		s.Icon = DialogQuestion
	}
	// No default buttons (MBDefButton2 is ignored): Enter answers nothing.
	if flags&0xF == MBYesNo {
		s.Buttons = []DialogButton{
			{Text: dialogText("no"), Kind: Secondary, Result: IDNo},
			{Text: dialogText("yes"), Kind: Primary, Result: IDYes},
		}
		s.CancelResult = IDNo
	} else {
		s.Buttons = []DialogButton{{Text: dialogText("ok"), Kind: Primary, Result: IDOK}}
		s.CancelResult = IDOK
	}
	if r, ok := dialog(owner, s); ok {
		return r
	}
	return nativeMessageBox(owner, title, text, flags)
}

// nativeMessageBox is the Windows message box, the fallback if a dialog
// window cannot be made.
func nativeMessageBox(owner *Window, title, text string, flags uint32) int {
	enableVisualStyles()
	var h uintptr
	if owner != nil && !owner.isDestroyed() {
		h = owner.hwnd
	}
	r, _, _ := procMessageBoxW.Call(h,
		uintptr(unsafe.Pointer(utf16Ptr(text))),
		uintptr(unsafe.Pointer(utf16Ptr(title))),
		uintptr(flags))
	return int(r)
}

// utf16Ptr converts s for Windows, dropping NUL characters (which Windows
// would take as the end of the text).
func utf16Ptr(s string) *uint16 {
	p, err := windows.UTF16PtrFromString(strings.ReplaceAll(s, "\x00", ""))
	if err != nil {
		p, _ = windows.UTF16PtrFromString("")
	}
	return p
}

// logFont is LOGFONTW.
type logFont struct {
	Height         int32
	Width          int32
	Escapement     int32
	Orientation    int32
	Weight         int32
	Italic         byte
	Underline      byte
	StrikeOut      byte
	CharSet        byte
	OutPrecision   byte
	ClipPrecision  byte
	Quality        byte
	PitchAndFamily byte
	FaceName       [32]uint16
}

// nonClientMetrics is NONCLIENTMETRICSW.
type nonClientMetrics struct {
	Size              uint32
	BorderWidth       int32
	ScrollWidth       int32
	ScrollHeight      int32
	CaptionWidth      int32
	CaptionHeight     int32
	CaptionFont       logFont
	SmCaptionWidth    int32
	SmCaptionHeight   int32
	SmCaptionFont     logFont
	MenuWidth         int32
	MenuHeight        int32
	MenuFont          logFont
	StatusFont        logFont
	MessageFont       logFont
	PaddedBorderWidth int32
}

// messageFont returns the font Windows uses for message boxes, sized for dpi.
func messageFont(dpi uint32) logFont {
	var ncm nonClientMetrics
	ncm.Size = uint32(unsafe.Sizeof(ncm))
	if procSystemParametersInfoForDpi.Find() == nil {
		if r, _, _ := procSystemParametersInfoForDpi.Call(spiGetNonClientMt, uintptr(ncm.Size), uintptr(unsafe.Pointer(&ncm)), 0, uintptr(dpi)); r != 0 {
			return ncm.MessageFont
		}
	}
	if r, _, _ := procSystemParametersInfoW.Call(spiGetNonClientMt, uintptr(ncm.Size), uintptr(unsafe.Pointer(&ncm)), 0); r != 0 {
		lf := ncm.MessageFont
		lf.Height = int32(scale(int(lf.Height), dpi)) // given for 96 DPI to an unaware caller
		return lf
	}
	lf := logFont{Height: -int32(scale(12, dpi)), Weight: 400}
	copy(lf.FaceName[:], windows.StringToUTF16("Segoe UI"))
	return lf
}

func createFont(lf logFont) uintptr {
	f, _, _ := procCreateFontIndirectW.Call(uintptr(unsafe.Pointer(&lf)))
	return f
}
