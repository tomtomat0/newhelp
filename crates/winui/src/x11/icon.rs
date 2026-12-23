//! The program's icons, read from the files Windows programs carry as resources.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppIcon {
    App,
    Connected,
}

/// An icon in one size.
pub(crate) struct Picture {
    /// Its edge in pixels.
    pub size: i32,
    /// Red, green, blue and opacity of each pixel.
    pub rgba: Vec<u8>,
}

/// The icon in every size it comes in, the smallest first.
pub(crate) fn app_icon(icon: AppIcon) -> &'static [Picture] {
    static ICONS: [OnceLock<Vec<Picture>>; 2] = [const { OnceLock::new() }; 2];
    match icon {
        AppIcon::App => ICONS[0].get_or_init(|| read_ico(include_bytes!("../../assets/newhelp.ico"))),
        AppIcon::Connected => ICONS[1].get_or_init(|| read_ico(include_bytes!("../../assets/newhelp-connected.ico"))),
    }
}

impl AppIcon {
    /// The largest of `pictures` that is not larger than `edge` pixels, else the
    /// smallest.
    pub fn at_size(pictures: &'static [Picture], edge: i32) -> &'static Picture {
        static NONE: Picture = Picture { size: 0, rgba: Vec::new() };
        pictures.iter().rev().find(|p| p.size <= edge).or(pictures.first()).unwrap_or(&NONE)
    }
}

/// The pictures of an ICO file whose entries are PNG files, as ours are.
fn read_ico(ico: &[u8]) -> Vec<Picture> {
    let entry = |e: &[u8]| {
        let number = |at: usize| Some(u32::from_le_bytes(e.get(at..at + 4)?.try_into().ok()?) as usize);
        let (length, start) = (number(8)?, number(12)?);
        let png = ico.get(start..start.checked_add(length)?)?;
        let picture = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.into_rgba8();
        (picture.width() == picture.height())
            .then(|| Picture { size: picture.width() as i32, rgba: picture.into_raw() })
    };
    // A header of 6 bytes, then 16 for each entry.
    let count = ico.get(4..6).map_or(0, |n| usize::from(u16::from_le_bytes([n[0], n[1]])));
    let entries = ico.get(6..).unwrap_or_default().chunks_exact(16).take(count);
    let mut all: Vec<_> = entries.filter_map(entry).collect();
    all.sort_by_key(|p| p.size);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icons_can_be_read() {
        for icon in [AppIcon::App, AppIcon::Connected] {
            let sizes: Vec<_> = app_icon(icon).iter().map(|p| p.size).collect();
            assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64, 256]);
            assert!(app_icon(icon).iter().all(|p| p.rgba.len() == (p.size * p.size * 4) as usize));
            let at = |edge| AppIcon::at_size(app_icon(icon), edge).size;
            assert_eq!((at(16), at(23), at(10), at(999)), (16, 20, 16, 256));
        }
        assert!(read_ico(b"").is_empty() && read_ico(&[0, 0, 1, 0, 9, 0, 1, 2, 3]).is_empty());
        assert_ne!(app_icon(AppIcon::App)[3].rgba, app_icon(AppIcon::Connected)[3].rgba);
    }
}
