//! Smart edges: what lies on the glass, and the page to deliver for it.
//!
//! A full page stays as scanned. One or more smaller items on the lid (a card, a receipt, a CD
//! sleeve) are cut out: one item is also straightened; several leave the page whole (cutting
//! to the area they share once cut away part of a page read as two items).
//!
//! How (on a 75 dpi copy of the page, every block reduced to its darkest pixel, so a thin
//! line survives):
//! - **ink**: darker than the background (the lid or the paper, which look alike) by
//!   more than its noise. The 4 mm at the glass edges are left out (the platen's frame).
//! - **parts**: ink joined across 1.5 mm gaps (letters to words, dashes to lines).
//! - **an item** is a part that shows its outline: two adjacent sides of its rectangle
//!   are lined with ink along most of their length. A card's edge is dark all round; white
//!   paper on the white lid casts a shadow line on two sides, which is enough. The rectangle's
//!   angle comes from the direction of the part's edges (gradient orientation), as a corner of
//!   two sides fixes it where the hull alone would not.
//! - **a page**: anything else. Ink outside every item (the text of a page around a picture,
//!   which looks like an item) means a page, and so does no item at all. Dust is ignored.
//!
//! An item reaching into the left-out edge strip is extended to the glass edge.

use crate::Frame;

/// Working resolution, dpi.
const WORK_DPI: u32 = 75;
/// Glass-edge strip left out, mm.
const EDGE_MM: f32 = 4.0;
/// Gaps closed between ink, mm.
const JOIN_MM: f32 = 1.5;
/// The smallest item side, mm.
const MIN_ITEM_MM: f32 = 15.0;
/// The share of a side's length that must show its edge.
const SIDE_COVER: f32 = 0.7;
/// Ink outside the items that is still dust: at most this many work pixels and this long (mm).
const DUST_PX: usize = 40;
const DUST_MM: f32 = 6.0;
/// Margin kept around a cut-out item, mm.
const MARGIN_MM: f32 = 1.0;

/// A rectangle at an angle, in page pixels: `u` is its first axis (`cos a, sin a`), `v` the
/// second (`-sin a, cos a`); it spans `a0..a1` along `u` and `b0..b1` along `v`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Radians, in (-45°, 45°].
    pub angle: f32,
    pub a0: f32,
    pub a1: f32,
    pub b0: f32,
    pub b1: f32,
}

impl Rect {
    fn axes(&self) -> ([f32; 2], [f32; 2]) {
        let (s, c) = self.angle.sin_cos();
        ([c, s], [-s, c])
    }

    pub fn size(&self) -> (f32, f32) {
        (self.a1 - self.a0, self.b1 - self.b0)
    }

    /// Corners in page pixels.
    pub fn corners(&self) -> [[f32; 2]; 4] {
        let (u, v) = self.axes();
        let p = |a: f32, b: f32| [a * u[0] + b * v[0], a * u[1] + b * v[1]];
        [p(self.a0, self.b0), p(self.a1, self.b0), p(self.a1, self.b1), p(self.a0, self.b1)]
    }

    fn contains(&self, x: f32, y: f32, tol: f32) -> bool {
        let (u, v) = self.axes();
        let (a, b) = (x * u[0] + y * u[1], x * v[0] + y * v[1]);
        a >= self.a0 - tol && a <= self.a1 + tol && b >= self.b0 - tol && b <= self.b1 + tol
    }

    fn scaled(&self, k: f32) -> Self {
        Self { angle: self.angle, a0: self.a0 * k, a1: self.a1 * k, b0: self.b0 * k, b1: self.b1 * k }
    }

    fn grown(&self, d: f32) -> Self {
        Self { angle: self.angle, a0: self.a0 - d, a1: self.a1 + d, b0: self.b0 - d, b1: self.b1 + d }
    }
}

/// What was found on the glass.
#[derive(Clone, Debug, PartialEq)]
pub enum Layout {
    /// A full page (or nothing to go by): delivered as scanned.
    Page,
    /// Separate items, in page pixels.
    Items(Vec<Rect>),
}

fn luma(px: &[u8]) -> u8 {
    match px {
        [r, g, b] => ((u32::from(*r) * 77 + u32::from(*g) * 150 + u32::from(*b) * 29) >> 8) as u8,
        _ => px[0],
    }
}

/// The page at the working resolution, each block its darkest luminance.
struct Work {
    w: usize,
    h: usize,
    /// Page pixels per work pixel.
    f: usize,
    px: Vec<u8>,
}

impl Work {
    fn new(data: &[u8], frame: Frame, resolution: u32) -> Self {
        let f = ((resolution as f32 / WORK_DPI as f32).round() as usize).max(1);
        let (pw, ch) = (frame.width as usize, frame.channels as usize);
        let (w, h) = (pw / f, frame.height as usize / f);
        let mut px = vec![255u8; w * h];
        for y in 0..h * f {
            let line = &data[y * pw * ch..(y + 1) * pw * ch];
            let row = &mut px[(y / f) * w..(y / f + 1) * w];
            for (x, p) in line.chunks_exact(ch).take(w * f).enumerate() {
                let l = luma(p);
                let o = &mut row[x / f];
                if l < *o {
                    *o = l;
                }
            }
        }
        Self { w, h, f, px }
    }

    fn at(&self, x: usize, y: usize) -> u8 {
        self.px[y * self.w + x]
    }
}

fn percentile(hist: &[u32; 256], p: f32) -> u8 {
    let n: u32 = hist.iter().sum();
    let want = ((n as f32 * p).ceil() as u32).max(1);
    let mut acc = 0;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= want {
            return v as u8;
        }
    }
    255
}

/// A binary image on the work grid.
struct Mask {
    w: usize,
    h: usize,
    on: Vec<bool>,
}

impl Mask {
    fn get(&self, x: isize, y: isize) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h && self.on[y as usize * self.w + x as usize]
    }

    /// Dilation by a (2r+1)² square, separably.
    fn dilated(&self, r: usize) -> Self {
        let (w, h) = (self.w, self.h);
        let mut rows = vec![false; w * h];
        for y in 0..h {
            let src = &self.on[y * w..(y + 1) * w];
            let mut last: Option<usize> = None;
            for x in 0..w + r {
                if x < w && src[x] {
                    last = Some(x);
                }
                // Pixel c = x - r is on when the last ink up to c + r is at c - r or later.
                if x >= r && last.is_some_and(|l| l + 2 * r >= x) {
                    rows[y * w + (x - r)] = true;
                }
            }
        }
        let mut out = vec![false; w * h];
        for x in 0..w {
            let mut last: Option<usize> = None;
            for y in 0..h + r {
                if y < h && rows[y * w + x] {
                    last = Some(y);
                }
                if y >= r && last.is_some_and(|l| l + 2 * r >= y) {
                    out[(y - r) * w + x] = true;
                }
            }
        }
        Self { w, h, on: out }
    }
}

/// Connected parts (8-neighbours) of `joined`, each as the ink pixels of `ink` inside it.
fn parts(joined: &Mask, ink: &Mask) -> Vec<Vec<(u16, u16)>> {
    let (w, h) = (joined.w, joined.h);
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !joined.on[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut pts = Vec::new();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            if ink.on[i] {
                pts.push((x as u16, y as u16));
            }
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if joined.on[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if !pts.is_empty() {
            out.push(pts);
        }
    }
    out
}

/// The outline of `pts`: the ink pixels with a 4-neighbour that is not ink.
fn outline(ink: &Mask, pts: &[(u16, u16)]) -> Vec<(u16, u16)> {
    pts.iter()
        .copied()
        .filter(|&(x, y)| {
            let (x, y) = (x as isize, y as isize);
            !(ink.get(x - 1, y) && ink.get(x + 1, y) && ink.get(x, y - 1) && ink.get(x, y + 1))
        })
        .collect()
}

/// How sharply `pts` line up along both axes at `angle`: the sum of squares of their
/// projections (binned per work pixel, split linearly between bins). Straight sides at the
/// right angle pile into few bins.
fn sharpness(pts: &[(u16, u16)], angle: f32, prof: &mut Vec<f32>) -> f32 {
    let (s, c) = angle.sin_cos();
    let mut total = 0.0;
    for axis in 0..2 {
        prof.clear();
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        let proj = |x: f32, y: f32| if axis == 0 { x * c + y * s } else { -x * s + y * c };
        for &(x, y) in pts {
            let p = proj(f32::from(x), f32::from(y));
            lo = lo.min(p);
            hi = hi.max(p);
        }
        prof.resize((hi - lo) as usize + 2, 0.0);
        for &(x, y) in pts {
            let p = proj(f32::from(x), f32::from(y)) - lo;
            let i = p as usize;
            let fr = p - i as f32;
            prof[i] += 1.0 - fr;
            prof[i + 1] += fr;
        }
        total += prof.iter().map(|v| v * v).sum::<f32>();
    }
    total
}

/// The angle of the item's sides, in (-45°, 45°]: the sharpest over whole degrees, refined
/// to a twentieth of one.
fn side_angle(edges: &[(u16, u16)]) -> f32 {
    let mut prof = Vec::new();
    let mut best = |cands: &mut dyn Iterator<Item = f32>| {
        let mut b = (0.0, f32::MIN);
        for a in cands {
            let v = sharpness(edges, a.to_radians(), &mut prof);
            if v > b.1 {
                b = (a, v);
            }
        }
        b.0
    };
    let coarse = best(&mut (-44..=45).map(|d| d as f32));
    best(&mut (-20..=20).map(|k| coarse + k as f32 * 0.05)).to_radians()
}

/// The rectangle at `angle` around `pts` (work pixels).
fn rect_at(pts: &[(u16, u16)], angle: f32) -> Rect {
    let mut a = angle;
    if a > std::f32::consts::FRAC_PI_4 {
        a -= std::f32::consts::FRAC_PI_2;
    }
    let (s, c) = a.sin_cos();
    let (mut a0, mut a1, mut b0, mut b1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for &(x, y) in pts {
        let (x, y) = (f32::from(x), f32::from(y));
        let (p, q) = (x * c + y * s, -x * s + y * c);
        a0 = a0.min(p);
        a1 = a1.max(p);
        b0 = b0.min(q);
        b1 = b1.max(q);
    }
    Rect { angle: a, a0, a1, b0, b1 }
}

/// The share of each side (in order: b0, a1, b1, a0) that has ink within `tol` inside it.
fn side_cover(ink: &Mask, r: &Rect, tol: f32) -> [f32; 4] {
    let (u, v) = r.axes();
    let p = |a: f32, b: f32| [a * u[0] + b * v[0], a * u[1] + b * v[1]];
    let neg = |d: [f32; 2]| [-d[0], -d[1]];
    let sides = [
        (p(r.a0, r.b0), u, r.a1 - r.a0, v),
        (p(r.a1, r.b0), v, r.b1 - r.b0, neg(u)),
        (p(r.a0, r.b1), u, r.a1 - r.a0, neg(v)),
        (p(r.a0, r.b0), v, r.b1 - r.b0, u),
    ];
    let mut out = [0.0; 4];
    for (o, (base, along, len, inward)) in out.iter_mut().zip(sides) {
        let n = len.floor() as usize + 1;
        let mut hits = 0;
        for t in 0..n {
            let t = t as f32;
            let hit = (0..=tol.floor() as usize).any(|q| {
                let q = q as f32;
                let x = base[0] + along[0] * t + inward[0] * q;
                let y = base[1] + along[1] * t + inward[1] * q;
                ink.get(x.round() as isize, y.round() as isize)
            });
            hits += usize::from(hit);
        }
        *o = hits as f32 / n as f32;
    }
    out
}

/// Finds what lies on the glass of a page of `frame` at `resolution` dpi.
pub fn detect(data: &[u8], frame: Frame, resolution: u32) -> Layout {
    if data.len() < frame.bytes_per_line() * frame.height as usize {
        return Layout::Page;
    }
    let work = Work::new(data, frame, resolution);
    let (w, h) = (work.w, work.h);
    // Work pixels per mm.
    let mm = resolution as f32 / work.f as f32 / 25.4;
    if w < 32 || h < 32 {
        return Layout::Page;
    }
    // The background: lid and paper, the brightest three quarters.
    let mut hist = [0u32; 256];
    for &v in &work.px {
        hist[v as usize] += 1;
    }
    let bg = percentile(&hist, 0.75);
    if bg < 160 {
        return Layout::Page;
    }
    let mut dev = [0u32; 256];
    for (v, &c) in hist.iter().enumerate() {
        dev[(v as i32 - i32::from(bg)).unsigned_abs() as usize] += c;
    }
    let sigma = f32::from(percentile(&dev, 0.5)) * 1.4826;
    let below = (f32::from(bg) - (4.0 * sigma).max(12.0)).max(0.0) as u8;
    let edge = (EDGE_MM * mm).round() as usize;
    let mut ink = Mask { w, h, on: vec![false; w * h] };
    for y in edge..h.saturating_sub(edge) {
        for x in edge..w.saturating_sub(edge) {
            ink.on[y * w + x] = work.at(x, y) < below;
        }
    }
    let joined = ink.dilated((JOIN_MM * mm).round().max(1.0) as usize);
    let mut items: Vec<Rect> = Vec::new();
    let mut rest = Vec::new();
    for pts in parts(&joined, &ink) {
        let rect = (pts.len() >= 20).then(|| rect_at(&pts, side_angle(&outline(&ink, &pts))));
        let item = rect.filter(|r| {
            let (sa, sb) = r.size();
            if sa.min(sb) < MIN_ITEM_MM * mm {
                return false;
            }
            let c = side_cover(&ink, r, (6.0 * mm).min(0.1 * sa.min(sb)));
            tracing::debug!("part {} px, {:.0} × {:.0} mm at {:.2}°, sides {c:.2?}", pts.len(), sa / mm, sb / mm, r.angle.to_degrees());
            (0..4).any(|i| c[i].min(c[(i + 1) % 4]) >= SIDE_COVER)
        });
        match item {
            Some(r) => items.push(r),
            None => rest.push(pts),
        }
    }
    if items.is_empty() {
        return Layout::Page;
    }
    let tol = 2.0 * mm;
    for pts in &rest {
        let inside = pts.iter().filter(|&&(x, y)| items.iter().any(|r| r.contains(f32::from(x), f32::from(y), tol))).count();
        if inside * 10 >= pts.len() * 9 {
            continue;
        }
        let (mut x0, mut x1, mut y0, mut y1) = (u16::MAX, 0, u16::MAX, 0);
        for &(x, y) in pts {
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
        }
        let long = f32::from((x1 - x0).max(y1 - y0)) >= DUST_MM * mm;
        if pts.len() >= DUST_PX || long {
            return Layout::Page;
        }
    }
    // Whole-glass "items" are a page.
    let glass = (w * h) as f32;
    if items.iter().any(|r| r.size().0 * r.size().1 > 0.8 * glass) {
        return Layout::Page;
    }
    // In page pixels: work pixel x covers page pixels [x f, (x + 1) f).
    let f = work.f as f32;
    let (pw, ph) = (frame.width as f32, frame.height as f32);
    let items = items
        .into_iter()
        .map(|r| {
            let mut r = Rect { angle: r.angle, a0: r.a0, a1: r.a1 + 1.0, b0: r.b0, b1: r.b1 + 1.0 }.scaled(f);
            reach_glass_edges(&mut r, pw, ph, (edge as f32 + 1.5) * f);
            r
        })
        .collect();
    Layout::Items(items)
}

/// Pushes a side that ends in the left-out edge strip out to the glass edge.
fn reach_glass_edges(r: &mut Rect, pw: f32, ph: f32, strip: f32) {
    let (u, v) = r.axes();
    // Outward normal of each side, and the side's two corners.
    let c = r.corners();
    let sides: [([f32; 2], [usize; 2]); 4] = [([-v[0], -v[1]], [0, 1]), (u, [1, 2]), (v, [2, 3]), ([-u[0], -u[1]], [3, 0])];
    for (k, (n, idx)) in sides.into_iter().enumerate() {
        // How far the side can move outward before every corner of it leaves the page.
        let near = idx.iter().any(|&i| {
            let [x, y] = c[i];
            (n[0] < -0.7 && x <= strip) || (n[0] > 0.7 && x >= pw - strip) || (n[1] < -0.7 && y <= strip) || (n[1] > 0.7 && y >= ph - strip)
        });
        if near {
            let d = strip;
            match k {
                0 => r.b0 -= d,
                1 => r.a1 += d,
                2 => r.b1 += d,
                _ => r.a0 -= d,
            }
        }
    }
}

/// The page to deliver: a page as it is; one item cut out and straightened; several items
/// leave the page whole. Returns the layout found as well.
pub fn smart_edges(data: Vec<u8>, frame: Frame, resolution: u32) -> (Frame, Vec<u8>, Layout) {
    let layout = detect(&data, frame, resolution);
    let margin = MARGIN_MM / 25.4 * resolution as f32;
    let (frame, out) = match &layout {
        Layout::Page => (frame, data),
        Layout::Items(items) if items.len() == 1 => {
            let r = items[0].grown(margin);
            if r.angle.abs() < 0.15f32.to_radians() { cut(&data, frame, &bounds(&[r])) } else { straighten(&data, frame, &r) }
        }
        // Several items: the whole glass. Cutting to the area they share lost the part of a
        // page that two misread blocks of it did not cover (a real scan).
        Layout::Items(_) => (frame, data),
    };
    (frame, out, layout)
}

/// The upright box (x0, y0, x1, y1) around the rectangles (not clipped to the page).
fn bounds(rs: &[Rect]) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for r in rs {
        for [x, y] in r.corners() {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    b
}

/// Copies the upright box, clipped to the page.
fn cut(data: &[u8], frame: Frame, b: &[f32; 4]) -> (Frame, Vec<u8>) {
    let (pw, ph, ch) = (frame.width as usize, frame.height as usize, frame.channels as usize);
    let x0 = (b[0].floor().max(0.0) as usize).min(pw - 1);
    let y0 = (b[1].floor().max(0.0) as usize).min(ph - 1);
    let x1 = (b[2].ceil().max(0.0) as usize).clamp(x0 + 1, pw);
    let y1 = (b[3].ceil().max(0.0) as usize).clamp(y0 + 1, ph);
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * ch);
    for y in y0..y1 {
        out.extend_from_slice(&data[(y * pw + x0) * ch..(y * pw + x1) * ch]);
    }
    (Frame { width: (x1 - x0) as u32, height: (y1 - y0) as u32, channels: frame.channels }, out)
}

/// Resamples the rectangle upright (bilinear); outside the page is white.
fn straighten(data: &[u8], frame: Frame, r: &Rect) -> (Frame, Vec<u8>) {
    let (pw, ph, ch) = (frame.width as usize, frame.height as usize, frame.channels as usize);
    let (u, v) = r.axes();
    let (ow, oh) = ((r.a1 - r.a0).round().max(1.0) as usize, (r.b1 - r.b0).round().max(1.0) as usize);
    let mut out = vec![255u8; ow * oh * ch];
    for oy in 0..oh {
        let b = r.b0 + oy as f32 + 0.5;
        for ox in 0..ow {
            let a = r.a0 + ox as f32 + 0.5;
            let x = a * u[0] + b * v[0] - 0.5;
            let y = a * u[1] + b * v[1] - 0.5;
            if x < 0.0 || y < 0.0 || x > (pw - 1) as f32 || y > (ph - 1) as f32 {
                continue;
            }
            let (xi, yi) = (x as usize, y as usize);
            let (fx, fy) = (x - xi as f32, y - yi as f32);
            let (x2, y2) = ((xi + 1).min(pw - 1), (yi + 1).min(ph - 1));
            let o = &mut out[(oy * ow + ox) * ch..(oy * ow + ox + 1) * ch];
            for (c, o) in o.iter_mut().enumerate() {
                let s = |xx: usize, yy: usize| f32::from(data[(yy * pw + xx) * ch + c]);
                let top = s(xi, yi) * (1.0 - fx) + s(x2, yi) * fx;
                let bot = s(xi, y2) * (1.0 - fx) + s(x2, y2) * fx;
                *o = (top * (1.0 - fy) + bot * fy).round() as u8;
            }
        }
    }
    (Frame { width: ow as u32, height: oh as u32, channels: frame.channels }, out)
}

#[cfg(test)]
mod tests;
