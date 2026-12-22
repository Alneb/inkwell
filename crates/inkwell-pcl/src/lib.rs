//! Decodes the printer data hpcups writes for HP inkjets such as the Deskjet 2050 (PCL3GUI: a PJL-wrapped PCL job of
//! contone RGB rows in Mode 10) back into pixels, so tests can check what would reach the paper
//! without printing, and so a future native driver can be compared with hpcups.
//!
//! Mode 10 ("Bert compression"), as HPLIP's encoder (`prnt/hpcups/Mode10.cpp`) defines it, per
//! row against a seed row (the previous row; white at the start of a page and after every
//! `ESC*b#Y` skip, where hpcups flushes the compressor). Each command byte is
//! `T SS CC RRR`:
//! - `T`: 0 literal, 1 run (RLE);
//! - `SS`: where the first pixel comes from: 0 new (encoded), 1 west (the pixel to its left in this
//!   row), 2 north-east (the seed pixel to its upper right), 3 the cached colour (the last *new*
//!   pixel of this row; white at row start);
//! - `CC`: pixels copied from the seed first (3 = more follow as VLI bytes);
//! - `RRR`: literal count − 1, or run count − 2 (7 = more follow).
//!
//! An encoded pixel is either a 2-byte delta from the seed pixel above it (`1 rrrrr ggggg bbbbb`,
//! signed, blue halved) or 3 bytes of `RGB >> 1` (blue's LSB lost). Literal counts over 8 are
//! extended by bytes interleaved after the 8th, 263rd, … pixel; seed and run counts by consecutive
//! VLI bytes (255 = another byte follows). Pixels after the last command are seed copies.

use std::io::Write;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("truncated at byte {0}")]
    Truncated(usize),
    #[error("row {row}: {why}")]
    Row { row: usize, why: String },
    #[error("raster data before the raster width (ESC*r#S) at byte {0}")]
    NoWidth(usize),
}

/// One decoded page: the printable area as hpcups sent it, top-left first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub width: usize,
    pub height: usize,
    /// From the configure-raster-data command, when present.
    pub resolution: Option<(u16, u16)>,
    /// `width * height * 3` bytes.
    pub rgb: Vec<u8>,
}

impl Page {
    /// ITU-R BT.601 luma, for pages printed black-only (where R = G = B anyway).
    pub fn gray(&self) -> Vec<u8> {
        self.rgb.as_chunks::<3>().0.iter().map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114 + 500) / 1000) as u8).collect()
    }

    /// Binary PPM (P6).
    pub fn write_ppm(&self, w: &mut impl Write) -> std::io::Result<()> {
        write!(w, "P6\n{} {}\n255\n", self.width, self.height)?;
        w.write_all(&self.rgb)
    }

    /// Binary PGM (P5) of [`Page::gray`].
    pub fn write_pgm(&self, w: &mut impl Write) -> std::io::Result<()> {
        write!(w, "P5\n{} {}\n255\n", self.width, self.height)?;
        w.write_all(&self.gray())
    }
}

/// Everything in a job that is not pixels, for tests that check the job's setup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Job {
    pub pages: Vec<Page>,
    /// `@PJL …` lines, in order.
    pub pjl: Vec<String>,
    /// Every PCL command but raster rows, as `(command, value, data)`: e.g. `("&lA", "26", [])`
    /// (page size) or `("*oW", "5", [0x0B, 1, 0, 0, 2])` (black-only mode).
    pub commands: Vec<(String, String, Vec<u8>)>,
}

type Px = [u8; 3];
const WHITE: Px = [0xFF; 3];

struct Bytes<'a> {
    d: &'a [u8],
    i: usize,
    base: usize,
}

impl Bytes<'_> {
    fn next(&mut self) -> Result<u8, Error> {
        let b = *self.d.get(self.i).ok_or(Error::Truncated(self.base + self.i))?;
        self.i += 1;
        Ok(b)
    }
    /// Consecutive VLI bytes: each adds its value; 255 means another follows.
    fn vli(&mut self) -> Result<usize, Error> {
        let mut n = 0;
        loop {
            let b = self.next()?;
            n += b as usize;
            if b != 255 {
                return Ok(n);
            }
        }
    }
    fn pixel(&mut self, above: Px) -> Result<Px, Error> {
        let b0 = self.next()?;
        if b0 & 0x80 != 0 {
            let v = ((b0 as u16) << 8) | self.next()? as u16;
            let s5 = |x: u16| ((x & 31) as i16 ^ 16) - 16; // sign-extend 5 bits
            let add = |c: u8, d: i16| (c as i16 + d).clamp(0, 255) as u8;
            Ok([add(above[0], s5(v >> 10)), add(above[1], s5(v >> 5)), add(above[2], s5(v) * 2)])
        } else {
            let v = ((b0 as u32) << 16) | ((self.next()? as u32) << 8) | self.next()? as u32;
            let v = v << 1;
            let b = v as u8;
            // Blue's lost LSB: copied from the bit above it, so 0xFF and 0x00 survive exactly.
            Ok([(v >> 16) as u8, (v >> 8) as u8, b | ((b >> 1) & 1)])
        }
    }
}

/// Decodes one Mode 10 row into `seed` (which then holds the new row).
fn decode_row(data: &[u8], base: usize, seed: &mut [Px]) -> Result<(), String> {
    let width = seed.len();
    let above = seed.to_vec();
    let mut b = Bytes { d: data, i: 0, base };
    let err = |e: Error| e.to_string();
    let mut cur = 0usize;
    let mut cached = WHITE;
    while b.i < data.len() {
        let cmd = b.next().map_err(err)?;
        let source = (cmd >> 5) & 3;
        let mut copy = ((cmd >> 3) & 3) as usize;
        let count = (cmd & 7) as usize;
        if copy == 3 {
            copy += b.vli().map_err(err)?;
        }
        cur += copy;
        if cur >= width {
            return Err(format!("seed copy runs past the row end ({cur} of {width})"));
        }
        let from_source = |row: &[Px], cur: usize, cached: Px| -> Result<Px, String> {
            Ok(match source {
                1 => *row.get(cur.wrapping_sub(1)).ok_or("west pixel at row start")?,
                2 => *above.get(cur + 1).ok_or("north-east pixel past row end")?,
                _ => cached,
            })
        };
        if cmd & 0x80 != 0 {
            let px = if source == 0 {
                let p = b.pixel(above[cur]).map_err(err)?;
                cached = p;
                p
            } else {
                from_source(seed, cur, cached)?
            };
            let mut total = count + 2;
            if count == 7 {
                total += b.vli().map_err(err)?;
            }
            let end = cur + total;
            if end > width {
                return Err(format!("run of {total} at {cur} passes the row end ({width})"));
            }
            seed[cur..end].fill(px);
            cur = end;
        } else {
            let mut total = count + 1;
            let mut more = count == 7;
            let mut k = 1;
            while k <= total {
                if cur >= width {
                    return Err(format!("literal passes the row end ({width})"));
                }
                let px = if k == 1 && source != 0 {
                    from_source(seed, cur, cached)?
                } else {
                    let p = b.pixel(above[cur]).map_err(err)?;
                    if k == 1 {
                        cached = p;
                    }
                    p
                };
                seed[cur] = px;
                cur += 1;
                if more && k >= 8 && (k - 8) % 255 == 0 {
                    let x = b.next().map_err(err)? as usize;
                    total = k + x;
                    more = x == 255;
                }
                k += 1;
            }
        }
    }
    Ok(())
}

/// Parses a whole job (as hpcups writes it, or as inkwell sends it).
pub fn decode(data: &[u8]) -> Result<Job, Error> {
    let mut job = Job::default();
    let mut width: Option<usize> = None;
    let mut resolution = None;
    let mut seed: Vec<Px> = Vec::new();
    let mut rows: Vec<u8> = Vec::new();
    let mut height = 0usize;
    let mut in_page = false;
    let mut i = 0;

    let end_page = |job: &mut Job, rows: &mut Vec<u8>, height: &mut usize, in_page: &mut bool, width: Option<usize>, resolution| {
        if *in_page {
            job.pages.push(Page { width: width.unwrap_or(0), height: *height, resolution, rgb: std::mem::take(rows) });
            *height = 0;
            *in_page = false;
        }
    };

    while i < data.len() {
        if data[i] != 0x1B {
            // PJL text or stray bytes (form feed): PJL lines are collected, the rest skipped.
            let j = data[i..].iter().position(|&c| c == 0x1B).map_or(data.len(), |p| i + p);
            for line in String::from_utf8_lossy(&data[i..j]).lines() {
                let line = line.trim_matches(|c: char| c.is_whitespace() || c == '\x0c');
                if line.starts_with("@PJL") {
                    job.pjl.push(line.to_string());
                }
            }
            i = j;
            continue;
        }
        let rest = &data[i..];
        if rest.starts_with(b"\x1b%-12345X") {
            i += 9;
            continue;
        }
        let Some(&p) = rest.get(1) else { return Err(Error::Truncated(i)) };
        if !(0x21..=0x2F).contains(&p) {
            // Two-byte command (ESC E = reset, ESC 9, …).
            if p == b'E' {
                end_page(&mut job, &mut rows, &mut height, &mut in_page, width, resolution);
            }
            job.commands.push((format!("{}", p as char), String::new(), Vec::new()));
            i += 2;
            continue;
        }
        let Some(&g) = rest.get(2) else { return Err(Error::Truncated(i)) };
        // Parameterised: ESC p g (value letter)+ ; lowercase letters chain, uppercase ends.
        let mut j = 3;
        loop {
            let start = j;
            while j < rest.len() && matches!(rest[j], b'0'..=b'9' | b'+' | b'-' | b'.') {
                j += 1;
            }
            let Some(&letter) = rest.get(j) else { return Err(Error::Truncated(i + j)) };
            j += 1;
            let value = std::str::from_utf8(&rest[start..j - 1]).unwrap_or("").to_string();
            let term = letter.to_ascii_uppercase();
            let n: i64 = value.parse::<f64>().map(|v| v as i64).unwrap_or(0);
            let name = format!("{}{}{}", p as char, g as char, term as char);
            let payload = if term == b'W' {
                let len = n.max(0) as usize;
                let d = rest.get(j..j + len).ok_or(Error::Truncated(i + j))?;
                j += len;
                d
            } else {
                &[][..]
            };
            match name.as_str() {
                "*bW" => {
                    let w = width.ok_or(Error::NoWidth(i))?;
                    if !in_page {
                        in_page = true;
                    }
                    if seed.len() != w {
                        seed = vec![WHITE; w];
                    }
                    // A zero-length row repeats the seed.
                    decode_row(payload, i + j - payload.len(), &mut seed).map_err(|why| Error::Row { row: height, why })?;
                    rows.extend(seed.iter().flatten());
                    height += 1;
                }
                "*bY" => {
                    let w = width.ok_or(Error::NoWidth(i))?;
                    in_page = true;
                    let skip = n.max(0) as usize;
                    rows.extend(std::iter::repeat_n(0xFF, skip * w * 3));
                    height += skip;
                    seed = vec![WHITE; w];
                }
                _ => {
                    match name.as_str() {
                        "*rS" => width = Some(n.max(0) as usize),
                        "*rA" => {
                            end_page(&mut job, &mut rows, &mut height, &mut in_page, width, resolution);
                            in_page = true;
                            seed = vec![WHITE; width.unwrap_or(0)];
                        }
                        "*rC" | "*rB" => end_page(&mut job, &mut rows, &mut height, &mut in_page, width, resolution),
                        "*gW" if payload.len() >= 8 => {
                            resolution = Some((u16::from_be_bytes([payload[4], payload[5]]), u16::from_be_bytes([payload[6], payload[7]])));
                        }
                        _ => {}
                    }
                    job.commands.push((name, value, payload.to_vec()));
                }
            }
            if letter.is_ascii_uppercase() || letter == b'@' {
                break;
            }
        }
        i += j;
    }
    end_page(&mut job, &mut rows, &mut height, &mut in_page, width, resolution);
    Ok(job)
}

#[cfg(test)]
mod tests;
