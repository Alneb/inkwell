use super::*;

use inkwell_device::FakeScanner;

fn raw_device(width: u32, height: u32, channels: u32, pad: u32, send_lines: u32) -> FakeScanner {
    FakeScanner { pad, send_lines, piece: 777, ..FakeScanner::new(width, height, channels) }
}

fn caps() -> ScanCaps {
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/deskjet2050/scan-caps.http")).unwrap();
    let r = inkwell_ledm::http::ResponseParser::new().feed(&raw).unwrap().unwrap();
    ScanCaps::parse(&r.text()).unwrap()
}

#[derive(Default)]
struct Collect {
    frame: Option<Frame>,
    data: Vec<u8>,
    calls: usize,
}

impl Sink for Collect {
    fn frame(&mut self, f: Frame) {
        assert!(self.frame.is_none() && self.data.is_empty());
        self.frame = Some(f);
    }
    fn lines(&mut self, d: &[u8]) {
        let f = self.frame.expect("frame first");
        assert_eq!(d.len() % f.bytes_per_line(), 0, "whole lines");
        self.data.extend_from_slice(d);
        self.calls += 1;
    }
}

/// At 75 dpi a pixel is 4 units of 1/300 inch: asks for exactly `width` × `height`.
fn settings(color: ScanColor, width: u32, height: u32) -> Settings {
    Settings { color, resolution: 75, region: (0, 0, width * 4, height * 4), transfer: Transfer::Raw, cleanup: Cleanup::OFF }
}

fn a4(color: ScanColor) -> Settings {
    Settings { region: (0, 0, 2550, 3508), ..settings(color, 0, 0) }
}

#[test]
fn raw_lines_arrive_whole_without_the_padding() {
    let dev = Arc::new(raw_device(40, 30, 3, 3, 30));
    let sc = Scanner::new(dev.clone(), caps());
    let mut out = Collect::default();
    let f = sc.scan(&settings(ScanColor::Color8, 40, 30), &|| false, &mut out).unwrap();
    assert_eq!(f, Frame { width: 40, height: 30, channels: 3 });
    assert_eq!(out.data.len(), 40 * 30 * 3);
    assert_eq!(out.data[(5 * 40 + 9) * 3 + 1], dev.pixel(9, 5, 1));
    let posted = dev.posted.lock().unwrap();
    assert!(posted[0].contains("<Format>Raw</Format>") && posted[0].contains("<XResolution>75</XResolution>"));
}

#[test]
fn a_short_page_is_padded_to_the_promised_height() {
    let dev = Arc::new(raw_device(20, 50, 1, 0, 44));
    let sc = Scanner::new(dev, caps());
    let mut out = Collect::default();
    sc.scan(&settings(ScanColor::Gray8, 20, 50), &|| false, &mut out).unwrap();
    assert_eq!(out.data.len(), 20 * 50);
    assert!(out.data[20 * 44..].iter().all(|&v| v == 255));
}

#[test]
fn settings_are_checked_and_one_scan_runs_at_a_time() {
    let dev = Arc::new(raw_device(8, 8, 1, 0, 8));
    let sc = Scanner::new(dev, caps());
    let bad = Settings { resolution: 123, ..a4(ScanColor::Gray8) };
    assert!(matches!(sc.check(&bad), Err(Error::Invalid(_))));
    let clipped = sc.check(&Settings { region: (2500, 0, 9999, 9999), ..a4(ScanColor::Gray8) }).unwrap();
    assert_eq!(clipped.region, (2500, 0, 50, 3508));
    let _g = sc.busy.lock().unwrap();
    assert!(sc.is_busy());
    assert!(matches!(sc.scan(&a4(ScanColor::Gray8), &|| false, &mut Collect::default()), Err(Error::Busy)));
}

#[test]
fn expected_frame_follows_the_resolution() {
    let s = Settings { resolution: 600, ..a4(ScanColor::Color8) };
    assert_eq!(Frame::expected(&s), Frame { width: 5100, height: 7016, channels: 3 });
    assert_eq!(Frame::expected(&s).bytes_per_line(), 15300);
}

#[test]
fn lines_go_out_while_the_page_still_arrives() {
    struct Timed(Instant, Vec<(Duration, usize)>);
    impl Sink for Timed {
        fn frame(&mut self, _: Frame) {}
        fn lines(&mut self, d: &[u8]) {
            self.1.push((self.0.elapsed(), d.len()));
        }
    }
    let dev = Arc::new(FakeScanner { piece: 64, delay: Duration::from_millis(2), ..FakeScanner::new(64, 400, 1) });
    let sc = Scanner::new(dev, caps());
    for cleanup in [Cleanup::OFF, Cleanup::LIVE] {
        let mut t = Timed(Instant::now(), Vec::new());
        sc.scan(&Settings { cleanup, resolution: 300, region: (0, 0, 64, 400), ..a4(ScanColor::Gray8) }, &|| false, &mut t).unwrap();
        let total = t.0.elapsed();
        assert!(t.1.len() > 10, "{cleanup:?}: {} deliveries", t.1.len());
        assert!(t.1[0].0 < total * 4 / 5, "{cleanup:?}: first lines at {:?} of {total:?}", t.1[0].0);
    }
}

#[test]
fn the_crop_delivers_the_whole_page_at_the_end_in_its_own_size() {
    #[derive(Default)]
    struct Got(Option<Frame>, usize, usize);
    impl Sink for Got {
        fn frame(&mut self, f: Frame) {
            assert!(self.0.is_none(), "one frame");
            self.0 = Some(f);
        }
        fn lines(&mut self, d: &[u8]) {
            self.1 += 1;
            self.2 += d.len();
        }
    }
    // The fake page has no item on it: a page, delivered whole, in one piece.
    let dev = Arc::new(FakeScanner { piece: 64, ..FakeScanner::new(64, 400, 1) });
    let sc = Scanner::new(dev, caps());
    let mut g = Got::default();
    let s = Settings { cleanup: Cleanup::DOCUMENT, resolution: 300, region: (0, 0, 64, 400), ..a4(ScanColor::Gray8) };
    let f = sc.scan(&s, &|| false, &mut g).unwrap();
    assert_eq!((g.0, g.1, g.2), (Some(f), 1, f.bytes_per_line() * f.height as usize));
}
