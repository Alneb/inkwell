use super::*;
use inkwell_device::FakeScanner;

fn fixtures() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/deskjet2050")
}

fn scanner() -> (Arc<Scanner>, Arc<FakeScanner>) {
    let raw = std::fs::read(fixtures().join("scan-caps.http")).unwrap();
    let caps = inkwell_ledm::ScanCaps::parse(&inkwell_ledm::http::ResponseParser::new().feed(&raw).unwrap().unwrap().text()).unwrap();
    // A gray A4 page at 300 dpi, as the settings below ask for.
    let fake = Arc::new(FakeScanner { piece: 1 << 16, ..FakeScanner::new(2480, 3508, 1) });
    let info = Info {
        make_and_model: "HP Deskjet 2050 J510 series".into(),
        serial: "SN1".into(),
        uuid: "5a4e9be3-4be4-833a-a025-5ea51dc4bf1a".into(),
        ..Default::default()
    };
    (Arc::new(Scanner::new(Arc::new(inkwell_scan::Scanner::new(fake.clone(), caps)), info)), fake)
}

const SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScanSettings xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
<pwg:Version>2.0</pwg:Version><scan:Intent>Document</scan:Intent>
<pwg:ScanRegions><pwg:ScanRegion><pwg:ContentRegionUnits>escl:ThreeHundredthsOfInches</pwg:ContentRegionUnits>
<pwg:Height>3508</pwg:Height><pwg:Width>2480</pwg:Width><pwg:XOffset>0</pwg:XOffset><pwg:YOffset>0</pwg:YOffset></pwg:ScanRegion></pwg:ScanRegions>
<pwg:InputSource>Platen</pwg:InputSource><scan:ColorMode>Grayscale8</scan:ColorMode>
<scan:XResolution>300</scan:XResolution><scan:YResolution>300</scan:YResolution>
<pwg:DocumentFormat>FORMAT</pwg:DocumentFormat></scan:ScanSettings>"#;

#[test]
fn capabilities_from_the_device() {
    let (s, _) = scanner();
    let x = s.capabilities();
    let e = Element::parse(&x).unwrap();
    assert_eq!(e.name, "ScannerCapabilities");
    assert_eq!(e.find("MaxWidth").unwrap().text, "2550");
    assert_eq!(e.find("MaxHeight").unwrap().text, "3508");
    assert!(x.contains("<scan:ColorMode>RGB24</scan:ColorMode>") && x.contains("<scan:ColorMode>Grayscale8</scan:ColorMode>"), "{x}");
    assert!(!x.contains("BlackAndWhite1"));
    for r in [75, 100, 200, 300, 600] {
        assert!(x.contains(&format!("<scan:XResolution>{r}</scan:XResolution>")), "{r}");
    }
    assert!(x.contains("<scan:DocumentFormatExt>application/pdf</scan:DocumentFormatExt>"));
}

#[test]
fn settings_are_checked() {
    let (s, _) = scanner();
    let ok = parse_settings(&SETTINGS.replace("FORMAT", "image/jpeg"), &s.caps).unwrap();
    assert_eq!(ok, Request { color: ScanColor::Gray8, resolution: 300, region: (0, 0, 2480, 3508), format: OutFormat::Jpeg, intent: Intent::Document });
    assert_eq!(ok.settings().cleanup, inkwell_scan::Cleanup::DOCUMENT);
    let photo = parse_settings(&SETTINGS.replace("FORMAT", "image/jpeg").replace(">Document<", ">Photo<"), &s.caps).unwrap();
    assert_eq!((photo.settings().cleanup, photo.settings().transfer), (inkwell_scan::Cleanup::OFF, inkwell_scan::Transfer::Raw));
    for (from, to, why) in [
        ("<scan:XResolution>300", "<scan:XResolution>250", "resolution"),
        ("Grayscale8", "BlackAndWhite1", "colour mode"),
        ("<pwg:InputSource>Platen", "<pwg:InputSource>Feeder", "input source"),
        ("FORMAT", "image/png", "document format"),
        ("<pwg:Width>2480", "<pwg:Width>2", "smaller"),
    ] {
        let e = parse_settings(&SETTINGS.replace(from, to).replace("FORMAT", "image/jpeg"), &s.caps).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    // Regions past the glass are clipped to it.
    let big = parse_settings(
        &SETTINGS.replace("FORMAT", "image/jpeg").replace("<pwg:Width>2480", "<pwg:Width>9999").replace("<pwg:XOffset>0", "<pwg:XOffset>50"),
        &s.caps,
    )
    .unwrap();
    assert_eq!(big.region, (50, 0, 2500, 3508));
}

#[test]
fn scan_jpeg_then_no_more_documents() {
    let (s, fake) = scanner();
    let id = s.create(&SETTINGS.replace("FORMAT", "image/jpeg")).unwrap();
    let doc = s.next_document(&id).unwrap();
    assert_eq!(doc.mime, "image/jpeg");
    assert_eq!(doc.size, Some((2480, 3508, 1)));
    assert!(doc.data.starts_with(&[0xFF, 0xD8]));
    assert_eq!(pdf::jpeg_size(&doc.data), Some((2480, 3508, 1)));
    assert!(matches!(s.next_document(&id), Err(Error::NotFound)));
    assert!(s.image_info(&id).is_ok());
    let sent = fake.posted.lock().unwrap();
    assert!(sent[0].contains("<ColorSpace>Gray</ColorSpace>") && sent[0].contains("<Width>2480</Width>"), "{}", sent[0]);
    assert!(s.status().contains("<pwg:JobState>Completed</pwg:JobState>"));
    assert!(s.status().contains("<pwg:State>Idle</pwg:State>"));
}

#[test]
fn scan_to_pdf() {
    let (s, _) = scanner();
    let id = s.create(&SETTINGS.replace("FORMAT", "application/pdf")).unwrap();
    let doc = s.next_document(&id).unwrap();
    assert_eq!(doc.mime, "application/pdf");
    assert!(doc.data.starts_with(b"%PDF-1.4") && doc.data.ends_with(b"%%EOF\n"));
    // 2480x3508 at 300 dpi is A4: 595.2 x 841.9 pt.
    let text = String::from_utf8_lossy(&doc.data);
    assert!(text.contains("/MediaBox [0 0 595.20 841.92]"), "{}", &text[..400]);
    // Ghostscript reads it, when present.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("s.pdf");
    std::fs::write(&p, &doc.data).unwrap();
    if let Ok(out) = std::process::Command::new("gs")
        .args(["-q", "-dNODISPLAY", "-dNOSAFER", "-c"])
        .arg(format!("({}) (r) file runpdfbegin pdfpagecount = quit", p.display()))
        .output()
    {
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1", "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn one_scan_at_a_time_and_delete() {
    let (s, _) = scanner();
    let a = s.create(&SETTINGS.replace("FORMAT", "image/jpeg")).unwrap();
    // The job stays Processing until its page is taken.
    std::thread::sleep(Duration::from_millis(100));
    assert!(matches!(s.create(&SETTINGS.replace("FORMAT", "image/jpeg")), Err(Error::Busy)));
    s.delete(&a).unwrap();
    assert!(s.status().contains("<pwg:JobState>Canceled</pwg:JobState>"));
    // The canceled scan winds down first (a client retries on 503).
    let t = std::time::Instant::now();
    let b = loop {
        match s.create(&SETTINGS.replace("FORMAT", "image/jpeg")) {
            Err(Error::Busy) if t.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(20)),
            r => break r.unwrap(),
        }
    };
    assert!(s.next_document(&b).is_ok());
    assert!(matches!(s.delete("nope"), Err(Error::NotFound)));
}

#[test]
fn jpeg_sizes() {
    let j = std::fs::read(fixtures().join("scan.jpg")).unwrap();
    assert_eq!(pdf::jpeg_size(&j), Some((2480, 3508, 3)));
    let ours = encode_jpeg(&vec![128u8; 30 * 20 * 3], Frame { width: 30, height: 20, channels: 3 }, 300).unwrap();
    assert_eq!(pdf::jpeg_size(&ours), Some((30, 20, 3)));
    assert_eq!(pdf::jpeg_size(b"nope"), None);
}

#[test]
fn pdf_of_several_pages_opens_in_ghostscript() {
    let f = inkwell_scan::Frame { width: 16, height: 8, channels: 1 };
    let j = crate::encode_jpeg(&[200u8; 128], f, 100).unwrap();
    let pdf = crate::pdf::from_jpegs(&[(&j, (16, 8, 1), 100), (&j, (16, 8, 1), 50)]);
    let s = String::from_utf8_lossy(&pdf);
    assert!(s.contains("/Count 2") && s.contains("/Kids [3 0 R 6 0 R]"), "{s}");
    // The second page is twice the size: the same pixels at half the resolution.
    assert!(s.contains("/MediaBox [0 0 11.52 5.76]") && s.contains("/MediaBox [0 0 23.04 11.52]"));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.pdf");
    std::fs::write(&p, &pdf).unwrap();
    let out = std::process::Command::new("gs")
        .args(["-q", "-dNODISPLAY", "-dNOSAFER", "-c"])
        .arg(format!("({}) (r) file runpdfbegin pdfpagecount = quit", p.display()))
        .output();
    match out {
        Ok(o) => assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "2", "{}", String::from_utf8_lossy(&o.stderr)),
        Err(_) => eprintln!("skipped: no gs"),
    }
}
