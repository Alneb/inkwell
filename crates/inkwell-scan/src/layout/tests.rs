use super::*;

const DPI: u32 = 150;
const LID: [u8; 3] = [248, 249, 246];

fn mm(v: f32) -> f32 {
    v / 25.4 * DPI as f32
}

/// A page of `w_mm` × `h_mm` showing the lid.
fn glass(w_mm: f32, h_mm: f32) -> (Frame, Vec<u8>) {
    let f = Frame { width: mm(w_mm) as u32, height: mm(h_mm) as u32, channels: 3 };
    let data = LID.repeat((f.width * f.height) as usize);
    (f, data)
}

/// Paints where `inside(a, b)` holds, (a, b) being mm from the rectangle's corner (x, y) along
/// its sides, turned by `deg`.
fn paint(f: Frame, d: &mut [u8], (x, y): (f32, f32), deg: f32, (rw, rh): (f32, f32), px: impl Fn(f32, f32) -> Option<[u8; 3]>) {
    let (s, c) = deg.to_radians().sin_cos();
    for py in 0..f.height {
        for qx in 0..f.width {
            let (dx, dy) = (qx as f32 / mm(1.0) - x, py as f32 / mm(1.0) - y);
            let (a, b) = (dx * c + dy * s, -dx * s + dy * c);
            if (0.0..rw).contains(&a)
                && (0.0..rh).contains(&b)
                && let Some(p) = px(a, b)
            {
                let i = ((py * f.width + qx) * 3) as usize;
                d[i..i + 3].copy_from_slice(&p);
            }
        }
    }
}

/// Lines of "text": dashes 2 mm tall, 6 mm apart, broken into words.
fn text(a: f32, b: f32) -> bool {
    b % 6.0 < 2.0 && a % 9.0 < 7.0
}

fn card(a: f32, b: f32) -> Option<[u8; 3]> {
    Some(if (8.0..60.0).contains(&a) && (10.0..40.0).contains(&b) && text(a, b) { [20, 20, 20] } else { [150, 160, 170] })
}

fn deg(r: &Rect) -> f32 {
    r.angle.to_degrees()
}

fn size_mm(r: &Rect) -> (f32, f32) {
    let (a, b) = r.size();
    (a / mm(1.0), b / mm(1.0))
}

fn near(v: f32, want: f32, tol: f32) -> bool {
    (v - want).abs() <= tol
}

#[test]
fn a_tilted_card_is_found_cut_out_and_straightened() {
    let (f, mut d) = glass(150.0, 200.0);
    paint(f, &mut d, (40.0, 60.0), 6.0, (85.6, 54.0), card);
    let Layout::Items(items) = detect(&d, f, DPI) else { panic!("no item") };
    assert_eq!(items.len(), 1);
    assert!(near(deg(&items[0]), 6.0, 0.4), "angle {}", deg(&items[0]));
    let (w, h) = size_mm(&items[0]);
    assert!(near(w, 85.6, 1.5) && near(h, 54.0, 1.5), "{w} × {h} mm");
    let (out, px, _) = smart_edges(d, f, DPI);
    assert!(near(out.width as f32 / mm(1.0), 87.6, 2.0) && near(out.height as f32 / mm(1.0), 56.0, 2.0), "{out:?}");
    // Straight: the card's top edge is level, so a row a little under it is card all along.
    let row = mm(1.0 + 3.0) as usize;
    let grey = (mm(4.0) as usize..out.width as usize - mm(4.0) as usize).filter(|&x| px[(row * out.width as usize + x) * 3] < 200).count();
    assert!(grey as f32 > 0.97 * (out.width as f32 - 2.0 * mm(4.0)), "{grey}");
}

#[test]
fn white_paper_on_the_lid_is_found_by_its_shadow_on_two_sides() {
    // A white sleeve: a shadow line on its left and bottom edges only, print inside.
    let (f, mut d) = glass(200.0, 250.0);
    paint(f, &mut d, (50.0, 60.0), -12.0, (110.0, 120.0), |a, b| {
        Some(if a < 0.8 || b > 119.2 {
            [205, 206, 204]
        } else if (20.0..90.0).contains(&a) && (30.0..100.0).contains(&b) && text(a, b) {
            [40, 40, 40]
        } else {
            [252, 252, 250]
        })
    });
    let Layout::Items(items) = detect(&d, f, DPI) else { panic!("no item") };
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(near(deg(&items[0]), -12.0, 0.4), "angle {}", deg(&items[0]));
    let (w, h) = size_mm(&items[0]);
    assert!(near(w, 110.0, 2.0) && near(h, 120.0, 2.0), "{w} × {h} mm");
}

#[test]
fn a_page_of_text_with_a_picture_stays_a_page() {
    // The picture is item-like (a dark rectangle), but there is text around it.
    let (f, mut d) = glass(210.0, 297.0);
    paint(f, &mut d, (20.0, 20.0), 0.0, (170.0, 100.0), |a, b| text(a, b).then_some([30, 30, 30]));
    paint(f, &mut d, (20.0, 140.0), 0.0, (70.0, 20.0), |_, _| Some([25, 25, 25]));
    assert_eq!(detect(&d, f, DPI), Layout::Page);
    let (out, px, _) = smart_edges(d.clone(), f, DPI);
    assert_eq!((out, px), (f, d));
}

#[test]
fn blank_dark_and_photo_pages_stay_pages() {
    let (f, d) = glass(100.0, 120.0);
    assert_eq!(detect(&d, f, DPI), Layout::Page);
    let dark = vec![40u8; d.len()];
    assert_eq!(detect(&dark, f, DPI), Layout::Page);
    let photo: Vec<u8> = (0..d.len()).map(|i| (i * 7 % 251) as u8).collect();
    assert_eq!(detect(&photo, f, DPI), Layout::Page);
}

#[test]
fn dust_does_not_spoil_an_item() {
    let (f, mut d) = glass(150.0, 200.0);
    paint(f, &mut d, (40.0, 60.0), 3.0, (85.6, 54.0), card);
    for (x, y) in [(10.0, 150.0), (120.0, 20.0), (100.0, 180.0)] {
        paint(f, &mut d, (x, y), 0.0, (0.6, 0.6), |_, _| Some([60, 60, 60]));
    }
    assert!(matches!(detect(&d, f, DPI), Layout::Items(v) if v.len() == 1));
}

#[test]
fn two_items_leave_the_page_whole() {
    let (f, mut d) = glass(200.0, 250.0);
    paint(f, &mut d, (20.0, 20.0), 0.0, (85.6, 54.0), card);
    paint(f, &mut d, (90.0, 150.0), 8.0, (85.6, 54.0), card);
    let Layout::Items(items) = detect(&d, f, DPI) else { panic!("no item") };
    assert_eq!(items.len(), 2);
    // The whole glass is kept: several items are never cut to the area they share.
    let (out, _, _) = smart_edges(d, f, DPI);
    assert_eq!((out.width, out.height), (f.width, f.height));
}

#[test]
fn a_card_in_the_corner_reaches_the_glass_edges() {
    // The card's top and left edges lie in the strip at the glass edge that is not looked at.
    let (f, mut d) = glass(150.0, 200.0);
    paint(f, &mut d, (0.0, 0.0), 0.0, (85.6, 54.0), card);
    let Layout::Items(items) = detect(&d, f, DPI) else { panic!("no item") };
    let [[x, y], ..] = items[0].corners();
    assert!(x <= 0.5 && y <= 0.5, "corner at {x}, {y}");
    let (out, _, _) = smart_edges(d, f, DPI);
    assert!(near(out.width as f32 / mm(1.0), 86.6, 1.5) && near(out.height as f32 / mm(1.0), 55.0, 1.5), "{out:?}");
}
