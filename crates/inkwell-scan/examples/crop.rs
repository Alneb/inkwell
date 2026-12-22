//! Runs the cleanup and the smart edges over a scanned page: `crop IN.pnm DPI OUT.pnm`.
use std::io::Write;

use inkwell_scan::{Cleanup, Frame};

fn read_pnm(b: &[u8]) -> (Frame, Vec<u8>) {
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i] == b'#' {
            while b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let s = i;
        while !b[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(&b[s..i]).unwrap().to_string());
    }
    let ch = if fields[0] == "P6" { 3 } else { 1 };
    let frame = Frame { width: fields[1].parse().unwrap(), height: fields[2].parse().unwrap(), channels: ch };
    (frame, b[i + 1..].to_vec())
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let [_, inp, dpi, out] = &a[..] else { panic!("usage: crop IN.pnm DPI OUT.pnm") };
    let dpi: u32 = dpi.parse().unwrap();
    let (frame, data) = read_pnm(&std::fs::read(inp).unwrap());
    let t = std::time::Instant::now();
    let mut c = inkwell_scan::clean::Cleaner::new(frame.width, frame.height, frame.channels, dpi, Cleanup::DOCUMENT);
    let mut cleaned = Vec::new();
    c.push(&data, &mut |b| cleaned.extend_from_slice(b));
    c.finish(&mut |b| cleaned.extend_from_slice(b));
    let t1 = t.elapsed();
    let (f, o, layout) = inkwell_scan::layout::smart_edges(cleaned, frame, dpi);
    eprintln!("clean {t1:?}, edges {:?}: {layout:?} -> {f:?}", t.elapsed() - t1);
    let mut file = std::fs::File::create(out).unwrap();
    write!(file, "P{}\n{} {}\n255\n", if f.channels == 3 { 6 } else { 5 }, f.width, f.height).unwrap();
    file.write_all(&o).unwrap();
}
