//! The printer icons IPP Everywhere asks for (`printer-icons`: 48, 128 and 512 px PNGs), drawn
//! here: a plain printer glyph, encoded as PNG with stored (uncompressed) deflate blocks, so no
//! image or compression library is needed.

/// Sizes served at `<path>/icon-<size>.png`.
pub const SIZES: [u32; 3] = [48, 128, 512];

/// RGBA pixels of the glyph at `size`×`size`.
fn draw(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut px = vec![0u8; (size * size * 4) as usize];
    let mut rect = |x0: f32, y0: f32, x1: f32, y1: f32, rgba: [u8; 4]| {
        for y in (y0 * s) as u32..((y1 * s) as u32).min(size) {
            for x in (x0 * s) as u32..((x1 * s) as u32).min(size) {
                let i = ((y * size + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&rgba);
            }
        }
    };
    let body = [0x3a, 0x40, 0x4a, 0xff];
    let paper = [0xfa, 0xfa, 0xf7, 0xff];
    let slot = [0x1d, 0x21, 0x27, 0xff];
    let ink = [0x2b, 0x6c, 0xb0, 0xff];
    rect(0.25, 0.08, 0.75, 0.40, paper); // sheet going in
    rect(0.08, 0.36, 0.92, 0.72, body); // body
    rect(0.18, 0.62, 0.82, 0.66, slot); // output slot
    rect(0.25, 0.64, 0.75, 0.94, paper); // sheet coming out
    rect(0.32, 0.72, 0.68, 0.75, ink); // a line printed on it
    rect(0.32, 0.79, 0.60, 0.82, ink);
    rect(0.78, 0.42, 0.85, 0.47, [0x5c, 0xd6, 0x7a, 0xff]); // power light
    px
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(kind);
    out.extend(data);
    let crc = crc32(&out[start..]);
    out.extend(crc.to_be_bytes());
}

/// The icon as a PNG file.
pub fn png(size: u32) -> Vec<u8> {
    let rgba = draw(size);
    let mut raw = Vec::with_capacity(rgba.len() + size as usize);
    for row in rgba.chunks((size * 4) as usize) {
        raw.push(0); // filter: none
        raw.extend(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push((i + 1 == blocks.len()) as u8);
        z.extend((b.len() as u16).to_le_bytes());
        z.extend((!(b.len() as u16)).to_le_bytes());
        z.extend(*b);
    }
    z.extend(adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(size.to_be_bytes());
    ihdr.extend(size.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pngs_decode() {
        for size in SIZES {
            let p = png(size);
            assert!(p.starts_with(b"\x89PNG\r\n\x1a\n"));
            // Inflate the IDAT with flate2 and check the size.
            let idat_len = u32::from_be_bytes(p[33..37].try_into().unwrap()) as usize;
            assert_eq!(&p[37..41], b"IDAT");
            let mut d = flate2::read::ZlibDecoder::new(&p[41..41 + idat_len]);
            let mut raw = Vec::new();
            std::io::Read::read_to_end(&mut d, &mut raw).unwrap();
            assert_eq!(raw.len(), (size * (size * 4 + 1)) as usize);
        }
        assert_eq!(crc32(b"IEND"), 0xAE426082);
    }
}
