//! CUPS raster streams: uncompressed v1/v3 (what Ghostscript's `cups` device writes and hpcups
//! reads) and, for reading, compressed v2 (`RaS2`), which is also PWG raster (PWG 5102.4), what IPP
//! Everywhere clients send. v2 lines are decoded as CUPS does (`raster-stream.c`): a line-repeat
//! byte, then PackBits-like runs counted in pixels, 128 = clear to the end of the line. 16-bit
//! samples stay in the stream's (big-endian) byte order.
//!
//! The 1796-byte page header (`cups_page_header2_t`) is kept verbatim, so a page we only
//! re-colour goes back out with exactly the header the driver expects. Typed accessors cover the
//! fields inkwell reads; offsets are from CUPS `raster.h`.

use std::io::{self, Read, Write};

pub const HEADER_SIZE: usize = 1796;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O: {0}")]
    Io(#[from] io::Error),
    #[error("not a CUPS raster stream (sync {0:02x?})")]
    BadSync([u8; 4]),
    #[error("compressed raster ({0}) is not supported here")]
    Compressed(&'static str),
    #[error("truncated page: wanted {wanted} data bytes, got {got}")]
    Truncated { wanted: usize, got: usize },
    #[error("implausible header: {0}")]
    BadHeader(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Big,
    Little,
}

/// Uncompressed sync words only: v1 (`RaSt`) and v3 (`RaS3`), either byte order.
fn parse_sync(sync: [u8; 4]) -> Result<(Endian, [u8; 4])> {
    match &sync {
        b"RaSt" | b"RaS3" => Ok((Endian::Big, sync)),
        b"tSaR" | b"3SaR" => Ok((Endian::Little, sync)),
        b"RaS2" | b"2SaR" => Err(Error::Compressed("v2")),
        _ => Err(Error::BadSync(sync)),
    }
}

/// Any sync word the reader accepts; true when lines are compressed (v2).
fn parse_read_sync(sync: [u8; 4]) -> Result<(Endian, [u8; 4], bool)> {
    match &sync {
        b"RaS2" => Ok((Endian::Big, sync, true)),
        b"2SaR" => Ok((Endian::Little, sync, true)),
        _ => parse_sync(sync).map(|(e, s)| (e, s, false)),
    }
}

/// `cupsColorSpace` values inkwell distinguishes; everything else is kept as `Other`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    W,
    Rgb,
    K,
    Cmyk,
    Rgbw,
    Sw,
    Srgb,
    Other(u32),
}

impl ColorSpace {
    pub fn from_raw(v: u32) -> Self {
        match v {
            0 => Self::W,
            1 => Self::Rgb,
            3 => Self::K,
            6 => Self::Cmyk,
            17 => Self::Rgbw,
            18 => Self::Sw,
            19 => Self::Srgb,
            other => Self::Other(other),
        }
    }

    /// Additive spaces: 0 = full ink, 255 = paper.
    pub fn is_additive(self) -> bool {
        matches!(self, Self::W | Self::Rgb | Self::Rgbw | Self::Sw | Self::Srgb)
    }
}

/// `cupsColorOrder`: chunky (pixel-interleaved) is the only one inkwell's stages touch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorOrder {
    Chunky,
    Banded,
    Planar,
    Other(u32),
}

impl ColorOrder {
    fn from_raw(v: u32) -> Self {
        match v {
            0 => Self::Chunky,
            1 => Self::Banded,
            2 => Self::Planar,
            o => Self::Other(o),
        }
    }
}

// Field offsets in cups_page_header2_t.
const OFF_HW_RESOLUTION: usize = 276;
const OFF_PAGE_SIZE: usize = 352;
const OFF_WIDTH: usize = 372;
const OFF_HEIGHT: usize = 376;
const OFF_BITS_PER_COLOR: usize = 384;
const OFF_BITS_PER_PIXEL: usize = 388;
const OFF_BYTES_PER_LINE: usize = 392;
const OFF_COLOR_ORDER: usize = 396;
const OFF_COLOR_SPACE: usize = 400;
const OFF_ROW_STEP: usize = 416;
const OFF_NUM_COLORS: usize = 420;
const OFF_PAGE_SIZE_NAME: usize = 1732;

#[derive(Clone)]
pub struct Header {
    raw: Box<[u8; HEADER_SIZE]>,
    endian: Endian,
}

impl std::fmt::Debug for Header {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Header")
            .field("resolution", &self.resolution())
            .field("size", &(self.width(), self.height()))
            .field("bits", &(self.bits_per_color(), self.bits_per_pixel()))
            .field("bytes_per_line", &self.bytes_per_line())
            .field("color_space", &self.color_space())
            .field("color_order", &self.color_order())
            .field("row_step", &self.row_step())
            .field("page_size_name", &self.page_size_name())
            .finish()
    }
}

impl Header {
    pub fn from_bytes(raw: [u8; HEADER_SIZE], endian: Endian) -> Result<Self> {
        let h = Self { raw: Box::new(raw), endian };
        h.validate()?;
        Ok(h)
    }

    /// A little-endian v3 header for an 8-bit sRGB page (chunky) of `page_pt` (points) at `dpi`,
    /// covering the whole media: what a composed page (e.g. an ID copy) is written with.
    pub fn srgb8(width: u32, height: u32, dpi: u32, page_pt: (u32, u32), page_size_name: &str) -> Result<Self> {
        let mut raw = [0u8; HEADER_SIZE];
        let mut put = |off: usize, v: u32| raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(OFF_HW_RESOLUTION, dpi);
        put(OFF_HW_RESOLUTION + 4, dpi);
        put(OFF_PAGE_SIZE, page_pt.0);
        put(OFF_PAGE_SIZE + 4, page_pt.1);
        put(OFF_WIDTH, width);
        put(OFF_HEIGHT, height);
        put(OFF_BITS_PER_COLOR, 8);
        put(OFF_BITS_PER_PIXEL, 24);
        put(OFF_BYTES_PER_LINE, width * 3);
        put(OFF_COLOR_SPACE, 19);
        put(OFF_NUM_COLORS, 3);
        let name = page_size_name.as_bytes();
        let n = name.len().min(63);
        raw[OFF_PAGE_SIZE_NAME..OFF_PAGE_SIZE_NAME + n].copy_from_slice(&name[..n]);
        Self::from_bytes(raw, Endian::Little)
    }

    fn validate(&self) -> Result<()> {
        let (w, bpp, bpl) = (self.width() as u64, self.bits_per_pixel() as u64, self.bytes_per_line() as u64);
        if w == 0 || self.height() == 0 || bpp == 0 {
            return Err(Error::BadHeader(format!("{self:?}")));
        }
        if bpl * 8 < w * bpp || bpl > 1 << 20 || self.height() > 1 << 20 {
            return Err(Error::BadHeader(format!("{self:?}")));
        }
        Ok(())
    }

    fn u32_at(&self, off: usize) -> u32 {
        let b: [u8; 4] = self.raw[off..off + 4].try_into().unwrap();
        match self.endian {
            Endian::Big => u32::from_be_bytes(b),
            Endian::Little => u32::from_le_bytes(b),
        }
    }

    pub fn endian(&self) -> Endian {
        self.endian
    }
    pub fn as_bytes(&self) -> &[u8; HEADER_SIZE] {
        &self.raw
    }
    /// Dots per inch, (x, y).
    pub fn resolution(&self) -> (u32, u32) {
        (self.u32_at(OFF_HW_RESOLUTION), self.u32_at(OFF_HW_RESOLUTION + 4))
    }
    /// Page size in points, (width, height).
    pub fn page_size_pt(&self) -> (u32, u32) {
        (self.u32_at(OFF_PAGE_SIZE), self.u32_at(OFF_PAGE_SIZE + 4))
    }
    pub fn width(&self) -> u32 {
        self.u32_at(OFF_WIDTH)
    }
    pub fn height(&self) -> u32 {
        self.u32_at(OFF_HEIGHT)
    }
    pub fn bits_per_color(&self) -> u32 {
        self.u32_at(OFF_BITS_PER_COLOR)
    }
    pub fn bits_per_pixel(&self) -> u32 {
        self.u32_at(OFF_BITS_PER_PIXEL)
    }
    pub fn bytes_per_line(&self) -> u32 {
        self.u32_at(OFF_BYTES_PER_LINE)
    }
    pub fn color_order(&self) -> ColorOrder {
        ColorOrder::from_raw(self.u32_at(OFF_COLOR_ORDER))
    }
    pub fn color_space(&self) -> ColorSpace {
        ColorSpace::from_raw(self.u32_at(OFF_COLOR_SPACE))
    }
    /// hpcups reuses `cupsRowStep` as the grey mode (2 = black only, 1 = composite).
    pub fn row_step(&self) -> u32 {
        self.u32_at(OFF_ROW_STEP)
    }
    pub fn num_colors(&self) -> u32 {
        self.u32_at(OFF_NUM_COLORS)
    }
    pub fn page_size_name(&self) -> String {
        let s = &self.raw[OFF_PAGE_SIZE_NAME..OFF_PAGE_SIZE_NAME + 64];
        let end = s.iter().position(|&b| b == 0).unwrap_or(64);
        String::from_utf8_lossy(&s[..end]).into_owned()
    }
    /// Bytes per pixel for chunky 8-bit pages, None otherwise.
    pub fn chunky_bytes_per_pixel(&self) -> Option<usize> {
        (self.color_order() == ColorOrder::Chunky && self.bits_per_color() == 8 && self.bits_per_pixel().is_multiple_of(8))
            .then(|| self.bits_per_pixel() as usize / 8)
    }
    pub fn data_len(&self) -> usize {
        self.bytes_per_line() as usize * self.height() as usize
    }
}

#[derive(Clone, Debug)]
pub struct Page {
    pub header: Header,
    pub data: Vec<u8>,
}

impl Page {
    pub fn row(&self, y: usize) -> &[u8] {
        let bpl = self.header.bytes_per_line() as usize;
        &self.data[y * bpl..(y + 1) * bpl]
    }
}

fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

pub struct Reader<R> {
    inner: R,
    endian: Endian,
    sync: [u8; 4],
    compressed: bool,
}

impl Header {
    /// cupsColorSpace values whose "clear" is white (0xFF), as CUPS decides for v2's 128 code.
    pub fn clears_to_white(&self) -> bool {
        matches!(self.u32_at(OFF_COLOR_SPACE), 0 | 1 | 17 | 18 | 19 | 20) // W RGB RGBW SW sRGB AdobeRGB
    }
}

impl<R: Read> Reader<R> {
    /// Reads and checks the sync word.
    pub fn new(mut inner: R) -> Result<Self> {
        let mut sync = [0u8; 4];
        let n = read_full(&mut inner, &mut sync)?;
        if n < 4 {
            return Err(Error::BadSync(sync));
        }
        let (endian, sync, compressed) = parse_read_sync(sync)?;
        Ok(Self { inner, endian, sync, compressed })
    }

    /// True for v2 / PWG raster.
    pub fn is_compressed(&self) -> bool {
        self.compressed
    }

    fn byte(&mut self) -> Result<u8> {
        let mut b = [0u8];
        if read_full(&mut self.inner, &mut b)? == 0 {
            return Err(Error::Truncated { wanted: 1, got: 0 });
        }
        Ok(b[0])
    }

    /// Decodes a v2 page body into `data` (bytes_per_line × height).
    fn read_compressed(&mut self, header: &Header, data: &mut [u8]) -> Result<()> {
        let bpl = header.bytes_per_line() as usize;
        let bpp = (if header.color_order() == ColorOrder::Chunky { header.bits_per_pixel() } else { header.bits_per_color() }).div_ceil(8).max(1) as usize;
        let rows = data.len() / bpl.max(1);
        let clear = if header.clears_to_white() { 0xFF } else { 0x00 };
        let mut y = 0;
        while y < rows {
            let repeat = self.byte()? as usize + 1;
            let line = &mut data[y * bpl..(y + 1) * bpl];
            let mut x = 0;
            while x < bpl {
                let n = self.byte()?;
                if n == 128 {
                    line[x..].fill(clear);
                    x = bpl;
                } else if n & 128 != 0 {
                    let count = ((257 - n as usize) * bpp).min(bpl - x);
                    let got = read_full(&mut self.inner, &mut line[x..x + count])?;
                    if got < count {
                        return Err(Error::Truncated { wanted: count, got });
                    }
                    x += count;
                } else {
                    let count = ((n as usize + 1) * bpp).min(bpl - x);
                    if count < bpp {
                        return Err(Error::BadHeader(format!("partial pixel at the end of line {y}")));
                    }
                    let got = read_full(&mut self.inner, &mut line[x..x + bpp])?;
                    if got < bpp {
                        return Err(Error::Truncated { wanted: bpp, got });
                    }
                    for k in bpp..count {
                        line[x + k] = line[x + k - bpp];
                    }
                    x += count;
                }
            }
            let n = repeat.min(rows - y);
            for k in 1..n {
                data.copy_within(y * bpl..(y + 1) * bpl, (y + k) * bpl);
            }
            y += n;
        }
        Ok(())
    }

    pub fn sync(&self) -> [u8; 4] {
        self.sync
    }

    /// The next page, or None at a clean end of stream.
    pub fn next_page(&mut self) -> Result<Option<Page>> {
        let mut raw = [0u8; HEADER_SIZE];
        let n = read_full(&mut self.inner, &mut raw)?;
        if n == 0 {
            return Ok(None);
        }
        if n < HEADER_SIZE {
            return Err(Error::Truncated { wanted: HEADER_SIZE, got: n });
        }
        let header = Header::from_bytes(raw, self.endian)?;
        let mut data = vec![0u8; header.data_len()];
        if self.compressed {
            self.read_compressed(&header, &mut data)?;
        } else {
            let got = read_full(&mut self.inner, &mut data)?;
            if got < data.len() {
                return Err(Error::Truncated { wanted: data.len(), got });
            }
        }
        Ok(Some(Page { header, data }))
    }

    /// The next page's header, its data read and discarded (for checking a stream cheaply).
    pub fn skip_page(&mut self) -> Result<Option<Header>> {
        let mut raw = [0u8; HEADER_SIZE];
        let n = read_full(&mut self.inner, &mut raw)?;
        if n == 0 {
            return Ok(None);
        }
        if n < HEADER_SIZE {
            return Err(Error::Truncated { wanted: HEADER_SIZE, got: n });
        }
        let header = Header::from_bytes(raw, self.endian)?;
        if self.compressed {
            let mut data = vec![0u8; header.data_len()];
            self.read_compressed(&header, &mut data)?;
            return Ok(Some(header));
        }
        let wanted = header.data_len();
        let got = io::copy(&mut (&mut self.inner).take(wanted as u64), &mut io::sink())? as usize;
        if got < wanted {
            return Err(Error::Truncated { wanted, got });
        }
        Ok(Some(header))
    }
}

pub struct Writer<W> {
    inner: W,
}

impl<W: Write> Writer<W> {
    /// Writes the sync word; pages must share its byte order.
    pub fn new(mut inner: W, sync: [u8; 4]) -> Result<Self> {
        parse_sync(sync)?;
        inner.write_all(&sync)?;
        Ok(Self { inner })
    }

    pub fn write_page(&mut self, page: &Page) -> Result<()> {
        if page.data.len() != page.header.data_len() {
            return Err(Error::Truncated { wanted: page.header.data_len(), got: page.data.len() });
        }
        self.inner.write_all(page.header.as_bytes())?;
        self.inner.write_all(&page.data)?;
        Ok(())
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal little-endian v3 header for an RGB 8-bit page.
    pub(crate) fn header(w: u32, h: u32) -> [u8; HEADER_SIZE] {
        let mut raw = [0u8; HEADER_SIZE];
        let mut put = |off: usize, v: u32| raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(OFF_HW_RESOLUTION, 600);
        put(OFF_HW_RESOLUTION + 4, 600);
        put(OFF_WIDTH, w);
        put(OFF_HEIGHT, h);
        put(OFF_BITS_PER_COLOR, 8);
        put(OFF_BITS_PER_PIXEL, 24);
        put(OFF_BYTES_PER_LINE, w * 3);
        put(OFF_COLOR_SPACE, 1);
        put(OFF_ROW_STEP, 2);
        raw[OFF_PAGE_SIZE_NAME..OFF_PAGE_SIZE_NAME + 2].copy_from_slice(b"A4");
        raw
    }

    #[test]
    fn round_trip_keeps_bytes() {
        let raw = header(5, 2);
        let mut stream = b"3SaR".to_vec();
        for p in 0..2u8 {
            stream.extend_from_slice(&raw);
            stream.extend((0..30).map(|i| i as u8 ^ p));
        }
        let mut r = Reader::new(&stream[..]).unwrap();
        let mut w = Writer::new(Vec::new(), r.sync()).unwrap();
        let mut pages = 0;
        while let Some(page) = r.next_page().unwrap() {
            assert_eq!(page.header.resolution(), (600, 600));
            assert_eq!(page.header.color_space(), ColorSpace::Rgb);
            assert_eq!(page.header.row_step(), 2);
            assert_eq!(page.header.page_size_name(), "A4");
            assert_eq!(page.header.chunky_bytes_per_pixel(), Some(3));
            w.write_page(&page).unwrap();
            pages += 1;
        }
        assert_eq!(pages, 2);
        assert_eq!(w.into_inner(), stream);
    }

    #[test]
    fn rejects_compressed_and_garbage() {
        assert!(Reader::new(&b"RaS2...."[..]).unwrap().is_compressed(), "v2 is read");
        assert!(matches!(Writer::new(Vec::new(), *b"RaS2"), Err(Error::Compressed(_))), "but never written");
        assert!(matches!(Reader::new(&b"%PDF-1.7"[..]), Err(Error::BadSync(_))));
    }

    #[test]
    fn truncated_page_is_an_error() {
        let mut stream = b"3SaR".to_vec();
        stream.extend_from_slice(&header(5, 2));
        stream.extend_from_slice(&[0; 10]);
        let mut r = Reader::new(&stream[..]).unwrap();
        assert!(matches!(r.next_page(), Err(Error::Truncated { wanted: 30, got: 10 })));
    }

    /// Real Ghostscript output (600x600 Best, KGray), when the data is on disk.
    #[test]
    fn reads_a_real_page() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/data/best.ras.gz");
        let Ok(f) = std::fs::File::open(path) else {
            eprintln!("skipped: {path} not present");
            return;
        };
        let mut r = Reader::new(flate2::read::GzDecoder::new(f)).unwrap();
        let page = r.next_page().unwrap().unwrap();
        assert_eq!(page.header.resolution(), (600, 600));
        assert_eq!(page.header.color_space(), ColorSpace::Rgb);
        assert_eq!(page.header.row_step(), 2);
        assert_eq!(page.header.page_size_name(), "A4");
        assert!(r.next_page().unwrap().is_none());
    }
}

#[cfg(test)]
mod pwg_tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn gs(args: &[&str]) -> bool {
        Command::new("gs").args(["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE"]).args(args).status().map(|s| s.success()).unwrap_or(false)
    }

    /// Ghostscript's pwgraster output (v2, compressed) decodes to exactly what its `cups` device
    /// writes uncompressed (v3) for the same page and colour space.
    #[test]
    fn pwg_raster_from_ghostscript_matches_uncompressed() {
        let page = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/data/testpage.pdf");
        let d = std::env::temp_dir().join(format!("inkwell-pwg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for (cs, bits) in [("18", "8"), ("19", "8"), ("3", "1")] {
            let (pwg, ras) = (d.join("t.pwg"), d.join("t.ras"));
            let common = ["-r150".to_string(), format!("-dcupsColorSpace={cs}"), format!("-dcupsBitsPerColor={bits}")];
            let run = |dev: &str, out: &Path| {
                let mut a: Vec<String> = vec![format!("-sDEVICE={dev}"), format!("-sOutputFile={}", out.display())];
                a.extend(common.iter().cloned());
                a.push(page.into());
                gs(&a.iter().map(String::as_str).collect::<Vec<_>>())
            };
            if !(run("pwgraster", &pwg) && run("cups", &ras)) {
                eprintln!("skipped: gs not available");
                return;
            }
            let mut r = Reader::new(std::fs::File::open(&pwg).unwrap()).unwrap();
            assert!(r.is_compressed());
            let got = r.next_page().unwrap().unwrap();
            assert!(r.next_page().unwrap().is_none());
            let mut r = Reader::new(std::fs::File::open(&ras).unwrap()).unwrap();
            assert!(!r.is_compressed());
            let want = r.next_page().unwrap().unwrap();
            assert_eq!((got.header.width(), got.header.height()), (want.header.width(), want.header.height()), "cs {cs}");
            assert_eq!(got.header.bytes_per_line(), want.header.bytes_per_line());
            let diff = got.data.iter().zip(&want.data).filter(|(a, b)| a != b).count();
            assert_eq!(diff, 0, "colour space {cs}, {bits} bit: {diff} bytes differ");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// CUPS's own sample (black_1, 300 dpi, A4): decodes to the whole page with some ink on it.
    #[test]
    fn cups_sample_pwg_black_1() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../inkwell-src/cups/examples/onepage-a4-300-black-1.pwg");
        let Ok(f) = std::fs::File::open(&p) else {
            eprintln!("skipped: {} missing", p.display());
            return;
        };
        let mut r = Reader::new(flate2::read::GzDecoder::new(f)).unwrap(); // the sample is gzipped
        let page = r.next_page().unwrap().unwrap();
        let h = &page.header;
        assert_eq!((h.width(), h.height(), h.bits_per_pixel(), h.resolution()), (2479, 3508, 1, (300, 300)));
        assert!(page.data.iter().any(|&b| b != 0), "black_1: 1 = ink, so some bits are set");
    }
}
