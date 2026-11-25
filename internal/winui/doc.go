// Package winui is a small layer over the Win32 user interface: one
// top-level window per locked OS thread with labels, buttons, check boxes,
// list boxes and text boxes laid out in device-independent pixels, a tray
// icon and message boxes. It calls user32, gdi32, shell32 and comctl32
// directly through golang.org/x/sys/windows, without cgo or a UI library.
//
// It is Windows-only; on other systems the package is empty.
package winui
