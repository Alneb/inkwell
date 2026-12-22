//! HP LEDM ("Low-End Data Model"): the HTTP/XML protocol HP's inkjets speak on its USB
//! interface ff/cc/00, for status, supplies and scanning (HPLIP: scan-type 7, status-type 11).
//! Pure code: framing ([`http`]) and documents; the transport lives in `inkwell-device`.
//! Shapes follow HPLIP's `scan/sane/bb_ledm.c` and the real replies in `tests/fixtures/deskjet2050/`.

pub mod dom;
pub mod http;
pub mod scan;

use dom::{Element, XmlError};

pub const PATH_PRODUCT_STATUS: &str = "/DevMgmt/ProductStatusDyn.xml";
pub const PATH_CONSUMABLES: &str = "/DevMgmt/ConsumableConfigDyn.xml";
pub const PATH_PRODUCT_CONFIG: &str = "/DevMgmt/ProductConfigDyn.xml";
pub const PATH_SCAN_CAPS: &str = "/Scan/ScanCaps";
pub const PATH_SCAN_STATUS: &str = "/Scan/Status";

#[derive(Debug, thiserror::Error)]
pub enum DocError {
    #[error(transparent)]
    Xml(#[from] XmlError),
    #[error("expected <{expected}>, got <{got}>")]
    WrongRoot { expected: &'static str, got: String },
}

fn root(xml: &str, expected: &'static str) -> Result<Element, DocError> {
    let r = Element::parse(xml)?;
    if r.name != expected {
        return Err(DocError::WrongRoot { expected, got: r.name });
    }
    Ok(r)
}

/// Device status categories inkwell acts on; the rest are kept verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusCategory {
    Ready,
    Processing,
    Scanning,
    Busy,
    /// Cleaning, aligning, warming up, …
    InPowerSave,
    OutOfPaper,
    Jam,
    CartridgeMissing,
    DoorOpen,
    SingleCartridgeMode,
    UsedConsumable,
    Other(String),
}

impl StatusCategory {
    fn from_str(s: &str) -> Self {
        match s {
            "ready" => Self::Ready,
            "processing" => Self::Processing,
            "scanProcessing" | "scanning" => Self::Scanning,
            "busy" => Self::Busy,
            "inPowerSave" => Self::InPowerSave,
            "mediaEmptyError" | "trayEmptyOrOpen" | "outOfPaper" => Self::OutOfPaper,
            "jamInPrinter" | "mediaJam" | "carriageJam" => Self::Jam,
            "cartridgeMissing" => Self::CartridgeMissing,
            "closeDoorOrCover" | "doorOpen" => Self::DoorOpen,
            "singleCartridgeMode" => Self::SingleCartridgeMode,
            "usedConsumable" => Self::UsedConsumable,
            other => Self::Other(other.to_string()),
        }
    }

    /// The condition in words a person reads, without device-specific instructions.
    pub fn describe(&self) -> String {
        match self {
            Self::Ready => "ready".into(),
            Self::Processing => "printing".into(),
            Self::Scanning => "scanning".into(),
            Self::Busy => "busy (cleaning, aligning or warming up)".into(),
            Self::InPowerSave => "sleeping".into(),
            Self::OutOfPaper => "out of paper: load paper in the tray".into(),
            Self::Jam => "paper jam: clear the jammed paper".into(),
            Self::CartridgeMissing => "a cartridge is missing or not seated".into(),
            Self::DoorOpen => "a door or cover is open: close it".into(),
            Self::SingleCartridgeMode => "printing with one cartridge only".into(),
            Self::UsedConsumable => "a refilled or used cartridge is installed".into(),
            Self::Other(s) => format!("printer reports \"{s}\""),
        }
    }

    /// True when the device cannot take a job until a person acts.
    pub fn blocks_printing(&self) -> bool {
        matches!(self, Self::OutOfPaper | Self::Jam | Self::CartridgeMissing | Self::DoorOpen)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub id: String,
    pub severity: String,
    pub marker_color: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProductStatus {
    pub categories: Vec<StatusCategory>,
    pub alerts: Vec<Alert>,
}

impl ProductStatus {
    pub fn parse(xml: &str) -> Result<Self, DocError> {
        let r = root(xml, "ProductStatusDyn")?;
        let categories = r.children_named("Status").filter_map(|s| s.text_of("StatusCategory")).map(StatusCategory::from_str).collect();
        let alerts = r
            .child("AlertTable")
            .map(|t| {
                t.children_named("Alert")
                    .map(|a| Alert {
                        id: a.text_of("ProductStatusAlertID").unwrap_or_default().to_string(),
                        severity: a.text_of("Severity").unwrap_or_default().to_string(),
                        marker_color: a.child("AlertDetails").and_then(|d| d.text_of("AlertDetailsMarkerColor")).map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self { categories, alerts })
    }

    pub fn is_ready(&self) -> bool {
        self.categories.contains(&StatusCategory::Ready) && !self.categories.iter().any(StatusCategory::blocks_printing)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsumableState {
    Ok,
    Low,
    VeryLow,
    Missing,
    /// Refilled or otherwise previously used (the printer cannot vouch for the level).
    Used,
    Other(String),
}

impl ConsumableState {
    fn from_str(s: &str) -> Self {
        match s {
            "ok" => Self::Ok,
            "low" => Self::Low,
            "veryLow" => Self::VeryLow,
            "missing" => Self::Missing,
            "used" => Self::Used,
            other => Self::Other(other.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Consumable {
    /// `K`, `CMY`, …
    pub label: String,
    pub state: ConsumableState,
    pub brand: Option<String>,
    pub percent_remaining: Option<u8>,
}

pub fn parse_consumables(xml: &str) -> Result<Vec<Consumable>, DocError> {
    let r = root(xml, "ConsumableConfigDyn")?;
    Ok(r.children_named("ConsumableInfo")
        .map(|c| {
            let life = c.child("ConsumableLifeState");
            Consumable {
                label: c.text_of("ConsumableLabelCode").unwrap_or_default().to_string(),
                state: life.and_then(|l| l.text_of("ConsumableState")).map(ConsumableState::from_str).unwrap_or(ConsumableState::Other(String::new())),
                brand: life.and_then(|l| l.text_of("Brand")).map(str::to_string),
                percent_remaining: c.text_of("ConsumablePercentageLevelRemaining").and_then(|p| p.parse().ok()),
            }
        })
        .collect())
}

/// Colour types the scanner offers, LEDM names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScanColor {
    /// 1-bit black and white.
    K1,
    Gray8,
    Color8,
}

impl ScanColor {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "K1" => Some(Self::K1),
            "Gray8" => Some(Self::Gray8),
            "Color8" => Some(Self::Color8),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::K1 => "K1",
            Self::Gray8 => "Gray8",
            Self::Color8 => "Color8",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanFormat {
    Raw,
    Jpeg,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColorEntry {
    pub color: ScanColor,
    pub formats: Vec<ScanFormat>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanResolution {
    pub x: u32,
    pub y: u32,
    pub colors: Vec<ScanColor>,
}

/// Platen capabilities; sizes in 1/300 inch, as LEDM states them.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanCaps {
    pub colors: Vec<ColorEntry>,
    pub min_size: (u32, u32),
    pub max_size: (u32, u32),
    pub max_optical: (u32, u32),
    pub resolutions: Vec<ScanResolution>,
    pub has_adf: bool,
}

fn num(e: &Element, name: &str) -> u32 {
    e.text_of(name).and_then(|t| t.parse().ok()).unwrap_or(0)
}

impl ScanCaps {
    pub fn parse(xml: &str) -> Result<Self, DocError> {
        let r = root(xml, "ScanCaps")?;
        let colors = r
            .child("ColorEntries")
            .map(|ce| {
                ce.children_named("ColorEntry")
                    .filter_map(|e| {
                        Some(ColorEntry {
                            color: ScanColor::from_str(e.text_of("ColorType")?)?,
                            formats: e
                                .child("Formats")
                                .map(|f| {
                                    f.children_named("Format")
                                        .filter_map(|x| match x.text.trim() {
                                            "Raw" => Some(ScanFormat::Raw),
                                            "Jpeg" => Some(ScanFormat::Jpeg),
                                            _ => None,
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let caps = r.child("Platen").and_then(|p| p.child("InputSourceCaps")).cloned().unwrap_or_default();
        let resolutions = caps
            .child("SupportedResolutions")
            .map(|s| {
                s.children_named("Resolution")
                    .map(|res| ScanResolution {
                        x: num(res, "XResolution"),
                        y: num(res, "YResolution"),
                        colors: res
                            .child("ColorTypes")
                            .map(|c| c.children_named("ColorType").filter_map(|t| ScanColor::from_str(t.text.trim())).collect())
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            colors,
            min_size: (num(&caps, "MinWidth"), num(&caps, "MinHeight")),
            max_size: (num(&caps, "MaxWidth"), num(&caps, "MaxHeight")),
            max_optical: (num(&caps, "MaxOpticalXResolution"), num(&caps, "MaxOpticalYResolution")),
            resolutions,
            has_adf: r.child("Adf").is_some(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScannerState {
    Idle,
    BusyWithScanJob,
    Other(String),
}

pub fn parse_scan_status(xml: &str) -> Result<ScannerState, DocError> {
    let r = root(xml, "ScanStatus")?;
    Ok(match r.text_of("ScannerState").unwrap_or_default() {
        "Idle" => ScannerState::Idle,
        "BusyWithScanJob" => ScannerState::BusyWithScanJob,
        other => ScannerState::Other(other.to_string()),
    })
}

/// The IEEE 1284 device ID (`MFG:HP;MDL:…;S:…;`), as key/value pairs.
pub fn parse_device_id(id: &str) -> Vec<(String, String)> {
    id.split(';').filter_map(|kv| kv.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> http::Response {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/deskjet2050").join(name);
        let raw = std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        http::ResponseParser::new().feed(&raw).unwrap().expect("complete response")
    }

    #[test]
    fn product_status_from_device() {
        let r = fixture("product-status.http");
        assert_eq!(r.status, 200);
        let s = ProductStatus::parse(&r.text()).unwrap();
        assert!(s.categories.contains(&StatusCategory::Ready));
        assert!(s.categories.contains(&StatusCategory::SingleCartridgeMode));
        assert!(s.is_ready());
        assert!(s.alerts.iter().any(|a| a.id == "singleCartridgeMode" && a.marker_color.as_deref() == Some("Cyan+Magenta+Yellow")));
    }

    #[test]
    fn consumables_from_device() {
        let c = parse_consumables(&fixture("consumables.http").text()).unwrap();
        assert_eq!(c.len(), 2);
        let cmy = c.iter().find(|x| x.label == "CMY").unwrap();
        assert_eq!(cmy.state, ConsumableState::Missing);
        let k = c.iter().find(|x| x.label == "K").unwrap();
        assert_eq!((k.state.clone(), k.brand.as_deref(), k.percent_remaining), (ConsumableState::Used, Some("HP"), Some(79)));
    }

    #[test]
    fn scan_caps_from_device() {
        let c = ScanCaps::parse(&fixture("scan-caps.http").text()).unwrap();
        assert!(!c.has_adf);
        assert_eq!(c.max_size, (2550, 3508));
        assert_eq!(c.max_optical, (1200, 2400));
        let res: Vec<_> = c.resolutions.iter().map(|r| (r.x, r.y)).collect();
        assert_eq!(res, [(75, 75), (100, 100), (200, 200), (300, 300), (600, 600), (1200, 1200), (1200, 2400), (1200, 4800)]);
        let color = c.colors.iter().find(|e| e.color == ScanColor::Color8).unwrap();
        assert_eq!(color.formats, [ScanFormat::Raw, ScanFormat::Jpeg]);
        let k1 = c.colors.iter().find(|e| e.color == ScanColor::K1).unwrap();
        assert_eq!(k1.formats, [ScanFormat::Raw]);
    }

    #[test]
    fn scan_status_from_device() {
        assert_eq!(parse_scan_status(&fixture("scan-status.http").text()).unwrap(), ScannerState::Idle);
    }

    #[test]
    fn device_id_from_device() {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/deskjet2050/device-id.txt");
        let id = parse_device_id(std::fs::read_to_string(p).unwrap().trim());
        let get = |k: &str| id.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("MFG"), Some("HP"));
        assert_eq!(get("MDL"), Some("Deskjet 2050 J510 series"));
        assert_eq!(get("LEDMDIS"), Some("USB#07-01-02,USB#FF-CC-00"));
    }

    #[test]
    fn wrong_document_is_an_error() {
        assert!(matches!(ScanCaps::parse(&fixture("scan-status.http").text()), Err(DocError::WrongRoot { .. })));
    }
}
