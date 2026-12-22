//! Pictures of the helpee's screen, small enough to send: [`capture`] reads
//! the whole desktop, [`scale`] shrinks it, and [`encode_jpeg`] compresses it
//! to fit a byte limit. [`shot`] does all three.
//!
//! Errors are written to follow "screen could not be captured: ".

use crate::session::CaptureFn;
use anyhow::{bail, Context};
use image::{codecs::jpeg::JpegEncoder, RgbImage};
use nh_core::{proto::Image, secure::MAX_PLAINTEXT};
use std::sync::Arc;

/// The longest side, in pixels, of a picture [`shot`] sends. Larger pictures
/// are no clearer to a model, only bigger.
pub const MAX_SIDE: u32 = 1568;

/// The largest JPEG that fits a message, where its bytes travel as base64.
pub const MAX_SHOT: usize = (MAX_PLAINTEXT - (64 << 10)) / 4 * 3;

/// The JPEG qualities [`encode_jpeg`] tries, best first.
const QUALITIES: [u8; 4] = [80, 65, 50, 35];

/// The desktop can't be read: no interactive session, or a locked or secure
/// desktop. Found with `downcast_ref` in [`capture`]'s errors.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NoDesktop(String);

/// A [`crate::Deps::capture`] that takes a [`shot`] of this process's desktop.
pub fn capture_fn(max_bytes: usize) -> CaptureFn {
    Arc::new(move || Box::pin(async move { tokio::task::spawn_blocking(move || shot(max_bytes)).await? }))
}

/// Captures the screen, scales it to at most [`MAX_SIDE`] pixels a side and
/// encodes it as a JPEG of at most `max_bytes` bytes (see [`MAX_SHOT`]).
pub fn shot(max_bytes: usize) -> anyhow::Result<Image> {
    let img = scale(capture()?, MAX_SIDE);
    let data = encode_jpeg(&img, max_bytes)?;
    Ok(Image { mime: "image/jpeg".into(), data, width: img.width().into(), height: img.height().into() })
}

/// Shrinks `src`, keeping its aspect ratio, so that neither side is longer
/// than `max_side` (at least 1). Each new pixel is the average of the source
/// area it covers, weighted by how much of each source pixel falls inside it,
/// so text and thin lines blur rather than vanish. If `src` already fits it is
/// returned unchanged.
pub fn scale(src: RgbImage, max_side: u32) -> RgbImage {
    let max_side = max_side.max(1);
    let (sw, sh) = src.dimensions();
    if sw <= max_side && sh <= max_side {
        return src;
    }
    let (dw, dh) =
        if sh > sw { (scale_side(sw, max_side, sh), max_side) } else { (max_side, scale_side(sh, max_side, sw)) };
    let (cols, rows) = (spans(sw, dw), spans(sh, dh));

    // For each new row: add up the source rows it covers (weights sum to sh),
    // then add up the columns each new pixel covers (weights sum to sw), and
    // divide by sw*sh.
    let mut acc = vec![0u32; sw as usize * 3];
    let total = u64::from(sw) * u64::from(sh);
    let mut out = Vec::with_capacity(dw as usize * dh as usize * 3);
    let lines: Vec<&[u8]> = src.as_raw().chunks_exact(sw as usize * 3).collect();
    for row in &rows {
        acc.fill(0);
        for (y, weight) in row {
            for (a, v) in acc.iter_mut().zip(lines[*y]) {
                *a += weight * u32::from(*v);
            }
        }
        for col in &cols {
            let mut sum = [0u64; 3];
            for (x, weight) in col {
                for (s, a) in sum.iter_mut().zip(&acc[x * 3..]) {
                    *s += u64::from(*weight) * u64::from(*a);
                }
            }
            out.extend(sum.map(|s| ((s + total / 2) / total) as u8));
        }
    }
    RgbImage::from_raw(dw, dh, out).expect("three bytes for each pixel")
}

/// `side * num / den`, rounded, and at least 1.
fn scale_side(side: u32, num: u32, den: u32) -> u32 {
    let (side, num, den) = (u64::from(side), u64::from(num), u64::from(den));
    ((side * num + den / 2) / den).max(1) as u32
}

/// For each of `dn` new pixels along a side of `sn` source pixels, the source
/// pixels it covers and how much of each. Measured in units of 1/dn of a
/// source pixel, new pixel d covers [d*sn, (d+1)*sn) and source pixel i covers
/// [i*dn, (i+1)*dn), so the weights are whole numbers and each new pixel's
/// weights sum to sn.
fn spans(sn: u32, dn: u32) -> Vec<Vec<(usize, u32)>> {
    let (sn, dn) = (sn as usize, dn as usize);
    let span = |d: usize| {
        let (lo, hi) = (d * sn, (d + 1) * sn);
        (lo / dn..hi.div_ceil(dn)).map(|i| (i, (hi.min((i + 1) * dn) - lo.max(i * dn)) as u32)).collect()
    };
    (0..dn).map(span).collect()
}

/// Compresses `img` as a JPEG of at most `max_bytes` bytes, trying lower
/// qualities in turn. It fails if even the lowest is too large.
pub fn encode_jpeg(img: &RgbImage, max_bytes: usize) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    for q in QUALITIES {
        buf.clear();
        JpegEncoder::new_with_quality(&mut buf, q).encode_image(img).context("JPEG encoding failed")?;
        if buf.len() <= max_bytes {
            return Ok(buf);
        }
    }
    bail!("the picture is too large to send ({} bytes at the lowest quality, at most {max_bytes} allowed)", buf.len())
}

/// The picture in a top-down bitmap whose pixels are blue, green, red, unused.
/// Fails if every pixel is black, which is what reading a locked desktop, a
/// minimised remote session or the secure desktop gives: no picture is better
/// than a black one the agent would take for the helpee's screen.
#[cfg_attr(not(windows), allow(dead_code))]
fn from_bgrx(bgrx: &[u8], w: u32, h: u32) -> anyhow::Result<RgbImage> {
    let rgb: Vec<u8> = bgrx.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    if rgb.iter().all(|b| *b == 0) {
        bail!(NoDesktop("the screen is black (locked, minimised remote session or secure desktop)".into()));
    }
    RgbImage::from_raw(w, h, rgb).context("the picture has the wrong size")
}

#[cfg(not(windows))]
pub fn capture() -> anyhow::Result<RgbImage> {
    bail!(NoDesktop("the screen can be read on Windows only".into()))
}

/// Takes a picture of the whole virtual desktop (every monitor) of the session
/// the program runs in, at the resolution Windows reports to it. It fails,
/// rather than returning a black picture, when the desktop can't be read (for
/// example while it is locked or a UAC prompt shows) or the picture is all
/// black.
#[cfg(windows)]
pub fn capture() -> anyhow::Result<RgbImage> {
    use std::{io::Error, ptr::null_mut};
    use windows_sys::Win32::{
        Graphics::Gdi::*,
        UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        },
    };

    /// Runs its closure when dropped: gives a GDI object back.
    struct Defer<F: FnMut()>(F);
    impl<F: FnMut()> Drop for Defer<F> {
        fn drop(&mut self) {
            (self.0)()
        }
    }

    // SAFETY: takes any index.
    let [x, y, w, h] = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN]
        .map(|i| unsafe { GetSystemMetrics(i) });
    if w <= 0 || h <= 0 {
        bail!(NoDesktop("the desktop could not be read: the screen size is unknown".into()));
    }
    // SAFETY: every object is checked before it is used and given back exactly
    // once, in the reverse order; `bits` points at w*h*4 bytes for as long as
    // the bitmap exists, and is read only after GdiFlush.
    unsafe {
        let screen = GetDC(null_mut());
        if screen.is_null() {
            bail!(NoDesktop(format!("the desktop could not be read (GetDC: {})", Error::last_os_error())));
        }
        let _screen = Defer(|| {
            ReleaseDC(null_mut(), screen);
        });
        let mem = CreateCompatibleDC(screen);
        if mem.is_null() {
            bail!("no memory for the picture (CreateCompatibleDC: {})", Error::last_os_error());
        }
        let _mem = Defer(|| {
            DeleteDC(mem);
        });
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // negative: rows run top to bottom
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() {
            bail!("no memory for a {w}x{h} picture (CreateDIBSection: {})", Error::last_os_error());
        }
        let _bitmap = Defer(|| {
            DeleteObject(bitmap);
        });
        if bits.is_null() {
            bail!("no memory for a {w}x{h} picture (CreateDIBSection gave no pixels)");
        }
        let old = SelectObject(mem, bitmap);
        if old.is_null() {
            bail!("the picture could not be prepared (SelectObject: {})", Error::last_os_error());
        }
        // A bitmap must be deselected before it is deleted.
        let _selected = Defer(|| {
            SelectObject(mem, old);
        });
        // CAPTUREBLT includes layered (see-through) windows.
        if BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT) == 0 {
            bail!(NoDesktop(format!(
                "the desktop could not be read; it may be locked or showing a secure prompt (BitBlt: {})",
                Error::last_os_error()
            )));
        }
        GdiFlush();
        from_bgrx(std::slice::from_raw_parts(bits.cast(), w as usize * h as usize * 4), w as u32, h as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn scale_sizes() {
        for (w, h, max, want) in [
            (7680, 2160, MAX_SIDE, (1568, 441)),
            (2160, 7680, MAX_SIDE, (441, 1568)),
            (100, 50, MAX_SIDE, (100, 50)),
            (3000, 1, 100, (100, 1)), // never rounds a side down to nothing
        ] {
            // Whatever the ratio, a uniform colour stays as it is.
            let c = Rgb([37, 141, 230]);
            let got = scale(RgbImage::from_pixel(w, h, c), max);
            assert_eq!(got.dimensions(), want);
            assert!(got.pixels().all(|p| *p == c));
        }
        let mut small = RgbImage::from_pixel(100, 50, Rgb([1, 2, 3]));
        small.put_pixel(99, 49, Rgb([9, 8, 7]));
        assert_eq!(scale(small.clone(), MAX_SIDE), small);
    }

    /// Half a, half b scaled to 3 columns: the middle one covers a third of
    /// the source, half of it on each side of the seam.
    #[test]
    fn scale_averages_at_a_seam() {
        let (a, b) = (Rgb([200, 0, 100]), Rgb([100, 200, 0]));
        let got = scale(RgbImage::from_fn(200, 100, |x, _| if x < 100 { a } else { b }), 3);
        assert_eq!(got.dimensions(), (3, 2));
        for row in got.rows() {
            assert_eq!(row.copied().collect::<Vec<_>>(), [a, Rgb([150, 100, 50]), b]);
        }
    }

    #[test]
    fn jpeg_fits() {
        let mut seed = 1u32;
        let side = MAX_SIDE;
        let img = RgbImage::from_fn(side, side, |x, y| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let n = seed >> 16 & 31;
            Rgb([(x * 200 / side + n) as u8, (y * 200 / side + n) as u8, (100 + n) as u8])
        });
        let best = encode_jpeg(&img, usize::MAX).unwrap().len();
        let limit = best * 2 / 3; // so that quality 80 does not fit
        let b = encode_jpeg(&img, limit).unwrap();
        assert!(b.len() <= limit);
        let got = image::load_from_memory(&b).unwrap();
        assert_eq!((got.width(), got.height()), img.dimensions());
        assert!(encode_jpeg(&img, 100).is_err());
    }

    #[test]
    fn bitmaps() {
        let img = from_bgrx(&[10, 20, 30, 0, 40, 50, 60, 7, 70, 80, 90, 0, 1, 2, 3, 255], 2, 2).unwrap();
        assert_eq!(img.as_raw(), &[30, 20, 10, 60, 50, 40, 90, 80, 70, 3, 2, 1]);
        // The unused byte does not count; one pixel that is not black does.
        let mut black = [0, 0, 0, 255].repeat(16);
        let e = from_bgrx(&black, 4, 4).unwrap_err();
        assert_eq!(e.to_string(), "the screen is black (locked, minimised remote session or secure desktop)");
        assert!(e.is::<NoDesktop>());
        black[61] = 1;
        assert!(from_bgrx(&black, 4, 4).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn real_desktop() {
        match shot(2 << 20) {
            Err(e) if e.is::<NoDesktop>() => eprintln!("no readable desktop: {e}"),
            r => {
                let i = r.unwrap();
                let got = image::load_from_memory(&i.data).unwrap();
                assert_eq!(
                    (i64::from(got.width()), i64::from(got.height()), &*i.mime),
                    (i.width, i.height, "image/jpeg")
                );
                assert!(i.data.len() <= 2 << 20 && i.width.max(i.height) <= MAX_SIDE.into());
            }
        }
    }
}
