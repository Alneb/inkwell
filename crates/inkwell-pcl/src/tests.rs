#![allow(clippy::unusual_byte_groupings)] // command bytes written as T_SS_CC_RRR, the format's fields

use super::*;

const K: Px = [0, 0, 0];

/// A one-page job: width, then rows given as raw Mode 10 bytes (None = `ESC*b#Y` skip of 1).
fn job(width: usize, rows: &[Option<&[u8]>]) -> Vec<u8> {
    let mut v = b"\x1bE\x1b%-12345X@PJL ENTER LANGUAGE=PCL3GUI\n".to_vec();
    v.extend(format!("\x1b*r{width}S\x1b*r1A").bytes());
    for r in rows {
        match r {
            Some(d) => {
                v.extend(format!("\x1b*b{}W", d.len()).bytes());
                v.extend_from_slice(d);
            }
            None => v.extend(b"\x1b*b1Y"),
        }
    }
    v.extend(b"\x1b*rC\x0c\x1bE\x1b%-12345X");
    v
}

fn rows(p: &Page) -> Vec<Vec<Px>> {
    p.rgb.chunks_exact(p.width * 3).map(|r| r.as_chunks::<3>().0.to_vec()).collect()
}

fn one_page(width: usize, r: &[Option<&[u8]>]) -> Vec<Vec<Px>> {
    let j = decode(&job(width, r)).unwrap();
    assert_eq!(j.pages.len(), 1);
    assert_eq!(j.pjl, vec!["@PJL ENTER LANGUAGE=PCL3GUI"]);
    rows(&j.pages[0])
}

#[test]
fn literal_new_pixel_full_and_rest_is_seed() {
    // Literal, new, copy 1, count 1: pixel 1 = 3-byte black (0x000000 >> 1). Pixels 0, 2, 3 stay white.
    let r = one_page(4, &[Some(&[0b0_00_01_000, 0, 0, 0])]);
    assert_eq!(r[0], vec![WHITE, K, WHITE, WHITE]);
}

#[test]
fn full_pixel_keeps_extremes_and_loses_only_blue_lsb() {
    // 0x123457 >> 1 = 0x091A2B; decodes to 12 34 57 (LSB of 0x56 copied from bit 1 = 1).
    let r = one_page(2, &[Some(&[0b0_00_00_000, 0x09, 0x1A, 0x2B])]);
    assert_eq!(r[0][0], [0x12, 0x34, 0x57]);
    let r = one_page(2, &[Some(&[0b0_00_00_000, 0x7F, 0xFF, 0xFF])]);
    assert_eq!(r[0][0], WHITE);
}

#[test]
fn short_delta_from_the_seed_above() {
    // Row 0: pixel 0 = 0x808080. Row 1: delta (+3, -16, -32 → halved -16) from it.
    let d = 0x8000u16 | (3 << 10) | ((-16i16 as u16 & 31) << 5) | (-16i16 as u16 & 31);
    let r = one_page(2, &[Some(&[0, 0x40, 0x40, 0x40]), Some(&[0, (d >> 8) as u8, d as u8])]);
    assert_eq!(r[0][0], [0x80; 3]);
    assert_eq!(r[1][0], [0x83, 0x70, 0x60]);
    assert_eq!(r[1][1], WHITE);
}

#[test]
fn runs_from_each_source() {
    // RLE new black ×3 at 0; then RLE from cached ×2 after a 1-pixel seed copy → 0..3 K, 3 W, 4..6 K.
    let r = one_page(8, &[Some(&[0b1_00_00_001, 0, 0, 0, 0b1_11_01_000])]);
    assert_eq!(r[0], vec![K, K, K, WHITE, K, K, WHITE, WHITE]);
    // West: RLE ×2 at 3 takes pixel 2 of this row.
    let r = one_page(6, &[Some(&[0b0_00_10_000, 0, 0, 0, 0b1_01_00_000])]);
    assert_eq!(r[0], vec![WHITE, WHITE, K, K, K, WHITE]);
    // North-east: row 1 run at 0 takes seed pixel 1 (black from row 0).
    let r = one_page(4, &[Some(&[0b0_00_01_000, 0, 0, 0]), Some(&[0b1_10_00_000])]);
    assert_eq!(r[1], vec![K, K, WHITE, WHITE]);
}

#[test]
fn long_counts_use_vli() {
    // Seed copy 3 + 260 (VLI 255, 5), then a run of 2 + 7 + 300 (VLI 255, 45) new black.
    let w = 3 + 260 + 309 + 1;
    let r = one_page(w, &[Some(&[0b1_00_11_111, 255, 5, 0, 0, 0, 255, 45])]);
    assert!(r[0][..263].iter().all(|&p| p == WHITE));
    assert!(r[0][263..572].iter().all(|&p| p == K));
    assert_eq!(r[0][572], WHITE);
}

#[test]
fn long_literal_spills_counts_between_pixels() {
    // Literal of 270 alternating pixels: count field 7, spill after pixel 8 (255 = 270-8 capped)
    // and after pixel 263 (7 = 270-263).
    let mut d = vec![0b0_00_00_111];
    let px = |i: usize| if i.is_multiple_of(2) { [0u8, 0, 0] } else { [0x3F, 0xFF, 0xFF] };
    for k in 1..=270 {
        d.extend(px(k - 1));
        if k == 8 {
            d.push(255);
        }
        if k == 263 {
            d.push(7);
        }
    }
    let r = one_page(271, &[Some(&d)]);
    for (i, p) in r[0][..270].iter().enumerate() {
        assert_eq!(*p, if i.is_multiple_of(2) { K } else { [0x7F, 0xFF, 0xFF] }, "pixel {i}");
    }
    assert_eq!(r[0][270], WHITE);
}

#[test]
fn skips_are_white_and_reset_the_seed() {
    // Row 0 black at 0; skip 1; row 2 is empty data (seed copy of whole row) → white, not black.
    let r = one_page(2, &[Some(&[0, 0, 0, 0]), None, Some(&[])]);
    assert_eq!(r, vec![vec![K, WHITE], vec![WHITE, WHITE], vec![WHITE, WHITE]]);
    // Without the skip, an empty row repeats the row above.
    let r = one_page(2, &[Some(&[0, 0, 0, 0]), Some(&[])]);
    assert_eq!(r[1], vec![K, WHITE]);
}

#[test]
fn malformed_rows_are_errors() {
    assert!(matches!(decode(&job(2, &[Some(&[0b1_00_00_111])])), Err(Error::Row { row: 0, .. })));
    assert!(matches!(decode(&job(2, &[Some(&[0b0_00_00_000, 0])])), Err(Error::Row { .. })));
    assert!(matches!(decode(&job(2, &[Some(&[0b0_01_00_000])])), Err(Error::Row { .. })), "west at row start");
    assert!(matches!(decode(b"\x1b*b1W\x00"), Err(Error::NoWidth(0))));
}

/// A job CUPS sent a real printer (Normal, 300 dpi): setup commands and one page.
#[test]
fn real_hpcups_job_from_cups() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/data/mono.pcl");
    let Ok(data) = std::fs::read(path) else {
        eprintln!("skipped: {path} missing");
        return;
    };
    let j = decode(&data).unwrap();
    assert_eq!(j.pages.len(), 1);
    let p = &j.pages[0];
    eprintln!("{}x{} {:?}", p.width, p.height, p.resolution);
    assert_eq!((p.width, p.resolution), (4810, Some((600, 300))), "Normal: 600x300 dpi, printable width in pixels");
    assert!(j.commands.iter().any(|(c, v, _)| c == "&lA" && v == "26"), "A4");
    assert!(j.pjl.iter().any(|l| l.contains("JOB")));
    let ink = p.gray().iter().filter(|&&g| g < 128).count();
    assert!(ink > 10_000, "text is there: {ink} dark pixels");
}
