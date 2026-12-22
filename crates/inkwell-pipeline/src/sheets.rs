//! Sheets for a printer that prints one side: the pages of a two-sided job split into two
//! passes (fronts, then backs after the person turns the stack over), each a raster of its own.
//!
//! How the stack goes back in is the printer's ([`ManualDuplex`]): whether the backs come in
//! page order or reversed, and whether a back is turned 180° for each binding edge. A sheet
//! with no back page gets a blank one, so it leaves the printer with the others.

use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use inkwell_raster::{Page, Reader, Writer};
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum SheetsError {
    #[error("raster: {0}")]
    Raster(#[from] inkwell_raster::Error),
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("cannot turn a page of {0} bits per pixel")]
    Depth(u32),
}

/// IPP `sides`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sides {
    One,
    LongEdge,
    ShortEdge,
}

impl Sides {
    pub fn from_ipp(s: &str) -> Option<Self> {
        Some(match s {
            "one-sided" => Self::One,
            "two-sided-long-edge" => Self::LongEdge,
            "two-sided-short-edge" => Self::ShortEdge,
            _ => return None,
        })
    }
}

/// How this printer takes a stack back for its second side (a printer profile setting).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ManualDuplex {
    /// The backs are fed last sheet first.
    pub reverse_backs: bool,
    /// Turn the backs 180° for long-edge (book) binding.
    pub turn_long_edge: bool,
    /// Turn the backs 180° for short-edge (calendar) binding.
    pub turn_short_edge: bool,
    /// What the person does between the passes, as told to them.
    pub instructions: String,
    /// The same instructions in other languages, by language code (`es`); the web app picks one.
    pub translations: std::collections::BTreeMap<String, String>,
}

impl Default for ManualDuplex {
    /// A straight paper path, printed side up in the output and print side facing out in the
    /// input tray, top edge fed first: the stack goes back printed side away, page 1 in front.
    fn default() -> Self {
        Self {
            reverse_backs: false,
            turn_long_edge: false,
            turn_short_edge: true,
            instructions: "Side one is printed. Take the printed sheets, turn the stack over and put it back in the input tray: \
                           printed side facing the back of the printer, top of the text down, page 1 in front. Then press Resume."
                .into(),
            translations: [(
                "es".to_string(),
                "La cara uno está impresa. Coge las hojas impresas, da la vuelta al montón y vuelve a ponerlo en la bandeja de \
                 entrada: la cara impresa mirando hacia la parte de atrás de la impresora, el texto boca abajo, la página 1 delante. \
                 Después pulsa Continuar."
                    .to_string(),
            )]
            .into(),
        }
    }
}

/// One side of one sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Page index (0-based); turned 180° when true.
    Page(usize, bool),
    Blank,
}

/// The two passes for `pages` pages, `copies` collated copies.
pub fn plan(pages: usize, copies: usize, sides: Sides, how: &ManualDuplex) -> (Vec<Side>, Vec<Side>) {
    let turn = match sides {
        Sides::One => false,
        Sides::LongEdge => how.turn_long_edge,
        Sides::ShortEdge => how.turn_short_edge,
    };
    let sheets = pages.div_ceil(2);
    let mut fronts = Vec::new();
    let mut backs = Vec::new();
    for _ in 0..copies {
        for s in 0..sheets {
            fronts.push(Side::Page(2 * s, false));
            backs.push(if 2 * s + 1 < pages { Side::Page(2 * s + 1, turn) } else { Side::Blank });
        }
    }
    if how.reverse_backs {
        backs.reverse();
    }
    (fronts, backs)
}

/// Splits a raster into one file per page in `dir` (`page-N.ras`, from 0); returns their paths.
pub fn split(input: &Path, dir: &Path) -> Result<Vec<PathBuf>, SheetsError> {
    let f = std::fs::File::open(input).map_err(|e| SheetsError::Io(input.into(), e))?;
    let mut r = Reader::new(BufReader::new(f))?;
    let sync = out_sync(r.sync());
    let mut out = Vec::new();
    while let Some(page) = r.next_page()? {
        let p = dir.join(format!("page-{}.ras", out.len()));
        write(&p, sync, std::iter::once(Ok(page)))?;
        out.push(p);
    }
    Ok(out)
}

/// Writes one pass from the split pages. Returns the number of sides written.
pub fn assemble(pages: &[PathBuf], sides: &[Side], output: &Path) -> Result<usize, SheetsError> {
    let Some(first) = pages.first() else { return Ok(0) };
    let (sync, model) = {
        let f = std::fs::File::open(first).map_err(|e| SheetsError::Io(first.clone(), e))?;
        let mut r = Reader::new(BufReader::new(f))?;
        (r.sync(), r.next_page()?)
    };
    let model = model.ok_or_else(|| SheetsError::Io(first.clone(), std::io::Error::other("no page")))?;
    let iter = sides.iter().map(|s| -> Result<Page, SheetsError> {
        match *s {
            Side::Blank => {
                let white = if model.header.clears_to_white() { 0xFF } else { 0 };
                Ok(Page { header: model.header.clone(), data: vec![white; model.data.len()] })
            }
            Side::Page(i, turn) => {
                let p = &pages[i];
                let f = std::fs::File::open(p).map_err(|e| SheetsError::Io(p.clone(), e))?;
                let mut page = Reader::new(BufReader::new(f))?.next_page()?.ok_or_else(|| SheetsError::Io(p.clone(), std::io::Error::other("no page")))?;
                if turn {
                    turn_page(&mut page)?;
                }
                Ok(page)
            }
        }
    });
    write(output, sync, iter)?;
    Ok(sides.len())
}

fn write(path: &Path, sync: [u8; 4], pages: impl Iterator<Item = Result<Page, SheetsError>>) -> Result<(), SheetsError> {
    let f = std::fs::File::create(path).map_err(|e| SheetsError::Io(path.into(), e))?;
    let mut w = Writer::new(BufWriter::new(f), sync)?;
    for p in pages {
        w.write_page(&p?)?;
    }
    use std::io::Write;
    w.into_inner().flush().map_err(|e| SheetsError::Io(path.into(), e))
}

/// The written stream is uncompressed: a v2 input becomes v3 of the same byte order.
fn out_sync(sync: [u8; 4]) -> [u8; 4] {
    match &sync {
        b"RaS2" => *b"RaS3",
        b"2SaR" => *b"3SaR",
        _ => sync,
    }
}

/// Turns a chunky page 180°: rows in reverse order, pixels in each row reversed.
pub fn turn_page(page: &mut Page) -> Result<(), SheetsError> {
    let bpp = page.header.bits_per_pixel();
    let bpl = page.header.bytes_per_line() as usize;
    let width = page.header.width() as usize;
    page.data.reverse(); // rows reversed, and each row's bytes reversed
    match bpp {
        8 | 16 | 24 | 32 | 48 | 64 => {
            // Bytes within a pixel came out reversed: put them back.
            let n = bpp as usize / 8;
            if n > 1 {
                for px in page.data.chunks_exact_mut(n) {
                    px.reverse();
                }
            }
            // A row padded past width*n would now start with the padding: move it back.
            let used = width * n;
            if used < bpl {
                for row in page.data.chunks_exact_mut(bpl) {
                    row.rotate_left(bpl - used);
                }
            }
        }
        1 | 2 | 4 => {
            // Bits within a byte came out in reverse byte order only: reverse the pixels in each byte,
            // then shift the row so its padding bits (now in front) go back to the end.
            let per = 8 / bpp as usize;
            for b in page.data.iter_mut() {
                *b = reverse_pixels(*b, bpp);
            }
            let pad = bpl * per - width;
            if pad > 0 {
                for row in page.data.chunks_exact_mut(bpl) {
                    shift_left_bits(row, pad * bpp as usize);
                }
            }
        }
        b => return Err(SheetsError::Depth(b)),
    }
    Ok(())
}

fn reverse_pixels(b: u8, bpp: u32) -> u8 {
    match bpp {
        1 => b.reverse_bits(),
        2 => (b >> 6) | ((b >> 2) & 0x0C) | ((b << 2) & 0x30) | (b << 6),
        _ => b.rotate_left(4),
    }
}

/// Shifts a row left by `bits` (< 8 * len), filling with zeros.
fn shift_left_bits(row: &mut [u8], bits: usize) {
    let (bytes, rem) = (bits / 8, bits % 8);
    let n = row.len();
    for i in 0..n {
        let a = row.get(i + bytes).copied().unwrap_or(0);
        let b = row.get(i + bytes + 1).copied().unwrap_or(0);
        row[i] = if rem == 0 { a } else { (a << rem) | (b >> (8 - rem)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkwell_raster::{Endian, HEADER_SIZE, Header};

    fn header(w: u32, h: u32, bpp: u32, bpl: u32, space: u32) -> Header {
        let mut raw = [0u8; HEADER_SIZE];
        let put = |raw: &mut [u8; HEADER_SIZE], off: usize, v: u32| raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut raw, 276, 10);
        put(&mut raw, 280, 10);
        put(&mut raw, 372, w);
        put(&mut raw, 376, h);
        put(&mut raw, 384, if bpp >= 8 { 8 } else { bpp });
        put(&mut raw, 388, bpp);
        put(&mut raw, 392, bpl);
        put(&mut raw, 400, space);
        put(&mut raw, 420, if bpp == 24 { 3 } else { 1 });
        Header::from_bytes(raw, Endian::Little).unwrap()
    }

    #[test]
    fn plan_long_edge_odd_pages() {
        let how = ManualDuplex::default();
        let (f, b) = plan(3, 1, Sides::LongEdge, &how);
        assert_eq!(f, [Side::Page(0, false), Side::Page(2, false)]);
        assert_eq!(b, [Side::Page(1, false), Side::Blank]);
        let (_, b) = plan(3, 2, Sides::ShortEdge, &ManualDuplex { reverse_backs: true, ..how });
        assert_eq!(b, [Side::Blank, Side::Page(1, true), Side::Blank, Side::Page(1, true)]);
    }

    #[test]
    fn turn_rgb_and_grey() {
        // 2x2 RGB, pixels a b / c d → d c / b a.
        let mut p = Page { header: header(2, 2, 24, 6, 1), data: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] };
        turn_page(&mut p).unwrap();
        assert_eq!(p.data, [10, 11, 12, 7, 8, 9, 4, 5, 6, 1, 2, 3]);
        // 3 wide grey with one padding byte per row.
        let mut p = Page { header: header(3, 1, 8, 4, 18), data: vec![1, 2, 3, 0] };
        turn_page(&mut p).unwrap();
        assert_eq!(p.data, [3, 2, 1, 0]);
    }

    #[test]
    fn turn_bilevel_with_padding() {
        // 10 px wide, 1 bit: pixels 0 and 8 set, 2 bytes, 6 padding bits.
        let mut p = Page { header: header(10, 1, 1, 2, 3), data: vec![0b1000_0000, 0b1000_0000] };
        turn_page(&mut p).unwrap();
        // Turned: pixel 9 and pixel 1 set.
        assert_eq!(p.data, [0b0100_0000, 0b0100_0000]);
        let mut q = p.clone();
        turn_page(&mut q).unwrap();
        assert_eq!(q.data, [0b1000_0000, 0b1000_0000]);
    }

    #[test]
    fn split_and_assemble() {
        let d = crate::tests_tmp();
        let input = d.path().join("in.ras");
        let h = header(2, 1, 8, 2, 18);
        write(&input, *b"3SaR", (1..=3u8).map(|i| Ok(Page { header: h.clone(), data: vec![i, 0] }))).unwrap();
        let pages = split(&input, d.path()).unwrap();
        assert_eq!(pages.len(), 3);
        let (_, backs) = plan(3, 1, Sides::ShortEdge, &ManualDuplex::default());
        let out = d.path().join("backs.ras");
        assert_eq!(assemble(&pages, &backs, &out).unwrap(), 2);
        let mut r = Reader::new(std::fs::File::open(&out).unwrap()).unwrap();
        assert_eq!(r.next_page().unwrap().unwrap().data, [0, 2]); // page 2 turned
        assert_eq!(r.next_page().unwrap().unwrap().data, [0xFF, 0xFF]); // blank, white for sGray
        assert!(r.next_page().unwrap().is_none());
    }
}
