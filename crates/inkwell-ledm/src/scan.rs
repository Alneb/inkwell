//! LEDM scan jobs (after HPLIP's `scan/sane/bb_ledm.c`): POST [`ScanSettings`] to `/Scan/Jobs`,
//! follow the `Location` to the job, poll it until the page is `ReadyToUpload`, then GET its
//! `BinaryURL`. Geometry is in 1/300 inch, as the ScanCaps state it.

use crate::dom::Element;
use crate::{DocError, ScanColor};

pub const PATH_SCAN_JOBS: &str = "/Scan/Jobs";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Raw,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanSettings {
    pub resolution: u32,
    pub color: ScanColor,
    pub format: Format,
    /// x, y, width, height in 1/300 inch.
    pub region: (u32, u32, u32, u32),
    /// JPEG quality factor as LEDM takes it (HPLIP sends 15; lower = better).
    pub q_factor: u32,
    /// -1000..1000 are typical; 1000 = neutral in HPLIP's defaults.
    pub brightness: i32,
    pub contrast: i32,
}

impl ScanSettings {
    pub fn to_xml(&self) -> String {
        let (space, depth) = match self.color {
            ScanColor::Color8 => ("Color", 8),
            ScanColor::Gray8 => ("Gray", 8),
            ScanColor::K1 => ("Gray", 1),
        };
        let (x, y, w, h) = self.region;
        format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<ScanSettings xmlns="http://www.hp.com/schemas/imaging/con/cnx/scan/2008/08/19">"#,
                "<XResolution>{r}</XResolution><YResolution>{r}</YResolution>",
                "<XStart>{x}</XStart><Width>{w}</Width><YStart>{y}</YStart><Height>{h}</Height>",
                "<Format>{fmt}</Format><CompressionQFactor>{q}</CompressionQFactor>",
                "<ColorSpace>{space}</ColorSpace><BitDepth>{depth}</BitDepth>",
                "<InputSource>Platen</InputSource><InputSourceType>Platen</InputSourceType>",
                "<GrayRendering>NTSC</GrayRendering>",
                "<ToneMap><Gamma>0</Gamma><Brightness>{b}</Brightness><Contrast>{c}</Contrast><Highlite>0</Highlite><Shadow>0</Shadow></ToneMap>",
                "<ContentType>Photo</ContentType></ScanSettings>"
            ),
            r = self.resolution,
            x = x,
            y = y,
            w = w,
            h = h,
            fmt = match self.format {
                Format::Jpeg => "Jpeg",
                Format::Raw => "Raw",
            },
            q = self.q_factor,
            space = space,
            depth = depth,
            b = self.brightness,
            c = self.contrast,
        )
    }
}

/// The body that cancels a job (PUT to the job URL).
pub const CANCEL_JOB: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
    r#"<j:Job xmlns:j="http://www.hp.com/schemas/imaging/con/ledm/jobs/2009/04/30">"#,
    "<j:JobState>Canceled</j:JobState></j:Job>"
);

#[derive(Clone, Debug, PartialEq)]
pub struct ScanJobState {
    /// `Processing`, `Completed`, `Canceled`, …
    pub job_state: String,
    /// Of the page not yet uploaded (`PreScanPage`): `PreparingScan`, `ReadyToUpload`, `CanceledByDevice`, …
    pub page_state: Option<String>,
    pub binary_url: Option<String>,
    /// Image size the device reports for the page, pixels.
    pub image_size: Option<(u32, u32)>,
    /// Bytes per line of a raw page, as the device reports it.
    pub bytes_per_line: Option<u32>,
}

impl ScanJobState {
    pub fn parse(xml: &str) -> Result<Self, DocError> {
        let r = Element::parse(xml)?;
        if r.name != "Job" {
            return Err(DocError::WrongRoot { expected: "Job", got: r.name });
        }
        let page = r.find("PreScanPage");
        let num = |e: &Element, n: &str| e.find(n).and_then(|x| x.text.trim().parse().ok());
        Ok(Self {
            job_state: r.text_of("JobState").unwrap_or_default().to_string(),
            page_state: page.and_then(|p| p.text_of("PageState")).map(str::to_string),
            binary_url: page.and_then(|p| p.text_of("BinaryURL")).map(str::to_string),
            image_size: page.and_then(|p| Some((num(p, "ImageWidth")?, num(p, "ImageHeight")?))),
            bytes_per_line: page.and_then(|p| num(p, "BytesPerLine")),
        })
    }

    pub fn ready(&self) -> bool {
        self.page_state.as_deref() == Some("ReadyToUpload") && self.binary_url.is_some()
    }

    pub fn canceled(&self) -> bool {
        self.job_state == "Canceled" || self.page_state.as_deref().is_some_and(|s| s.starts_with("Canceled"))
    }
}

/// The path of a `Location` header, which the device may send as an absolute URL.
pub fn location_path(loc: &str) -> &str {
    match loc.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
        None => loc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_xml() {
        let s = ScanSettings {
            resolution: 300,
            color: ScanColor::Gray8,
            format: Format::Jpeg,
            region: (0, 0, 2550, 3508),
            q_factor: 15,
            brightness: 1000,
            contrast: 1000,
        };
        let x = s.to_xml();
        assert!(x.contains("<XResolution>300</XResolution><YResolution>300</YResolution>"));
        assert!(x.contains("<Width>2550</Width><YStart>0</YStart><Height>3508</Height>"));
        assert!(x.contains("<ColorSpace>Gray</ColorSpace><BitDepth>8</BitDepth>"));
        let parsed = Element::parse(&x).unwrap();
        assert_eq!(parsed.text_of("Format"), Some("Jpeg"));
    }

    #[test]
    fn job_states() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<j:Job xmlns:j="http://www.hp.com/schemas/imaging/con/ledm/jobs/2009/04/30">
 <j:JobUrl>/Jobs/JobList/2</j:JobUrl><j:JobCategory>Scan</j:JobCategory><j:JobState>Processing</j:JobState>
 <ScanJob xmlns="http://www.hp.com/schemas/imaging/con/cnx/scan/2008/08/19">
  <PreScanPage><PageNumber>1</PageNumber><PageState>ReadyToUpload</PageState>
   <BufferInfo><ImageWidth>2550</ImageWidth><ImageHeight>3508</ImageHeight><BytesPerLine>7650</BytesPerLine></BufferInfo>
   <BinaryURL>/Scan/Jobs/2/Pages/1</BinaryURL></PreScanPage>
 </ScanJob></j:Job>"#;
        let s = ScanJobState::parse(xml).unwrap();
        assert!(s.ready() && !s.canceled());
        assert_eq!(s.binary_url.as_deref(), Some("/Scan/Jobs/2/Pages/1"));
        assert_eq!((s.image_size, s.bytes_per_line), (Some((2550, 3508)), Some(7650)));
        let done = ScanJobState::parse("<j:Job xmlns:j=\"x\"><j:JobState>Canceled</j:JobState></j:Job>").unwrap();
        assert!(done.canceled() && !done.ready());
        assert_eq!(location_path("http://localhost:8080/Jobs/JobList/2"), "/Jobs/JobList/2");
        assert_eq!(location_path("/Jobs/JobList/2"), "/Jobs/JobList/2");
    }
}
