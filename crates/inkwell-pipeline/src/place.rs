//! Puts already-rasterized pages (PWG raster from IPP clients, decoded images) onto the page raster
//! the driver expects, so they take the same road to the printer as rendered PDFs.
//!
//! The target is described by a *template* header: the one Ghostscript writes for a blank page
//! with the job's PPD choices ([`template`]), so its size, resolution, colour layout and the
//! imageable area (the PPD's `HWMargins`) are exactly what the PDF path produces. Each target
//! pixel is mapped back to the media and sampled from the source (nearest neighbour). A source
//! page of another size is scaled to fit the imageable area and centred in it; one of the same size (within 1 %) is
//! placed 1:1, so a client that rendered for our media gets its pixels where it put them.

use std::path::Path;

use inkwell_ppd::Ppd;
use inkwell_raster::{ColorOrder, ColorSpace, Header, Page};

use crate::render::{Ghostscript, RenderError, Scaling};

#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    #[error("source page: {0}")]
    Source(String),
    #[error("target raster: {0}")]
    Target(String),
    #[error(transparent)]
    Render(#[from] RenderError),
}

/// A source page in a form the sampler reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    /// 1 bit per pixel, 1 = black (PWG `black_1`).
    Black1,
    /// 8-bit grey, 255 = white (`sgray_8`, `W`).
    Gray8,
    /// 8-bit RGB (`srgb_8`, `adobe-rgb_8`, `RGB`).
    Rgb8,
    /// 16-bit RGB, big-endian (`srgb_16`): the high byte is used.
    Rgb16,
    /// 16-bit grey, big-endian.
    Gray16,
    /// 8-bit CMYK, 255 = full ink (`cmyk_8`): converted naively (no profile).
    Cmyk8,
}

impl Pixels {
    pub fn of(h: &Header) -> Result<Self, PlaceError> {
        if h.color_order() != ColorOrder::Chunky {
            return Err(PlaceError::Source("planar pages are not supported".into()));
        }
        let (cs, bpc, bpp) = (h.color_space(), h.bits_per_color(), h.bits_per_pixel());
        Ok(match (cs, bpc, bpp) {
            (ColorSpace::K, 1, 1) => Pixels::Black1,
            (ColorSpace::W | ColorSpace::Sw, 8, 8) => Pixels::Gray8,
            (ColorSpace::W | ColorSpace::Sw, 16, 16) => Pixels::Gray16,
            (ColorSpace::Rgb | ColorSpace::Srgb | ColorSpace::Other(20), 8, 24) => Pixels::Rgb8,
            (ColorSpace::Rgb | ColorSpace::Srgb | ColorSpace::Other(20), 16, 48) => Pixels::Rgb16,
            (ColorSpace::Cmyk, 8, 32) => Pixels::Cmyk8,
            _ => return Err(PlaceError::Source(format!("unsupported pixels: {cs:?}, {bpc} bits per colour, {bpp} per pixel"))),
        })
    }

    /// RGB of pixel `x` in a row.
    #[inline]
    fn rgb(self, row: &[u8], x: usize) -> [u8; 3] {
        match self {
            Pixels::Black1 => {
                if row[x / 8] & (0x80 >> (x % 8)) != 0 {
                    [0; 3]
                } else {
                    [255; 3]
                }
            }
            Pixels::Gray8 => [row[x]; 3],
            Pixels::Gray16 => [row[x * 2]; 3],
            Pixels::Rgb8 => [row[x * 3], row[x * 3 + 1], row[x * 3 + 2]],
            Pixels::Rgb16 => [row[x * 6], row[x * 6 + 2], row[x * 6 + 4]],
            Pixels::Cmyk8 => {
                let (c, m, y, k) = (row[x * 4] as u16, row[x * 4 + 1] as u16, row[x * 4 + 2] as u16, row[x * 4 + 3] as u16);
                [(255 - (c + k).min(255)) as u8, (255 - (m + k).min(255)) as u8, (255 - (y + k).min(255)) as u8]
            }
        }
    }
}

/// A source page: pixels plus where they sit on its media.
pub struct Source<'a> {
    pub pixels: Pixels,
    pub width: usize,
    pub height: usize,
    pub bytes_per_line: usize,
    /// Dots per inch, x and y.
    pub resolution: (f64, f64),
    pub data: &'a [u8],
}

impl<'a> Source<'a> {
    pub fn from_page(p: &'a Page) -> Result<Self, PlaceError> {
        let h = &p.header;
        let (rx, ry) = h.resolution();
        if rx == 0 || ry == 0 {
            return Err(PlaceError::Source("no resolution in the page header".into()));
        }
        Ok(Self {
            pixels: Pixels::of(h)?,
            width: h.width() as usize,
            height: h.height() as usize,
            bytes_per_line: h.bytes_per_line() as usize,
            resolution: (rx as f64, ry as f64),
            data: &p.data,
        })
    }
    /// Media size in points, from the pixel size (PWG pages cover the whole media).
    fn media_pt(&self) -> (f64, f64) {
        (self.width as f64 * 72.0 / self.resolution.0, self.height as f64 * 72.0 / self.resolution.1)
    }
}

/// The header Ghostscript writes for a blank page with these choices: the target of [`place`].
pub fn template(gs: &Ghostscript, ppd: &Ppd, choices: &[(&str, &str)], dir: &Path) -> Result<Header, PlaceError> {
    let ps = dir.join("blank.ps");
    let out = dir.join("blank.ras");
    std::fs::write(&ps, "%!PS\nshowpage\n").map_err(|e| PlaceError::Target(e.to_string()))?;
    gs.render(ppd, choices, Scaling::None, &ps, &out)?;
    let f = std::fs::File::open(&out).map_err(|e| PlaceError::Target(e.to_string()))?;
    let h = inkwell_raster::Reader::new(std::io::BufReader::new(f))
        .and_then(|mut r| r.skip_page())
        .map_err(|e| PlaceError::Target(e.to_string()))?
        .ok_or_else(|| PlaceError::Target("blank page rendered no page".into()))?;
    let _ = std::fs::remove_file(ps);
    let _ = std::fs::remove_file(out);
    Ok(h)
}

/// Draws `src` onto a new page with the template's header. `margins_pt` are the PPD's
/// `HWMargins` (left, bottom, right, top): the template's pixel (0, 0) is at (left, top) on the media.
pub fn place(src: &Source<'_>, template: &Header, margins_pt: [f64; 4]) -> Result<Page, PlaceError> {
    let (tw, th) = (template.width() as usize, template.height() as usize);
    let (trx, try_) = template.resolution();
    let bpp = template
        .chunky_bytes_per_pixel()
        .filter(|&b| b == 1 || b == 3 || (b == 4 && template.color_space() == ColorSpace::Rgbw))
        .ok_or_else(|| PlaceError::Target("only 8-bit grey/K, RGB or RGBW targets are supported".into()))?;
    let k_target = bpp == 1 && matches!(template.color_space(), ColorSpace::K);
    let (media_w, media_h) = template.page_size_pt();
    let (media_w, media_h) = (media_w as f64, media_h as f64);
    let (src_w, src_h) = src.media_pt();

    // 1:1 when the client rendered for this media (either orientation is not guessed: portrait).
    let same = (src_w / media_w - 1.0).abs() < 0.01 && (src_h / media_h - 1.0).abs() < 0.01;
    // Otherwise fitted into the imageable area, so nothing falls in the margins.
    let [ml, mb, mr, mt] = margins_pt;
    let (iw, ih) = (media_w - ml - mr, media_h - mt - mb);
    let (scale, off_x, off_y) = if same {
        (1.0, 0.0, 0.0)
    } else {
        let s = (iw / src_w).min(ih / src_h);
        (s, ml + (iw - src_w * s) / 2.0, mt + (ih - src_h * s) / 2.0)
    };

    let bpl = template.bytes_per_line() as usize;
    let mut data = vec![if k_target { 0 } else { 255 }; bpl * th]; // white (RGBW white is 255 ×4)
    // Source column for each target column, computed once.
    let cols: Vec<Option<usize>> = (0..tw)
        .map(|x| {
            let media_x = margins_pt[0] + (x as f64 + 0.5) * 72.0 / trx as f64; // points
            let sx = ((media_x - off_x) / scale) * src.resolution.0 / 72.0;
            (sx >= 0.0 && (sx as usize) < src.width).then_some(sx as usize)
        })
        .collect();
    for y in 0..th {
        let media_y = margins_pt[3] + (y as f64 + 0.5) * 72.0 / try_ as f64; // from the top
        let sy = ((media_y - off_y) / scale) * src.resolution.1 / 72.0;
        if sy < 0.0 || sy as usize >= src.height {
            continue;
        }
        let srow = &src.data[sy as usize * src.bytes_per_line..(sy as usize + 1) * src.bytes_per_line];
        let trow = &mut data[y * bpl..y * bpl + tw * bpp];
        for (x, sx) in cols.iter().enumerate() {
            let Some(sx) = *sx else { continue };
            let [r, g, b] = src.pixels.rgb(srow, sx);
            if bpp == 3 {
                trow[x * 3..x * 3 + 3].copy_from_slice(&[r, g, b]);
            } else if bpp == 4 {
                // RGBW as gs's cups device writes fills: W stays 255 (no separate black).
                trow[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, 255]);
            } else {
                let gray = ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114 + 500) / 1000) as u8;
                trow[x] = if k_target { 255 - gray } else { gray };
            }
        }
    }
    Ok(Page { header: template.clone(), data })
}

/// Whether 1-based page `n` is in a page list (`1-3,5`); no list = every page.
pub fn in_page_list(list: Option<&str>, n: usize) -> bool {
    let Some(list) = list else { return true };
    list.split(',').any(|r| match r.split_once('-') {
        Some((a, b)) => a.parse::<usize>().is_ok_and(|a| a <= n) && b.parse::<usize>().is_ok_and(|b| n <= b),
        None => r.parse::<usize>() == Ok(n),
    })
}

/// Converts the pages of a raster file (PWG or CUPS raster) in `pages` (all when None) onto the
/// template, writing a CUPS raster the driver reads. Returns the number of pages written.
pub fn raster_file(input: &Path, template: &Header, margins_pt: [f64; 4], output: &Path, pages: Option<&str>) -> Result<usize, PlaceError> {
    let f = std::fs::File::open(input).map_err(|e| PlaceError::Source(e.to_string()))?;
    let mut r = inkwell_raster::Reader::new(std::io::BufReader::new(f)).map_err(|e| PlaceError::Source(e.to_string()))?;
    let out = std::fs::File::create(output).map_err(|e| PlaceError::Target(e.to_string()))?;
    let sync = if template.endian() == inkwell_raster::Endian::Little { *b"3SaR" } else { *b"RaS3" };
    let mut w = inkwell_raster::Writer::new(std::io::BufWriter::new(out), sync).map_err(|e| PlaceError::Target(e.to_string()))?;
    let list = pages;
    let mut pages = 0;
    let mut n = 0;
    while let Some(page) = r.next_page().map_err(|e| PlaceError::Source(e.to_string()))? {
        n += 1;
        if !in_page_list(list, n) {
            continue;
        }
        let placed = place(&Source::from_page(&page)?, template, margins_pt)?;
        w.write_page(&placed).map_err(|e| PlaceError::Target(e.to_string()))?;
        pages += 1;
    }
    std::io::Write::flush(&mut w.into_inner()).map_err(|e| PlaceError::Target(e.to_string()))?;
    if pages == 0 {
        return Err(PlaceError::Source("no pages".into()));
    }
    Ok(pages)
}

/// RGB image turned a quarter clockwise: pixel (x, y) goes to (h-1-y, x); the result is h wide.
fn quarter_turn(rgb: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut turned = vec![0u8; rgb.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = (h - 1 - y, x);
            turned[(ny * h + nx) * 3..(ny * h + nx) * 3 + 3].copy_from_slice(&rgb[(y * w + x) * 3..(y * w + x) * 3 + 3]);
        }
    }
    turned
}

/// Decodes a JPEG and places it on one page: fitted to the imageable area and centred, turned a
/// quarter when its orientation differs from the paper's (IPP `print-scaling=auto` for images).
pub fn jpeg_file(input: &Path, template: &Header, margins_pt: [f64; 4], output: &Path) -> Result<usize, PlaceError> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace as ZColor;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let bytes = std::fs::read(input).map_err(|e| PlaceError::Source(e.to_string()))?;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ZColor::RGB);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&bytes), opts);
    let mut rgb = dec.decode().map_err(|e| PlaceError::Source(format!("JPEG: {e:?}")))?;
    let info = dec.info().ok_or_else(|| PlaceError::Source("JPEG: no header".into()))?;
    let (mut w, mut h) = (info.width as usize, info.height as usize);
    if rgb.len() != w * h * 3 {
        return Err(PlaceError::Source(format!("JPEG: {} bytes for {w}x{h} RGB", rgb.len())));
    }
    let (mw, mh) = template.page_size_pt();
    if (w > h) != (mw > mh) && w != h {
        rgb = quarter_turn(&rgb, w, h);
        std::mem::swap(&mut w, &mut h);
    }
    // Any resolution: a page-sized photo never matches the media within 1 %, so it is fitted.
    let src = Source { pixels: Pixels::Rgb8, width: w, height: h, bytes_per_line: w * 3, resolution: (72.0, 72.0), data: &rgb };
    let placed = place(&src, template, margins_pt)?;
    let out = std::fs::File::create(output).map_err(|e| PlaceError::Target(e.to_string()))?;
    let sync = if template.endian() == inkwell_raster::Endian::Little { *b"3SaR" } else { *b"RaS3" };
    let mut wr = inkwell_raster::Writer::new(std::io::BufWriter::new(out), sync).map_err(|e| PlaceError::Target(e.to_string()))?;
    wr.write_page(&placed).map_err(|e| PlaceError::Target(e.to_string()))?;
    std::io::Write::flush(&mut wr.into_inner()).map_err(|e| PlaceError::Target(e.to_string()))?;
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 inch media at 10 dpi, imageable area = whole page, RGB.
    fn tmpl(w: u32, h: u32, res: u32, page_pt: (u32, u32)) -> Header {
        let mut raw = [0u8; inkwell_raster::HEADER_SIZE];
        let put = |raw: &mut [u8; inkwell_raster::HEADER_SIZE], off: usize, v: u32| raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut raw, 276, res);
        put(&mut raw, 280, res);
        put(&mut raw, 352, page_pt.0);
        put(&mut raw, 356, page_pt.1);
        put(&mut raw, 372, w);
        put(&mut raw, 376, h);
        put(&mut raw, 384, 8);
        put(&mut raw, 388, 24);
        put(&mut raw, 392, w * 3);
        put(&mut raw, 400, 1); // RGB
        put(&mut raw, 420, 3);
        Header::from_bytes(raw, inkwell_raster::Endian::Little).unwrap()
    }

    #[test]
    fn same_media_is_one_to_one_with_margins() {
        // Target: 40x20 px at 10 dpi = 288x144 pt; imageable area starts 7.2 pt (1 px) in, top 14.4 pt (2 px).
        let t = tmpl(38, 17, 10, (288, 144));
        // Source: same media at 20 dpi, grey, black pixel at media (10.25, 5.25) px@10dpi → source (20..21, 10..11).
        let mut data = vec![255u8; 80 * 40];
        data[10 * 80 + 20] = 0;
        data[10 * 80 + 21] = 0;
        data[11 * 80 + 20] = 0;
        data[11 * 80 + 21] = 0;
        let src = Source { pixels: Pixels::Gray8, width: 80, height: 40, bytes_per_line: 80, resolution: (20.0, 20.0), data: &data };
        let p = place(&src, &t, [7.2, 0.0, 0.0, 14.4]).unwrap();
        let black: Vec<(usize, usize)> = (0..17).flat_map(|y| (0..38).map(move |x| (x, y))).filter(|&(x, y)| p.data[(y * 38 + x) * 3] == 0).collect();
        assert_eq!(black, vec![(9, 3)], "media pixel (10, 5) minus margins (1, 2)");
    }

    #[test]
    fn other_media_is_fitted_and_centred() {
        // Target 4x2 in at 10 dpi, no margins; source 1x1 in, all black 1-bit at 8 dpi.
        let t = tmpl(40, 20, 10, (288, 144));
        let data = vec![0xFFu8; 8]; // 8 rows × 1 byte: all black
        let src = Source { pixels: Pixels::Black1, width: 8, height: 8, bytes_per_line: 1, resolution: (8.0, 8.0), data: &data };
        let p = place(&src, &t, [0.0; 4]).unwrap();
        let row: Vec<u8> = (0..40).map(|x| p.data[(10 * 40 + x) * 3]).collect();
        // Scaled to 2x2 in (fits the height), centred: x 10..30 black.
        assert!(row[..10].iter().all(|&v| v == 255) && row[10..30].iter().all(|&v| v == 0) && row[30..].iter().all(|&v| v == 255), "{row:?}");
    }

    #[test]
    fn page_lists() {
        assert!(in_page_list(None, 7));
        let l = Some("1-3,5,9-9");
        assert_eq!((1..=10).filter(|&n| in_page_list(l, n)).collect::<Vec<_>>(), vec![1, 2, 3, 5, 9]);
    }

    #[test]
    fn quarter_turn_is_clockwise() {
        let (w, h) = (3usize, 2usize);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| [i as u8; 3]).collect();
        // 0 1 2      3 0
        // 3 4 5  ->  4 1
        //            5 2
        let px: Vec<u8> = quarter_turn(&rgb, w, h).chunks(3).map(|c| c[0]).collect();
        assert_eq!(px, vec![3, 0, 4, 1, 5, 2]);
    }
}
