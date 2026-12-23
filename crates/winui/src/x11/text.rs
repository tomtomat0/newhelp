//! Text: the PC's fonts, shaping, line breaks and drawing.

use super::raster::{pt, Canvas, Mask, Path};
use crate::handle::lock;
use crate::metrics::scale;
use crate::theme::TextStyle;
use fontdb::{Database, FaceInfo, Stretch, Style, ID};
use harfrust::{Buffer, BufferFlags, Direction, Font as ShapeFont, ShapeOptions, ShaperFont};
use skrifa::instance::{Location, Size};
use skrifa::outline::{
    DrawSettings, Engine, HintingInstance, HintingOptions, OutlineGlyphCollection, OutlinePen, SmoothMode, Target,
};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path as FilePath;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Families for the user interface, the best first: the ones desktops use, then
/// whatever else reads well on a screen.
const SANS: &[&str] = &[
    "Adwaita Sans",
    "Inter",
    "Inter Variable",
    "Ubuntu Sans",
    "Ubuntu",
    "Cantarell",
    "Noto Sans",
    "Open Sans",
    "Roboto",
    "Source Sans 3",
    "Lato",
    "Carlito",
    "Liberation Sans",
    "Arimo",
    "Nimbus Sans",
    "DejaVu Sans",
    "FreeSans",
];
const MONO: &[&str] = &[
    "Adwaita Mono",
    "Ubuntu Sans Mono",
    "Ubuntu Mono",
    "Noto Sans Mono",
    "JetBrains Mono",
    "Source Code Pro",
    "Hack",
    "Liberation Mono",
    "Cousine",
    "Nimbus Mono PS",
    "DejaVu Sans Mono",
    "FreeMono",
];
const SYSTEM_DIRS: &[&str] = &[
    "/usr/share/fonts",
    "/usr/local/share/fonts",
    "/usr/share/X11/fonts",
    "/run/current-system/sw/share/X11/fonts",
    "/run/host/fonts",
];
const WGHT: Tag = Tag::new(b"wght");

/// The windows are laid out for Segoe UI and Consolas; these are the widths, in
/// ems, of the alphabet in the first and of any character in the second. Wider
/// fonts are drawn a little smaller, so texts still fit.
const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz";
const ALPHABET_WIDTH: f32 = 13.0;
const MONO_WIDTH: f32 = 0.56;
const MIN_SHRINK: f32 = 0.8;
/// The heights of their lines, in ems.
const LINE_HEIGHT: f32 = 1.33;
const MONO_LINE_HEIGHT: f32 = 1.17;

/// Glyphs up to this size are fitted to whole pixels vertically, as desktops do.
const HINT_UP_TO: f32 = 26.0;
/// Glyphs are drawn at this many positions within a pixel.
const SUBPIXELS: f32 = 4.0;
/// How many glyphs a font keeps drawn.
const MAX_MASKS: usize = 4096;
/// How often all fonts are searched in vain for a character before new unknown
/// characters are given up at once: text may come from the network.
const MAX_FAILED_SEARCHES: u32 = 64;

/// The kind of font a text is set in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Family {
    Sans,
    Mono,
}

/// A font file's face, ready to shape and draw. Kept for the life of the process.
struct Face {
    font: FontRef<'static>,
    outlines: OutlineGlyphCollection<'static>,
    shape: ShapeFont,
    location: Location,
    units: f32,
    /// The family has no such weight: the outlines are thickened.
    embolden: bool,
}

struct Fonts {
    db: Database,
    /// The faces read so far, `None` for a broken file.
    faces: Mutex<HashMap<(ID, u16), Option<&'static Face>>>,
    sized: Mutex<HashMap<(Family, u16, i32), &'static Font>>,
    fallback: Mutex<Fallback>,
}

/// The faces that stand in where the chosen one lacks a character.
#[derive(Default)]
struct Fallback {
    known: HashMap<char, Option<ID>>,
    /// The faces that helped before, tried first.
    used: Vec<ID>,
    failed: u32,
}

/// A face at a size in pixels. Kept for the life of the process.
pub(crate) struct Font {
    weight: u16,
    /// The size the glyphs are drawn at.
    size: f32,
    /// A line's height, and its baseline from its top.
    pub line: i32,
    baseline: i32,
    face: &'static Face,
    hinting: Mutex<HashMap<usize, Option<Arc<HintingInstance>>>>,
    /// Drawn glyphs by face, glyph and position within the pixel.
    masks: Mutex<HashMap<(usize, u32, u8), Arc<Mask>>>,
}

/// The PC's fonts, read on first use.
fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = Database::new();
        for dir in SYSTEM_DIRS {
            db.load_fonts_dir(dir);
        }
        // Root reads no fonts from a user's folders.
        if !rustix::process::getuid().is_root() {
            if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
                for dir in [".local/share/fonts", ".fonts"] {
                    db.load_fonts_dir(FilePath::new(&home).join(dir));
                }
            }
        }
        Fonts { db, faces: Mutex::default(), sized: Mutex::default(), fallback: Mutex::default() }
    })
}

/// Reads the PC's fonts in the background, so the first window opens sooner.
pub(crate) fn preload() {
    let _ = std::thread::Builder::new().name("fonts".into()).spawn(|| {
        for style in [TextStyle::Body, TextStyle::Button, TextStyle::Small] {
            style_font(style, 96);
        }
    });
}

/// The font for `s` at `dpi`; `None` if the PC has no font at all.
pub(crate) fn style_font(s: TextStyle, dpi: u32) -> Option<&'static Font> {
    let spec = s.spec();
    let family = if spec.face.is_some() { Family::Mono } else { Family::Sans };
    font(family, spec.weight as u16, scale(spec.dips, dpi))
}

static NO_FONTS: AtomicBool = AtomicBool::new(false);

/// Makes the PC look as if it had no fonts at all.
pub fn set_no_fonts(on: bool) {
    NO_FONTS.store(on, Ordering::SeqCst);
}

/// The font of `family` at `px` pixels; `None` if the PC has no font at all.
pub(crate) fn font(family: Family, weight: u16, px: i32) -> Option<&'static Font> {
    if NO_FONTS.load(Ordering::SeqCst) {
        return None;
    }
    let (fonts, px) = (fonts(), px.clamp(1, 2000));
    if let Some(f) = lock(&fonts.sized).get(&(family, weight, px)) {
        return Some(f);
    }
    let made: &'static Font = Box::leak(Box::new(Font::new(fonts, family, weight, px)?));
    Some(lock(&fonts.sized).entry((family, weight, px)).or_insert(made))
}

/// The family for a face asked for by name.
pub(crate) fn family_of(face: &str) -> Family {
    let face = face.to_ascii_lowercase();
    let mono = ["consolas", "courier", "mono", "console"].iter().any(|m| face.contains(m));
    if mono {
        Family::Mono
    } else {
        Family::Sans
    }
}

impl Fonts {
    /// Face `id` at `weight`, read from its file the first time.
    fn face(&self, id: ID, weight: u16) -> Option<&'static Face> {
        let mut faces = lock(&self.faces);
        *faces.entry((id, weight)).or_insert_with(|| {
            let info = self.db.face(id)?;
            let data = self.db.with_face_data(id, |data, index| (data.to_vec(), index));
            let (data, index) = data?;
            // Never freed: a program uses a handful of faces, and forever.
            let face = Face::new(Box::leak(data.into_boxed_slice()), index, info, weight)?;
            Some(Box::leak(Box::new(face)))
        })
    }

    /// The upright faces of a family, or of all.
    fn upright<'a>(&'a self, family: Option<&'a str>) -> impl Iterator<Item = &'a FaceInfo> {
        self.db.faces().filter(move |f| {
            let named = family.is_none_or(|name| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)));
            named && f.style == Style::Normal && f.stretch == Stretch::Normal
        })
    }

    /// The face of `family` nearest to `weight`: a heavier one rather than a
    /// lighter one that would have to be thickened.
    fn nearest(&self, family: &str, weight: u16) -> Option<&'static Face> {
        let distance = |f: &FaceInfo| {
            let (w, want) = (i32::from(f.weight.0), i32::from(weight));
            if w >= want {
                w - want
            } else {
                (want - w) * 3
            }
        };
        let mut faces: Vec<_> = self.upright(Some(family)).collect();
        faces.sort_by_key(|f| distance(f));
        faces.iter().filter_map(|f| self.face(f.id, weight)).find(|f| f.has_latin())
    }

    fn choose(&self, family: Family, weight: u16) -> Option<&'static Face> {
        let names = if family == Family::Mono { MONO } else { SANS };
        if let Some(f) = names.iter().find_map(|name| self.nearest(name, weight)) {
            return Some(f);
        }
        // Not one of the known families: any with Latin letters, sans serif first.
        let score = |f: &FaceInfo| {
            let sans = f.families.iter().any(|(n, _)| n.to_ascii_lowercase().contains("sans"));
            (f.monospaced != (family == Family::Mono), !sans)
        };
        let mut all: Vec<_> = self.upright(None).collect();
        all.sort_by_key(|f| score(f));
        let names = all.iter().filter_map(|f| f.families.first());
        if let Some(f) = names.filter_map(|(name, _)| self.nearest(name, weight)).next() {
            return Some(f);
        }
        self.db.faces().filter_map(|f| self.face(f.id, weight)).next()
    }

    /// A face that has `c`, which `than` lacks.
    fn fallback(&self, c: char, than: &'static Face, weight: u16) -> Option<&'static Face> {
        let id = {
            let mut fallback = lock(&self.fallback);
            match fallback.known.get(&c) {
                Some(id) => *id,
                None => {
                    let id = self.search(c, &mut fallback);
                    if fallback.known.len() >= 65_536 {
                        fallback.known.clear();
                    }
                    fallback.known.insert(c, id);
                    id
                }
            }
        };
        self.face(id?, weight).filter(|f| !std::ptr::eq(*f, than))
    }

    fn search(&self, c: char, fallback: &mut Fallback) -> Option<ID> {
        let has = |id: ID| {
            let mapped = |data: &[u8], index| {
                let font = FontRef::from_index(data, index).ok()?;
                let glyph = font.charmap().map(c)?;
                // A colour font has the character, but no outline to draw.
                font.outline_glyphs().get(glyph).map(|_| ())
            };
            self.db.with_face_data(id, mapped).flatten().is_some()
        };
        if let Some(&id) = fallback.used.iter().find(|&&id| has(id)) {
            return Some(id);
        }
        if fallback.failed >= MAX_FAILED_SEARCHES {
            return None;
        }
        let known = ["DejaVu Sans", "Noto Sans", "Noto Sans Symbols2", "Noto Sans Symbols", "Symbola"];
        let known = known.iter().flat_map(|name| self.upright(Some(name)));
        let found = known.chain(self.upright(None)).map(|f| f.id).find(|&id| has(id));
        match found {
            Some(id) => fallback.used.push(id),
            None => fallback.failed += 1,
        }
        found
    }
}

impl Face {
    fn new(data: &'static [u8], index: u32, info: &FaceInfo, weight: u16) -> Option<Face> {
        let font = FontRef::from_index(data, index).ok()?;
        let axes = font.axes();
        let mut shape = ShapeFont::new(data, index)?;
        let mut location = Location::default();
        let variable = axes.get_by_tag(WGHT);
        if variable.is_some() {
            location = axes.location([(WGHT, f32::from(weight))]);
            shape = shape.instance_builder().variations([("wght", f32::from(weight))]).build();
        }
        let heaviest = variable.map_or(info.weight.0, |a| a.max_value() as u16);
        let units = f32::from(shape.units_per_em()).max(1.0);
        let embolden = weight >= 600 && heaviest < 550;
        Some(Face { outlines: font.outline_glyphs(), font, shape, location, units, embolden })
    }

    fn glyph(&self, c: char) -> Option<GlyphId> {
        self.font.charmap().map(c).filter(|g| g.to_u32() != 0)
    }

    fn has_latin(&self) -> bool {
        "aZ0ß".chars().all(|c| self.glyph(c).is_some_and(|g| self.outlines.get(g).is_some()))
    }

    /// The width in ems of `s`, letter by letter.
    fn ems(&self, s: &str) -> f32 {
        let m = self.font.glyph_metrics(Size::unscaled(), &self.location);
        s.chars().filter_map(|c| m.advance_width(self.glyph(c)?)).sum::<f32>() / self.units
    }

    fn key(&'static self) -> usize {
        std::ptr::from_ref(self) as usize
    }
}

/// Draws a glyph's outline into a [`Path`], moved right by `x` pixels.
struct Pen {
    path: Path,
    x: f32,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(pt(x + self.x, -y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(pt(x + self.x, -y));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path.quad_to(pt(cx + self.x, -cy), pt(x + self.x, -y));
    }

    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.path.cubic_to(pt(cx + self.x, -cy), pt(dx + self.x, -dy), pt(x + self.x, -y));
    }

    fn close(&mut self) {}
}

/// A glyph of a shaped text.
#[derive(Clone, Copy)]
struct Glyph {
    face: &'static Face,
    id: u32,
    /// Where it is drawn from its line's start, in pixels.
    x: f32,
    y: f32,
    advance: f32,
    /// The byte of the text it belongs to.
    cluster: usize,
}

/// How text is broken into lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wrap {
    /// Only at line ends.
    Off,
    /// Between words, and within one that is too long for a line.
    Words,
}

/// One line of a laid out text.
#[derive(Clone)]
pub(crate) struct Line {
    /// Its bytes in the text, without the line end.
    pub text: Range<usize>,
    /// Its width in pixels, without spaces at its end.
    pub width: f32,
    glyphs: Vec<Glyph>,
    /// Where each character starts: its byte and its x in pixels. The last one is
    /// the line's end.
    stops: Vec<(usize, f32)>,
}

impl Line {
    /// The x in pixels of the character at byte `at`.
    pub fn x_of(&self, at: usize) -> f32 {
        let i = self.stops.partition_point(|s| s.0 < at).min(self.stops.len() - 1);
        self.stops[i].1
    }

    /// The byte of the character boundary nearest to `x` pixels.
    pub fn byte_at(&self, x: f32) -> usize {
        let i = self.stops.partition_point(|s| s.1 < x).min(self.stops.len() - 1);
        let (at, right) = self.stops[i];
        match i.checked_sub(1).map(|i| self.stops[i]) {
            Some((before, left)) if x - left < right - x => before,
            _ => at,
        }
    }

    /// The line's whole width, spaces at its end included.
    pub fn full_width(&self) -> f32 {
        self.stops[self.stops.len() - 1].1
    }
}

/// Keeps the invisible characters that join others with the text before them.
fn joins(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{0300}'..='\u{036F}' | '\u{20D0}'..='\u{20F0}')
}

/// Whether `c` belongs to a script written from right to left.
fn right_to_left(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}' | '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}')
}

impl Font {
    fn new(fonts: &Fonts, family: Family, weight: u16, px: i32) -> Option<Font> {
        let face = fonts.choose(family, weight)?;
        // The regular weight decides, so a text keeps its size when it gets bold.
        let regular = fonts.choose(family, 400).unwrap_or(face);
        let (wanted, em_line) = match family {
            Family::Sans => (ALPHABET_WIDTH / regular.ems(ALPHABET).max(0.1), LINE_HEIGHT),
            Family::Mono => (MONO_WIDTH / regular.ems("0").max(0.01), MONO_LINE_HEIGHT),
        };
        let size = px as f32 * wanted.clamp(MIN_SHRINK, 1.0);
        let line = (px as f32 * em_line).round().max(1.0);
        let m = face.font.metrics(Size::new(size), &face.location);
        let (ascent, descent) = if m.ascent > 0.0 { (m.ascent, -m.descent) } else { (size, size * 0.25) };
        let baseline = ((line - ascent - descent) / 2.0 + ascent).round() as i32;
        let (hinting, masks) = Default::default();
        Some(Font { weight, size, line: line as i32, baseline, face, hinting, masks })
    }

    /// The face to draw `c` in.
    fn face_for(&self, c: char) -> &'static Face {
        if self.face.glyph(c).is_some() || c.is_control() || c.is_whitespace() || joins(c) {
            return self.face;
        }
        fonts().fallback(c, self.face, self.weight).unwrap_or(self.face)
    }

    /// Shapes one line of text (no line ends).
    fn shape(&self, s: &str, base: usize) -> Vec<Glyph> {
        let mut out = Vec::with_capacity(s.len());
        let mut chars = s.char_indices().peekable();
        while let Some(&(start, first)) = chars.peek() {
            // A run in one face and one direction.
            let (mut face, mut rtl) = (self.face_for(first), right_to_left(first));
            let mut strong = !first.is_whitespace();
            let mut buffer = Buffer::new();
            buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
            while let Some(&(i, c)) = chars.peek() {
                // A space goes with either side.
                if !c.is_whitespace() && !joins(c) {
                    let (f, r) = (self.face_for(c), right_to_left(c));
                    if !strong {
                        (face, rtl, strong) = (f, r, true);
                    } else if !std::ptr::eq(f, face) || r != rtl {
                        break;
                    }
                }
                let shown = if c.is_control() { ' ' } else { c };
                buffer.push(shown.into(), (base + i) as u32);
                chars.next();
            }
            buffer.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
            buffer.guess_segment_properties();
            if harfrust::shape(&ShaperFont::new(&face.shape), &mut buffer, ShapeOptions::new()).is_err() {
                continue; // a broken font: the text is missing
            }
            let k = self.size / face.units;
            for (info, p) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                let cluster = info.cluster as usize;
                let tab = s.as_bytes().get(cluster - base) == Some(&b'\t');
                out.push(Glyph {
                    face,
                    id: info.glyph_id,
                    x: p.x_offset as f32 * k,
                    y: p.y_offset as f32 * k,
                    advance: p.x_advance as f32 * k * if tab { 4.0 } else { 1.0 },
                    cluster,
                });
            }
            debug_assert!(start < s.len());
        }
        out
    }

    /// Breaks `s` into lines at most `width` pixels wide. There is always at least
    /// one line.
    pub fn layout(&self, s: &str, width: i32, wrap: Wrap) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut start = 0;
        for part in s.split('\n') {
            self.layout_paragraph(part.strip_suffix('\r').unwrap_or(part), start, width as f32, wrap, &mut lines);
            start += part.len() + 1;
        }
        lines
    }

    /// Lays out `s`, which has no line ends and starts at byte `base`.
    pub fn layout_paragraph(&self, s: &str, base: usize, width: f32, wrap: Wrap, lines: &mut Vec<Line>) {
        let glyphs = self.shape(s, base);
        // How far each character moves the pen; a ligature's width is its first
        // character's.
        let mut advances = vec![0.0f32; s.len()];
        for g in &glyphs {
            advances[g.cluster - base] += g.advance;
        }
        let first = lines.len();
        let mut from = 0;
        loop {
            let to = if wrap == Wrap::Off { s.len() } else { line_end(s, from, &advances, width, wrap) };
            lines.push(empty_line(s, base, from..to, &advances));
            from = to;
            if from >= s.len() {
                break;
            }
        }
        // Each glyph goes to its line, after the ones placed there before it.
        let lines = &mut lines[first..];
        let mut pens = vec![0.0; lines.len()];
        for g in glyphs {
            let i = lines.partition_point(|l| l.text.start <= g.cluster).saturating_sub(1);
            lines[i].glyphs.push(Glyph { x: pens[i] + g.x, ..g });
            pens[i] += g.advance;
        }
    }

    /// The width in pixels of `s` on one line.
    pub fn width(&self, s: &str) -> f32 {
        self.shape(s, 0).iter().map(|g| g.advance).sum()
    }

    /// The height in pixels of `s` wrapped at `width` pixels.
    pub fn height(&self, s: &str, width: i32, wrap: Wrap) -> i32 {
        self.layout(s, width, wrap).len() as i32 * self.line
    }

    /// `s` on one line, cut and ended with "…" if it is wider than `width` pixels.
    pub fn single_line(&self, s: &str, width: i32) -> Line {
        let s = s.replace(['\r', '\n'], " ");
        let whole = |s: &str| {
            let mut lines = Vec::new();
            self.layout_paragraph(s, 0, 0.0, Wrap::Off, &mut lines);
            lines.swap_remove(0)
        };
        let line = whole(&s);
        let width = width as f32 + 0.5;
        if line.width <= width {
            return line;
        }
        let room = (width - self.width("…")).max(0.0);
        let fits = line.stops.iter().take_while(|stop| stop.1 <= room).last().map_or(0, |stop| stop.0);
        whole(&format!("{}…", s[..fits].trim_end()))
    }

    fn mask(&self, face: &'static Face, id: u32, part: u8) -> Arc<Mask> {
        let key = (face.key(), id, part);
        if let Some(m) = lock(&self.masks).get(&key) {
            return m.clone();
        }
        let mask = Arc::new(self.draw_glyph(face, id, f32::from(part) / SUBPIXELS));
        let mut masks = lock(&self.masks);
        if masks.len() >= MAX_MASKS {
            masks.clear();
        }
        masks.insert(key, mask.clone());
        mask
    }

    fn draw_glyph(&self, face: &'static Face, id: u32, x: f32) -> Mask {
        let Some(outline) = face.outlines.get(GlyphId::new(id)) else { return Mask::default() };
        let hinting = self.hinting(face);
        let mut pen = Pen { path: Path::default(), x };
        let mut draw = |x: f32| {
            pen.x = x;
            let hinted = hinting.as_ref().is_some_and(|h| {
                let before = pen.path.len();
                let ok = outline.draw(DrawSettings::hinted(h, false), &mut pen).is_ok();
                if !ok {
                    pen.path.truncate(before);
                }
                ok
            });
            if !hinted {
                let _ = outline.draw(DrawSettings::unhinted(Size::new(self.size), &face.location), &mut pen);
            }
        };
        draw(x);
        if face.embolden {
            draw(x + (self.size / 24.0).max(0.4));
        }
        Mask::new(&pen.path)
    }

    fn hinting(&self, face: &'static Face) -> Option<Arc<HintingInstance>> {
        if self.size > HINT_UP_TO {
            return None;
        }
        let mut hinting = lock(&self.hinting);
        let made = hinting.entry(face.key()).or_insert_with(|| {
            let target =
                Target::Smooth { mode: SmoothMode::Light, symmetric_rendering: true, preserve_linear_metrics: true };
            let options = HintingOptions { engine: Engine::Auto(None), target };
            HintingInstance::new(&face.outlines, Size::new(self.size), &face.location, options).ok().map(Arc::new)
        });
        made.clone()
    }

    /// Draws `line` with its top left corner at `x`, `y`.
    pub fn draw(&self, canvas: &mut Canvas, line: &Line, x: i32, y: i32, color: u32) {
        let clip = canvas.clip();
        // Glyphs may stick out of their line a little.
        if y > clip.bottom + self.line || y + 2 * self.line < clip.top {
            return;
        }
        for g in &line.glyphs {
            let at = x as f32 + g.x;
            if at > clip.right as f32 + self.size || at + g.advance + 2.0 * self.size < clip.left as f32 {
                continue;
            }
            let quarters = (at * SUBPIXELS).round();
            let whole = (quarters / SUBPIXELS).floor();
            let mask = self.mask(g.face, g.id, (quarters - whole * SUBPIXELS) as u8);
            canvas.draw_mask(&mask, whole as i32, y + self.baseline - g.y.round() as i32, color);
        }
    }
}

/// Where the line of `s` that starts at `from` ends: the start of the next one.
fn line_end(s: &str, from: usize, advances: &[f32], width: f32, wrap: Wrap) -> usize {
    let (mut x, mut break_at) = (0.0, None);
    let mut chars = s[from..].char_indices().map(|(i, c)| (from + i, c)).peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map_or(s.len(), |n| n.0);
        x += advances[i];
        if c == ' ' || c == '\t' {
            // Spaces hang over the edge.
            break_at = Some(next);
            continue;
        }
        if x > width + 0.01 {
            if let Some(at) = break_at {
                return at;
            }
            // Not before a character drawn as part of the one before it, and always
            // at least one per line.
            if wrap == Wrap::Words && i > from && advances[i] > 0.0 {
                return i;
            }
        }
        // A break is allowed after a hyphen or slash within a word.
        if matches!(c, '-' | '/' | '\u{2013}' | '\u{2014}') && chars.peek().is_some_and(|n| n.1.is_alphabetic()) {
            break_at = Some(next);
        }
    }
    s.len()
}

/// The line that shows `part` of `s` (which starts at byte `base`), without its
/// glyphs.
fn empty_line(s: &str, base: usize, part: Range<usize>, advances: &[f32]) -> Line {
    let mut stops = Vec::new();
    let (mut x, mut width) = (0.0, 0.0);
    for (i, c) in s[part.clone()].char_indices() {
        stops.push((base + part.start + i, x));
        x += advances[part.start + i];
        if c != ' ' && c != '\t' {
            width = x;
        }
    }
    stops.push((base + part.end, x));
    Line { text: base + part.start..base + part.end, width, glyphs: Vec::new(), stops }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body() -> &'static Font {
        style_font(TextStyle::Body, 96).expect("the tests need a font")
    }

    fn texts<'a>(s: &'a str, lines: &[Line]) -> Vec<&'a str> {
        lines.iter().map(|l| &s[l.text.clone()]).collect()
    }

    #[test]
    fn lines_break_between_words() {
        let f = body();
        let s = "eins zwei drei\r\nvier\n\nfünf";
        assert_eq!(texts(s, &f.layout(s, 1000, Wrap::Words)), ["eins zwei drei", "vier", "", "fünf"]);
        let two = f.width("eins zwei").ceil() as i32;
        assert_eq!(texts(s, &f.layout(s, two, Wrap::Words))[..2], ["eins zwei ", "drei"]);
        assert_eq!(f.layout("", 10, Wrap::Words).len(), 1);
        // A long word is broken; at least one character is on a line.
        let long = "Donaudampfschifffahrt";
        let lines = f.layout(long, 40, Wrap::Words);
        assert!(lines.len() > 2 && lines.iter().all(|l| l.width < 40.1));
        assert_eq!(f.layout("äöü", 1, Wrap::Words).len(), 3);
        assert_eq!(texts("a/b", &f.layout("a/b", 1, Wrap::Words)), ["a", "/", "b"]);
    }

    #[test]
    fn places_in_a_line() {
        let f = body();
        let line = &f.layout("aä b", 1000, Wrap::Off)[0];
        for at in [0, 1, 3, 4, 5] {
            assert_eq!(line.byte_at(line.x_of(at)), at);
        }
        assert_eq!((line.byte_at(-5.0), line.byte_at(1e6)), (0, 5));
        assert!(line.x_of(3) > line.x_of(1) && line.full_width() == line.x_of(5));
    }

    #[test]
    fn long_lines_are_cut() {
        let f = body();
        assert_eq!(f.single_line("ab\ncd", 1000).stops.len(), 6);
        let cut = f.single_line("a single line that is too long", 80);
        assert!(cut.width <= 80.5 && cut.width > 50.0);
        assert!(f.single_line("too long", 0).stops.len() == 2);
    }

    /// Other faces help out, and no text (it may come from anywhere) is a problem.
    #[test]
    fn any_text_can_be_drawn() {
        let mut canvas = Canvas::new(300, 40);
        let all: String = (1..0x3000).step_by(7).filter_map(char::from_u32).collect();
        for s in ["Größe ● … ✓", "\u{202E}abc\u{0}\t\u{7}", "שלום abc", "e\u{301}\u{301}\u{301}", "👩‍👩‍👧", &all]
        {
            for line in body().layout(s, 200, Wrap::Words) {
                body().draw(&mut canvas, &line, 3, 3, 0x00FF_FFFF);
            }
        }
        assert!(canvas.pixels.iter().any(|&p| p != 0));
    }

    #[test]
    fn styles_differ() {
        let f = |s| style_font(s, 96).unwrap();
        assert!(f(TextStyle::Heading).width("Heading") > body().width("Heading"));
        assert_eq!(f(TextStyle::Mono).width("iiii"), f(TextStyle::Mono).width("WWWW"));
        assert!(std::ptr::eq(body(), f(TextStyle::Body)));
        assert_eq!((family_of("Consolas"), family_of("Segoe UI")), (Family::Mono, Family::Sans));
        let double = style_font(TextStyle::Body, 192).unwrap();
        assert!((double.width("Größe") / body().width("Größe") - 2.0).abs() < 0.02);
    }
}
