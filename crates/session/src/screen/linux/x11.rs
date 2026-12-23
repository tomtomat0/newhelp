//! Reading X11's root window, which shows every monitor.

use super::no_desktop;
use anyhow::{bail, Context};
use image::RgbImage;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder, VisualClass},
    rust_connection::RustConnection,
};

/// The most bytes to ask for at once.
const PART: usize = 4 << 20;

/// How the server puts a colour into the bytes of a pixel.
struct Layout {
    bits: usize,
    /// Bits between the starts of two rows are a multiple of this.
    pad: usize,
    big_endian: bool,
    /// Which bits are red, green and blue.
    masks: [u32; 3],
}

impl Layout {
    fn row_bytes(&self, width: usize) -> usize {
        (width * self.bits).div_ceil(self.pad) * self.pad / 8
    }

    /// Adds the colours of the rows in `data` to `rgb`.
    fn read(&self, data: &[u8], width: usize, rgb: &mut Vec<u8>) {
        for row in data.chunks_exact(self.row_bytes(width)) {
            for pixel in row.chunks_exact(self.bits / 8).take(width) {
                let join = |value: u32, b: &u8| value << 8 | u32::from(*b);
                let value = if self.big_endian { pixel.iter().fold(0, join) } else { pixel.iter().rev().fold(0, join) };
                rgb.extend(self.masks.map(|mask| level(value, mask)));
            }
        }
    }
}

/// The bits of `value` in `mask` (which lie next to each other) as 0 to 255.
fn level(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let (value, most) = (u64::from((value & mask) >> shift), u64::from(mask >> shift));
    ((value * 255 + most / 2) / most) as u8
}

pub fn capture() -> anyhow::Result<RgbImage> {
    let (x, screen) =
        RustConnection::connect(None).map_err(|e| no_desktop(format!("the desktop could not be reached ({e})")))?;
    let setup = x.setup();
    let screen = setup.roots.get(screen).context("the desktop has no screen")?;
    // Its size now; the screen's may be from before a monitor was added.
    let size = x.get_geometry(screen.root)?.reply().context("the desktop could not be read")?;
    let (width, height) = (size.width, size.height);
    let format = setup.pixmap_formats.iter().find(|f| f.depth == screen.root_depth).context("a strange screen")?;
    let mut visuals = screen.allowed_depths.iter().flat_map(|d| &d.visuals);
    let visual = visuals.find(|v| v.visual_id == screen.root_visual).context("a strange screen")?;
    if visual.class != VisualClass::TRUE_COLOR || !matches!(format.bits_per_pixel, 16 | 24 | 32) {
        bail!("screens with {} colour bits are not supported", screen.root_depth);
    }
    if width == 0 || height == 0 {
        bail!(no_desktop("the desktop could not be read: it has no size"));
    }
    let layout = Layout {
        bits: format.bits_per_pixel.into(),
        pad: format.scanline_pad.max(8).into(),
        big_endian: setup.image_byte_order == ImageOrder::MSB_FIRST,
        masks: [visual.red_mask, visual.green_mask, visual.blue_mask],
    };

    let row = layout.row_bytes(width.into());
    let rows = (PART / row).clamp(1, height.into()) as u16;
    let mut rgb = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    let mut y = 0;
    while y < height {
        let rows = rows.min(height - y);
        let part = x.get_image(ImageFormat::Z_PIXMAP, screen.root, 0, y as i16, width, rows, u32::MAX)?;
        let part = part.reply().map_err(|e| no_desktop(format!("the desktop could not be read ({e})")))?;
        let data = part.data.get(..row * usize::from(rows)).context("the desktop gave only a part of the picture")?;
        layout.read(data, width.into(), &mut rgb);
        y += rows;
    }
    RgbImage::from_raw(width.into(), height.into(), rgb).context("the picture has the wrong size")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(bits: usize, big_endian: bool, masks: [u32; 3], width: usize, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Layout { bits, pad: 32, big_endian, masks }.read(data, width, &mut out);
        out
    }

    #[test]
    fn layouts() {
        let masks = [0xff0000, 0xff00, 0xff];
        assert_eq!(rgb(32, false, masks, 2, &[1, 2, 3, 255, 4, 5, 6, 0]), [3, 2, 1, 6, 5, 4]);
        assert_eq!(rgb(32, true, masks, 1, &[255, 1, 2, 3]), [1, 2, 3]);
        assert_eq!(rgb(24, false, masks, 1, &[1, 2, 3, 9, 4, 5, 6, 9]), [3, 2, 1, 6, 5, 4]);
        // Ten bits a colour.
        let ten = [0x3ff << 20, 0x3ff << 10, 0x3ff];
        let value = 1023u32 << 20 | 512 << 10 | 4;
        assert_eq!(rgb(32, false, ten, 1, &value.to_le_bytes()), [255, 128, 1]);
        let five = [0xf800, 0x7e0, 0x1f];
        assert_eq!(rgb(16, false, five, 1, &[0xff, 0xff, 0, 0, 0x1f, 0, 0, 0]), [255, 255, 255, 0, 0, 255]);
    }
}
