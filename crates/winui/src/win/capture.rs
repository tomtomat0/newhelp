//! Pictures of windows and checks of their layout, for tests and screenshots.

use super::sys::{rect, size, size_of, system_fn, Gdi, Selected, WindowDc, EMPTY};
use super::window::{window_rect, Window, WindowHandle};
use std::io;
use std::path::Path;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, RedrawWindow, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HDC, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

system_fn! {
    dwm_flush = "dwmapi.dll", c"DwmFlush", fn() -> i32;
}

const PW_RENDERFULLCONTENT: u32 = 2;
/// How long `capture` keeps trying on a busy desktop to get two equal, complete
/// pictures in a row.
const BUDGET: Duration = Duration::from_secs(3);
/// A pixel (BGRA) that no palette uses. The bitmap is filled with it first, which
/// tells a window that was not painted from one painted black (high contrast).
const SENTINEL: [u8; 4] = [0x5A, 0xA5, 0x5A, 0x00];

/// A device context of our own, deleted on drop.
struct MemoryDc(HDC);

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { DeleteDC(self.0) };
    }
}

/// Writes a PNG of the whole window (frame included) to `path`. The window must be
/// shown (it may be off-screen). It may be called on any thread.
pub fn capture(w: &WindowHandle, path: &Path) -> io::Result<()> {
    let hwnd = w.hwnd();
    let (cx, cy) = size(&window_rect(hwnd));
    if cx <= 0 || cy <= 0 {
        return Err(io::Error::other("the window has no size"));
    }
    let failed = |what: &str| io::Error::other(format!("{what} failed"));
    let screen = WindowDc::get(null_mut()).ok_or_else(|| failed("GetDC"))?;
    // SAFETY: a valid DC, freed by MemoryDc.
    let dc = MemoryDc(unsafe { CreateCompatibleDC(screen.dc) });
    if dc.0.is_null() {
        return Err(failed("CreateCompatibleDC"));
    }
    // SAFETY: plain data.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>(),
        biWidth: cx,
        biHeight: -cy, // top-down
        biPlanes: 1,
        biBitCount: 32,
        ..info.bmiHeader
    };
    let mut bits = null_mut();
    // SAFETY: a valid description and out pointer.
    let bitmap = Gdi(unsafe { CreateDIBSection(dc.0, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) });
    if bitmap.0.is_null() || bits.is_null() {
        return Err(failed("CreateDIBSection"));
    }
    let _selected = Selected::new(dc.0, bitmap.0);
    let len = cx as usize * cy as usize * 4;

    // A window shown a moment ago may not have its composed surface yet, or only part of
    // it (cards but no controls). Force a synchronous repaint and capture until two
    // pictures in a row are the same and not blank. Only the client area is compared: the
    // caption (focus, hover and animations) may change and is not what is tested.
    let client = client_rect_in_window(hwnd);
    let deadline = Instant::now() + BUDGET;
    let mut previous: Option<Vec<u8>> = None;
    while Instant::now() < deadline {
        // SAFETY: `bits` is the bitmap's `len` bytes, and nothing else uses them while a
        // slice exists.
        let picture = unsafe {
            RedrawWindow(
                hwnd,
                std::ptr::null(),
                null_mut(),
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN | RDW_ERASE,
            );
            if let Some(flush) = dwm_flush() {
                flush(); // the compositor has the repaint before PrintWindow asks
            }
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), len).as_chunks_mut::<4>().0.fill(SENTINEL);
            let printed = PrintWindow(hwnd, dc.0, PW_RENDERFULLCONTENT) != 0;
            printed.then(|| std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec())
        };
        // The lower half is below the caption.
        if let Some(picture) = picture.filter(|p| !unpainted(&p[len / 2..])) {
            if previous.as_ref().is_some_and(|p| same_rect(p, &picture, cx as usize, &client)) {
                return save(path, cx as u32, cy as u32, picture);
            }
            previous = Some(picture);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Err(io::Error::other("PrintWindow gave no complete, stable picture"))
}

/// Writes a BGRA picture as a PNG.
fn save(path: &Path, cx: u32, cy: u32, mut bgra: Vec<u8>) -> io::Result<()> {
    for px in bgra.as_chunks_mut::<4>().0 {
        *px = [px[2], px[1], px[0], 0xFF];
    }
    image::save_buffer_with_format(path, &bgra, cx, cy, image::ColorType::Rgba8, image::ImageFormat::Png)
        .map_err(io::Error::other)
}

/// The client area in the pixels of the whole window's picture; the whole window if it
/// cannot be told.
fn client_rect_in_window(hwnd: HWND) -> RECT {
    let outer = window_rect(hwnd);
    let (wx, wy) = size(&outer);
    let (mut client, mut at) = (EMPTY, POINT { x: 0, y: 0 });
    // SAFETY: valid out pointers.
    let ok = unsafe { GetClientRect(hwnd, &mut client) != 0 && ClientToScreen(hwnd, &mut at) != 0 };
    let (cw, ch) = size(&client);
    if !ok || cw <= 0 || ch <= 0 {
        return rect(0, 0, wx, wy);
    }
    let (x, y) = (at.x - outer.left, at.y - outer.top);
    rect(x, y, (x + cw).min(wx), (y + ch).min(wy))
}

/// Whether the BGRA pictures `a` and `b`, `width` pixels wide, are the same inside `r`.
fn same_rect(a: &[u8], b: &[u8], width: usize, r: &RECT) -> bool {
    if a.len() != b.len() || r.left < 0 || r.top < 0 || r.right <= r.left || r.bottom <= r.top {
        return a == b;
    }
    (r.top as usize..r.bottom as usize).all(|y| {
        let row = (y * width + r.left as usize) * 4..(y * width + r.right as usize) * 4;
        a.get(row.clone()) == b.get(row)
    })
}

/// Whether nothing was drawn into a bitmap filled with SENTINEL.
fn unpainted(bgra: &[u8]) -> bool {
    bgra.as_chunks::<4>().0.iter().all(|px| px[..3] == SENTINEL[..3])
}

/// The visible controls' layout problems: for each pair whose rectangles intersect,
/// `A|B` with their texts, and for each that is not entirely inside the client area,
/// `A|window`. Cards are not controls and never count.
pub fn overlaps(w: &Window) -> Vec<String> {
    let (cw, ch) = w.client_size();
    let visible: Vec<_> = w.controls().into_iter().filter(|c| c.is_visible()).collect();
    let mut out = Vec::new();
    for (i, a) in visible.iter().enumerate() {
        let (ax, ay, acx, acy) = a.rect();
        if ax < 0 || ay < 0 || ax + acx > cw || ay + acy > ch {
            out.push(format!("{}|window", a.text()));
        }
        for b in &visible[i + 1..] {
            let (bx, by, bcx, bcy) = b.rect();
            if ax < bx + bcx && bx < ax + acx && ay < by + bcy && by < ay + acy {
                out.push(format!("{}|{}", a.text(), b.text()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_compared_in_the_client_area() {
        let a = vec![0u8; 4 * 4 * 4];
        let mut b = a.clone();
        b[0] = 1; // the caption changed
        assert!(same_rect(&a, &b, 4, &rect(1, 1, 3, 4)));
        b[(2 * 4 + 1) * 4] = 1;
        assert!(!same_rect(&a, &b, 4, &rect(1, 1, 3, 4)));
        assert!(unpainted(&SENTINEL.repeat(3)) && !unpainted(&[0, 0, 0, 0]));
    }
}
