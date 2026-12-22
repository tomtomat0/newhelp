//! Anti-aliased shapes through the GDI+ flat API (gdiplus.dll). GDI+ is
//! started once per process and never shut down. If it cannot start, the
//! shapes fall back to plain GDI (jagged corners, but drawn).

use super::sys::{rect, size, system_fn, Gdi, Selected};
use crate::win::sys::wide;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC, DrawTextW, FillRect, GetStockObject,
    Polyline, RoundRect, SetBkMode, SetTextColor, DRAW_TEXT_FORMAT, HDC, HFONT, NULL_BRUSH, PS_INSIDEFRAME, PS_NULL,
    PS_SOLID, SRCCOPY, TRANSPARENT,
};

type Obj = *mut c_void; // GpGraphics, GpBrush, GpPen, GpPath

/// GdiplusStartupInput.
#[repr(C)]
pub(crate) struct StartupInput {
    version: u32,
    debug_event_callback: *const c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

/// GpPointF: a point in pixels.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PointF {
    pub x: f32,
    pub y: f32,
}

pub(crate) fn pt(x: f32, y: f32) -> PointF {
    PointF { x, y }
}

system_fn! {
    gdiplus_startup = "gdiplus.dll", c"GdiplusStartup", fn(*mut usize, *const StartupInput, *mut c_void) -> i32;
    gdip_create_from_hdc = "gdiplus.dll", c"GdipCreateFromHDC", fn(HDC, *mut Obj) -> i32;
    gdip_delete_graphics = "gdiplus.dll", c"GdipDeleteGraphics", fn(Obj) -> i32;
    gdip_set_smoothing_mode = "gdiplus.dll", c"GdipSetSmoothingMode", fn(Obj, i32) -> i32;
    gdip_set_pixel_offset_mode = "gdiplus.dll", c"GdipSetPixelOffsetMode", fn(Obj, i32) -> i32;
    gdip_create_solid_fill = "gdiplus.dll", c"GdipCreateSolidFill", fn(u32, *mut Obj) -> i32;
    gdip_delete_brush = "gdiplus.dll", c"GdipDeleteBrush", fn(Obj) -> i32;
    gdip_create_pen = "gdiplus.dll", c"GdipCreatePen1", fn(u32, f32, i32, *mut Obj) -> i32;
    gdip_delete_pen = "gdiplus.dll", c"GdipDeletePen", fn(Obj) -> i32;
    gdip_set_pen_line_join = "gdiplus.dll", c"GdipSetPenLineJoin", fn(Obj, i32) -> i32;
    gdip_set_pen_start_cap = "gdiplus.dll", c"GdipSetPenStartCap", fn(Obj, i32) -> i32;
    gdip_set_pen_end_cap = "gdiplus.dll", c"GdipSetPenEndCap", fn(Obj, i32) -> i32;
    gdip_create_path = "gdiplus.dll", c"GdipCreatePath", fn(i32, *mut Obj) -> i32;
    gdip_delete_path = "gdiplus.dll", c"GdipDeletePath", fn(Obj) -> i32;
    gdip_add_path_arc = "gdiplus.dll", c"GdipAddPathArc", fn(Obj, f32, f32, f32, f32, f32, f32) -> i32;
    gdip_add_path_rectangle = "gdiplus.dll", c"GdipAddPathRectangle", fn(Obj, f32, f32, f32, f32) -> i32;
    gdip_add_path_ellipse = "gdiplus.dll", c"GdipAddPathEllipse", fn(Obj, f32, f32, f32, f32) -> i32;
    gdip_close_path_figure = "gdiplus.dll", c"GdipClosePathFigure", fn(Obj) -> i32;
    gdip_fill_path = "gdiplus.dll", c"GdipFillPath", fn(Obj, Obj, Obj) -> i32;
    gdip_draw_arc = "gdiplus.dll", c"GdipDrawArc", fn(Obj, Obj, f32, f32, f32, f32, f32, f32) -> i32;
    gdip_draw_lines = "gdiplus.dll", c"GdipDrawLines", fn(Obj, Obj, *const PointF, i32) -> i32;
}

const SMOOTHING_MODE_ANTI_ALIAS: i32 = 4;
const PIXEL_OFFSET_MODE_HALF: i32 = 4;
const UNIT_PIXEL: i32 = 2;
const FILL_MODE_ALTERNATE: i32 = 0;
const LINE_JOIN_ROUND: i32 = 2;
const LINE_CAP_ROUND: i32 = 2;

/// Starts GDI+ once and reports whether it runs.
fn gdiplus_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(|| {
        let Some(startup) = gdiplus_startup() else { return false };
        let input = StartupInput {
            version: 1,
            debug_event_callback: std::ptr::null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        let mut token = 0;
        // SAFETY: valid pointers; without suppressed thread the output may be null.
        unsafe { startup(&mut token, &input, null_mut()) == 0 }
    })
}

/// A COLORREF (0x00BBGGRR) as an opaque GDI+ ARGB (0xFFRRGGBB).
fn argb(c: u32) -> u32 {
    0xFF00_0000 | (c & 0xFF) << 16 | (c & 0xFF00) | c >> 16 & 0xFF
}

/// A GDI+ object deleted on drop.
struct Owned {
    obj: Obj,
    delete: Option<unsafe extern "system" fn(Obj) -> i32>,
}

impl Owned {
    /// The object `create` makes (it returns the GDI+ status), `None` if it
    /// fails.
    fn make(
        delete: Option<unsafe extern "system" fn(Obj) -> i32>,
        create: impl FnOnce(&mut Obj) -> Option<i32>,
    ) -> Option<Owned> {
        let mut obj = null_mut();
        (create(&mut obj)? == 0).then_some(Owned { obj, delete })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(delete) = self.delete {
            // SAFETY: we own the object.
            unsafe { delete(self.obj) };
        }
    }
}

/// A closed shape made of rounded rectangles and ellipses.
struct Path(Owned);

impl Path {
    fn new() -> Option<Path> {
        // SAFETY: (all calls here) a valid out pointer.
        Owned::make(gdip_delete_path(), |p| Some(unsafe { gdip_create_path()?(FILL_MODE_ALTERNATE, p) })).map(Path)
    }

    /// Adds a closed rounded rectangle with corner radius `r`.
    fn round_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<()> {
        let p = self.0.obj;
        let r = r.min(w / 2.0).min(h / 2.0);
        // SAFETY: p is a live path.
        unsafe {
            if r <= 0.0 {
                gdip_add_path_rectangle()?(p, x, y, w, h);
                return Some(());
            }
            let d = 2.0 * r;
            let arc = gdip_add_path_arc()?;
            arc(p, x, y, d, d, 180.0, 90.0);
            arc(p, x + w - d, y, d, d, 270.0, 90.0);
            arc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            arc(p, x, y + h - d, d, d, 90.0, 90.0);
            gdip_close_path_figure()?(p);
        }
        Some(())
    }

    fn ellipse(&self, x: f32, y: f32, w: f32, h: f32) -> Option<()> {
        // SAFETY: a live path.
        unsafe { gdip_add_path_ellipse()?(self.0.obj, x, y, w, h) };
        Some(())
    }
}

/// A GDI+ Graphics on an HDC, anti-aliased, with pixel centres at +0.5 so
/// integer rectangles cover whole pixels.
struct Graphics(Owned);

impl Graphics {
    fn new(hdc: HDC) -> Option<Graphics> {
        if !gdiplus_ready() {
            return None;
        }
        // SAFETY: hdc is a device context; valid out pointer.
        let g = Owned::make(gdip_delete_graphics(), |g| Some(unsafe { gdip_create_from_hdc()?(hdc, g) }))?;
        // SAFETY: a live graphics.
        unsafe {
            gdip_set_smoothing_mode()?(g.obj, SMOOTHING_MODE_ANTI_ALIAS);
            gdip_set_pixel_offset_mode()?(g.obj, PIXEL_OFFSET_MODE_HALF);
        }
        Some(Graphics(g))
    }

    /// Fills what `build` adds to a new path in `color`.
    fn fill(&self, color: u32, build: impl FnOnce(&Path) -> Option<()>) -> Option<()> {
        let path = Path::new()?;
        // SAFETY: a valid out pointer; then live objects.
        let brush = Owned::make(gdip_delete_brush(), |b| Some(unsafe { gdip_create_solid_fill()?(argb(color), b) }))?;
        build(&path)?;
        unsafe { gdip_fill_path()?(self.0.obj, brush.obj, path.0.obj) };
        Some(())
    }
}

/// A pen with round caps and joins.
fn pen(color: u32, width: f32) -> Option<Owned> {
    // SAFETY: a valid out pointer; then a live pen.
    unsafe {
        let p = Owned::make(gdip_delete_pen(), |p| Some(gdip_create_pen()?(argb(color), width, UNIT_PIXEL, p)))?;
        gdip_set_pen_line_join()?(p.obj, LINE_JOIN_ROUND);
        gdip_set_pen_start_cap()?(p.obj, LINE_CAP_ROUND);
        gdip_set_pen_end_cap()?(p.obj, LINE_CAP_ROUND);
        Some(p)
    }
}

/// The left, top, width and height of `r`.
fn xywh(r: &RECT) -> (f32, f32, f32, f32) {
    let (w, h) = size(r);
    (r.left as f32, r.top as f32, w as f32, h as f32)
}

/// Fills `r` (pixels) with corner radius `radius` (pixels).
pub(crate) fn fill_round_rect(hdc: HDC, r: &RECT, radius: i32, fill: u32) {
    let Some(g) = Graphics::new(hdc) else { return gdi_round_rect(hdc, r, radius, Shape::Fill(fill)) };
    let (x, y, w, h) = xywh(r);
    g.fill(fill, |p| p.round_rect(x, y, w, h, radius as f32));
}

/// Draws a border `width` pixels wide just inside `r`, with outer corner radius
/// `radius`. It fills the ring between the outer shape and the shape inset by
/// `width`, so the border stays crisp and the inside is left as it is.
pub(crate) fn stroke_round_rect(hdc: HDC, r: &RECT, radius: i32, width: i32, color: u32) {
    if width <= 0 {
        return;
    }
    let Some(g) = Graphics::new(hdc) else { return gdi_round_rect(hdc, r, radius, Shape::Border(width, color)) };
    let (x, y, w, h) = xywh(r);
    let bw = width as f32;
    g.fill(color, |p| {
        p.round_rect(x, y, w, h, radius as f32)?;
        if w > 2.0 * bw && h > 2.0 * bw {
            p.round_rect(x + bw, y + bw, w - 2.0 * bw, h - 2.0 * bw, (radius as f32 - bw).max(0.0))?;
        }
        Some(())
    });
}

/// Fills the ellipse in `r`.
pub(crate) fn fill_ellipse(hdc: HDC, r: &RECT, fill: u32) {
    let Some(g) = Graphics::new(hdc) else { return gdi_round_rect(hdc, r, r.right - r.left, Shape::Fill(fill)) };
    let (x, y, w, h) = xywh(r);
    g.fill(fill, |p| p.ellipse(x, y, w, h));
}

/// Draws part of a ring inside `r`, `width` pixels thick: `sweep` degrees
/// clockwise from `start` (0 is 3 o'clock). A sweep of 360 is a full ring.
pub(crate) fn stroke_arc(hdc: HDC, r: &RECT, start: f32, sweep: f32, width: i32, color: u32) {
    let (x, y, w, h) = xywh(r);
    let half = width as f32 / 2.0;
    let draw = || {
        let g = Graphics::new(hdc)?;
        let p = pen(color, width as f32)?;
        // SAFETY: live objects.
        unsafe {
            gdip_draw_arc()?(g.0.obj, p.obj, x + half, y + half, w - 2.0 * half, h - 2.0 * half, start, sweep);
        }
        Some(())
    };
    let _ = draw(); // without GDI+ there is no ring
}

/// Draws a polyline through `points` (pixels) with a round pen `width` pixels
/// wide: ticks and crosses.
pub(crate) fn stroke_lines(hdc: HDC, points: &[PointF], width: f32, color: u32) {
    if points.len() < 2 {
        return;
    }
    let Some(g) = Graphics::new(hdc) else { return gdi_polyline(hdc, points, width, color) };
    if let (Some(p), Some(draw)) = (pen(color, width), gdip_draw_lines()) {
        // SAFETY: live objects and a slice with its length.
        unsafe { draw(g.0.obj, p.obj, points.as_ptr(), points.len() as i32) };
    }
}

/// What the GDI fallback draws.
enum Shape {
    Fill(u32),
    /// A border's width and colour.
    Border(i32, u32),
}

fn gdi_round_rect(hdc: HDC, r: &RECT, radius: i32, shape: Shape) {
    // SAFETY: plain GDI calls; the objects outlive their selection.
    unsafe {
        let (brush, pen, extra) = match shape {
            // A null pen leaves out the last row and column.
            Shape::Fill(color) => (Some(Gdi::brush(color)), Gdi(CreatePen(PS_NULL, 0, 0)), 1),
            Shape::Border(width, color) => (None, Gdi(CreatePen(PS_INSIDEFRAME, width, color)), 0),
        };
        let _brush = Selected::new(hdc, brush.as_ref().map_or_else(|| GetStockObject(NULL_BRUSH), |b| b.0));
        let _pen = Selected::new(hdc, pen.0);
        RoundRect(hdc, r.left, r.top, r.right + extra, r.bottom + extra, 2 * radius, 2 * radius);
    }
}

fn gdi_polyline(hdc: HDC, points: &[PointF], width: f32, color: u32) {
    // SAFETY: as above; a slice with its length.
    unsafe {
        let pen = Gdi(CreatePen(PS_SOLID, ((width + 0.5) as i32).max(1), color));
        let _pen = Selected::new(hdc, pen.0);
        let points: Vec<POINT> =
            points.iter().map(|p| POINT { x: (p.x + 0.5) as i32, y: (p.y + 0.5) as i32 }).collect();
        Polyline(hdc, points.as_ptr(), points.len() as i32);
    }
}

/// Runs `paint` with an off-screen bitmap the size of `r` and its rectangle,
/// then copies it to `r` of `hdc` in one go so nothing flickers. If there is no
/// memory for the bitmap, `paint` draws to `hdc` itself.
pub(crate) fn buffered(hdc: HDC, r: &RECT, paint: impl FnOnce(HDC, RECT)) {
    let (w, h) = size(r);
    // SAFETY: the bitmap is deselected before it is deleted, the DC deleted last.
    unsafe {
        let dc = if w > 0 && h > 0 { CreateCompatibleDC(hdc) } else { null_mut() };
        if dc.is_null() {
            return paint(hdc, *r);
        }
        let bmp = Gdi(CreateCompatibleBitmap(hdc, w, h));
        if bmp.0.is_null() {
            paint(hdc, *r);
        } else {
            let selected = Selected::new(dc, bmp.0);
            paint(dc, rect(0, 0, w, h));
            BitBlt(hdc, r.left, r.top, w, h, dc, 0, 0, SRCCOPY);
            drop(selected);
        }
        DeleteDC(dc);
    }
}

/// Fills `r` with a solid colour.
pub(crate) fn fill_solid(hdc: HDC, r: &RECT, color: u32) {
    // SAFETY: valid rectangle and brush.
    unsafe { FillRect(hdc, r, Gdi::brush(color).0) };
}

/// Draws `s` in `font` and `color` inside `r` with DrawTextW `flags`. With
/// DT_CALCRECT it only measures; it returns the rectangle DrawTextW leaves.
pub(crate) fn draw_text(hdc: HDC, s: &str, font: HFONT, color: u32, r: RECT, flags: DRAW_TEXT_FORMAT) -> RECT {
    let mut r = r;
    let _font = Selected::new(hdc, font);
    // SAFETY: a NUL-terminated string and a valid rectangle.
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        DrawTextW(hdc, wide(s).as_ptr(), -1, &mut r, flags);
    }
    r
}
