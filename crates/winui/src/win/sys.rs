//! Helpers over raw Win32: strings, owned GDI objects, and functions looked up
//! at run time.

use std::ffi::{c_void, CStr};
use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{COLORREF, FARPROC, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, GetDC, ReleaseDC, SelectObject, HDC, HGDIOBJ, LOGFONTW,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// `s` as a NUL-terminated wide string. NUL characters in it are dropped
/// (Windows would take them as the end of the text).
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().filter(|&c| c != 0).chain([0]).collect()
}

/// The text in `buf` up to its first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Reads the NUL-terminated wide string at `p`.
///
/// # Safety
/// `p` must point to one.
pub(crate) unsafe fn from_wide_ptr(p: PWSTR) -> String {
    let mut n = 0;
    // SAFETY: up to its NUL the string is readable (the caller's promise).
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

/// Copies `s` into the fixed-size `buf`, cut so a NUL follows it.
pub(crate) fn copy_wide(buf: &mut [u16], s: &str) {
    let w = wide(s);
    let n = w.len().min(buf.len()) - 1;
    buf[..n].copy_from_slice(&w[..n]);
    buf[n] = 0;
}

pub(crate) fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}

pub(crate) const EMPTY: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

/// The width and height of `r`.
pub(crate) fn size(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}

/// The size of `T` for a Win32 size field.
pub(crate) fn size_of<T>() -> u32 {
    std::mem::size_of::<T>() as u32
}

/// `sym` of a DLL loaded from the system directory only.
///
/// Functions of DLLs that Windows does not always take from there
/// (comctl32, dwmapi, gdiplus, uxtheme) are looked up this way instead of
/// being imported: with an import, such a DLL planted next to the program (say
/// in the downloads folder) would be loaded at its start. Functions that older
/// Windows versions lack are too, so the program still starts there.
pub(crate) fn find(dll: &str, sym: &CStr) -> FARPROC {
    // SAFETY: both names are NUL-terminated; the module stays loaded.
    unsafe {
        let module = LoadLibraryExW(wide(dll).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, sym.as_ptr().cast())
    }
}

/// Declares `fn name() -> Option<its function pointer>`, looked up once with
/// [`find`].
macro_rules! system_fn {
    ($($name:ident = $dll:literal, $sym:literal, fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {$(
        pub(crate) fn $name() -> Option<unsafe extern "system" fn($($arg),*) $(-> $ret)?> {
            static F: std::sync::OnceLock<Option<unsafe extern "system" fn($($arg),*) $(-> $ret)?>> =
                std::sync::OnceLock::new();
            *F.get_or_init(|| {
                let f = $crate::win::sys::find($dll, $sym)?;
                // SAFETY: the declared type is the function's documented signature.
                Some(unsafe {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn($($arg),*) $(-> $ret)?,
                    >(f)
                })
            })
        }
    )*};
}
pub(crate) use system_fn;

/// A GDI object (brush, font, pen, region, bitmap) deleted on drop. May be
/// null if Windows could not make it.
pub(crate) struct Gdi(pub HGDIOBJ);

impl Gdi {
    pub fn brush(color: COLORREF) -> Gdi {
        // SAFETY: no pointers.
        Gdi(unsafe { CreateSolidBrush(color) })
    }

    pub fn font(lf: &LOGFONTW) -> Gdi {
        // SAFETY: lf is a valid LOGFONTW.
        Gdi(unsafe { CreateFontIndirectW(lf) })
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we own the object.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// The device context of a window (or of the screen), released on drop.
pub(crate) struct WindowDc {
    hwnd: HWND,
    pub dc: HDC,
}

impl WindowDc {
    /// `None` if there is none.
    pub fn get(hwnd: HWND) -> Option<WindowDc> {
        // SAFETY: an invalid hwnd gives a null DC.
        let dc = unsafe { GetDC(hwnd) };
        (!dc.is_null()).then_some(WindowDc { hwnd, dc })
    }
}

impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: got with GetDC for the same window on this thread.
        unsafe { ReleaseDC(self.hwnd, self.dc) };
    }
}

/// An object selected into a device context until dropped.
pub(crate) struct Selected {
    dc: HDC,
    old: *mut c_void,
}

impl Selected {
    pub fn new(dc: HDC, obj: HGDIOBJ) -> Selected {
        // SAFETY: a wrong object fails with null.
        Selected { dc, old: unsafe { SelectObject(dc, obj) } }
    }
}

impl Drop for Selected {
    fn drop(&mut self) {
        if !self.old.is_null() {
            // SAFETY: puts back what was selected before.
            unsafe { SelectObject(self.dc, self.old) };
        }
    }
}
