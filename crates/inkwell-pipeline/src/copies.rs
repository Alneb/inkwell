//! Copy sheets composed from scans: an ID or passport copy puts the front and the back of a card
//! on one sheet, each at its true size (as a copy shop does), front in the top half, back in the
//! bottom half, each centred in its half.
//!
//! The sheet is a whole-media sRGB page, so the print path places it 1:1 ([`crate::place`]);
//! the halves keep clear of the paper edge by [`MARGIN_MM`], more than any printer's hardware
//! margin. A side too big for its half (a passport's double page, say) is scaled down to fit,
//! never up.

use inkwell_raster::{Header, Page};

/// Kept clear around the halves and between them, mm.
pub const MARGIN_MM: f64 = 10.0;

/// An 8-bit image (grey or RGB, rows packed) and the resolution it was scanned at.
pub struct Image<'a> {
    pub width: usize,
    pub height: usize,
    /// 1 (grey) or 3 (RGB).
    pub channels: usize,
    pub dpi: f64,
    pub data: &'a [u8],
}

impl Image<'_> {
    /// Size in mm.
    pub fn size_mm(&self) -> (f64, f64) {
        (self.width as f64 / self.dpi * 25.4, self.height as f64 / self.dpi * 25.4)
    }

    #[inline]
    fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * self.channels;
        if self.channels == 3 { [self.data[i], self.data[i + 1], self.data[i + 2]] } else { [self.data[i]; 3] }
    }
}

/// The media to compose on.
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    /// Width and height in points.
    pub size_pt: (u32, u32),
    /// PWG/PPD size name for the header (e.g. `A4`).
    pub name: String,
    pub dpi: u32,
}

impl Media {
    pub fn a4(dpi: u32) -> Self {
        Self { size_pt: (595, 842), name: "A4".into(), dpi }
    }
}

/// Where a side landed: its box on the sheet in mm (x, y, width, height) and the scale (1 = true size).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub mm: [f64; 4],
    pub scale: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum CopiesError {
    #[error("{0}: {1}x{2} with {3} channel(s) needs {4} bytes, has {5}")]
    Size(&'static str, usize, usize, usize, usize, usize),
    #[error("{0} has no resolution")]
    Resolution(&'static str),
    #[error(transparent)]
    Raster(#[from] inkwell_raster::Error),
}

fn check(name: &'static str, im: &Image<'_>) -> Result<(), CopiesError> {
    if !(im.channels == 1 || im.channels == 3) || im.width == 0 || im.height == 0 || im.data.len() < im.width * im.height * im.channels {
        return Err(CopiesError::Size(name, im.width, im.height, im.channels, im.width * im.height * im.channels, im.data.len()));
    }
    if im.dpi.is_nan() || im.dpi <= 0.0 {
        return Err(CopiesError::Resolution(name));
    }
    Ok(())
}

/// The ID copy: `front` in the top half, `back` in the bottom half, at true size where they fit.
pub fn id_sheet(front: &Image<'_>, back: &Image<'_>, media: &Media) -> Result<(Page, [Placed; 2]), CopiesError> {
    check("the front", front)?;
    check("the back", back)?;
    let (w_mm, h_mm) = (media.size_pt.0 as f64 / 72.0 * 25.4, media.size_pt.1 as f64 / 72.0 * 25.4);
    let half = (h_mm - 3.0 * MARGIN_MM) / 2.0;
    let slots = [[MARGIN_MM, MARGIN_MM, w_mm - 2.0 * MARGIN_MM, half], [MARGIN_MM, 2.0 * MARGIN_MM + half, w_mm - 2.0 * MARGIN_MM, half]];

    let px = |mm: f64| (mm / 25.4 * media.dpi as f64).round() as usize;
    let (pw, ph) = (px(w_mm), px(h_mm));
    let mut data = vec![255u8; pw * ph * 3];
    let mut placed = [Placed { mm: [0.0; 4], scale: 1.0 }; 2];
    for (k, (im, slot)) in [front, back].into_iter().zip(slots).enumerate() {
        let (iw, ih) = im.size_mm();
        let scale = (slot[2] / iw).min(slot[3] / ih).min(1.0);
        let (bw, bh) = (iw * scale, ih * scale);
        let (bx, by) = (slot[0] + (slot[2] - bw) / 2.0, slot[1] + (slot[3] - bh) / 2.0);
        placed[k] = Placed { mm: [bx, by, bw, bh], scale };
        // Each sheet pixel in the box samples the image (nearest): sheet mm → image pixels.
        let (x0, y0, x1, y1) = (px(bx), px(by), px(bx + bw).min(pw), px(by + bh).min(ph));
        let per_px = im.dpi / (media.dpi as f64 * scale); // image pixels per sheet pixel
        for y in y0..y1 {
            let sy = (((y - y0) as f64 + 0.5) * per_px) as usize;
            if sy >= im.height {
                break;
            }
            let row = &mut data[y * pw * 3..(y + 1) * pw * 3];
            for x in x0..x1 {
                let sx = (((x - x0) as f64 + 0.5) * per_px) as usize;
                if sx >= im.width {
                    break;
                }
                row[x * 3..x * 3 + 3].copy_from_slice(&im.rgb(sx, sy));
            }
        }
    }
    let header = Header::srgb8(pw as u32, ph as u32, media.dpi, media.size_pt, &media.name)?;
    Ok((Page { header, data }, placed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card of `w_mm` x `h_mm` at `dpi`, one flat colour.
    fn card(w_mm: f64, h_mm: f64, dpi: f64, rgb: &[u8]) -> (usize, usize, Vec<u8>) {
        let (w, h) = ((w_mm / 25.4 * dpi).round() as usize, (h_mm / 25.4 * dpi).round() as usize);
        (w, h, rgb.repeat(w * h))
    }

    fn ink_box(p: &Page, rgb: [u8; 3]) -> (usize, usize, usize, usize) {
        let (w, h) = (p.header.width() as usize, p.header.height() as usize);
        let mut b = (usize::MAX, usize::MAX, 0, 0);
        for y in 0..h {
            for x in 0..w {
                if p.data[(y * w + x) * 3..(y * w + x) * 3 + 3] == rgb {
                    b = (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1));
                }
            }
        }
        b
    }

    #[test]
    fn id_card_at_true_size_front_over_back() {
        // A bank card (85.6 x 54 mm) scanned at 300 dpi, printed at 300.
        let (fw, fh, fd) = card(85.6, 54.0, 300.0, &[200, 0, 0]);
        let (bw, bh, bd) = card(85.6, 54.0, 300.0, &[0, 0, 200]);
        let front = Image { width: fw, height: fh, channels: 3, dpi: 300.0, data: &fd };
        let back = Image { width: bw, height: bh, channels: 3, dpi: 300.0, data: &bd };
        let (page, placed) = id_sheet(&front, &back, &Media::a4(300)).unwrap();
        assert_eq!((page.header.width(), page.header.height()), (2479, 3508)); // 595 pt
        assert_eq!(page.header.page_size_pt(), (595, 842));
        assert_eq!(placed.map(|p| p.scale), [1.0, 1.0]);

        let f = ink_box(&page, [200, 0, 0]);
        let b = ink_box(&page, [0, 0, 200]);
        // True size, to a pixel.
        assert!((f.2 - f.0).abs_diff(fw) <= 1 && (f.3 - f.1).abs_diff(fh) <= 1, "{f:?}");
        assert!((b.2 - b.0).abs_diff(bw) <= 1 && (b.3 - b.1).abs_diff(bh) <= 1, "{b:?}");
        // Centred across; front in the top half, back in the bottom half.
        assert!((f.0 + f.2).abs_diff(2479) <= 2, "{f:?}");
        assert!(f.3 < 3508 / 2 && b.1 > 3508 / 2, "{f:?} {b:?}");
    }

    #[test]
    fn a_side_too_big_is_scaled_down_and_grey_works() {
        // A passport's open double page (250 x 176 mm) does not fit a half of A4: it is shrunk.
        let (w, h, d) = card(250.0, 176.0, 150.0, &[90]);
        let big = Image { width: w, height: h, channels: 1, dpi: 150.0, data: &d };
        let (page, placed) = id_sheet(&big, &big, &Media::a4(300)).unwrap();
        assert!(placed[0].scale < 1.0);
        let [x, y, bw, bh] = placed[0].mm;
        assert!(x >= MARGIN_MM - 1e-9 && x + bw <= 210.0 - MARGIN_MM + 0.5 && y + bh <= 148.5, "{:?}", placed[0]);
        assert!((bw / bh - 250.0 / 176.0).abs() < 1e-2);
        assert!(ink_box(&page, [90, 90, 90]).2 > 0);
    }

    #[test]
    fn bad_images_are_refused() {
        let im = Image { width: 10, height: 10, channels: 3, dpi: 300.0, data: &[0; 10] };
        assert!(matches!(id_sheet(&im, &im, &Media::a4(300)), Err(CopiesError::Size(..))));
    }
}
