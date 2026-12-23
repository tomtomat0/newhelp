//! What is read from Windows: the theme, fonts, icons and the common controls'
//! look.

use super::sys::{copy_wide, size_of, system_fn, wide, Gdi, WindowDc};
use super::window::windows;
use crate::handle::lock;
use crate::metrics::scale;
use crate::theme::{choose_font, Palette, TextStyle, FACE_FALLBACK};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Mutex, Once};
use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Graphics::Gdi::{
    EnumFontFamiliesExW, GetSysColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, HFONT, LOGFONTW, TEXTMETRICW,
};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{CreateActCtxW, ACTCTXW};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::INITCOMMONCONTROLSEX;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    LoadIconW, LoadImageW, SendMessageW, SystemParametersInfoW, HICON, IDI_APPLICATION, IDI_INFORMATION, IDI_SHIELD,
    IMAGE_ICON, LR_SHARED, NONCLIENTMETRICSW, SM_CXSMICON, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS,
    WM_SYSCOLORCHANGE,
};

system_fn! {
    init_common_controls_ex = "comctl32.dll", c"InitCommonControlsEx", fn(*const INITCOMMONCONTROLSEX) -> i32;
    load_icon_with_scale_down = "comctl32.dll", c"LoadIconWithScaleDown",
        fn(*mut c_void, *const u16, i32, i32, *mut HICON) -> i32;
    system_parameters_info_for_dpi = "user32.dll", c"SystemParametersInfoForDpi",
        fn(u32, u32, *mut c_void, u32, u32) -> i32;
    get_system_metrics_for_dpi = "user32.dll", c"GetSystemMetricsForDpi", fn(i32, u32) -> i32;
}

/// Replaces what [`current_palette`] reads from Windows.
static PALETTE_FOR_TEST: Mutex<Option<Palette>> = Mutex::new(None);

/// The palette for the system's state: system colours when high contrast is
/// on, else light or dark following the Windows app theme (a missing setting
/// means light).
pub fn current_palette() -> Palette {
    if let Some(p) = *lock(&PALETTE_FOR_TEST) {
        return p;
    }
    // SAFETY: no pointers.
    Palette::choose(high_contrast_on(), apps_use_light_theme(), |i| unsafe { GetSysColor(i) })
}

/// Sets only what [`current_palette`] returns, without telling the windows.
pub(crate) fn override_palette(p: Option<Palette>) {
    *lock(&PALETTE_FOR_TEST) = p;
}

/// Makes [`current_palette`] return `p` (`None` goes back to the system's) and
/// repaints every window in it.
pub fn set_palette(p: Option<Palette>) {
    override_palette(p);
    for hwnd in windows() {
        // SAFETY: at worst the window is gone and the call fails.
        unsafe { SendMessageW(hwnd as _, WM_SYSCOLORCHANGE, 0, 0) };
    }
}

fn high_contrast_on() -> bool {
    let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>(), dwFlags: 0, lpszDefaultScheme: null_mut() };
    // SAFETY: a structure of the size it says.
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, (&raw mut hc).cast(), 0) };
    ok != 0 && hc.dwFlags & HCF_HIGHCONTRASTON != 0
}

fn apps_use_light_theme() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let (mut v, mut len) = (0u32, 4u32);
    // SAFETY: NUL-terminated names and a buffer of len bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            wide("AppsUseLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut v).cast(),
            &mut len,
        )
    };
    r != 0 || v != 0
}

/// Makes controls use the current Windows look (common controls version 6)
/// without a manifest in the program: it makes the manifest Windows keeps in
/// shell32.dll (resource 124) the process's default activation context. If that
/// fails, controls keep the classic look.
pub(crate) fn enable_visual_styles() {
    const ACTCTX_FLAG_ASSEMBLY_DIRECTORY_VALID: u32 = 0x4;
    const ACTCTX_FLAG_RESOURCE_NAME_VALID: u32 = 0x8;
    const ACTCTX_FLAG_SET_PROCESS_DEFAULT: u32 = 0x10;
    const SHELL32_MANIFEST: usize = 124;
    const ICC_STANDARD_CLASSES: u32 = 0x4000;
    const ICC_WIN95_CLASSES: u32 = 0xFF;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut buf = [0u16; 260];
        // SAFETY: a buffer with its length.
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            return;
        }
        let dir = String::from_utf16_lossy(&buf[..n]);
        let (source, assembly_dir) = (wide(&format!(r"{dir}\shell32.dll")), wide(&dir));
        let ctx = ACTCTXW {
            cbSize: size_of::<ACTCTXW>(),
            dwFlags: ACTCTX_FLAG_ASSEMBLY_DIRECTORY_VALID
                | ACTCTX_FLAG_RESOURCE_NAME_VALID
                | ACTCTX_FLAG_SET_PROCESS_DEFAULT,
            lpSource: source.as_ptr(),
            lpAssemblyDirectory: assembly_dir.as_ptr(),
            lpResourceName: SHELL32_MANIFEST as *const u16,
            // SAFETY: plain data.
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: the strings outlive the call. comctl32 is looked up after
        // it, so the version the context names is used.
        unsafe {
            CreateActCtxW(&ctx);
            if let Some(init) = init_common_controls_ex() {
                init(&INITCOMMONCONTROLSEX { dwSize: 8, dwICC: ICC_STANDARD_CLASSES | ICC_WIN95_CLASSES });
            }
        }
    });
}

// --- fonts ---

/// The font Windows uses for message boxes, sized for `dpi`.
pub(crate) fn message_font(dpi: u32) -> LOGFONTW {
    // SAFETY: plain data; structures of the size they say.
    unsafe {
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cbSize = size_of::<NONCLIENTMETRICSW>();
        let p = (&raw mut ncm).cast();
        if let Some(info) = system_parameters_info_for_dpi() {
            if info(SPI_GETNONCLIENTMETRICS, size_of::<NONCLIENTMETRICSW>(), p, 0, dpi) != 0 {
                return ncm.lfMessageFont;
            }
        }
        if SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, size_of::<NONCLIENTMETRICSW>(), p, 0) != 0 {
            let mut lf = ncm.lfMessageFont;
            lf.lfHeight = scale(lf.lfHeight, dpi); // given for 96 DPI to an unaware caller
            return lf;
        }
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfHeight = -scale(12, dpi);
        lf.lfWeight = 400;
        copy_wide(&mut lf.lfFaceName, FACE_FALLBACK);
        lf
    }
}

/// A font owned by the cache below, never deleted.
struct SharedFont(Gdi);
// SAFETY: GDI fonts may be used from any thread of the process.
unsafe impl Send for SharedFont {}

#[derive(Default)]
struct Fonts {
    fonts: HashMap<(TextStyle, u32), SharedFont>,
    faces: HashMap<String, bool>,
}

/// The shared font for `s` at `dpi`, kept for the life of the process.
pub(crate) fn style_font(s: TextStyle, dpi: u32) -> HFONT {
    static CACHE: Mutex<Option<Fonts>> = Mutex::new(None);
    let mut cache = lock(&CACHE);
    let Fonts { fonts, faces } = cache.get_or_insert_default();
    let font = fonts.entry((s, dpi)).or_insert_with(|| {
        let spec = s.spec();
        let (face, weight) = choose_font(&spec, |f| match faces.get(f) {
            Some(&has) => has,
            None => {
                let has = face_installed(f);
                faces.insert(f.to_string(), has);
                has
            }
        });
        // SAFETY: plain data.
        let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
        lf.lfHeight = -scale(spec.dips, dpi);
        lf.lfWeight = weight;
        lf.lfCharSet = DEFAULT_CHARSET;
        lf.lfQuality = CLEARTYPE_QUALITY;
        copy_wide(&mut lf.lfFaceName, face);
        SharedFont(Gdi::font(&lf))
    });
    font.0 .0
}

/// Reports whether Windows has a font family called `face`.
fn face_installed(face: &str) -> bool {
    unsafe extern "system" fn found(_: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, flag: LPARAM) -> i32 {
        // SAFETY: flag is the address of a bool that outlives the enumeration.
        unsafe { *(flag as *mut bool) = true };
        0 // stop
    }
    let Some(screen) = WindowDc::get(null_mut()) else { return false };
    let mut has = false;
    // SAFETY: plain data; the callback only writes `has`.
    unsafe {
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfCharSet = DEFAULT_CHARSET;
        copy_wide(&mut lf.lfFaceName, face);
        EnumFontFamiliesExW(screen.dc, &lf, Some(found), (&raw mut has) as LPARAM, 0);
    }
    has
}

// --- icons ---

/// The program's icon resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppIcon {
    App = 1,
    Connected = 2,
}

/// The icon from the program's resources, scaled to `size` x `size` pixels. The
/// handle is shared: the system caches it and it must not be destroyed. A
/// program without the resource (a test) gets the stock application or
/// information icon.
pub(crate) fn app_icon(icon: AppIcon, size: i32) -> HICON {
    // SAFETY: resource IDs instead of names.
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let h = LoadImageW(inst, icon as usize as *const u16, IMAGE_ICON, size, size, LR_SHARED);
        if !h.is_null() {
            return h;
        }
        let stock = if icon == AppIcon::Connected { IDI_INFORMATION } else { IDI_APPLICATION };
        LoadIconW(null_mut(), stock)
    }
}

/// The edge of a small icon in pixels for `dpi`.
pub(crate) fn small_icon_size(dpi: u32) -> i32 {
    // SAFETY: no pointers.
    match get_system_metrics_for_dpi().map(|f| unsafe { f(SM_CXSMICON, dpi) }) {
        Some(s) if s != 0 => s,
        _ => scale(16, dpi),
    }
}

/// The system's administrator shield at small-icon size for `dpi` (null if it
/// cannot be loaded) and that size in pixels. Icons are kept for the life of
/// the process.
pub(crate) fn shield_icon(dpi: u32) -> (HICON, i32) {
    static ICONS: Mutex<Option<HashMap<i32, usize>>> = Mutex::new(None);
    let size = small_icon_size(dpi);
    let mut icons = lock(&ICONS);
    let icon = *icons.get_or_insert_default().entry(size).or_insert_with(|| {
        let mut h: HICON = null_mut();
        // SAFETY: a stock icon ID and a valid out pointer.
        unsafe {
            if let Some(load) = load_icon_with_scale_down() {
                load(null_mut(), IDI_SHIELD, size, size, &mut h);
            }
            if h.is_null() {
                h = LoadIconW(null_mut(), IDI_SHIELD);
            }
        }
        h as usize
    });
    (icon as HICON, size)
}
