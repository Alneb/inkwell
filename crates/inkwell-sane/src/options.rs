//! The options a SANE client sees, and the scan settings they make.
//!
//! Standard names where SANE has them (mode, resolution, preview, source, tl-x … br-y,
//! compression), so Simple Scan, Skanpage, XSane and scanimage set them without knowing us;
//! `clean-up` and `crop` are ours: the live document cleanup ([`inkwell_scan::clean`]) and the
//! smart edges ([`inkwell_scan::layout`]), off by default here as it holds the page to the end.

use inkwell_ledm::ScanColor;
use inkwell_scan::{Cleanup, Settings, Transfer};

use crate::wire::Writer;

pub const TYPE_BOOL: i32 = 0;
pub const TYPE_INT: i32 = 1;
pub const TYPE_FIXED: i32 = 2;
pub const TYPE_STRING: i32 = 3;
pub const TYPE_GROUP: i32 = 5;

const UNIT_NONE: i32 = 0;
const UNIT_MM: i32 = 3;
const UNIT_DPI: i32 = 4;

const CAP_SOFT_SELECT: i32 = 1;
const CAP_SOFT_DETECT: i32 = 4;
const CAP_ADVANCED: i32 = 64;

pub const INFO_INEXACT: i32 = 1;
pub const INFO_RELOAD_PARAMS: i32 = 4;

/// 1/300 inch per mm.
const PER_MM: f64 = 300.0 / 25.4;

pub fn fixed(mm: f64) -> i32 {
    (mm * 65536.0).round() as i32
}

pub fn unfixed(v: i32) -> f64 {
    f64::from(v) / 65536.0
}

#[derive(Clone, Debug, PartialEq)]
enum Constraint {
    None,
    /// min, max, quant (in the option's own encoding).
    Range(i32, i32, i32),
    Words(Vec<i32>),
    Strings(Vec<&'static str>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Id {
    Count,
    GroupMode,
    Mode,
    Resolution,
    Source,
    Preview,
    GroupGeometry,
    TlX,
    TlY,
    BrX,
    BrY,
    GroupEnhancement,
    CleanUp,
    Crop,
    Compression,
}

pub const ALL: [Id; 15] = [
    Id::Count,
    Id::GroupMode,
    Id::Mode,
    Id::Resolution,
    Id::Source,
    Id::Preview,
    Id::GroupGeometry,
    Id::TlX,
    Id::TlY,
    Id::BrX,
    Id::BrY,
    Id::GroupEnhancement,
    Id::CleanUp,
    Id::Crop,
    Id::Compression,
];

/// What the device offers, as the options present it.
#[derive(Clone, Debug)]
pub struct Offer {
    /// "Color" and/or "Gray".
    pub modes: Vec<(&'static str, ScanColor)>,
    /// Resolutions offered in colour (gray adds none on many printers).
    pub resolutions: Vec<u32>,
    /// Platen size in 1/300 inch.
    pub max: (u32, u32),
}

impl Offer {
    pub fn from_caps(caps: &inkwell_ledm::ScanCaps) -> Self {
        let colors = inkwell_scan::colors(caps);
        let mut modes = Vec::new();
        if colors.contains(&ScanColor::Color8) {
            modes.push(("Color", ScanColor::Color8));
        }
        if colors.contains(&ScanColor::Gray8) {
            modes.push(("Gray", ScanColor::Gray8));
        }
        let mut resolutions: Vec<u32> = colors.iter().flat_map(|&c| inkwell_scan::resolutions(caps, c)).collect();
        resolutions.sort_unstable();
        resolutions.dedup();
        Self { modes, resolutions, max: caps.max_size }
    }
}

/// One handle's option values.
#[derive(Clone, Debug, PartialEq)]
pub struct Values {
    pub mode: usize,
    pub resolution: u32,
    pub preview: bool,
    /// SANE_Fixed mm.
    pub tl_x: i32,
    pub tl_y: i32,
    pub br_x: i32,
    pub br_y: i32,
    pub clean_up: bool,
    pub crop: bool,
    pub jpeg: bool,
}

pub struct Desc {
    name: &'static str,
    title: &'static str,
    desc: &'static str,
    kind: i32,
    unit: i32,
    size: i32,
    cap: i32,
    constraint: Constraint,
}

impl Values {
    pub fn new(o: &Offer) -> Self {
        Self {
            mode: 0,
            resolution: if o.resolutions.contains(&300) { 300 } else { o.resolutions.first().copied().unwrap_or(300) },
            preview: false,
            tl_x: 0,
            tl_y: 0,
            br_x: fixed(f64::from(o.max.0) / PER_MM),
            br_y: fixed(f64::from(o.max.1) / PER_MM),
            clean_up: true,
            crop: false,
            jpeg: false,
        }
    }

    /// The settings a scan with these values asks for (the scanner still checks them).
    pub fn settings(&self, o: &Offer) -> Settings {
        let u = |mm: i32| (unfixed(mm) * PER_MM).round().max(0.0) as u32;
        let (x0, x1) = (u(self.tl_x.min(self.br_x)), u(self.tl_x.max(self.br_x)));
        let (y0, y1) = (u(self.tl_y.min(self.br_y)), u(self.tl_y.max(self.br_y)));
        Settings {
            color: o.modes.get(self.mode).map(|m| m.1).unwrap_or(ScanColor::Color8),
            resolution: self.resolution,
            region: (x0, y0, x1 - x0, y1 - y0),
            transfer: if self.jpeg || self.preview { Transfer::Jpeg } else { Transfer::Raw },
            cleanup: Cleanup { crop: self.crop, ..if self.clean_up { Cleanup::LIVE } else { Cleanup::OFF } },
        }
    }
}

pub fn describe(id: Id, o: &Offer) -> Desc {
    let mm = |v: u32| fixed(f64::from(v) / PER_MM);
    let group = |title| Desc { name: "", title, desc: "", kind: TYPE_GROUP, unit: UNIT_NONE, size: 0, cap: 0, constraint: Constraint::None };
    let sel = CAP_SOFT_SELECT | CAP_SOFT_DETECT;
    let strings = |v: Vec<&'static str>| (v.iter().map(|s| s.len() as i32 + 1).max().unwrap_or(1), Constraint::Strings(v));
    match id {
        Id::Count => Desc {
            name: "",
            title: "Number of options",
            desc: "Read-only option that specifies how many options a specific device supports.",
            kind: TYPE_INT,
            unit: UNIT_NONE,
            size: 4,
            cap: CAP_SOFT_DETECT,
            constraint: Constraint::None,
        },
        Id::GroupMode => group("Scan Mode"),
        Id::Mode => {
            let (size, c) = strings(o.modes.iter().map(|m| m.0).collect());
            Desc {
                name: "mode",
                title: "Scan mode",
                desc: "Selects the scan mode (e.g., lineart, monochrome, or color).",
                kind: TYPE_STRING,
                unit: UNIT_NONE,
                size,
                cap: sel,
                constraint: c,
            }
        }
        Id::Resolution => Desc {
            name: "resolution",
            title: "Scan resolution",
            desc: "Sets the resolution of the scanned image.",
            kind: TYPE_INT,
            unit: UNIT_DPI,
            size: 4,
            cap: sel,
            constraint: Constraint::Words(o.resolutions.iter().map(|&r| r as i32).collect()),
        },
        Id::Source => {
            let (size, c) = strings(vec!["Flatbed"]);
            Desc {
                name: "source",
                title: "Scan source",
                desc: "Selects the scan source (such as a document-feeder).",
                kind: TYPE_STRING,
                unit: UNIT_NONE,
                size,
                cap: sel,
                constraint: c,
            }
        }
        Id::Preview => Desc {
            name: "preview",
            title: "Preview",
            desc: "Request a preview-quality scan (faster, compressed transfer).",
            kind: TYPE_BOOL,
            unit: UNIT_NONE,
            size: 4,
            cap: sel,
            constraint: Constraint::None,
        },
        Id::GroupGeometry => group("Geometry"),
        Id::TlX => Desc {
            name: "tl-x",
            title: "Top-left x",
            desc: "Top-left x position of scan area.",
            kind: TYPE_FIXED,
            unit: UNIT_MM,
            size: 4,
            cap: sel,
            constraint: Constraint::Range(0, mm(o.max.0), 0),
        },
        Id::TlY => Desc {
            name: "tl-y",
            title: "Top-left y",
            desc: "Top-left y position of scan area.",
            kind: TYPE_FIXED,
            unit: UNIT_MM,
            size: 4,
            cap: sel,
            constraint: Constraint::Range(0, mm(o.max.1), 0),
        },
        Id::BrX => Desc {
            name: "br-x",
            title: "Bottom-right x",
            desc: "Bottom-right x position of scan area.",
            kind: TYPE_FIXED,
            unit: UNIT_MM,
            size: 4,
            cap: sel,
            constraint: Constraint::Range(0, mm(o.max.0), 0),
        },
        Id::BrY => Desc {
            name: "br-y",
            title: "Bottom-right y",
            desc: "Bottom-right y position of scan area.",
            kind: TYPE_FIXED,
            unit: UNIT_MM,
            size: 4,
            cap: sel,
            constraint: Constraint::Range(0, mm(o.max.1), 0),
        },
        Id::GroupEnhancement => group("Enhancement"),
        Id::CleanUp => Desc {
            name: "clean-up",
            title: "Clean up document",
            desc: "Removes the scanner's colour tint and the dark bands at the glass edges, measured on each page (for documents; turn it off for photos).",
            kind: TYPE_BOOL,
            unit: UNIT_NONE,
            size: 4,
            cap: sel,
            constraint: Constraint::None,
        },
        Id::Crop => Desc {
            name: "crop",
            title: "Crop to the item",
            desc: "Cuts out a card, receipt or other item smaller than the page and straightens it; a full page stays whole. The page then appears only when the scan has finished.",
            kind: TYPE_BOOL,
            unit: UNIT_NONE,
            size: 4,
            cap: sel,
            constraint: Constraint::None,
        },
        Id::Compression => {
            let (size, c) = strings(vec!["None", "JPEG"]);
            Desc {
                name: "compression",
                title: "Transfer",
                desc: "None: lossless, and the page appears as it is scanned. JPEG: about a third faster, softer, and shown only at the end.",
                kind: TYPE_STRING,
                unit: UNIT_NONE,
                size,
                cap: sel | CAP_ADVANCED,
                constraint: c,
            }
        }
    }
}

/// The option descriptor array (GET_OPTION_DESCRIPTORS reply).
pub fn write_descriptors(w: &mut Writer, o: &Offer) {
    w.word(ALL.len() as i32);
    for id in ALL {
        let d = describe(id, o);
        w.word(0); // not null
        w.string(Some(d.name)).string(Some(d.title)).string(Some(d.desc));
        w.word(d.kind).word(d.unit).word(d.size).word(d.cap);
        match &d.constraint {
            Constraint::None => {
                w.word(0);
            }
            Constraint::Range(a, b, q) => {
                w.word(1).word(0).word(*a).word(*b).word(*q);
            }
            Constraint::Words(v) => {
                w.word(2).word(v.len() as i32 + 1).word(v.len() as i32);
                for x in v {
                    w.word(*x);
                }
            }
            Constraint::Strings(v) => {
                w.word(3).word(v.len() as i32 + 1);
                for s in v {
                    w.string(Some(s));
                }
                w.string(None);
            }
        }
    }
}

/// A value as it goes on the wire: words, or a string of the option's size.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Word(i32),
    Str(String),
}

pub fn get(id: Id, v: &Values, o: &Offer) -> Option<Value> {
    Some(match id {
        Id::Count => Value::Word(ALL.len() as i32),
        Id::Mode => Value::Str(o.modes.get(v.mode)?.0.into()),
        Id::Resolution => Value::Word(v.resolution as i32),
        Id::Source => Value::Str("Flatbed".into()),
        Id::Preview => Value::Word(i32::from(v.preview)),
        Id::TlX => Value::Word(v.tl_x),
        Id::TlY => Value::Word(v.tl_y),
        Id::BrX => Value::Word(v.br_x),
        Id::BrY => Value::Word(v.br_y),
        Id::CleanUp => Value::Word(i32::from(v.clean_up)),
        Id::Crop => Value::Word(i32::from(v.crop)),
        Id::Compression => Value::Str(if v.jpeg { "JPEG" } else { "None" }.into()),
        Id::GroupMode | Id::GroupGeometry | Id::GroupEnhancement => return None,
    })
}

/// Sets a value; returns the info bits, or None when it is not settable or not allowed.
pub fn set(id: Id, val: &Value, v: &mut Values, o: &Offer) -> Option<i32> {
    let d = describe(id, o);
    let mut info = 0;
    let clamp = |x: i32| match d.constraint {
        Constraint::Range(a, b, _) => x.clamp(a, b),
        _ => x,
    };
    match (id, val) {
        (Id::Mode, Value::Str(s)) => {
            v.mode = o.modes.iter().position(|m| m.0.eq_ignore_ascii_case(s))?;
            info |= INFO_RELOAD_PARAMS;
        }
        (Id::Source, Value::Str(s)) => {
            if !s.eq_ignore_ascii_case("Flatbed") {
                return None;
            }
        }
        (Id::Resolution, Value::Word(r)) => {
            let near = o.resolutions.iter().copied().min_by_key(|&x| (i64::from(x) - i64::from(*r)).abs())?;
            if near as i32 != *r {
                info |= INFO_INEXACT;
            }
            v.resolution = near;
            info |= INFO_RELOAD_PARAMS;
        }
        (Id::Preview, Value::Word(b)) => {
            v.preview = *b != 0;
            info |= INFO_RELOAD_PARAMS;
        }
        (Id::TlX | Id::TlY | Id::BrX | Id::BrY, Value::Word(x)) => {
            let c = clamp(*x);
            if c != *x {
                info |= INFO_INEXACT;
            }
            *match id {
                Id::TlX => &mut v.tl_x,
                Id::TlY => &mut v.tl_y,
                Id::BrX => &mut v.br_x,
                _ => &mut v.br_y,
            } = c;
            info |= INFO_RELOAD_PARAMS;
        }
        (Id::CleanUp, Value::Word(b)) => v.clean_up = *b != 0,
        (Id::Crop, Value::Word(b)) => {
            v.crop = *b != 0;
            info |= INFO_RELOAD_PARAMS;
        }
        (Id::Compression, Value::Str(s)) => {
            v.jpeg = match s.to_ascii_lowercase().as_str() {
                "none" => false,
                "jpeg" => true,
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(info)
}

pub fn size(id: Id, o: &Offer) -> i32 {
    describe(id, o).size
}

pub fn kind(id: Id, o: &Offer) -> i32 {
    describe(id, o).kind
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer() -> Offer {
        Offer { modes: vec![("Color", ScanColor::Color8), ("Gray", ScanColor::Gray8)], resolutions: vec![75, 100, 150, 200, 300, 600, 1200], max: (2550, 3508) }
    }

    #[test]
    fn defaults_are_the_whole_platen_at_300_dpi_cleaned() {
        let o = offer();
        let s = Values::new(&o).settings(&o);
        assert_eq!((s.color, s.resolution, s.region, s.transfer, s.cleanup), (ScanColor::Color8, 300, (0, 0, 2550, 3508), Transfer::Raw, Cleanup::LIVE));
    }

    #[test]
    fn setting_snaps_and_says_so() {
        let o = offer();
        let mut v = Values::new(&o);
        assert_eq!(set(Id::Resolution, &Value::Word(270), &mut v, &o), Some(INFO_INEXACT | INFO_RELOAD_PARAMS));
        assert_eq!(v.resolution, 300);
        assert_eq!(set(Id::BrY, &Value::Word(fixed(400.0)), &mut v, &o), Some(INFO_INEXACT | INFO_RELOAD_PARAMS));
        assert_eq!(v.br_y, fixed(3508.0 / PER_MM));
        assert_eq!(set(Id::Mode, &Value::Str("gray".into()), &mut v, &o), Some(INFO_RELOAD_PARAMS));
        assert_eq!(set(Id::Mode, &Value::Str("Lineart".into()), &mut v, &o), None);
        set(Id::BrX, &Value::Word(fixed(100.0)), &mut v, &o);
        set(Id::BrY, &Value::Word(fixed(50.0)), &mut v, &o);
        set(Id::Compression, &Value::Str("JPEG".into()), &mut v, &o);
        let s = v.settings(&o);
        assert_eq!((s.color, s.region, s.transfer), (ScanColor::Gray8, (0, 0, 1181, 591), Transfer::Jpeg));
        assert_eq!(get(Id::Mode, &v, &o), Some(Value::Str("Gray".into())));
    }
}
