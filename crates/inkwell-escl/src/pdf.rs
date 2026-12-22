//! A one-page PDF around a JPEG, unchanged (DCTDecode): what a scan client gets when it asks
//! for application/pdf.

/// Width, height and component count from the JPEG's SOF marker.
pub fn jpeg_size(j: &[u8]) -> Option<(u32, u32, u8)> {
    if j.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= j.len() {
        if j[i] != 0xFF {
            return None;
        }
        let m = j[i + 1];
        if m == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&m) && ![0xC4, 0xC8, 0xCC].contains(&m) {
            let s = j.get(i + 4..i + 10)?;
            let h = u16::from_be_bytes([s[1], s[2]]) as u32;
            let w = u16::from_be_bytes([s[3], s[4]]) as u32;
            return Some((w, h, s[5]));
        }
        if m == 0xDA {
            return None; // scan data before any SOF
        }
        i += 2 + len;
    }
    None
}

/// The PDF; the page is the image's size at `dpi`.
pub fn from_jpeg(jpeg: &[u8], size: (u32, u32, u8), dpi: u32) -> Vec<u8> {
    from_jpegs(&[(jpeg, size, dpi)])
}

/// A page for [`from_jpegs`]: the JPEG, its (width, height, components), its dpi.
pub type JpegPage<'a> = (&'a [u8], (u32, u32, u8), u32);

/// One page per JPEG, each the image's size at its `dpi`.
pub fn from_jpegs(pages: &[JpegPage<'_>]) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    let obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, head: String, stream: Option<&[u8]>| {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{head}\n", offsets.len()).as_bytes());
        if let Some(s) = stream {
            out.extend(b"stream\n");
            out.extend(s);
            out.extend(b"\nendstream\n");
        }
        out.extend(b"endobj\n");
    };
    // Objects: 1 catalog, 2 pages, then per page: page, image, contents.
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + 3 * i)).collect();
    obj(&mut out, &mut offsets, "<< /Type /Catalog /Pages 2 0 R >>".into(), None);
    obj(&mut out, &mut offsets, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()), None);
    for (i, (jpeg, (w, h, comps), dpi)) in pages.iter().enumerate() {
        let n = 3 + 3 * i;
        let pw = *w as f64 * 72.0 / (*dpi).max(1) as f64;
        let ph = *h as f64 * 72.0 / (*dpi).max(1) as f64;
        let cs = match comps {
            1 => "/DeviceGray",
            4 => "/DeviceCMYK /Decode [1 0 1 0 1 0 1 0]",
            _ => "/DeviceRGB",
        };
        let content = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q\n");
        obj(
            &mut out,
            &mut offsets,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] /Resources << /XObject << /Im0 {} 0 R >> >> /Contents {} 0 R >>",
                n + 1,
                n + 2
            ),
            None,
        );
        obj(
            &mut out,
            &mut offsets,
            format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {cs} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
                jpeg.len()
            ),
            Some(jpeg),
        );
        obj(&mut out, &mut offsets, format!("<< /Length {} >>", content.len()), Some(content.as_bytes()));
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for o in &offsets {
        out.extend(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1).as_bytes());
    out
}
