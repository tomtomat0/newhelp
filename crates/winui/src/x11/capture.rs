//! Pictures of windows, for tests and screenshots.

use super::paint::rgb_bytes;
use super::raster::Canvas;
use crate::{Window, WindowHandle};
use std::io;
use std::path::Path;

impl Window {
    /// The client area as it looks now.
    pub(crate) fn picture(&self) -> Canvas {
        let (cx, cy) = self.client_size_px();
        let mut canvas = Canvas::new(cx, cy);
        self.draw(&mut canvas);
        canvas
    }
}

/// Writes a PNG of the window's client area to `path` (its frame belongs to the window
/// manager and is not part of it). The window may be hidden. It may be called on any
/// thread.
pub fn capture(w: &WindowHandle, path: &Path) -> io::Result<()> {
    let picture = w.call(Window::picture).ok_or_else(|| io::Error::other("the window is gone"))?;
    let rgb: Vec<u8> = picture.pixels.iter().copied().flat_map(rgb_bytes).collect();
    let (cx, cy) = (picture.width as u32, picture.height as u32);
    image::save_buffer_with_format(path, &rgb, cx, cy, image::ColorType::Rgb8, image::ImageFormat::Png)
        .map_err(io::Error::other)
}
