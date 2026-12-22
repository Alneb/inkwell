//! The SANE net binary codec (sane-backends `sanei/sanei_codec_bin.c`, `sanei_wire.c`): words are
//! 4 bytes big-endian; a string is an array of bytes whose length counts the NUL (0 = null);
//! an array is a length word and its elements; a pointer is an `is_null` word and the value.

use std::io::{self, Read, Write};

/// Requests carry at most this much in one array (saned allows 1 MiB in all).
const MAX_ARRAY: u32 = 1 << 20;

pub struct Reader<R> {
    r: R,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

impl<R: Read> Reader<R> {
    pub fn new(r: R) -> Self {
        Self { r }
    }

    pub fn word(&mut self) -> io::Result<i32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b)?;
        Ok(i32::from_be_bytes(b))
    }

    fn len(&mut self) -> io::Result<usize> {
        let n = self.word()? as u32;
        if n > MAX_ARRAY {
            return Err(bad("array too long"));
        }
        Ok(n as usize)
    }

    pub fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.len()?;
        let mut v = vec![0u8; n];
        self.r.read_exact(&mut v)?;
        Ok(v)
    }

    /// None for the null string.
    pub fn string(&mut self) -> io::Result<Option<String>> {
        let b = self.bytes()?;
        if b.is_empty() {
            return Ok(None);
        }
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Ok(Some(String::from_utf8_lossy(&b[..end]).into_owned()))
    }

    pub fn words(&mut self) -> io::Result<Vec<i32>> {
        let n = self.len()?;
        (0..n).map(|_| self.word()).collect()
    }
}

/// Builds one reply; `send` writes it at once.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn word(&mut self, w: i32) -> &mut Self {
        self.buf.extend_from_slice(&w.to_be_bytes());
        self
    }
    pub fn string(&mut self, s: Option<&str>) -> &mut Self {
        match s {
            None => self.word(0),
            Some(s) => {
                self.word(s.len() as i32 + 1);
                self.buf.extend_from_slice(s.as_bytes());
                self.buf.push(0);
                self
            }
        }
    }
    /// A string value of a fixed size (an option's), NUL-padded.
    pub fn padded(&mut self, s: &str, size: usize) -> &mut Self {
        self.word(size as i32);
        let mut b = s.as_bytes().to_vec();
        b.truncate(size.saturating_sub(1));
        b.resize(size, 0);
        self.buf.extend_from_slice(&b);
        self
    }
    pub fn send(&mut self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&self.buf)?;
        w.flush()?;
        self.buf.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut w = Writer::new();
        w.word(-2).string(Some("net")).string(None).padded("Color", 8);
        assert_eq!(&w.buf[..12], &[0xff, 0xff, 0xff, 0xfe, 0, 0, 0, 4, b'n', b'e', b't', 0]);
        let mut r = Reader::new(&w.buf[..]);
        assert_eq!(r.word().unwrap(), -2);
        assert_eq!(r.string().unwrap().as_deref(), Some("net"));
        assert_eq!(r.string().unwrap(), None);
        assert_eq!(r.string().unwrap().as_deref(), Some("Color"));
    }
}
