//! Requests go through the real codec both ways: built with the `ipp` crate, serialized, parsed
//! by [`handle_stream`], and the reply parsed back.

use super::*;
use ipp::payload::IppPayload;
use std::io::{Cursor, Write};

const PPD: &str = "/usr/share/ppd/HP/hp-deskjet_2050_j510_series.ppd.gz";
const URI: &str = "ipp://localhost:8631/ipp/print";

fn cfg() -> IppConfig {
    serde_json::from_value(serde_json::json!({
        "name": "Deskjet",
        "listen": "127.0.0.1:8631",
        "color_modes": { "monochrome": { "ColorModel": "KGray" }, "color": { "ColorModel": "RGB" } },
        "qualities": { "3": { "OutputMode": "FastDraft" }, "4": { "OutputMode": "Normal" }, "5": { "OutputMode": "Best" } },
        "media_types": { "stationery": { "MediaType": "Plain" }, "photographic": { "MediaType": "Photo" } },
        "max_document_bytes": 1000000
    }))
    .unwrap()
}

fn printer() -> Option<(tempfile::TempDir, Printer)> {
    if !std::path::Path::new(PPD).exists() {
        eprintln!("skipped: HPLIP PPD missing");
        return None;
    }
    let ppd = inkwell_ppd::Ppd::open(std::path::Path::new(PPD)).unwrap();
    let defaults: BTreeMap<String, String> = [("PageSize", "A4"), ("OutputMode", "Best"), ("ColorModel", "KGray"), ("MediaType", "Plain")]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    let st = Static::new(&ppd, "MFG:HP;MDL:Deskjet 2050 J510 series;CMD:PCL;SN:CN00TEST000001;", None, defaults).unwrap();
    let d = tempfile::tempdir().unwrap();
    let p = Printer { cfg: cfg(), st, live: Default::default(), spool_dir: d.path().join("spool") };
    Some((d, p))
}

fn req(op: Operation) -> IppRequestResponse {
    let mut r = IppRequestResponse::new(IppVersion::v2_0(), op, Some(URI.parse().unwrap())).unwrap();
    r.attributes_mut().add(DelimiterTag::OperationAttributes, IppAttribute::with_name("requesting-user-name", name("alice")).unwrap());
    r
}

fn op(r: &mut IppRequestResponse, n: &str, v: IppValue) {
    r.attributes_mut().add(DelimiterTag::OperationAttributes, IppAttribute::with_name(n, v).unwrap());
}
fn job(r: &mut IppRequestResponse, n: &str, v: IppValue) {
    r.attributes_mut().add(DelimiterTag::JobAttributes, IppAttribute::with_name(n, v).unwrap());
}

fn send(p: &Printer, r: IppRequestResponse) -> IppRequestResponse {
    let origin = Origin { host: "localhost:8631".into(), tls: false };
    let bytes = handle_stream(p, r.into_read(), &origin);
    ipp::parser::IppParser::new(ipp::reader::IppReader::new(Cursor::new(bytes))).parse().unwrap()
}

fn status(r: &IppRequestResponse) -> u16 {
    r.header().operation_or_status as u16
}

fn get<'a>(r: &'a IppRequestResponse, tag: DelimiterTag, n: &str) -> Option<&'a IppValue> {
    r.attributes().groups_of(tag).flat_map(|g| g.attributes()).find(|a| a.name().as_str() == n).map(|a| a.value())
}

const PDF: &[u8] = b"%PDF-1.4\n% inkwell test document\n";

#[test]
fn printer_attributes_from_ppd_and_config() {
    let Some((_d, p)) = printer() else { return };
    let r = send(&p, req(Operation::GetPrinterAttributes));
    assert_eq!(status(&r), 0);
    let pa = DelimiterTag::PrinterAttributes;
    assert_eq!(get(&r, pa, "printer-name").unwrap().to_string(), "Deskjet");
    assert_eq!(get(&r, pa, "printer-make-and-model").unwrap().to_string(), "HP Deskjet 2050 J510 series");
    assert_eq!(get(&r, pa, "printer-uri-supported").unwrap().to_string(), URI);
    assert_eq!(get(&r, pa, "media-default").unwrap().to_string(), "iso_a4_210x297mm");
    assert_eq!(get(&r, pa, "print-quality-default").unwrap(), &enm(5), "Best is the host default, read back through the map");
    assert_eq!(get(&r, pa, "print-color-mode-default").unwrap().to_string(), "monochrome");
    assert_eq!(get(&r, pa, "media-type-supported").unwrap(), &kws(&["photographic", "stationery"]));
    let uuid = get(&r, pa, "printer-uuid").unwrap().to_string();
    assert!(uuid.starts_with("urn:uuid:") && uuid.len() == 45, "{uuid}");
    let formats = get(&r, pa, "document-format-supported").unwrap().to_string();
    assert!(formats.contains("image/pwg-raster") && formats.contains("image/jpeg") && formats.contains("application/pdf"));
    let IppValue::Array(db) = get(&r, pa, "media-col-database").unwrap() else { panic!() };
    assert!(db.len() > 10);
    assert_eq!(member(member(&db[0], "media-size").unwrap(), "x-dimension"), Some(&int(10160)), "4x6 in first, as in the PPD");
    assert_eq!(member(&db[0], "media-bottom-margin"), Some(&int(1448)), "HWMargins bottom 41.04 pt");

    // requested-attributes narrows the reply; groups expand.
    let mut q = req(Operation::GetPrinterAttributes);
    op(&mut q, "requested-attributes", kws(&["printer-state", "media-col-database"]));
    let r = send(&p, q);
    let names: Vec<String> = r.attributes().groups_of(pa).flat_map(|g| g.attributes()).map(|a| a.name().to_string()).collect();
    assert_eq!(names, vec!["printer-state", "media-col-database"]);
    let mut q = req(Operation::GetPrinterAttributes);
    op(&mut q, "requested-attributes", kw("job-template"));
    let r = send(&p, q);
    assert!(get(&r, pa, "copies-supported").is_some() && get(&r, pa, "printer-name").is_none());
}

#[test]
fn print_job_queues_the_decompressed_document_with_mapped_options() {
    let Some((_d, p)) = printer() else { return };
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(PDF).unwrap();
    let mut q = req(Operation::PrintJob);
    op(&mut q, "job-name", name("report"));
    op(&mut q, "document-format", mime("application/pdf"));
    op(&mut q, "compression", kw("gzip"));
    job(&mut q, "media", kw("na_letter_8.5x11in"));
    job(&mut q, "print-quality", enm(4));
    job(&mut q, "print-color-mode", kw("color"));
    job(&mut q, "copies", int(2));
    *q.payload_mut() = IppPayload::new(Cursor::new(gz.finish().unwrap()));
    let r = send(&p, q);
    assert_eq!(status(&r), 0, "{:?}", get(&r, DelimiterTag::OperationAttributes, "status-message"));
    let ja = DelimiterTag::JobAttributes;
    let id = as_int(get(&r, ja, "job-id").unwrap()).unwrap() as i64;
    assert_eq!(get(&r, ja, "job-uri").unwrap().to_string(), format!("{URI}/{id}"));
    assert_eq!(get(&r, ja, "job-state").unwrap(), &enm(3));

    let spool = Spool::open(&p.spool_dir).unwrap();
    let j = spool.get(id).unwrap();
    assert_eq!((j.user.as_str(), j.title.as_str(), j.copies), ("alice", "report", 2));
    let opts: BTreeMap<_, _> = j.options.iter().cloned().collect();
    assert_eq!(opts.get("PageSize").map(String::as_str), Some("Letter"));
    assert_eq!(opts.get("OutputMode").map(String::as_str), Some("Normal"));
    assert_eq!(opts.get("ColorModel").map(String::as_str), Some("RGB"));
    assert_eq!(std::fs::read(spool.document(id)).unwrap(), PDF, "stored decompressed");
}

#[test]
fn unsupported_values_are_reported_or_refused_with_fidelity() {
    let Some((_d, p)) = printer() else { return };
    let mut q = req(Operation::ValidateJob);
    job(&mut q, "sides", kw("two-sided-long-edge"));
    job(&mut q, "media", kw("iso_a3_297x420mm"));
    let r = send(&p, q);
    assert_eq!(status(&r), 0x0001);
    let un = DelimiterTag::UnsupportedAttributes;
    assert_eq!(get(&r, un, "sides").unwrap().to_string(), "two-sided-long-edge");
    assert!(get(&r, un, "media").is_some());

    let mut q = req(Operation::ValidateJob);
    op(&mut q, "ipp-attribute-fidelity", boolean(true));
    job(&mut q, "sides", kw("two-sided-long-edge"));
    assert_eq!(status(&send(&p, q)), 0x040B);

    let mut q = req(Operation::ValidateJob);
    op(&mut q, "document-format", mime("application/vnd.ms-excel"));
    assert_eq!(status(&send(&p, q)), 0x040A);
    let mut q = req(Operation::ValidateJob);
    op(&mut q, "compression", kw("compress"));
    assert_eq!(status(&send(&p, q)), 0x040F);
}

#[test]
fn create_send_get_cancel() {
    let Some((_d, p)) = printer() else { return };
    let mut q = req(Operation::CreateJob);
    op(&mut q, "job-name", name("two-step"));
    job(
        &mut q,
        "media-col",
        col(vec![("media-size", col(vec![("x-dimension", int(21000)), ("y-dimension", int(29700))])), ("media-type", kw("photographic"))]),
    );
    let r = send(&p, q);
    assert_eq!(status(&r), 0);
    let id = as_int(get(&r, DelimiterTag::JobAttributes, "job-id").unwrap()).unwrap();
    assert_eq!(get(&r, DelimiterTag::JobAttributes, "job-state-reasons").unwrap().to_string(), "job-incoming");

    let mut q = req(Operation::SendDocument);
    op(&mut q, "job-id", int(id));
    op(&mut q, "last-document", boolean(true));
    op(&mut q, "document-format", mime("application/pdf"));
    *q.payload_mut() = IppPayload::new(Cursor::new(PDF.to_vec()));
    let r = send(&p, q);
    assert_eq!(status(&r), 0, "{:?}", get(&r, DelimiterTag::OperationAttributes, "status-message"));

    let spool = Spool::open(&p.spool_dir).unwrap();
    let j = spool.get(id as i64).unwrap();
    assert!(!j.incoming);
    let opts: BTreeMap<_, _> = j.options.iter().cloned().collect();
    assert_eq!((opts["PageSize"].as_str(), opts["MediaType"].as_str()), ("A4", "Photo"));

    // A second document is refused: one document per job.
    let mut q = req(Operation::SendDocument);
    op(&mut q, "job-id", int(id));
    op(&mut q, "last-document", boolean(true));
    *q.payload_mut() = IppPayload::new(Cursor::new(PDF.to_vec()));
    assert_eq!(status(&send(&p, q)), 0x0509);

    let mut q = req(Operation::GetJobAttributes);
    op(&mut q, "job-id", int(id));
    let r = send(&p, q);
    assert_eq!(get(&r, DelimiterTag::JobAttributes, "job-state").unwrap(), &enm(3));
    assert_eq!(get(&r, DelimiterTag::JobAttributes, "document-format").unwrap().to_string(), "application/pdf");
    assert_eq!(get(&r, DelimiterTag::JobAttributes, "job-originating-user-name").unwrap().to_string(), "alice");

    let mut q = req(Operation::GetJobs);
    op(&mut q, "which-jobs", kw("not-completed"));
    op(&mut q, "requested-attributes", kws(&["job-id", "job-state"]));
    let r = send(&p, q);
    assert_eq!(r.attributes().groups_of(DelimiterTag::JobAttributes).count(), 1);

    let mut q = req(Operation::CancelJob);
    op(&mut q, "job-id", int(id));
    assert_eq!(status(&send(&p, q)), 0);
    let mut q = req(Operation::CancelJob);
    op(&mut q, "job-id", int(id));
    assert_eq!(status(&send(&p, q)), 0x0404, "already canceled");
    let mut q = req(Operation::GetJobs);
    op(&mut q, "which-jobs", kw("completed"));
    let r = send(&p, q);
    assert_eq!(r.attributes().groups_of(DelimiterTag::JobAttributes).count(), 1);
    let mut q = req(Operation::GetJobAttributes);
    op(&mut q, "job-id", int(999));
    assert_eq!(status(&send(&p, q)), 0x0406);
}

#[test]
fn close_without_document_and_cancel_my_jobs() {
    let Some((_d, p)) = printer() else { return };
    let r = send(&p, req(Operation::CreateJob));
    let a = as_int(get(&r, DelimiterTag::JobAttributes, "job-id").unwrap()).unwrap();
    let mut q = req(Operation::CloseJob);
    op(&mut q, "job-id", int(a));
    let r = send(&p, q);
    assert_eq!(status(&r), 0);
    assert_eq!(get(&r, DelimiterTag::JobAttributes, "job-state").unwrap(), &enm(7));

    let r = send(&p, req(Operation::CreateJob));
    let b = as_int(get(&r, DelimiterTag::JobAttributes, "job-id").unwrap()).unwrap();
    assert_eq!(status(&send(&p, req(Operation::CancelMyJobs))), 0);
    assert_eq!(Spool::open(&p.spool_dir).unwrap().get(b as i64).unwrap().state, State::Canceled);
}

#[test]
fn malformed_requests() {
    let Some((_d, p)) = printer() else { return };
    // No printer-uri.
    let r = IppRequestResponse::new(IppVersion::v2_0(), Operation::GetPrinterAttributes, None).unwrap();
    assert_eq!(status(&send(&p, r)), 0x0400);
    // IPP/3.0.
    let mut r = req(Operation::GetPrinterAttributes);
    r.header_mut().version = IppVersion(0x0300);
    assert_eq!(status(&send(&p, r)), 0x0503);
    // Unknown operation.
    let mut r = req(Operation::GetPrinterAttributes);
    r.header_mut().operation_or_status = 0x0010; // Pause-Printer
    assert_eq!(status(&send(&p, r)), 0x0501);
    // Garbage.
    let origin = Origin { host: "x".into(), tls: false };
    let bytes = handle_stream(&p, Cursor::new(b"GET / HTTP/1.1".to_vec()), &origin);
    assert_eq!(u16::from_be_bytes([bytes[2], bytes[3]]), 0x0400);
    // Document too large.
    let mut q = req(Operation::PrintJob);
    *q.payload_mut() = IppPayload::new(Cursor::new(vec![b'x'; 1_000_001]));
    assert_eq!(status(&send(&p, q)), 0x0408);
}

#[test]
fn uuid_is_stable_and_well_formed() {
    let a = uuid_from("inkwell:CN00TEST000001:x");
    assert_eq!(a, uuid_from("inkwell:CN00TEST000001:x"));
    assert_ne!(a, uuid_from("inkwell:other:x"));
    assert_eq!(a.len(), 36);
    assert_eq!(&a[14..15], "8", "version nibble");
}

#[test]
fn datetime_is_utc_civil() {
    let d = datetime(1797726254); // 2026-12-20T00:24:14Z
    assert_eq!((d.year, d.month, d.day, d.hour, d.minutes, d.seconds), (2026, 12, 20, 0, 24, 14));
    let d = datetime(951782400); // 2000-02-29T00:00:00Z
    assert_eq!((d.year, d.month, d.day), (2000, 2, 29));
}

#[test]
fn shared_quality_mapping_reports_the_highest_default() {
    use crate::attrs::default_of;
    let best: BTreeMap<String, String> = [("OutputMode".to_string(), "Best".to_string())].into();
    let map: BTreeMap<String, BTreeMap<String, String>> =
        [("3".to_string(), [("OutputMode".to_string(), "Normal".to_string())].into()), ("4".to_string(), best.clone()), ("5".to_string(), best.clone())].into();
    assert_eq!(default_of(&map, &best), Some("5"));
}

#[test]
fn two_sided_by_hand_holds_and_releases() {
    let Some((_d, mut p)) = printer() else { return };
    p.st.two_sided = true;
    let mut q = req(Operation::GetPrinterAttributes);
    op(&mut q, "requested-attributes", kws(&["sides-supported", "operations-supported"]));
    let r = send(&p, q);
    assert!(get(&r, DelimiterTag::PrinterAttributes, "sides-supported").unwrap().to_string().contains("two-sided-short-edge"));
    let mut q = req(Operation::PrintJob);
    op(&mut q, "document-format", mime("application/pdf"));
    job(&mut q, "sides", kw("two-sided-long-edge"));
    *q.payload_mut() = IppPayload::new(Cursor::new(PDF.to_vec()));
    let r = send(&p, q);
    assert_eq!(status(&r), 0, "{:?}", get(&r, DelimiterTag::OperationAttributes, "status-message"));
    let id = as_int(get(&r, DelimiterTag::JobAttributes, "job-id").unwrap()).unwrap();
    let release = |p: &Printer| {
        let mut q = req(Operation::ReleaseJob);
        op(&mut q, "job-id", int(id));
        status(&send(p, q))
    };
    assert_eq!(release(&p), 0x0404, "not held while pending");

    let mut spool = Spool::open(&p.spool_dir).unwrap();
    assert_eq!(spool.get(id as i64).unwrap().attrs["sides"], "two-sided-long-edge");
    spool.claim_next().unwrap();
    spool.set_held(id as i64, Some("turn the stack over")).unwrap();
    let mut q = req(Operation::GetJobAttributes);
    op(&mut q, "job-id", int(id));
    let r = send(&p, q);
    let ja = DelimiterTag::JobAttributes;
    assert_eq!(get(&r, ja, "job-state").unwrap(), &enm(6));
    assert_eq!(get(&r, ja, "job-state-reasons").unwrap().to_string(), "job-suspended-by-system");
    assert_eq!(get(&r, ja, "job-state-message").unwrap().to_string(), "turn the stack over");
    assert_eq!(get(&r, ja, "sides").unwrap().to_string(), "two-sided-long-edge");
    assert_eq!(release(&p), 0);
    assert!(spool.release_requested(id as i64).unwrap());
}

#[test]
fn web_choices_map_like_ipp() {
    let Some((_d, p)) = printer() else { return };
    let c = Choices {
        copies: Some(2),
        media: Some("iso_a5_148x210mm".into()),
        media_type: Some("photographic".into()),
        color_mode: Some("color".into()),
        quality: Some(3),
        page_ranges: Some("1-3, 5".into()),
        ..Default::default()
    };
    let t = p.template_for(&c, "doc.pdf").unwrap();
    assert_eq!(t.copies, 2);
    for want in [("PageSize", "A5"), ("MediaType", "Photo"), ("ColorModel", "RGB"), ("OutputMode", "FastDraft")] {
        assert!(t.options.iter().any(|(a, b)| (a.as_str(), b.as_str()) == want), "{want:?} missing from {:?}", t.options);
    }
    assert_eq!(t.attrs.get("page-ranges").and_then(|v| v.as_str()), Some("1-3,5"));
    assert_eq!(t.attrs.get("job-name").and_then(|v| v.as_str()), Some("doc.pdf"));
    // Refused by name, as IPP would list them unsupported.
    let e = p.template_for(&Choices { color_mode: Some("sepia".into()), ..Default::default() }, "x").unwrap_err();
    assert!(e.contains("print-color-mode"), "{e}");
    // Two-sided only when the printer offers it.
    assert!(p.template_for(&Choices { sides: Some("two-sided-long-edge".into()), ..Default::default() }, "x").is_err());
    assert!(p.template_for(&Choices { page_ranges: Some("3-1".into()), ..Default::default() }, "x").is_err());
    // Pages per sheet: the offered counts only; one is no imposition at all.
    let t = p.template_for(&Choices { number_up: Some(4), ..Default::default() }, "x").unwrap();
    assert_eq!(t.attrs.get("number-up").and_then(|v| v.as_i64()), Some(4));
    assert!(!p.template_for(&Choices { number_up: Some(1), ..Default::default() }, "x").unwrap().attrs.contains_key("number-up"));
    assert!(p.template_for(&Choices { number_up: Some(3), ..Default::default() }, "x").unwrap_err().contains("number-up"));
    // A booklet is printed on both sides, so not here.
    assert!(p.template_for(&Choices { booklet: true, ..Default::default() }, "x").unwrap_err().contains("imposition-template"));
}
