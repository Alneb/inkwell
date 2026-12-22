//! Live document cleanup: the scanner's colour cast and the dark bands at the glass edges,
//! measured on each page, applied while the lines stream.
//!
//! The first inch of the page is held back and measured:
//! - **paper white**, per channel: the middle of the bright, near-neutral pixels. A curve maps it
//!   to 255 (and the faint noise around it, so the background comes out clean). Black stays black.
//! - **edge bands**: a dark run of rows (top) or columns (left, right) that starts at the very
//!   edge and is at most 4 mm wide: the platen's frame and the paper edge's shadow. A row or
//!   column counts only when nearly all of it is dark (the frame runs the whole edge; a picture
//!   or heading touching the edge does not). Inside a band only the dark run joined to the edge
//!   (and its shadow) becomes white, pixel by pixel, so what lies in the band but off the frame
//!   stays. The bottom band is found at the end of the page, from a 4 mm lag.
//!
//! Then every line goes out through the same curve, so the output has the size that was
//! promised before the scan (the SANE parameters) and arrives as the head travels. A page with
//! no paper white (a photo filling the glass, a dark page) is left as it is.

/// What to clean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleanup {
    /// Map the measured paper white to white (removes the scanner's tint).
    pub white: bool,
    /// Whiten the dark bands at the glass edges.
    pub edges: bool,
    /// Smart edges after the scan ([`crate::layout`]): an item smaller than the page is cut
    /// out (and straightened, when alone); a full page stays whole. The page size is then
    /// known only at the end.
    pub crop: bool,
}

impl Cleanup {
    pub const OFF: Self = Self { white: false, edges: false, crop: false };
    /// What a page streamed live gets: everything but the crop.
    pub const LIVE: Self = Self { white: true, edges: true, crop: false };
    pub const DOCUMENT: Self = Self { white: true, edges: true, crop: true };

    /// Anything done while the lines stream.
    pub fn any(self) -> bool {
        self.white || self.edges
    }
}

/// The widest band taken for a glass edge, in mm.
const MAX_BAND_MM: f32 = 4.0;
/// A band found is widened by this much (mm): its edge is a ramp, and the frame not quite straight.
const BAND_MARGIN_MM: f32 = 0.5;
/// Paper white more than this far from neutral is not measured from: it is not paper.
const MAX_CHROMA: u8 = 24;
/// The most a channel is brightened: a darker "white" is not paper.
const MAX_GAIN: f32 = 1.3;
/// The part of a row or column that must be dark for it to be part of a glass band.
const BAND_COVER: f32 = 0.9;
/// Rows and columns sampled for the medians (more add time, not accuracy).
const SAMPLES: usize = 320;

#[derive(Clone, Debug, PartialEq)]
pub struct Calibration {
    /// Per channel (one for gray).
    pub lut: Vec<[u8; 256]>,
    /// The measured paper white, per channel, if there was paper.
    pub white: Option<Vec<u8>>,
    pub top: usize,
    pub left: usize,
    pub right: usize,
    /// Rows at the bottom whitened (set at the end).
    pub bottom: usize,
    /// Luminance under which a row or column counts as part of an edge band.
    edge_below: u8,
    /// Per column, the dark rows joined to the top (bottom) edge, margin included: what of the
    /// band is whitened there.
    top_runs: Vec<u16>,
    bottom_runs: Vec<u16>,
    margin: usize,
}

/// Streams lines through the cleanup. `push` takes whole lines and hands on whole lines; the
/// output is delayed by up to an inch while the page is measured.
pub struct Cleaner {
    width: usize,
    height: usize,
    channels: usize,
    opts: Cleanup,
    hold: usize,
    lag: usize,
    max_band: usize,
    held: Vec<u8>,
    /// Index of the first held line.
    next_out: usize,
    calib: Option<Calibration>,
}

fn luma(px: &[u8]) -> u8 {
    match px {
        [r, g, b] => ((u32::from(*r) * 77 + u32::from(*g) * 150 + u32::from(*b) * 29) >> 8) as u8,
        [v] => *v,
        _ => px[0],
    }
}

/// The median of a 256-bin histogram.
fn hist_median(h: &[u32; 256]) -> Option<u8> {
    let n: u32 = h.iter().sum();
    if n == 0 {
        return None;
    }
    let mut acc = 0;
    for (v, &c) in h.iter().enumerate() {
        acc += c;
        if acc * 2 >= n {
            return Some(v as u8);
        }
    }
    Some(255)
}

fn hist_percentile(h: &[u32; 256], p: f32) -> Option<u8> {
    let n: u32 = h.iter().sum();
    if n == 0 {
        return None;
    }
    let want = (n as f32 * p).ceil() as u32;
    let mut acc = 0;
    for (v, &c) in h.iter().enumerate() {
        acc += c;
        if acc >= want.max(1) {
            return Some(v as u8);
        }
    }
    Some(255)
}

/// Robust spread around `m` (median absolute deviation, as a standard deviation).
fn hist_sigma(h: &[u32; 256], m: u8) -> f32 {
    let mut dev = [0u32; 256];
    for (v, &c) in h.iter().enumerate() {
        dev[(v as i32 - i32::from(m)).unsigned_abs() as usize] += c;
    }
    f32::from(hist_median(&dev).unwrap_or(0)) * 1.4826
}

fn stride(n: usize) -> usize {
    n.div_ceil(SAMPLES).max(1)
}

impl Calibration {
    fn identity(channels: usize) -> Self {
        let mut l = [0u8; 256];
        for (i, v) in l.iter_mut().enumerate() {
            *v = i as u8;
        }
        Self {
            lut: vec![l; channels],
            white: None,
            top: 0,
            left: 0,
            right: 0,
            bottom: 0,
            edge_below: 0,
            top_runs: Vec::new(),
            bottom_runs: Vec::new(),
            margin: 0,
        }
    }

    /// Measures `rows` lines of `width` pixels of `channels` bytes.
    pub fn measure(data: &[u8], width: usize, channels: usize, opts: Cleanup, max_band: usize) -> Self {
        let mut c = Self::measure_exact(data, width, channels, opts, max_band);
        let m = Self::margin(max_band);
        c.margin = m;
        if c.top > 0 {
            let line = width * channels;
            c.top_runs =
                (0..width).map(|x| Self::run_of(c.edge_below, c.top, m, |y| luma(&data[y * line + x * channels..y * line + (x + 1) * channels]))).collect();
        }
        for b in [&mut c.top, &mut c.left, &mut c.right] {
            if *b > 0 {
                *b += m;
            }
        }
        c
    }

    /// The dark run joined to the edge, `at(0)` being the edge, at most `band` long, with the
    /// shadow `margin` added (none when the edge there is not dark).
    fn run_of(below: u8, band: usize, margin: usize, at: impl Fn(usize) -> u8) -> u16 {
        let n = (0..band).take_while(|&i| at(i) < below).count();
        if n == 0 { 0 } else { (n + margin).min(band + margin) as u16 }
    }

    fn margin(max_band: usize) -> usize {
        ((max_band as f32 * BAND_MARGIN_MM / MAX_BAND_MM).round() as usize).max(1)
    }

    fn measure_exact(data: &[u8], width: usize, channels: usize, opts: Cleanup, max_band: usize) -> Self {
        let mut c = Self::identity(channels);
        let line = width * channels;
        let rows = data.len().checked_div(line).unwrap_or(0);
        if width < 32 || rows < 16 {
            return c;
        }
        let px = |y: usize, x: usize| &data[y * line + x * channels..y * line + (x + 1) * channels];
        // Paper level: a high percentile of the luminance in the middle of the page.
        let (x0, x1) = (width / 8, width - width / 8);
        let mut mid = [0u32; 256];
        for y in (rows / 8..rows).step_by(stride(rows)) {
            for x in (x0..x1).step_by(stride(x1 - x0)) {
                mid[luma(px(y, x)) as usize] += 1;
            }
        }
        let paper = hist_percentile(&mid, 0.95).unwrap_or(0);
        if paper < 160 {
            // No paper to measure from: a photo or a dark page.
            return c;
        }
        let p_sigma = hist_sigma(&mid, paper).max(1.0);
        c.edge_below = paper.saturating_sub((4.0 * p_sigma).max(6.0) as u8);
        if opts.edges {
            // Top: leading rows whose median (across the middle) is dark.
            let row_level = |y: usize| {
                let mut h = [0u32; 256];
                for x in (x0..x1).step_by(stride(x1 - x0)) {
                    h[luma(px(y, x)) as usize] += 1;
                }
                hist_percentile(&h, BAND_COVER).unwrap_or(255)
            };
            let top = (0..rows.min(max_band + 1)).take_while(|&y| row_level(y) < c.edge_below).count();
            c.top = if top <= max_band { top } else { 0 };
            // Left and right: leading columns whose median (down the measured rows) is dark.
            let (y0, y1) = (c.top, rows);
            let col_level = |x: usize| {
                let mut h = [0u32; 256];
                for y in (y0..y1).step_by(stride(y1 - y0)) {
                    h[luma(px(y, x)) as usize] += 1;
                }
                hist_percentile(&h, BAND_COVER).unwrap_or(255)
            };
            if y1 > y0 + 8 {
                let lim = max_band.min(width / 4);
                let left = (0..=lim).take_while(|&x| col_level(x) < c.edge_below).count();
                let right = (0..=lim).take_while(|&i| col_level(width - 1 - i) < c.edge_below).count();
                c.left = if left <= lim { left } else { 0 };
                c.right = if right <= lim { right } else { 0 };
            }
        }
        if opts.white {
            // Paper white per channel: the median of bright, near-neutral pixels inside the bands.
            let floor = paper.saturating_sub((6.0 * p_sigma).max(12.0) as u8);
            let mut hist = vec![[0u32; 256]; channels];
            let (mut n, mut seen) = (0u32, 0u32);
            let (ys, xs) = (c.top.max(rows / 16)..rows, c.left.max(x0 / 2)..width - c.right.max(x0 / 2));
            for y in ys.clone().step_by(stride(ys.len())) {
                for x in xs.clone().step_by(stride(xs.len())) {
                    let p = px(y, x);
                    seen += 1;
                    let (lo, hi) = (p.iter().min().copied().unwrap_or(0), p.iter().max().copied().unwrap_or(0));
                    if luma(p) >= floor && hi - lo <= MAX_CHROMA {
                        n += 1;
                        for (h, &v) in hist.iter_mut().zip(p) {
                            h[v as usize] += 1;
                        }
                    }
                }
            }
            // Paper must be a fair part of what was measured.
            if n * 20 >= seen {
                let mut white = Vec::new();
                for (i, h) in hist.iter().enumerate() {
                    let m = hist_median(h).unwrap_or(255);
                    white.push(m);
                    // A little under the median, so the paper's own grain becomes white too.
                    let target = (f32::from(m) - 2.0 * hist_sigma(h, m)).clamp(255.0 / MAX_GAIN, 255.0);
                    for (v, out) in c.lut[i].iter_mut().enumerate() {
                        *out = ((v as f32) * 255.0 / target).round().min(255.0) as u8;
                    }
                }
                c.white = Some(white);
            }
        }
        c
    }

    /// Bottom: trailing rows of `data` (the last lines of the page) whose median is dark.
    fn measure_bottom(&mut self, data: &[u8], width: usize, channels: usize, max_band: usize) {
        let line = width * channels;
        if self.edge_below == 0 || line == 0 || width < 32 {
            return;
        }
        let rows = data.len() / line;
        let (x0, x1) = (width / 8, width - width / 8);
        let dark = |y: usize| {
            let mut h = [0u32; 256];
            for x in (x0..x1).step_by(stride(x1 - x0)) {
                h[luma(&data[y * line + x * channels..y * line + (x + 1) * channels]) as usize] += 1;
            }
            hist_percentile(&h, BAND_COVER).unwrap_or(255) < self.edge_below
        };
        let n = (0..rows.min(max_band + 1)).take_while(|&i| dark(rows - 1 - i)).count();
        self.bottom = if n == 0 || n > max_band { 0 } else { n + Self::margin(max_band) };
        if self.bottom > 0 {
            let (below, m) = (self.edge_below, Self::margin(max_band));
            self.bottom_runs = (0..width)
                .map(|x| Self::run_of(below, n, m, |i| luma(&data[(rows - 1 - i) * line + x * channels..(rows - 1 - i) * line + (x + 1) * channels])))
                .collect();
        }
    }

    /// Cleans one line (absolute index `y` of `height`) in place.
    fn apply(&self, line: &mut [u8], y: usize, height: usize, channels: usize) {
        let width = line.len() / channels;
        // Top and bottom: per column, only the dark run joined to the edge.
        let runs = if y < self.top {
            Some((&self.top_runs, y))
        } else if y + self.bottom >= height {
            Some((&self.bottom_runs, height - 1 - y))
        } else {
            None
        };
        if let Some((runs, d)) = runs {
            for (px, &r) in line.chunks_exact_mut(channels).zip(runs) {
                if d < r as usize {
                    px.fill(255);
                }
            }
        }
        if self.white.is_some() {
            for px in line.chunks_exact_mut(channels) {
                for (v, lut) in px.iter_mut().zip(&self.lut) {
                    *v = lut[*v as usize];
                }
            }
        }
        // Left and right: on this line, the dark run joined to the edge (and its shadow).
        let (below, m) = (self.edge_below, self.margin);
        let at = |line: &[u8], x: usize| luma(&line[x * channels..(x + 1) * channels]);
        if self.left > 0 {
            let r = Self::run_of(below, self.left - m, m, |i| at(line, i)) as usize;
            line[..r.min(width) * channels].fill(255);
        }
        if self.right > 0 {
            let r = Self::run_of(below, self.right - m, m, |i| at(line, width - 1 - i)) as usize;
            line[(width - r.min(width)) * channels..].fill(255);
        }
    }
}

impl Cleaner {
    /// A page of `width` × `height` pixels of `channels` bytes, at `resolution` dpi.
    pub fn new(width: u32, height: u32, channels: u8, resolution: u32, opts: Cleanup) -> Self {
        let res = resolution.max(1) as usize;
        let max_band = ((MAX_BAND_MM / 25.4) * res as f32).round() as usize;
        Self {
            width: width as usize,
            height: height as usize,
            channels: channels as usize,
            opts,
            hold: res.min(height as usize),
            lag: max_band + 1,
            max_band,
            held: Vec::new(),
            next_out: 0,
            calib: None,
        }
    }

    fn line(&self) -> usize {
        self.width * self.channels
    }

    /// What was measured, once the first inch has been seen.
    pub fn calibration(&self) -> Option<&Calibration> {
        self.calib.as_ref()
    }

    /// Takes whole lines; hands cleaned lines to `out` as soon as they can go.
    pub fn push(&mut self, data: &[u8], out: &mut dyn FnMut(&[u8])) {
        if !self.opts.any() {
            out(data);
            return;
        }
        self.held.extend_from_slice(data);
        let line = self.line();
        if line == 0 {
            return;
        }
        let held = self.held.len() / line;
        if self.calib.is_none() {
            if held < self.hold {
                return;
            }
            self.calib = Some(Calibration::measure(&self.held, self.width, self.channels, self.opts, self.max_band));
        }
        if held > self.lag {
            self.emit(held - self.lag, out);
        }
    }

    /// The page is complete: the rest goes out.
    pub fn finish(&mut self, out: &mut dyn FnMut(&[u8])) {
        if !self.opts.any() {
            return;
        }
        if self.calib.is_none() {
            self.calib = Some(Calibration::measure(&self.held, self.width, self.channels, self.opts, self.max_band));
        }
        if self.opts.edges {
            let (w, c, m) = (self.width, self.channels, self.max_band);
            if let Some(cal) = self.calib.as_mut() {
                cal.measure_bottom(&self.held, w, c, m);
                // The band counts from the page's end; the held lines are its last ones.
                let end = self.next_out + self.held.len() / (w * c).max(1);
                if end < self.height {
                    cal.bottom = 0;
                }
            }
        }
        let held = self.held.len() / self.line().max(1);
        self.emit(held, out);
    }

    fn emit(&mut self, lines: usize, out: &mut dyn FnMut(&[u8])) {
        let line = self.line();
        let cal = self.calib.as_ref().expect("measured");
        let mut chunk: Vec<u8> = self.held.drain(..lines * line).collect();
        for (i, l) in chunk.chunks_exact_mut(line).enumerate() {
            cal.apply(l, self.next_out + i, self.height, self.channels);
        }
        self.next_out += lines;
        if !chunk.is_empty() {
            out(&chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 300 dpi page like a cheap flatbed's: tinted paper, a dark band at the top, a shadow on the
    /// left, a bottom band, and some "text".
    fn page(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let mut px = [249u8, 252, 248];
                if y < 15 || y >= h - 10 {
                    px = [45, 46, 46];
                } else if x < 12 {
                    px = [190 + (x as u8) * 4; 3];
                } else if (y / 20) % 3 == 0 && (100..w - 100).contains(&x) && (x / 7) % 2 == 0 {
                    px = [30, 30, 30];
                }
                v.extend_from_slice(&px);
            }
        }
        v
    }

    fn run(data: &[u8], w: usize, h: usize, opts: Cleanup, step: usize) -> (Vec<u8>, Calibration) {
        let mut c = Cleaner::new(w as u32, h as u32, 3, 300, opts);
        let mut out = Vec::new();
        for chunk in data.chunks(w * 3 * step) {
            c.push(chunk, &mut |b| out.extend_from_slice(b));
        }
        c.finish(&mut |b| out.extend_from_slice(b));
        (out, c.calibration().cloned().unwrap_or_else(|| Calibration::identity(3)))
    }

    #[test]
    fn tint_and_edges_go_white_and_text_stays() {
        let (w, h) = (600, 900);
        let src = page(w, h);
        for step in [1, 7, 1000] {
            let (out, cal) = run(&src, w, h, Cleanup::DOCUMENT, step);
            assert_eq!(out.len(), src.len(), "step {step}");
            assert_eq!(cal.white.as_deref(), Some(&[249, 252, 248][..]));
            assert_eq!((cal.top, cal.bottom), (15 + 6, 10 + 6));
            assert!((16..=19).contains(&cal.left) && cal.right == 0, "left {}", cal.left);
            let at = |x: usize, y: usize| &out[(y * w + x) * 3..(y * w + x) * 3 + 3];
            assert_eq!(at(300, 5), [255, 255, 255], "top band");
            assert_eq!(at(300, h - 3), [255, 255, 255], "bottom band");
            assert_eq!(at(3, 400), [255, 255, 255], "left shadow");
            assert_eq!(at(300, 30), [255, 255, 255], "paper");
            assert_eq!(at(100, 40 * 3), at(100, 120));
            let text = at(100, 125);
            assert!(text.iter().all(|&v| v <= 35), "text stays dark: {text:?}");
        }
    }

    #[test]
    fn off_is_a_pass_through_and_a_photo_is_left_alone() {
        let (w, h) = (200, 400);
        let src = page(w, h);
        assert_eq!(run(&src, w, h, Cleanup::OFF, 3).0, src);
        let photo: Vec<u8> = (0..w * h).flat_map(|i| [(i % 97) as u8, 80, (i % 151) as u8]).collect();
        let (out, cal) = run(&photo, w, h, Cleanup::DOCUMENT, 5);
        assert_eq!((out, cal.white, cal.top, cal.left), (photo, None, 0, 0));
    }

    #[test]
    fn a_short_page_still_comes_out_whole() {
        let (w, h) = (300, 40);
        let src = page(w, h);
        let (out, _) = run(&src, w, h, Cleanup::DOCUMENT, 4);
        assert_eq!(out.len(), src.len());
    }

    #[test]
    fn a_dark_block_touching_an_edge_stays() {
        // Plain paper, with a black heading touching the top edge over half the width and a
        // black mark touching the left edge in a short stretch: neither is the glass frame.
        let (w, h) = (600, 600);
        let mut src = vec![236u8; w * h * 3];
        let mut ink = |x0: usize, x1: usize, y0: usize, y1: usize| {
            for y in y0..y1 {
                for x in x0..x1 {
                    src[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[15, 15, 15]);
                }
            }
        };
        ink(150, 450, 0, 30);
        ink(0, 30, 200, 260);
        let (out, cal) = run(&src, w, h, Cleanup::DOCUMENT, 50);
        assert_eq!((cal.top, cal.left), (0, 0));
        let at = |x: usize, y: usize| out[(y * w + x) * 3];
        assert!(at(300, 10) < 40 && at(10, 230) < 40, "the heading and the mark stay");
    }

    #[test]
    fn inside_a_band_only_the_frame_goes() {
        // A frame along the whole top edge, 8 rows, and under it, still inside the 4 mm a band
        // may take, a word that does not touch the frame.
        let (w, h) = (600, 600);
        let mut src = vec![236u8; w * h * 3];
        for y in 0..8 {
            for x in 0..w {
                src[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[10, 10, 10]);
            }
        }
        // A frame edge that is not straight: 4 more rows on the left half.
        for y in 8..12 {
            for x in 0..w / 2 {
                src[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[10, 10, 10]);
            }
        }
        for y in 30..34 {
            for x in 400..420 {
                src[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[15, 15, 15]);
            }
        }
        let (out, cal) = run(&src, w, h, Cleanup::DOCUMENT, 50);
        assert!(cal.top > 0, "the frame is found");
        let at = |x: usize, y: usize| out[(y * w + x) * 3];
        assert_eq!((at(100, 3), at(100, 10), at(500, 3)), (255, 255, 255), "the frame goes");
        assert!(at(410, 31) < 40, "the word stays");
    }

    #[test]
    fn content_wider_than_a_band_is_not_an_edge() {
        // A dark block 10 mm wide at the left edge, the full height: a picture, not the glass.
        let (w, h) = (600, 600);
        let mut src = page(w, h);
        for y in 0..h {
            for x in 0..118 {
                src[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
        let (_, cal) = run(&src, w, h, Cleanup::DOCUMENT, 50);
        assert_eq!(cal.left, 0);
    }
}
