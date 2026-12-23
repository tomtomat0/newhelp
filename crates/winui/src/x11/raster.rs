//! Drawing in memory: rectangles, anti-aliased shapes and glyph masks.

/// A rectangle in pixels; `right` and `bottom` are just outside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub(crate) const EMPTY: Rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };

pub(crate) fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect { left, top, right, bottom }
}

/// The width and height of `r`.
pub(crate) fn size(r: &Rect) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}

impl Rect {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        rect(self.left.max(o.left), self.top.max(o.top), self.right.min(o.right), self.bottom.min(o.bottom))
    }

    /// The smallest rectangle around both.
    pub fn union(&self, o: &Rect) -> Rect {
        match (self.is_empty(), o.is_empty()) {
            (true, _) => *o,
            (_, true) => *self,
            _ => rect(self.left.min(o.left), self.top.min(o.top), self.right.max(o.right), self.bottom.max(o.bottom)),
        }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// The rectangle shrunk by `d` pixels on every side.
    pub fn inset(&self, d: i32) -> Rect {
        rect(self.left + d, self.top + d, self.right - d, self.bottom - d)
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        rect(self.left + dx, self.top + dy, self.right + dx, self.bottom + dy)
    }
}

/// A point in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Point {
    pub x: f32,
    pub y: f32,
}

pub(crate) fn pt(x: f32, y: f32) -> Point {
    Point { x, y }
}

/// Closed outlines, flattened into lines. Where outlines of one direction
/// overlap, the inside stays filled; one of the other direction cuts a hole.
#[derive(Default)]
pub(crate) struct Path {
    points: Vec<Point>,
    /// Where each outline starts in `points`.
    starts: Vec<usize>,
}

impl Path {
    pub fn move_to(&mut self, p: Point) {
        self.starts.push(self.points.len());
        self.points.push(p);
    }

    pub fn line_to(&mut self, p: Point) {
        self.points.push(p);
    }

    /// How much was added, for [`Path::truncate`].
    pub fn len(&self) -> (usize, usize) {
        (self.points.len(), self.starts.len())
    }

    /// Takes back what was added since [`Path::len`] was `len`.
    pub fn truncate(&mut self, len: (usize, usize)) {
        self.points.truncate(len.0);
        self.starts.truncate(len.1);
    }

    fn last(&self) -> Point {
        self.points.last().copied().unwrap_or(pt(0.0, 0.0))
    }

    pub fn quad_to(&mut self, c: Point, p: Point) {
        let a = self.last();
        // How far the curve leaves its chord, which halves twice with each split.
        let bend = ((a.x - 2.0 * c.x + p.x).abs() + (a.y - 2.0 * c.y + p.y).abs()) / 4.0;
        let n = steps(bend);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let at = |a: f32, c: f32, p: f32| u * u * a + 2.0 * u * t * c + t * t * p;
            self.line_to(pt(at(a.x, c.x, p.x), at(a.y, c.y, p.y)));
        }
    }

    pub fn cubic_to(&mut self, c: Point, d: Point, p: Point) {
        let a = self.last();
        let bend = |a: f32, c: f32, d: f32, p: f32| (a - 2.0 * c + d).abs().max((c - 2.0 * d + p).abs());
        let n = steps(bend(a.x, c.x, d.x, p.x) + bend(a.y, c.y, d.y, p.y));
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let at = |a: f32, c: f32, d: f32, p: f32| {
                u * u * u * a + 3.0 * u * u * t * c + 3.0 * u * t * t * d + t * t * t * p
            };
            self.line_to(pt(at(a.x, c.x, d.x, p.x), at(a.y, c.y, d.y, p.y)));
        }
    }

    /// Goes along the circle around `c` from `start` degrees for `sweep` degrees
    /// (clockwise, 0 is 3 o'clock).
    fn arc_to(&mut self, c: Point, radius: f32, start: f32, sweep: f32) {
        let turn = sweep.abs() / 360.0;
        let n = ((2.0 * std::f32::consts::PI * radius * turn / 0.7).ceil()).clamp(2.0, 400.0) as i32;
        for i in 0..=n {
            let a = (start + sweep * i as f32 / n as f32).to_radians();
            self.line_to(pt(c.x + radius * a.cos(), c.y + radius * a.sin()));
        }
    }

    fn start(&mut self) {
        self.starts.push(self.points.len());
    }

    /// Adds a rounded rectangle with corner radius `r`.
    fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = r.min(w / 2.0).min(h / 2.0);
        self.start();
        if r <= 0.0 {
            self.points.extend([pt(x, y), pt(x + w, y), pt(x + w, y + h), pt(x, y + h)]);
            return;
        }
        self.arc_to(pt(x + r, y + r), r, 180.0, 90.0);
        self.arc_to(pt(x + w - r, y + r), r, 270.0, 90.0);
        self.arc_to(pt(x + w - r, y + h - r), r, 0.0, 90.0);
        self.arc_to(pt(x + r, y + h - r), r, 90.0, 90.0);
    }

    /// Turns the outline added last around, so it cuts a hole.
    fn reverse_last(&mut self) {
        if let Some(&start) = self.starts.last() {
            self.points[start..].reverse();
        }
    }

    /// Adds a line from `a` to `b`, `width` thick, with round ends.
    fn capsule(&mut self, a: Point, b: Point, width: f32) {
        let angle = (b.y - a.y).atan2(b.x - a.x).to_degrees();
        self.start();
        self.arc_to(b, width / 2.0, angle - 90.0, 180.0);
        self.arc_to(a, width / 2.0, angle + 90.0, 180.0);
    }

    /// Every line of the outlines, closing lines included.
    fn lines(&self) -> impl Iterator<Item = (Point, Point)> + '_ {
        let ends = self.starts.iter().skip(1).copied().chain([self.points.len()]);
        self.starts.iter().zip(ends).flat_map(|(&start, end)| {
            let outline = &self.points[start..end];
            outline.iter().copied().zip(outline.iter().copied().cycle().skip(1))
        })
    }

    /// The pixels the outlines touch.
    fn bounds(&self) -> Rect {
        let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &self.points {
            if !p.x.is_finite() || !p.y.is_finite() {
                return EMPTY;
            }
            b = (b.0.min(p.x), b.1.min(p.y), b.2.max(p.x), b.3.max(p.y));
        }
        match self.points.is_empty() {
            true => EMPTY,
            false => rect(b.0.floor() as i32, b.1.floor() as i32, b.2.ceil() as i32, b.3.ceil() as i32),
        }
    }
}

/// How many lines stand in for a curve that leaves its chord by `bend` pixels.
fn steps(bend: f32) -> i32 {
    (bend / 0.1).sqrt().ceil().clamp(1.0, 64.0) as i32
}

/// How much of each pixel a path covers.
///
/// Each line adds, in the rows it crosses, the area to its right to the pixel it
/// is in and the height it covers to the pixel after it; the running sum of a row
/// is then the covered area. Lines going up and down cancel each other out.
struct Coverage {
    area: Rect,
    stride: usize,
    cells: Vec<f32>,
}

impl Coverage {
    /// `rows` limits the rows that are computed.
    fn new(path: &Path, rows: &Rect) -> Option<Coverage> {
        let b = path.bounds();
        let area = rect(b.left, b.top.max(rows.top), b.right, b.bottom.min(rows.bottom));
        let (w, h) = size(&area);
        // Larger than any screen: a broken font, not a shape.
        if area.is_empty() || w > 32_768 || h > 32_768 {
            return None;
        }
        let stride = w as usize + 2;
        let mut c = Coverage { area, stride, cells: vec![0.0; stride * h as usize] };
        for (a, b) in path.lines() {
            c.line(a, b);
        }
        Some(c)
    }

    fn line(&mut self, a: Point, b: Point) {
        if a.y == b.y {
            return;
        }
        let (dir, top, bottom) = if a.y < b.y { (1.0, a, b) } else { (-1.0, b, a) };
        let slope = (bottom.x - top.x) / (bottom.y - top.y);
        let (y0, y1) = (top.y.max(self.area.top as f32), bottom.y.min(self.area.bottom as f32));
        let mut y = y0;
        while y < y1 {
            let row = y.floor();
            let next = (row + 1.0).min(y1);
            let x = |y: f32| (top.x + (y - top.y) * slope - self.area.left as f32).max(0.0);
            let (xa, xb) = (x(y), x(next));
            let start = (row as i32 - self.area.top) as usize * self.stride;
            self.span(start, xa.min(xb), xa.max(xb), dir * (next - y));
            y = next;
        }
    }

    /// A line through one row (which starts at `row`), from `x0` to `x1`, that
    /// covers `height` of it.
    fn span(&mut self, row: usize, x0: f32, x1: f32, height: f32) {
        let last = self.stride - 2;
        let (first, end) = ((x0 as usize).min(last), (x1 as usize).min(last));
        let cells = &mut self.cells[row..row + self.stride];
        if first == end {
            let right = 1.0 - ((x0 + x1) / 2.0 - first as f32);
            cells[first] += height * right;
            cells[first + 1] += height * (1.0 - right);
            return;
        }
        let per_x = height / (x1 - x0);
        for i in first..=end {
            let (l, r) = (x0.max(i as f32), x1.min(i as f32 + 1.0));
            let h = per_x * (r - l);
            let right = 1.0 - ((l + r) / 2.0 - i as f32);
            cells[i] += h * right;
            cells[i + 1] += h * (1.0 - right);
        }
    }

    /// Calls `f` with each pixel that is covered, and how much (0 to 1).
    fn pixels(&self, mut f: impl FnMut(i32, i32, f32)) {
        for (y, row) in self.cells.chunks_exact(self.stride).enumerate() {
            let mut sum = 0.0;
            for (x, cell) in row[..self.stride - 2].iter().enumerate() {
                sum += cell;
                let covered = f32::min(f32::abs(sum), 1.0);
                if covered > 1.0 / 512.0 {
                    f(self.area.left + x as i32, self.area.top + y as i32, covered);
                }
            }
        }
    }
}

/// A glyph's coverage, 0 to 255 for each pixel.
#[derive(Default)]
pub(crate) struct Mask {
    /// Where its pixels are from the glyph's origin.
    pub area: Rect,
    pub alpha: Vec<u8>,
}

impl Mask {
    pub fn new(path: &Path) -> Mask {
        let bounds = path.bounds();
        let Some(c) = Coverage::new(path, &bounds) else { return Mask::default() };
        let w = c.stride - 2;
        let mut alpha = vec![0; w * (c.area.bottom - c.area.top) as usize];
        c.pixels(|x, y, a| {
            alpha[(y - c.area.top) as usize * w + (x - c.area.left) as usize] = (a * 255.0 + 0.5) as u8;
        });
        Mask { area: c.area, alpha }
    }
}

/// A picture in memory, `0x00RRGGBB` for each pixel. Nothing is drawn outside
/// its clip rectangle. The colours of the drawing calls are COLORREFs, as in
/// [`crate::Palette`].
pub(crate) struct Canvas {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
    clip: Rect,
}

/// A COLORREF (0x00BBGGRR) as a pixel, or a pixel as a COLORREF.
pub(crate) fn swap(c: u32) -> u32 {
    (c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF
}

/// `top` over `under`, `a` of 256 opaque.
fn mix(under: u32, top: u32, a: u32) -> u32 {
    let part = |mask: u32| ((under & mask) as u64 * (256 - a) as u64 + (top & mask) as u64 * a as u64) >> 8;
    (part(0x00FF_00FF) as u32 & 0x00FF_00FF) | (part(0x0000_FF00) as u32 & 0x0000_FF00)
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Canvas {
        let (width, height) = (width.max(0), height.max(0));
        let all = rect(0, 0, width, height);
        Canvas { width, height, pixels: vec![0; width as usize * height as usize], clip: all }
    }

    /// Draws only inside `r` (and inside the picture) from now on.
    pub fn set_clip(&mut self, r: &Rect) {
        self.clip = r.intersect(&rect(0, 0, self.width, self.height));
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    fn row(&mut self, y: i32, left: i32, right: i32) -> &mut [u32] {
        let start = y as usize * self.width as usize;
        &mut self.pixels[start + left as usize..start + right as usize]
    }

    /// Fills `r` with a solid colour.
    pub fn fill(&mut self, r: &Rect, color: u32) {
        let r = r.intersect(&self.clip);
        if !r.is_empty() {
            for y in r.top..r.bottom {
                self.row(y, r.left, r.right).fill(swap(color));
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: u32, a: u32) {
        if self.clip.contains(x, y) {
            let i = y as usize * self.width as usize + x as usize;
            self.pixels[i] = mix(self.pixels[i], color, a);
        }
    }

    fn fill_path(&mut self, path: &Path, color: u32) {
        let color = swap(color);
        if let Some(c) = Coverage::new(path, &self.clip.clone()) {
            c.pixels(|x, y, a| self.blend(x, y, color, (a * 256.0 + 0.5) as u32));
        }
    }

    /// Draws a glyph with its origin at `x`, `y`.
    pub fn draw_mask(&mut self, m: &Mask, x: i32, y: i32, color: u32) {
        let at = m.area.offset(x, y);
        let seen = at.intersect(&self.clip);
        if seen.is_empty() {
            return;
        }
        let (color, w) = (swap(color), (at.right - at.left) as usize);
        for y in seen.top..seen.bottom {
            let from = (y - at.top) as usize * w + (seen.left - at.left) as usize;
            let row = self.row(y, seen.left, seen.right);
            for (px, &a) in row.iter_mut().zip(&m.alpha[from..]) {
                if a != 0 {
                    *px = mix(*px, color, u32::from(a) + u32::from(a >> 7));
                }
            }
        }
    }

    /// Fills `r` with corner radius `radius` (pixels).
    pub fn fill_round_rect(&mut self, r: &Rect, radius: i32, fill: u32) {
        let mut p = Path::default();
        let (w, h) = size(r);
        p.round_rect(r.left as f32, r.top as f32, w as f32, h as f32, radius as f32);
        self.fill_path(&p, fill);
    }

    /// Draws a border `width` pixels wide just inside `r`, with outer corner
    /// radius `radius`. The inside is left as it is.
    pub fn stroke_round_rect(&mut self, r: &Rect, radius: i32, width: i32, color: u32) {
        if width <= 0 {
            return;
        }
        let ((w, h), bw) = (size(r), width as f32);
        let (x, y, w, h) = (r.left as f32, r.top as f32, w as f32, h as f32);
        let mut p = Path::default();
        p.round_rect(x, y, w, h, radius as f32);
        if w > 2.0 * bw && h > 2.0 * bw {
            p.round_rect(x + bw, y + bw, w - 2.0 * bw, h - 2.0 * bw, (radius as f32 - bw).max(0.0));
            p.reverse_last();
        }
        self.fill_path(&p, color);
    }

    /// Fills what a rounded rectangle leaves free in the corners of `r`.
    pub fn fill_corners(&mut self, r: &Rect, radius: i32, fill: u32) {
        let (w, h) = size(r);
        let (x, y, w, h) = (r.left as f32, r.top as f32, w as f32, h as f32);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let mut p = Path::default();
        p.round_rect(x, y, w, h, 0.0);
        p.round_rect(x, y, w, h, radius as f32);
        p.reverse_last();
        self.fill_path(&p, fill);
    }

    /// Fills the circle in `r`.
    pub fn fill_circle(&mut self, r: &Rect, fill: u32) {
        self.fill_round_rect(r, r.right - r.left, fill);
    }

    /// Draws part of a ring inside `r`, `width` pixels thick, with round ends:
    /// `sweep` degrees clockwise from `start` (0 is 3 o'clock). A sweep of 360 is
    /// a full ring.
    pub fn stroke_arc(&mut self, r: &Rect, start: f32, sweep: f32, width: i32, color: u32) {
        if sweep >= 360.0 {
            return self.stroke_round_rect(r, r.right - r.left, width, color);
        }
        let c = pt((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let half = width as f32 / 2.0;
        let outer = (r.right - r.left) as f32 / 2.0;
        let end = |degrees: f32| {
            let a = degrees.to_radians();
            pt(c.x + (outer - half) * a.cos(), c.y + (outer - half) * a.sin())
        };
        let mut p = Path::default();
        p.start();
        p.arc_to(c, outer, start, sweep);
        p.arc_to(end(start + sweep), half, start + sweep, 180.0);
        p.arc_to(c, outer - 2.0 * half, start + sweep, -sweep);
        p.arc_to(end(start), half, start + 180.0, 180.0);
        self.fill_path(&p, color);
    }

    /// Draws lines through `points` (pixels) with a round pen `width` pixels wide:
    /// ticks and crosses.
    pub fn stroke_lines(&mut self, points: &[Point], width: f32, color: u32) {
        let mut p = Path::default();
        for ends in points.windows(2) {
            p.capsule(ends[0], ends[1], width);
        }
        self.fill_path(&p, color);
    }

    /// Fills the shape inside `points`.
    pub fn fill_polygon(&mut self, points: &[Point], color: u32) {
        let mut p = Path::default();
        p.start();
        p.points.extend_from_slice(points);
        self.fill_path(&p, color);
    }

    /// Draws the picture `icon` (RGBA, `size` pixels wide and high) at `x`, `y`.
    pub fn draw_icon(&mut self, icon: &[u8], size: i32, x: i32, y: i32) {
        for (i, px) in icon.as_chunks::<4>().0.iter().enumerate() {
            let (dx, dy) = (i as i32 % size.max(1), i as i32 / size.max(1));
            let color = u32::from(px[0]) << 16 | u32::from(px[1]) << 8 | u32::from(px[2]);
            self.blend(x + dx, y + dy, color, u32::from(px[3]) + u32::from(px[3] >> 7));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: u32 = 0x00FF_FFFF;

    fn covered(c: &Canvas) -> f64 {
        c.pixels.iter().map(|p| f64::from(p & 0xFF) / 255.0).sum()
    }

    fn at(c: &Canvas, x: i32, y: i32) -> u32 {
        c.pixels[(y * c.width + x) as usize]
    }

    #[test]
    fn colours_are_drawn_as_they_are() {
        let mut c = Canvas::new(4, 4);
        c.fill(&rect(-5, 1, 2, 99), 0x0033_2211); // r 11, g 22, b 33
        assert_eq!([at(&c, 0, 0), at(&c, 0, 1), at(&c, 1, 3), at(&c, 2, 1)], [0, 0x0011_2233, 0x0011_2233, 0]);
        c.fill_round_rect(&rect(0, 0, 4, 4), 0, 0x0033_2211);
        assert!(c.pixels.iter().all(|&p| p == 0x0011_2233), "a square covers whole pixels");
        assert_eq!(mix(0x0010_2030, 0x00F0_E0D0, 256), 0x00F0_E0D0);
        assert_eq!(mix(0x0010_2030, 0x00F0_E0D0, 0), 0x0010_2030);
    }

    #[test]
    fn shapes_cover_their_area() {
        let near = |a: f64, b: f64| assert!((a - b).abs() < b * 0.01 + 0.5, "{a} is not {b}");
        let pi = std::f64::consts::PI;
        let mut c = Canvas::new(60, 60);
        c.fill_circle(&rect(10, 10, 50, 50), WHITE);
        near(covered(&c), pi * 400.0);
        let mut c = Canvas::new(60, 60);
        c.stroke_round_rect(&rect(5, 5, 55, 45), 8, 2, WHITE);
        near(covered(&c), 50.0 * 40.0 - (4.0 - pi) * 64.0 - (46.0 * 36.0 - (4.0 - pi) * 36.0));
        assert_eq!((at(&c, 30, 25), at(&c, 30, 5), at(&c, 5, 5)), (0, 0x00FF_FFFF, 0));
        let mut c = Canvas::new(60, 60);
        c.stroke_arc(&rect(10, 10, 50, 50), 0.0, 90.0, 4, WHITE);
        near(covered(&c), pi / 4.0 * (400.0 - 256.0) + pi * 4.0);
        assert!(at(&c, 40, 40) == 0 && at(&c, 20, 20) == 0);
        let mut c = Canvas::new(60, 60);
        c.stroke_lines(&[pt(10.0, 10.0), pt(40.0, 50.0)], 3.0, WHITE);
        near(covered(&c), 150.0 + pi * 2.25);
    }

    /// Redrawing a part of the picture gives the same pixels as drawing all of it.
    #[test]
    fn a_clipped_redraw_changes_nothing() {
        let draw = |c: &mut Canvas| {
            c.fill(&rect(0, 0, 80, 60), 0x0020_3040);
            c.fill_round_rect(&rect(3, 4, 70, 50), 9, WHITE);
            c.stroke_lines(&[pt(5.5, 7.0), pt(60.0, 40.2), pt(20.0, 44.0)], 2.5, 0x0000_00FF);
        };
        let mut c = Canvas::new(80, 60);
        draw(&mut c);
        let whole = c.pixels.clone();
        for r in [rect(0, 0, 9, 9), rect(17, 11, 43, 39), rect(-4, 30, 500, 31)] {
            c.set_clip(&r);
            draw(&mut c);
            assert!(c.pixels == whole, "{r:?}");
        }
    }

    #[test]
    fn broken_shapes_draw_nothing() {
        let mut c = Canvas::new(10, 10);
        c.fill_polygon(&[pt(f32::NAN, 0.0), pt(5.0, 5.0), pt(0.0, 9.0)], WHITE);
        c.fill_polygon(&[], WHITE);
        c.fill_round_rect(&rect(5, 5, 2, 9), 3, WHITE);
        c.stroke_lines(&[pt(1.0, 1.0)], 2.0, WHITE);
        assert!(c.pixels.iter().all(|&p| p == 0));
        c.fill_polygon(&[pt(-1e9, 0.0), pt(1e9, 5.0), pt(0.0, 9.0)], WHITE);
        Canvas::new(-3, 7).fill(&rect(0, 0, 9, 9), WHITE);
    }
}
