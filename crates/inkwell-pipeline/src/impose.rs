//! Several pages on one sheet (N-up) and booklets, on the rendered raster: each page is shrunk
//! into its cell by area averaging (so small text stays clean) and turned a quarter when the
//! cells lie the other way, then the sheets go on through the filters and the driver like any
//! page. Runs before the filters, so they see the sheets as they will print.
//!
//! Prior art: cups-filters' `pdftopdf` (number-up, number-up-layout, booklet) imposes at the PDF
//! level; here the render is already raster, and a box filter from 600 dpi gives the same text a
//! 2-up PDF render would (the cell is ~0.7 of the page, the equivalent of ~420 dpi).
//!
//! Layout, as CUPS does it: cells in rows, left to right, top to bottom, in the reading view.
//! When pages are turned (2-up and 6-up on a portrait sheet), the reading view is the sheet
//! turned a quarter anticlockwise: its top edge on the left, so the first page is in the top half.
//!
//! A booklet is 2-up, two-sided on the short edge, with the pages in folding order: sheet `s`
//! carries `N-1-2s | 2s` on the front and `2s+1 | N-2-2s` on the back (N padded to a multiple of
//! four with blanks); fold the printed stack in half and it reads in order.

use std::io::{BufReader, BufWriter};
use std::path::Path;

use inkwell_raster::{Page, Reader, Writer};

#[derive(Debug, thiserror::Error)]
pub enum ImposeError {
    #[error("{0}: {1}")]
    Io(std::path::PathBuf, std::io::Error),
    #[error("raster: {0}")]
    Raster(#[from] inkwell_raster::Error),
    #[error("several pages per sheet need 8-bit pages (this job has {0} bits per colour)")]
    Depth(u32),
    #[error("{0} pages per sheet is not offered (1, 2, 4, 6, 9 or 16)")]
    Count(u32),
}

/// What goes on each sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Imposition {
    /// This many pages per side: 2, 4, 6, 9 or 16.
    NUp(u32),
    /// Folding order, 2-up; print it two-sided on the short edge.
    Booklet,
}

pub const NUMBER_UP: [u32; 6] = [1, 2, 4, 6, 9, 16];

/// The grid for `n` pages of `page` size on a `sheet`: (columns, rows, turned) in the sheet's
/// own coordinates, chosen for the largest pages.
pub fn grid(n: u32, page: (f64, f64), sheet: (f64, f64)) -> (u32, u32, bool) {
    let mut best = (1, 1, false, 0.0);
    for c in 1..=n {
        if !n.is_multiple_of(c) {
            continue;
        }
        let r = n / c;
        for turned in [false, true] {
            let (pw, ph) = if turned { (page.1, page.0) } else { page };
            let scale = (sheet.0 / c as f64 / pw).min(sheet.1 / r as f64 / ph);
            // Prefer unturned when equal (4-up, 9-up, 16-up on a portrait sheet).
            if scale > best.3 * 1.0001 {
                best = (c, r, turned, scale);
            }
        }
    }
    (best.0, best.1, best.2)
}

/// Pages per side in the order they go on the sheets; None is a blank cell.
pub fn order(pages: usize, how: Imposition) -> Vec<Vec<Option<usize>>> {
    match how {
        Imposition::NUp(n) => {
            let n = n.max(1) as usize;
            (0..pages.div_ceil(n)).map(|s| (0..n).map(|k| Some(s * n + k).filter(|&p| p < pages)).collect()).collect()
        }
        Imposition::Booklet => {
            let total = pages.div_ceil(4).max(1) * 4;
            let at = |i: usize| (i < pages).then_some(i);
            let mut sides = Vec::new();
            for s in 0..total / 4 {
                sides.push(vec![at(total - 1 - 2 * s), at(2 * s)]);
                sides.push(vec![at(2 * s + 1), at(total - 2 - 2 * s)]);
            }
            sides
        }
    }
}

/// Writes the imposed sheets of `input` to `output`; returns the sheet count. Pages are kept
/// deflated in memory as they are read (mostly white, they shrink ~100×) and inflated one at a
/// time when placed: memory holds one sheet and one page whatever the document's length, and
/// nothing extra goes to disk.
pub fn impose(input: &Path, output: &Path, how: Imposition) -> Result<usize, ImposeError> {
    let n = match how {
        Imposition::NUp(n) if NUMBER_UP.contains(&n) => n,
        Imposition::NUp(n) => return Err(ImposeError::Count(n)),
        Imposition::Booklet => 2,
    };
    let t0 = std::time::Instant::now();
    let f = std::fs::File::open(input).map_err(|e| ImposeError::Io(input.into(), e))?;
    let mut r = Reader::new(BufReader::with_capacity(1 << 20, f))?;
    let sync = match &r.sync() {
        b"RaS2" => *b"RaS3",
        b"2SaR" => *b"3SaR",
        s => *s,
    };
    let mut packed: Vec<Vec<u8>> = Vec::new();
    let mut first: Option<inkwell_raster::Header> = None;
    while let Some(p) = r.next_page()? {
        if p.header.chunky_bytes_per_pixel().is_none() {
            return Err(ImposeError::Depth(p.header.bits_per_color()));
        }
        if first.as_ref().is_some_and(|h| h.width() != p.header.width() || h.height() != p.header.height() || h.bytes_per_line() != p.header.bytes_per_line()) {
            return Err(ImposeError::Io(input.into(), std::io::Error::other("pages of different sizes cannot share a sheet")));
        }
        first.get_or_insert_with(|| p.header.clone());
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, &p.data).map_err(|e| ImposeError::Io(input.into(), e))?;
        packed.push(z.finish().map_err(|e| ImposeError::Io(input.into(), e))?);
    }
    tracing::debug!(pages = packed.len(), kib = packed.iter().map(Vec::len).sum::<usize>() / 1024, secs = t0.elapsed().as_secs_f32(), "impose: pages read");
    let Some(sheet_hdr) = first else {
        std::fs::copy(input, output).map_err(|e| ImposeError::Io(output.into(), e))?;
        return Ok(0);
    };
    let (sw, sh) = (sheet_hdr.width() as usize, sheet_hdr.height() as usize);
    let (cols, rows, turned) = grid(n, (sw as f64, sh as f64), (sw as f64, sh as f64));
    let white = if sheet_hdr.clears_to_white() { 0xFF } else { 0 };
    let bpl = sheet_hdr.bytes_per_line() as usize;
    let bpp = sheet_hdr.chunky_bytes_per_pixel().unwrap();
    let unpack = |i: usize| -> Result<Page, ImposeError> {
        let mut data = Vec::with_capacity(sheet_hdr.data_len());
        std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(&packed[i][..]), &mut data).map_err(|e| ImposeError::Io(input.into(), e))?;
        Ok(Page { header: sheet_hdr.clone(), data })
    };

    let out = std::fs::File::create(output).map_err(|e| ImposeError::Io(output.into(), e))?;
    let mut w = Writer::new(BufWriter::with_capacity(1 << 20, out), sync)?;
    let sides = order(packed.len(), how);
    let mut data = vec![white; bpl * sh];
    for side in &sides {
        data.fill(white);
        for (k, p) in side.iter().enumerate() {
            let Some(p) = p else { continue };
            let page = unpack(*p)?;
            // The cell in the reading view (k row-major), then in sheet pixels.
            let vc = if turned { rows } else { cols };
            let (cx, cy) = (k as u32 % vc, k as u32 / vc);
            let (cw, ch) = (sw / cols as usize, sh / rows as usize);
            let cell = if turned {
                // Reading view = sheet turned a quarter anticlockwise: view column → sheet row
                // (top to bottom), view row → sheet column (right to left).
                ((cols - 1 - cy) as usize * cw, cx as usize * ch, cw, ch)
            } else {
                (cx as usize * cw, cy as usize * ch, cw, ch)
            };
            place(&page, turned, cell, &mut data, bpl, bpp);
        }
        let page = Page { header: sheet_hdr.clone(), data };
        w.write_page(&page)?;
        data = page.data;
    }
    use std::io::Write;
    w.into_inner().flush().map_err(|e| ImposeError::Io(output.into(), e))?;
    tracing::debug!(sides = sides.len(), secs = t0.elapsed().as_secs_f32(), "impose: done");
    Ok(sides.len())
}

/// Source spans: destination index `d` averages source indices `spans[d].0 .. spans[d].1`.
fn spans(dest: usize, src: usize, inv: f64) -> Vec<(usize, usize)> {
    (0..dest)
        .map(|d| {
            let a = ((d as f64 * inv) as usize).min(src - 1);
            (a, (((d + 1) as f64 * inv) as usize).clamp(a + 1, src))
        })
        .collect()
}

/// Shrinks `page` into the cell (x, y, w, h) of the sheet, centred, by area averaging; turned
/// a quarter clockwise first when `turned` (so it reads upright in the reading view). Rows of
/// the cell are shared out among the CPUs.
fn place(page: &Page, turned: bool, (x0, y0, cw, ch): (usize, usize, usize, usize), sheet: &mut [u8], sheet_bpl: usize, bpp: usize) {
    let (pw, ph) = (page.header.width() as usize, page.header.height() as usize);
    let pbpl = page.header.bytes_per_line() as usize;
    // The page's size as it lies on the sheet.
    let (lw, lh) = if turned { (ph, pw) } else { (pw, ph) };
    let scale = (cw as f64 / lw as f64).min(ch as f64 / lh as f64).min(1.0);
    let (dw, dh) = (((lw as f64 * scale).floor() as usize).clamp(1, cw), ((lh as f64 * scale).floor() as usize).clamp(1, ch));
    let (ox, oy) = (x0 + (cw - dw) / 2, y0 + (ch - dh) / 2);
    let inv = 1.0 / scale;
    let xs = spans(dw, lw, inv);
    let ys = spans(dh, lh, inv);
    let data = &page.data;
    // One destination row: laid (lx, ly) is page (lx, ly), or, turned a quarter clockwise,
    // page (ly, ph-1-lx); either way the inner sum runs along one page row.
    let do_row = |dy: usize, row: &mut [u8]| {
        let (ly0, ly1) = ys[dy];
        let mut acc = [0u32; 8];
        for (dx, &(lx0, lx1)) in xs.iter().enumerate() {
            acc[..bpp].iter_mut().for_each(|a| *a = 0);
            let (outer, inner) = if turned { ((lx0, lx1), (ly0, ly1)) } else { ((ly0, ly1), (lx0, lx1)) };
            for o in outer.0..outer.1 {
                let py = if turned { ph - 1 - o } else { o };
                let run = &data[py * pbpl + inner.0 * bpp..py * pbpl + inner.1 * bpp];
                for px in run.chunks_exact(bpp) {
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += *v as u32;
                    }
                }
            }
            let count = ((outer.1 - outer.0) * (inner.1 - inner.0)) as u32;
            let d = (ox + dx) * bpp;
            for (o, a) in row[d..d + bpp].iter_mut().zip(&acc) {
                *o = ((a + count / 2) / count) as u8;
            }
        }
    };
    let rows = &mut sheet[oy * sheet_bpl..(oy + dh) * sheet_bpl];
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8);
    let band = dh.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (b, chunk) in rows.chunks_mut(band * sheet_bpl).enumerate() {
            let do_row = &do_row;
            s.spawn(move || {
                for (i, row) in chunk.chunks_mut(sheet_bpl).enumerate() {
                    do_row(b * band + i, row);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grids_like_cups() {
        let a4 = (595.0, 842.0);
        assert_eq!(grid(2, a4, a4), (1, 2, true), "2-up: two turned pages, one above the other");
        assert_eq!(grid(4, a4, a4), (2, 2, false));
        assert_eq!(grid(6, a4, a4), (2, 3, true));
        assert_eq!(grid(9, a4, a4), (3, 3, false));
        assert_eq!(grid(16, a4, a4), (4, 4, false));
        assert_eq!(grid(1, a4, a4), (1, 1, false));
    }

    #[test]
    fn booklet_order_folds_into_reading_order() {
        // 5 pages → 8 with 3 blanks; sheet 0: [7|0] [1|6], sheet 1: [5|2] [3|4].
        let o = order(5, Imposition::Booklet);
        assert_eq!(o, vec![vec![None, Some(0)], vec![Some(1), None], vec![None, Some(2)], vec![Some(3), Some(4)]]);
        assert_eq!(order(3, Imposition::NUp(2)), vec![vec![Some(0), Some(1)], vec![Some(2), None]]);
    }

    /// A grey page `w`×`h`, white with a black square in its top left quarter.
    fn page(w: u32, h: u32) -> Page {
        let header = inkwell_raster::Header::srgb8(w, h, 72, (w, h), "Test").unwrap();
        let mut data = vec![0xFFu8; (w * h * 3) as usize];
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let i = ((y * w + x) * 3) as usize;
                data[i..i + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        Page { header, data }
    }

    fn write(path: &Path, pages: &[Page]) {
        let mut w = Writer::new(std::fs::File::create(path).unwrap(), *b"3SaR").unwrap();
        for p in pages {
            w.write_page(p).unwrap();
        }
    }

    fn read(path: &Path) -> Vec<Page> {
        let mut r = Reader::new(std::fs::File::open(path).unwrap()).unwrap();
        std::iter::from_fn(|| r.next_page().unwrap()).collect()
    }

    fn px(p: &Page, x: u32, y: u32) -> u8 {
        p.data[((y * p.header.width() + x) * 3) as usize]
    }

    #[test]
    fn two_up_turns_and_stacks() {
        let d = tempfile::tempdir().unwrap();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        write(&i, &[page(200, 280), page(200, 280), page(200, 280)]);
        assert_eq!(impose(&i, &o, Imposition::NUp(2)).unwrap(), 2);
        let s = read(&o);
        assert_eq!((s.len(), s[0].header.width(), s[0].header.height()), (2, 200, 280));
        // Cell = top half (200×140); the page laid sideways is 280×200 → scale 0.5 → 140×100,
        // centred at x 30..170, y 20..120. Its top-left quarter, turned a quarter clockwise,
        // lies in the laid page's top RIGHT quarter: x 100..170, y 20..70.
        assert_eq!(px(&s[0], 140, 40), 0, "the black corner, turned");
        assert_eq!(px(&s[0], 60, 40), 0xFF, "the other half of the turned page is white");
        assert_eq!(px(&s[0], 140, 100), 0xFF);
        assert_eq!(px(&s[0], 10, 10), 0xFF, "outside the page: white");
        // Second page in the bottom half, same place.
        assert_eq!(px(&s[0], 140, 180), 0);
        // Sheet 2 has one page; its bottom cell is blank.
        assert_eq!(px(&s[1], 140, 40), 0);
        assert_eq!(px(&s[1], 140, 180), 0xFF);
    }

    #[test]
    fn four_up_keeps_pages_upright() {
        let d = tempfile::tempdir().unwrap();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        write(&i, &vec![page(200, 280); 4]);
        assert_eq!(impose(&i, &o, Imposition::NUp(4)).unwrap(), 1);
        let s = &read(&o)[0];
        // Each cell 100×140, the page at half size; its black quarter is the cell's top left.
        for (cx, cy) in [(0, 0), (100, 0), (0, 140), (100, 140)] {
            assert_eq!(px(s, cx + 20, cy + 30), 0, "cell at {cx},{cy}");
            assert_eq!(px(s, cx + 75, cy + 30), 0xFF);
            assert_eq!(px(s, cx + 20, cy + 105), 0xFF);
        }
    }

    #[test]
    fn grey_text_is_averaged_not_dropped() {
        // A one-pixel line every other row shrinks to 50 % grey at half size, not black or white.
        let d = tempfile::tempdir().unwrap();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        let mut p = page(200, 280);
        for y in (0..280).step_by(2) {
            for x in 100..200 {
                let k = ((y * 200 + x) * 3) as usize;
                p.data[k..k + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        write(&i, &[p.clone(), p.clone(), p.clone(), p]);
        impose(&i, &o, Imposition::NUp(4)).unwrap();
        let v = px(&read(&o)[0], 75, 105);
        assert!((120..=135).contains(&v), "{v}");
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let d = tempfile::tempdir().unwrap();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        write(&i, &[page(20, 28)]);
        assert!(matches!(impose(&i, &o, Imposition::NUp(3)), Err(ImposeError::Count(3))));
    }
}
