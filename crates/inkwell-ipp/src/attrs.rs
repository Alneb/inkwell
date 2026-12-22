//! Printer attributes (IPP Everywhere, PWG 5100.14; values after PAPPL's `printer-ipp.c`), built
//! from the PPD, the host config and the printer's live state.

use std::collections::BTreeMap;

use ipp::value::IppValue;

use crate::{IppConfig, Live, Static};

// ---- value helpers (inputs are constants or checked strings; invalid ones are bugs) ----

pub fn kw(s: &str) -> IppValue {
    IppValue::new_keyword(s).expect("keyword")
}
pub fn text(s: &str) -> IppValue {
    IppValue::new_text_without_language(s).unwrap_or_else(|_| IppValue::new_text_without_language(truncate(s, 1023)).expect("text"))
}
pub fn name(s: &str) -> IppValue {
    IppValue::new_name_without_language(s).unwrap_or_else(|_| IppValue::new_name_without_language(truncate(s, 255)).expect("name"))
}
pub fn uri(s: &str) -> IppValue {
    IppValue::new_uri(s).expect("uri")
}
pub fn mime(s: &str) -> IppValue {
    IppValue::new_mime_media_type(s).expect("mime")
}
pub fn int(i: i32) -> IppValue {
    IppValue::Integer(i)
}
pub fn enm(i: i32) -> IppValue {
    IppValue::Enum(i)
}
pub fn boolean(b: bool) -> IppValue {
    IppValue::Boolean(b)
}
pub fn arr(v: Vec<IppValue>) -> IppValue {
    if v.len() == 1 { v.into_iter().next().unwrap() } else { IppValue::Array(v) }
}
pub fn kws(v: &[&str]) -> IppValue {
    arr(v.iter().map(|s| kw(s)).collect())
}
pub fn col(members: Vec<(&str, IppValue)>) -> IppValue {
    IppValue::Collection(members.into_iter().map(|(k, v)| (ipp::value::IppName::new(k).expect("member name"), v)).collect())
}
fn truncate(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
/// The out-of-band `unknown` value (tag 0x12).
pub fn unknown() -> IppValue {
    IppValue::new_other(0x12, Default::default())
}

pub const OPERATIONS: &[i32] = &[0x02, 0x04, 0x05, 0x06, 0x08, 0x09, 0x0a, 0x0b, 0x0d, 0x39, 0x3b, 0x3c];
pub const FORMATS: &[&str] = &["application/pdf", "application/postscript", "image/jpeg", "image/pwg-raster", "application/octet-stream"];
pub const RASTER_TYPES: &[&str] = &["black_1", "sgray_8", "srgb_8", "srgb_16", "cmyk_8"];
pub const RASTER_RESOLUTIONS: &[i32] = &[150, 300, 600];
pub const JOB_CREATION: &[&str] = &[
    "copies",
    "finishings",
    "ipp-attribute-fidelity",
    "job-name",
    "media",
    "media-col",
    "imposition-template",
    "multiple-document-handling",
    "number-up",
    "orientation-requested",
    "output-bin",
    "page-ranges",
    "print-color-mode",
    "print-content-optimize",
    "print-quality",
    "print-rendering-intent",
    "print-scaling",
    "printer-resolution",
    "sides",
];

/// media-col for a medium: size, the PPD's hardware margins, source and type.
pub fn media_col(m: &crate::media::Medium, margins: [i32; 4], media_type: &str) -> IppValue {
    let [l, b, r, t] = margins;
    col(vec![
        ("media-size", col(vec![("x-dimension", int(m.size.0)), ("y-dimension", int(m.size.1))])),
        ("media-size-name", kw(&m.pwg)),
        ("media-bottom-margin", int(b)),
        ("media-left-margin", int(l)),
        ("media-right-margin", int(r)),
        ("media-top-margin", int(t)),
        ("media-source", kw("main")),
        ("media-type", kw(media_type)),
    ])
}

/// Which IPP value the host defaults correspond to, for a config map (e.g. print-quality → choices).
/// When several values map to the defaults, the last one wins: a host that prints "normal" as Best
/// (desktop CUPS always defaults its driverless queues to normal) still reports "high" as the default.
pub fn default_of<'a>(map: &'a BTreeMap<String, BTreeMap<String, String>>, defaults: &BTreeMap<String, String>) -> Option<&'a str> {
    map.iter().rev().find(|(_, ch)| !ch.is_empty() && ch.iter().all(|(k, v)| defaults.get(k) == Some(v))).map(|(k, _)| k.as_str())
}

/// HTTP URLs the printer serves besides IPP.
pub struct Web {
    pub status: String,
    pub icons: Vec<String>,
}

/// All printer attributes, in a stable order. `base_uris` are the printer URIs the client used.
pub fn printer_attributes(st: &Static, cfg: &IppConfig, live: &Live, base_uris: &[String], web: &Web, now: i64) -> Vec<(&'static str, IppValue)> {
    let mut a: Vec<(&'static str, IppValue)> = Vec::new();
    let mut add = |n: &'static str, v: IppValue| a.push((n, v));

    // -- description
    add("printer-uri-supported", arr(base_uris.iter().map(|u| uri(u)).collect()));
    add("uri-security-supported", kws(&vec!["none"; base_uris.len()]));
    add("uri-authentication-supported", kws(&vec!["requesting-user-name"; base_uris.len()]));
    add("printer-name", name(&cfg.name));
    add("printer-info", text(cfg.info.as_deref().unwrap_or(&cfg.name)));
    add("printer-location", text(cfg.location.as_deref().unwrap_or("")));
    add("printer-make-and-model", text(&st.make_and_model));
    add("printer-device-id", text(&st.device_id));
    add("printer-uuid", uri(&format!("urn:uuid:{}", st.uuid)));
    add("printer-geo-location", cfg.geo_location.as_deref().map(uri).unwrap_or_else(unknown));
    add("printer-more-info", uri(&web.status));
    add("printer-icons", arr(web.icons.iter().map(|u| uri(u)).collect()));
    add("printer-organization", text(&cfg.organization));
    add("printer-organizational-unit", text(&cfg.organizational_unit));
    add("pages-per-minute", int(cfg.pages_per_minute));
    if cfg.color_modes.contains_key("color") {
        add("pages-per-minute-color", int(cfg.pages_per_minute_color));
    }
    add("printer-kind", kws(&["document", "envelope", "photo"]));
    add("ipp-versions-supported", kws(&["1.1", "2.0"]));
    add("ipp-features-supported", kws(&["ipp-everywhere"]));
    add("operations-supported", arr(OPERATIONS.iter().map(|&o| enm(o)).collect()));
    add("charset-configured", IppValue::new_charset("utf-8").unwrap());
    add("charset-supported", IppValue::new_charset("utf-8").unwrap());
    add("natural-language-configured", IppValue::new_natural_language("en").unwrap());
    add("generated-natural-language-supported", IppValue::new_natural_language("en").unwrap());
    add("document-format-supported", arr(FORMATS.iter().map(|f| mime(f)).collect()));
    add("document-format-default", mime("application/octet-stream"));
    add("compression-supported", kws(&["none", "deflate", "gzip"]));
    add("pdl-override-supported", kw("attempted"));
    add("multiple-document-jobs-supported", boolean(false));
    add("multiple-operation-time-out", int(crate::MULTIPLE_OPERATION_TIMEOUT.as_secs() as i32));
    add("multiple-operation-time-out-action", kw("abort-job"));
    add("job-ids-supported", boolean(true));
    add("preferred-attributes-supported", boolean(false));
    add("job-creation-attributes-supported", kws(JOB_CREATION));
    add("printer-get-attributes-supported", kws(&["document-format"]));
    add("which-jobs-supported", kws(&["completed", "not-completed", "all"]));
    add("overrides-supported", kws(&["document-number", "pages"]));
    add("identify-actions-supported", kws(&["display"]));
    add("identify-actions-default", kws(&["display"]));
    add("pwg-raster-document-resolution-supported", arr(RASTER_RESOLUTIONS.iter().map(|&r| IppValue::new_resolution(r, r, 3)).collect()));
    add("pwg-raster-document-type-supported", kws(RASTER_TYPES));
    add("pwg-raster-document-sheet-back", kw("normal"));
    add("pdf-versions-supported", kws(&["adobe-1.3", "adobe-1.4", "adobe-1.5", "adobe-1.6", "adobe-1.7", "iso-32000-1_2008"]));
    add("color-supported", boolean(cfg.color_modes.contains_key("color")));
    add("printer-config-change-time", int(st.config_time as i32));
    add("printer-config-change-date-time", IppValue::new_datetime(datetime(st.config_time)));
    add("printer-current-time", IppValue::new_datetime(datetime(now)));
    add("printer-up-time", int(now as i32));

    // -- live state
    add("printer-state", enm(live.state as i32));
    add("printer-state-reasons", kws(&live.reasons.iter().map(String::as_str).collect::<Vec<_>>()));
    add("printer-state-message", text(&live.message));
    add("printer-state-change-time", int(live.changed as i32));
    add("printer-state-change-date-time", IppValue::new_datetime(datetime(live.changed)));
    // PWG 5100.13 supply strings, one per cartridge, plus where to read more.
    let colorant = |c: &str| match c {
        "#000000" => "black",
        "#00FFFF#FF00FF#FFFF00" => "cyan-magenta-yellow",
        _ => "unknown",
    };
    add(
        "printer-supply",
        if live.supplies.is_empty() {
            unknown()
        } else {
            arr(live
                .supplies
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let v = format!(
                        "index={};class=supplyThatIsConsumed;type=inkCartridge;unit=percent;maxcapacity=100;level={};colorantname={};",
                        i + 1,
                        s.level,
                        colorant(&s.color)
                    );
                    IppValue::new_octet_string(v.into_bytes().into())
                })
                .collect())
        },
    );
    add("printer-supply-description", if live.supplies.is_empty() { unknown() } else { arr(live.supplies.iter().map(|s| text(&s.name)).collect()) });
    add("printer-supply-info-uri", uri(&web.status));
    add("printer-is-accepting-jobs", boolean(true));
    add("queued-job-count", int(live.queued));
    if !live.supplies.is_empty() {
        add("marker-names", arr(live.supplies.iter().map(|s| name(&s.name)).collect()));
        add("marker-colors", arr(live.supplies.iter().map(|s| name(&s.color)).collect()));
        add("marker-types", arr(live.supplies.iter().map(|_| kw("ink-cartridge")).collect()));
        add("marker-levels", arr(live.supplies.iter().map(|s| int(s.level)).collect()));
        add("marker-low-levels", arr(live.supplies.iter().map(|_| int(10)).collect()));
        add("marker-high-levels", arr(live.supplies.iter().map(|_| int(100)).collect()));
    }

    // -- job template: media
    let media_type_default = default_of(&cfg.media_types, &st.defaults).unwrap_or("stationery");
    let default_medium = st.defaults.get("PageSize").and_then(|p| st.media.iter().find(|m| &m.ppd == p)).unwrap_or(&st.media[0]);
    add("media-supported", arr(st.media.iter().map(|m| kw(&m.pwg)).collect()));
    add("media-default", kw(&default_medium.pwg));
    add("media-ready", kw(&default_medium.pwg));
    add("media-size-supported", arr(st.media.iter().map(|m| col(vec![("x-dimension", int(m.size.0)), ("y-dimension", int(m.size.1))])).collect()));
    let [l, b, r, t] = st.margins;
    add("media-bottom-margin-supported", int(b));
    add("media-left-margin-supported", int(l));
    add("media-right-margin-supported", int(r));
    add("media-top-margin-supported", int(t));
    add("media-source-supported", kws(&["main"]));
    let mut types: Vec<&str> = cfg.media_types.keys().map(String::as_str).collect();
    if types.is_empty() {
        types.push("stationery");
    }
    add("media-type-supported", kws(&types));
    add(
        "media-col-supported",
        kws(&[
            "media-bottom-margin",
            "media-left-margin",
            "media-right-margin",
            "media-size",
            "media-size-name",
            "media-source",
            "media-top-margin",
            "media-type",
        ]),
    );
    add("media-col-database", arr(st.media.iter().map(|m| media_col(m, st.margins, media_type_default)).collect()));
    add("media-col-default", media_col(default_medium, st.margins, media_type_default));
    add("media-col-ready", media_col(default_medium, st.margins, media_type_default));

    // -- job template: everything else
    add("copies-supported", IppValue::new_range_of_integer(1, 99));
    add("copies-default", int(1));
    add("page-ranges-supported", boolean(true));
    add("finishings-supported", enm(3));
    add("finishings-default", enm(3));
    add("sides-supported", kws(if st.two_sided { &["one-sided", "two-sided-long-edge", "two-sided-short-edge"] } else { &["one-sided"] }));
    add("sides-default", kw("one-sided"));
    // Several pages per sheet, and booklets (folding order, two-sided by hand on the short edge).
    add("number-up-supported", arr([1, 2, 4, 6, 9, 16].iter().map(|n| int(*n)).collect()));
    add("number-up-default", int(1));
    add("imposition-template-supported", kws(if st.two_sided { &["none", "booklet"] } else { &["none"] }));
    add("imposition-template-default", kw("none"));
    add("orientation-requested-supported", arr(vec![enm(3), enm(4), enm(5), enm(6)]));
    add("orientation-requested-default", enm(3));
    add("output-bin-supported", kws(&["face-up"]));
    add("output-bin-default", kw("face-up"));
    add("multiple-document-handling-supported", kws(&["separate-documents-uncollated-copies", "separate-documents-collated-copies"]));
    add("print-scaling-supported", kws(&["auto", "auto-fit", "fill", "fit", "none"]));
    add("print-scaling-default", kw("auto"));
    add("print-content-optimize-supported", kws(&["auto", "graphic", "photo", "text", "text-and-graphic"]));
    add("print-content-optimize-default", kw("auto"));
    add("print-rendering-intent-supported", kws(&["auto"]));
    add("print-rendering-intent-default", kw("auto"));
    let modes: Vec<&str> = cfg.color_modes.keys().map(String::as_str).collect();
    add("print-color-mode-supported", kws(&modes));
    add("print-color-mode-default", kw(default_of(&cfg.color_modes, &st.defaults).unwrap_or(modes[0])));
    let qualities: Vec<i32> = cfg.qualities.keys().filter_map(|q| q.parse().ok()).collect();
    add("print-quality-supported", arr(qualities.iter().map(|&q| enm(q)).collect()));
    add("print-quality-default", enm(default_of(&cfg.qualities, &st.defaults).and_then(|q| q.parse().ok()).unwrap_or(4)));
    add("printer-resolution-supported", IppValue::new_resolution(600, 600, 3));
    add("printer-resolution-default", IppValue::new_resolution(600, 600, 3));
    add("job-account-id-supported", boolean(false));
    add("job-accounting-user-id-supported", boolean(false));
    add("feed-orientation-supported", kws(&["short-edge-first"]));
    add("feed-orientation-default", kw("short-edge-first"));
    add("landscape-orientation-requested-preferred", enm(4));
    a
}

/// RFC 2579 DateAndTime in UTC.
pub fn datetime(unix: i64) -> ipp::value::IppDateTime {
    let days = unix.div_euclid(86400);
    let secs = unix.rem_euclid(86400);
    // Civil from days (H. Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = if m <= 2 { y + 1 } else { y } as u16;
    ipp::value::IppDateTime {
        year: y,
        month: m,
        day: d,
        hour: (secs / 3600) as u8,
        minutes: (secs % 3600 / 60) as u8,
        seconds: (secs % 60) as u8,
        deci_seconds: 0,
        utc_dir: '+',
        utc_hours: 0,
        utc_mins: 0,
    }
}

/// Group names a client may request instead of attribute names (RFC 8011 §4.2.5.1, 5100.14).
pub fn wanted(requested: &[String], name: &str, group: Group) -> bool {
    requested.is_empty()
        || requested.iter().any(|r| {
            r == name
                || r == "all"
                || (r == "printer-description" && group == Group::Description)
                || (r == "job-template" && group == Group::JobTemplate)
                || (r == "media-col-database" && name == "media-col-database")
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Description,
    JobTemplate,
}

/// Job-template attributes (the rest are description).
pub fn group_of(name: &str) -> Group {
    const TEMPLATE: &[&str] = &[
        "copies",
        "finishings",
        "media",
        "media-col",
        "orientation-requested",
        "output-bin",
        "page-ranges",
        "print-color-mode",
        "print-content-optimize",
        "print-quality",
        "print-rendering-intent",
        "print-scaling",
        "printer-resolution",
        "sides",
        "multiple-document-handling",
        "feed-orientation",
    ];
    if TEMPLATE.iter().any(|t| {
        name == *t
            || name.strip_prefix(t).is_some_and(|rest| {
                rest.starts_with('-') && (rest.ends_with("-supported") || rest.ends_with("-default") || rest.ends_with("-ready") || rest.ends_with("-database"))
            })
    }) || name.starts_with("media-")
    {
        Group::JobTemplate
    } else {
        Group::Description
    }
}
