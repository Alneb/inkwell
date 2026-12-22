//! Runs the live cleanup over a raw page: `clean IN.raw WIDTH HEIGHT CHANNELS DPI OUT.pnm`.
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let [_, inp, w, h, ch, dpi, out] = &a[..] else { panic!("usage: clean IN.raw W H CH DPI OUT.pnm") };
    let (w, h, ch, dpi): (u32, u32, u8, u32) = (w.parse().unwrap(), h.parse().unwrap(), ch.parse().unwrap(), dpi.parse().unwrap());
    let data = std::fs::read(inp).unwrap();
    let t = std::time::Instant::now();
    let mut c = inkwell_scan::clean::Cleaner::new(w, h, ch, dpi, inkwell_scan::Cleanup::DOCUMENT);
    let mut o = Vec::new();
    for chunk in data.chunks(w as usize * ch as usize * 37) {
        c.push(chunk, &mut |b| o.extend_from_slice(b));
    }
    c.finish(&mut |b| o.extend_from_slice(b));
    eprintln!("{:?} in {:?}", c.calibration(), t.elapsed());
    let mut f = std::fs::File::create(out).unwrap();
    write!(f, "P{}\n{w} {h}\n255\n", if ch == 3 { 6 } else { 5 }).unwrap();
    f.write_all(&o).unwrap();
}
