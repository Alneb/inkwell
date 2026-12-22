//! inkwell's IPP printer (IPP/2.0, IPP Everywhere): one printer, its jobs in the spool.
//!
//! The protocol layer only: requests arrive parsed (the `ipp` crate's codec), documents are
//! decompressed into the spool, and the queue worker prints them like any other job. Option
//! values are never hardwired: media come from the PPD ([`media`]), and IPP's
//! `print-color-mode`, `print-quality` and `media-type` map to PPD choices through the host
//! config ([`IppConfig`]). Defaults are the host config's PPD defaults, read back through the
//! same maps.
//!
//! Operations: Print-Job, Validate-Job, Create-Job, Send-Document, Close-Job, Cancel-Job,
//! Cancel-My-Jobs, Get-Job-Attributes, Get-Jobs, Get-Printer-Attributes, Identify-Printer, and
//! Release-Job for a job that waits for a person (between the sides of a manual two-sided job).

pub mod attrs;
pub mod dnssd;
pub mod icon;
pub mod media;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use ipp::attribute::{IppAttribute, IppAttributeGroup};
use ipp::model::{DelimiterTag, IppVersion, Operation, StatusCode};
use ipp::request::IppRequestResponse;
use ipp::value::IppValue;
/// Job attribute values for [`Printer::job_template`].
pub use ipp::value::IppValue as Value;
use serde::Deserialize;

use attrs::*;
use inkwell_spool::{CancelResult, Job, NewJob, Spool, State};

/// How long a Create-Job may wait for its document.
pub const MULTIPLE_OPERATION_TIMEOUT: Duration = Duration::from_secs(300);

/// The `ipp` section of the host config.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IppConfig {
    /// printer-name (also the DNS-SD instance name).
    pub name: String,
    #[serde(default)]
    pub info: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    /// `geo:` URI.
    #[serde(default)]
    pub geo_location: Option<String>,
    /// printer-uuid; derived from the device serial when absent.
    #[serde(default)]
    pub uuid: Option<String>,
    /// Where the server listens, e.g. `0.0.0.0:8631`.
    pub listen: std::net::SocketAddr,
    /// Resource path of the printer.
    #[serde(default = "default_path")]
    pub path: String,
    /// print-color-mode keyword → PPD choices, e.g. `"monochrome": {"ColorModel": "KGray"}`.
    pub color_modes: BTreeMap<String, BTreeMap<String, String>>,
    /// print-quality (3 draft, 4 normal, 5 high) → PPD choices.
    pub qualities: BTreeMap<String, BTreeMap<String, String>>,
    /// media-type keyword → PPD choices, e.g. `"stationery": {"MediaType": "Plain"}`.
    #[serde(default)]
    pub media_types: BTreeMap<String, BTreeMap<String, String>>,
    /// Largest document accepted, bytes.
    #[serde(default = "default_max_document")]
    pub max_document_bytes: u64,
    #[serde(default)]
    pub organization: String,
    #[serde(default)]
    pub organizational_unit: String,
    /// Rated speed (pages-per-minute): black and, when colour is offered, colour.
    #[serde(default = "one")]
    pub pages_per_minute: i32,
    #[serde(default = "one")]
    pub pages_per_minute_color: i32,
}

fn one() -> i32 {
    1
}

fn default_path() -> String {
    "/ipp/print".into()
}
fn default_max_document() -> u64 {
    512 << 20
}

/// IPP printer-state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrinterState {
    Idle = 3,
    Processing = 4,
    Stopped = 5,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Supply {
    pub name: String,
    /// A marker-colors value: `#000000`, `#00FFFF#FF00FF#FFFF00` (tri-colour) …
    pub color: String,
    /// Percent, or -1 unknown, -2 missing (IPP's marker-levels conventions: -1 unknown, -3 "some").
    pub level: i32,
}

/// What changes while the server runs (from LEDM status and the spool).
#[derive(Clone, Debug)]
pub struct Live {
    pub state: PrinterState,
    pub reasons: Vec<String>,
    pub message: String,
    pub changed: i64,
    pub supplies: Vec<Supply>,
    pub queued: i32,
}

impl Default for Live {
    fn default() -> Self {
        Self { state: PrinterState::Idle, reasons: vec!["none".into()], message: String::new(), changed: now(), supplies: vec![], queued: 0 }
    }
}

/// What is fixed for the server's life.
#[derive(Clone, Debug)]
pub struct Static {
    pub make_and_model: String,
    pub device_id: String,
    pub uuid: String,
    pub media: Vec<media::Medium>,
    /// HWMargins as left, bottom, right, top in hundredths of mm.
    pub margins: [i32; 4],
    /// The host config's PPD defaults.
    pub defaults: BTreeMap<String, String>,
    pub config_time: i64,
    /// Two-sided jobs are offered (printed manually: the person turns the stack over).
    pub two_sided: bool,
}

impl Static {
    pub fn new(ppd: &inkwell_ppd::Ppd, device_id: &str, uuid: Option<&str>, defaults: BTreeMap<String, String>) -> Result<Self, String> {
        let media = media::media(ppd);
        if media.is_empty() {
            return Err("the PPD lists no page sizes".into());
        }
        let m = ppd.hw_margins().unwrap_or([0.0; 4]);
        let serial = device_id.split(';').find_map(|f| f.strip_prefix("SN:").or_else(|| f.strip_prefix("SERN:"))).unwrap_or("");
        let field = |k: &str| device_id.split(';').find_map(|f| f.strip_prefix(k)).map(str::to_string);
        let make_and_model = match (field("MFG:"), field("MDL:")) {
            (Some(mfg), Some(mdl)) => format!("{mfg} {mdl}"),
            _ => ppd.attr("ModelName").unwrap_or("Printer").trim_matches('"').to_string(),
        };
        Ok(Self {
            make_and_model,
            device_id: if device_id.is_empty() {
                ppd.attr("1284DeviceID").unwrap_or("MFG:Unknown;MDL:Unknown;").trim_matches('"').to_string()
            } else {
                device_id.to_string()
            },
            uuid: uuid.map(str::to_string).unwrap_or_else(|| uuid_from(&format!("inkwell:{serial}:{}", ppd.attr("ModelName").unwrap_or("")))),
            media,
            margins: [media::pt_to_hmm(m[0]), media::pt_to_hmm(m[1]), media::pt_to_hmm(m[2]), media::pt_to_hmm(m[3])],
            defaults,
            config_time: now(),
            two_sided: false,
        })
    }
}

/// A stable UUID-shaped id from a string (FNV-1a 128, version/variant bits set as for v8).
pub fn uuid_from(s: &str) -> String {
    let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
    for b in s.bytes() {
        h ^= b as u128;
        h = h.wrapping_mul(0x0000000001000000000000000000013B);
    }
    let mut b = h.to_be_bytes();
    b[6] = (b[6] & 0x0F) | 0x80;
    b[8] = (b[8] & 0x3F) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &x[0..8], &x[8..12], &x[12..16], &x[16..20], &x[20..32])
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// An IPP error: status plus a message for status-message.
#[derive(Debug)]
pub struct Failure(pub StatusCode, pub String);

impl<E: std::fmt::Display> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure(StatusCode::ServerErrorInternalError, e.to_string())
    }
}

fn fail<T>(code: StatusCode, msg: impl Into<String>) -> Result<T, Failure> {
    Err(Failure(code, msg.into()))
}

/// The printer: configuration, fixed facts, live state, and the spool directory.
pub struct Printer {
    pub cfg: IppConfig,
    pub st: Static,
    pub live: Arc<RwLock<Live>>,
    pub spool_dir: PathBuf,
}

/// Where a request came from, for URIs in replies.
pub struct Origin {
    /// `host:port` as the client addressed us (the HTTP Host header).
    pub host: String,
    pub tls: bool,
}

impl Origin {
    pub fn base(&self, path: &str) -> String {
        format!("{}://{}{}", if self.tls { "ipps" } else { "ipp" }, self.host, path)
    }
    /// The same host over HTTP(S), for icons and the status page.
    pub fn http(&self, path: &str) -> String {
        format!("{}://{}{}", if self.tls { "https" } else { "http" }, self.host, path)
    }
}

// ---- reading request attributes ----

fn group(req: &IppRequestResponse, tag: DelimiterTag) -> impl Iterator<Item = &IppAttribute> {
    req.attributes().groups_of(tag).flat_map(|g| g.attributes().iter())
}
fn op_attr<'a>(req: &'a IppRequestResponse, n: &str) -> Option<&'a IppValue> {
    group(req, DelimiterTag::OperationAttributes).find(|a| a.name().as_str() == n).map(|a| a.value())
}
fn as_str(v: &IppValue) -> Option<&str> {
    Some(match v {
        IppValue::Keyword(s) | IppValue::MimeMediaType(s) | IppValue::MemberAttrName(s) => s,
        IppValue::NameWithoutLanguage(s) => s,
        IppValue::NameWithLanguage { name, .. } => name,
        IppValue::TextWithoutLanguage(s) => s,
        IppValue::TextWithLanguage { text, .. } => text,
        IppValue::Uri(s) | IppValue::UriScheme(s) => s,
        IppValue::Charset(s) => s,
        IppValue::NaturalLanguage(s) => s,
        _ => return None,
    })
}
fn as_int(v: &IppValue) -> Option<i32> {
    match v {
        IppValue::Integer(i) | IppValue::Enum(i) => Some(*i),
        _ => None,
    }
}
fn as_bool(v: &IppValue) -> Option<bool> {
    match v {
        IppValue::Boolean(b) => Some(*b),
        _ => None,
    }
}
fn values(v: &IppValue) -> Vec<&IppValue> {
    match v {
        IppValue::Array(a) => a.iter().collect(),
        v => vec![v],
    }
}
fn member<'a>(v: &'a IppValue, n: &str) -> Option<&'a IppValue> {
    match v {
        IppValue::Collection(m) => m.iter().find(|(k, _)| k.as_str() == n).map(|(_, v)| v),
        _ => None,
    }
}

/// A job's choices in IPP terms (keywords as IPP names them), for jobs not sent over IPP.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Choices {
    pub copies: Option<i32>,
    /// PWG media name, e.g. `iso_a4_210x297mm`.
    pub media: Option<String>,
    pub media_type: Option<String>,
    pub color_mode: Option<String>,
    /// 3 draft, 4 normal, 5 high.
    pub quality: Option<i32>,
    pub sides: Option<String>,
    pub scaling: Option<String>,
    /// Pages to print, e.g. `1-3,5`.
    pub page_ranges: Option<String>,
    /// Pages per sheet.
    pub number_up: Option<i32>,
    /// Print as a booklet (two-sided, folding order).
    pub booklet: bool,
    /// Leave out the config's filters (the boldness correction) for this job.
    pub no_filters: bool,
}

/// `1-3,5` → [(1,3),(5,5)]; None when malformed, empty, or a range runs backwards.
pub fn parse_ranges(s: &str) -> Option<Vec<(i32, i32)>> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse().ok()?, b.trim().parse().ok()?),
            None => {
                let n = part.parse().ok()?;
                (n, n)
            }
        };
        if a < 1 || b < a {
            return None;
        }
        out.push((a, b));
    }
    (!out.is_empty()).then_some(out)
}

/// A job template in spool terms: PPD choices, copies, and the attributes stored with the job.
/// The job attribute (`"off"`) that leaves the config's filters out of a web job.
pub const NO_FILTERS: &str = "inkwell-filters";

#[derive(Debug, Clone)]
pub struct JobTemplate {
    pub options: Vec<(String, String)>,
    pub copies: u32,
    pub attrs: serde_json::Map<String, serde_json::Value>,
}

/// A request's job template, checked and turned into spool terms.
struct Template {
    options: Vec<(String, String)>,
    copies: u32,
    /// Stored with the job, echoed in job attributes.
    attrs: serde_json::Map<String, serde_json::Value>,
    /// Attributes or values we do not support: (name, value as sent).
    unsupported: Vec<(String, IppValue)>,
}

impl Printer {
    pub fn live(&self) -> Live {
        self.live.read().unwrap().clone()
    }

    /// Handles one request; never fails (errors become IPP status codes).
    pub fn handle(&self, req: IppRequestResponse, origin: &Origin) -> IppRequestResponse {
        let version = req.header().version;
        let id = req.header().request_id;
        let op = req.header().operation_or_status;
        let result = self.dispatch(req, origin);
        let (status, msg, groups) = match result {
            Ok((status, groups)) => (status, None, groups),
            Err(Failure(code, msg)) => {
                tracing::info!(op = format!("{op:#06x}"), status = ?code, "{msg}");
                (code, Some(msg), vec![])
            }
        };
        let major = version.0 >> 8;
        let version = if (1..=2).contains(&major) { version } else { IppVersion::v2_0() };
        let mut resp = IppRequestResponse::new_response(version, status, id).expect("response header");
        if let Some(m) = msg {
            resp.attributes_mut().add(DelimiterTag::OperationAttributes, IppAttribute::with_name("status-message", text(&m)).unwrap());
        }
        for g in groups {
            resp.attributes_mut().groups_mut().push(g);
        }
        resp
    }

    fn dispatch(&self, req: IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let v = req.header().version.0;
        if !(1..=2).contains(&(v >> 8)) {
            return fail(StatusCode::ServerErrorVersionNotSupported, format!("IPP/{}.{} is not supported", v >> 8, v & 0xFF));
        }
        // RFC 8011 §4.1.4: charset and language come first among the operation attributes.
        let first: Vec<&str> = group(&req, DelimiterTag::OperationAttributes).take(2).map(|a| a.name().as_str()).collect();
        if first != ["attributes-charset", "attributes-natural-language"] {
            return fail(StatusCode::ClientErrorBadRequest, "attributes-charset and attributes-natural-language must come first");
        }
        if req.attributes().groups().iter().filter(|g| g.tag() == DelimiterTag::OperationAttributes).count() > 1 {
            return fail(StatusCode::ClientErrorBadRequest, "more than one operation attributes group");
        }
        if req.header().request_id == 0 {
            return fail(StatusCode::ClientErrorBadRequest, "request-id must not be 0");
        }
        let op = <Operation as num_traits::FromPrimitive>::from_i16(req.header().operation_or_status);
        let targets_printer = op_attr(&req, "printer-uri").is_some();
        let targets_job = op_attr(&req, "job-uri").is_some();
        if !targets_printer && !targets_job {
            return fail(StatusCode::ClientErrorBadRequest, "missing printer-uri");
        }
        match op {
            Some(Operation::GetPrinterAttributes) => self.get_printer_attributes(&req, origin),
            Some(Operation::ValidateJob) => self.validate_job(&req),
            Some(Operation::PrintJob) => self.print_job(req, origin),
            Some(Operation::CreateJob) => self.create_job(&req, origin),
            Some(Operation::SendDocument) => self.send_document(req, origin),
            Some(Operation::CloseJob) => self.close_job(&req, origin),
            Some(Operation::CancelJob) => self.cancel_job(&req),
            Some(Operation::CancelMyJobs) => self.cancel_my_jobs(&req),
            Some(Operation::ReleaseJob) => self.release_job(&req),
            Some(Operation::GetJobAttributes) => self.get_job_attributes(&req, origin),
            Some(Operation::GetJobs) => self.get_jobs(&req, origin),
            Some(Operation::IdentifyPrinter) => {
                tracing::info!(user = self.user(&req), "Identify-Printer");
                Ok((StatusCode::SuccessfulOk, vec![]))
            }
            _ => fail(StatusCode::ServerErrorOperationNotSupported, format!("operation {:#06x} is not supported", req.header().operation_or_status)),
        }
    }

    fn spool(&self) -> Result<Spool, Failure> {
        Spool::open(&self.spool_dir).map_err(|e| Failure(StatusCode::ServerErrorInternalError, e.to_string()))
    }

    fn user(&self, req: &IppRequestResponse) -> String {
        op_attr(req, "requesting-user-name").and_then(as_str).filter(|s| !s.is_empty()).unwrap_or("anonymous").to_string()
    }

    fn requested(req: &IppRequestResponse) -> Vec<String> {
        op_attr(req, "requested-attributes").map(|v| values(v).into_iter().filter_map(as_str).map(str::to_string).collect()).unwrap_or_default()
    }

    // ---- printer ----

    fn get_printer_attributes(&self, req: &IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        if let Some(f) = op_attr(req, "document-format").and_then(as_str)
            && !FORMATS.contains(&f)
        {
            return fail(StatusCode::ClientErrorDocumentFormatNotSupported, format!("{f} is not supported"));
        }
        let requested = Self::requested(req);
        let mut live = self.live();
        live.queued = self.spool()?.list(1000)?.iter().filter(|j| !j.state.is_terminal()).count() as i32;
        let base = vec![origin.base(&self.cfg.path)];
        let web = Web { status: origin.http("/"), icons: icon::SIZES.iter().map(|s| origin.http(&format!("{}/icon-{s}.png", self.cfg.path))).collect() };
        let mut g = IppAttributeGroup::new(DelimiterTag::PrinterAttributes);
        for (n, v) in printer_attributes(&self.st, &self.cfg, &live, &base, &web, now()) {
            if wanted(&requested, n, group_of(n)) {
                g.attributes_mut().push(IppAttribute::with_name(n, v).unwrap());
            }
        }
        Ok((StatusCode::SuccessfulOk, vec![g]))
    }

    // ---- job template ----

    fn template(&self, req: &IppRequestResponse) -> Result<Template, Failure> {
        let job: Vec<(&str, &IppValue)> = group(req, DelimiterTag::JobAttributes).map(|a| (a.name().as_str(), a.value())).collect();
        Ok(self.template_of(&job, op_attr(req, "job-name").and_then(as_str)))
    }

    /// The job template from job attributes (as a request sends them) and the job name.
    fn template_of(&self, job: &[(&str, &IppValue)], job_name: Option<&str>) -> Template {
        let job_attr = |n: &str| job.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
        let mut t = Template { options: vec![], copies: 1, attrs: Default::default(), unsupported: vec![] };
        let mut unsupported = |n: &str, v: &IppValue| t.unsupported.push((n.to_string(), v.clone()));
        let mut opts: Vec<(String, String)> = vec![];
        let mut attrs = serde_json::Map::new();
        let mut copies = 1u32;

        if let Some(v) = job_attr("copies") {
            match as_int(v) {
                Some(n @ 1..=99) => {
                    copies = n as u32;
                    attrs.insert("copies".into(), n.into());
                }
                _ => unsupported("copies", v),
            }
        }
        // media or media-col (media-col wins when both are sent).
        let mut medium = None;
        if let Some(v) = job_attr("media") {
            match as_str(v).and_then(|n| media::find(&self.st.media, Some(n), None)) {
                Some(m) => medium = Some(m),
                None => unsupported("media", v),
            }
        }
        if let Some(mc) = job_attr("media-col") {
            let size = member(mc, "media-size").and_then(|s| Some((as_int(member(s, "x-dimension")?)?, as_int(member(s, "y-dimension")?)?)));
            let size_name = member(mc, "media-size-name").and_then(as_str);
            if size.is_some() || size_name.is_some() {
                match media::find(&self.st.media, size_name, size) {
                    Some(m) => medium = Some(m),
                    None => unsupported("media-col", mc),
                }
            }
            if let Some(mt) = member(mc, "media-type") {
                match as_str(mt).and_then(|k| self.cfg.media_types.get(k).map(|c| (k, c))) {
                    Some((k, choices)) => {
                        opts.extend(choices.iter().map(|(a, b)| (a.clone(), b.clone())));
                        attrs.insert("media-type".into(), k.into());
                    }
                    None => unsupported("media-col", mc),
                }
            }
        }
        if let Some(m) = medium {
            opts.push(("PageSize".into(), m.ppd.clone()));
            attrs.insert("media".into(), m.pwg.clone().into());
        }
        for (ipp_name, map) in [("print-color-mode", &self.cfg.color_modes), ("print-quality", &self.cfg.qualities)] {
            if let Some(v) = job_attr(ipp_name) {
                let key = match v {
                    IppValue::Enum(i) | IppValue::Integer(i) => Some(i.to_string()),
                    v => as_str(v).map(str::to_string),
                };
                // auto colour modes take the default mapping.
                let key = key.map(|k| if k == "auto" || k == "auto-monochrome" { default_of(map, &self.st.defaults).unwrap_or(&k).to_string() } else { k });
                match key.as_deref().and_then(|k| map.get(k).map(|c| (k, c))) {
                    Some((k, choices)) => {
                        opts.extend(choices.iter().map(|(a, b)| (a.clone(), b.clone())));
                        attrs.insert(ipp_name.into(), k.into());
                    }
                    None => unsupported(ipp_name, v),
                }
            }
        }
        if let Some(v) = job_attr("sides") {
            match as_str(v) {
                Some("one-sided") => {}
                Some(k @ ("two-sided-long-edge" | "two-sided-short-edge")) if self.st.two_sided => {
                    attrs.insert("sides".into(), k.into());
                }
                _ => unsupported("sides", v),
            }
        }
        if let Some(v) = job_attr("number-up") {
            match as_int(v) {
                Some(1) => {}
                Some(n @ (2 | 4 | 6 | 9 | 16)) => {
                    attrs.insert("number-up".into(), n.into());
                }
                _ => unsupported("number-up", v),
            }
        }
        if let Some(v) = job_attr("imposition-template") {
            match as_str(v) {
                Some("none") => {}
                // A booklet is printed two-sided on the short edge, whatever `sides` said.
                Some("booklet") if self.st.two_sided && !attrs.contains_key("number-up") => {
                    attrs.insert("imposition-template".into(), "booklet".into());
                    attrs.insert("sides".into(), "two-sided-short-edge".into());
                }
                _ => unsupported("imposition-template", v),
            }
        }
        if let Some(v) = job_attr("page-ranges") {
            let ranges: Option<Vec<(i32, i32)>> = values(v)
                .into_iter()
                .map(|r| match r {
                    IppValue::RangeOfInteger { min, max } if *min >= 1 && max >= min => Some((*min, *max)),
                    _ => None,
                })
                .collect();
            match ranges {
                Some(r) => {
                    let list = r.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect::<Vec<_>>().join(",");
                    attrs.insert("page-ranges".into(), list.into());
                }
                None => unsupported("page-ranges", v),
            }
        }
        for n in [
            "print-scaling",
            "orientation-requested",
            "finishings",
            "output-bin",
            "print-content-optimize",
            "print-rendering-intent",
            "printer-resolution",
            "multiple-document-handling",
        ] {
            if let Some(v) = job_attr(n) {
                let ok = match n {
                    "print-scaling" => matches!(as_str(v), Some("auto" | "auto-fit" | "fill" | "fit" | "none")),
                    "orientation-requested" => matches!(as_int(v), Some(3..=6)),
                    "finishings" => values(v).iter().all(|x| as_int(x) == Some(3)),
                    "output-bin" => as_str(v) == Some("face-up"),
                    "print-content-optimize" => matches!(as_str(v), Some("auto" | "graphic" | "photo" | "text" | "text-and-graphic")),
                    "print-rendering-intent" => as_str(v) == Some("auto"),
                    "printer-resolution" => matches!(v, IppValue::Resolution { cross_feed: 600, feed: 600, units: 3 }),
                    _ => matches!(as_str(v), Some("separate-documents-uncollated-copies" | "separate-documents-collated-copies")),
                };
                if ok {
                    if let Some(s) = as_str(v) {
                        attrs.insert(n.into(), s.into());
                    }
                } else {
                    unsupported(n, v);
                }
            }
        }
        // Anything else in the job group we do not know.
        let known: Vec<&str> = JOB_CREATION.to_vec();
        for &(n, v) in job {
            if !known.contains(&n) && n != "job-priority" && n != "job-hold-until" && n != "job-sheets" {
                unsupported(n, v);
            }
        }
        if let Some(n) = job_name {
            attrs.insert("job-name".into(), n.into());
        }
        t.options = opts;
        t.copies = copies;
        t.attrs = attrs;
        t
    }

    /// A job template from plain choices (the web app), as [`Printer::job_template`].
    pub fn template_for(&self, c: &Choices, job_name: &str) -> Result<JobTemplate, String> {
        for v in [&c.media, &c.media_type, &c.color_mode, &c.sides, &c.scaling, &c.page_ranges].into_iter().flatten() {
            if v.len() > 255 || !v.is_ascii() {
                return Err(format!("not a valid choice: {v:?}"));
            }
        }
        let kw = attrs::kw;
        let mut job: Vec<(&str, IppValue)> = Vec::new();
        if let Some(n) = c.copies {
            job.push(("copies", IppValue::Integer(n)));
        }
        if let Some(m) = &c.media {
            job.push(("media", kw(m)));
        }
        if let Some(t) = &c.media_type {
            job.push(("media-col", attrs::col(vec![("media-type", kw(t))])));
        }
        if let Some(m) = &c.color_mode {
            job.push(("print-color-mode", kw(m)));
        }
        if let Some(q) = c.quality {
            job.push(("print-quality", IppValue::Enum(q)));
        }
        if let Some(s) = &c.sides {
            job.push(("sides", kw(s)));
        }
        if let Some(s) = &c.scaling {
            job.push(("print-scaling", kw(s)));
        }
        if let Some(n) = c.number_up {
            job.push(("number-up", IppValue::Integer(n)));
        }
        if c.booklet {
            job.push(("imposition-template", kw("booklet")));
        }
        if let Some(r) = &c.page_ranges {
            let ranges = parse_ranges(r).ok_or_else(|| format!("pages: {r:?} is not a list of pages like 1-3,5"))?;
            job.push(("page-ranges", IppValue::Array(ranges.into_iter().map(|(min, max)| IppValue::RangeOfInteger { min, max }).collect())));
        }
        let mut t = self.job_template(&job, job_name)?;
        if c.no_filters {
            t.attrs.insert(NO_FILTERS.into(), "off".into());
        }
        Ok(t)
    }

    /// A job template for a job not sent over IPP (the web app): the same checks and mapping as
    /// an IPP job with these job attributes. Anything unsupported is refused, by name.
    pub fn job_template(&self, job: &[(&str, IppValue)], job_name: &str) -> Result<JobTemplate, String> {
        let refs: Vec<(&str, &IppValue)> = job.iter().map(|(n, v)| (*n, v)).collect();
        let t = self.template_of(&refs, Some(job_name));
        if !t.unsupported.is_empty() {
            let names: Vec<String> = t.unsupported.iter().map(|(n, v)| format!("{n}={v}")).collect();
            return Err(format!("not supported: {}", names.join(", ")));
        }
        Ok(JobTemplate { options: t.options, copies: t.copies, attrs: t.attrs })
    }

    /// Checks document-format and compression; returns (format, compression).
    fn document_params(&self, req: &IppRequestResponse) -> Result<(String, Option<String>), Failure> {
        let format = op_attr(req, "document-format").and_then(as_str).unwrap_or("application/octet-stream").to_string();
        if !FORMATS.contains(&format.as_str()) {
            return fail(StatusCode::ClientErrorDocumentFormatNotSupported, format!("{format} is not supported"));
        }
        let compression = op_attr(req, "compression").and_then(as_str).map(str::to_string);
        if let Some(c) = &compression
            && !["none", "deflate", "gzip"].contains(&c.as_str())
        {
            return fail(StatusCode::ClientErrorCompressionNotSupported, format!("{c} compression is not supported"));
        }
        Ok((format, compression.filter(|c| c != "none")))
    }

    /// Unsupported template values: an error with fidelity, else reported back.
    fn check_fidelity(req: &IppRequestResponse, t: &Template) -> Result<(StatusCode, Option<IppAttributeGroup>), Failure> {
        if t.unsupported.is_empty() {
            return Ok((StatusCode::SuccessfulOk, None));
        }
        let mut g = IppAttributeGroup::new(DelimiterTag::UnsupportedAttributes);
        for (n, v) in &t.unsupported {
            if let Ok(a) = IppAttribute::with_name(n.as_str(), v.clone()) {
                g.attributes_mut().push(a);
            }
        }
        if op_attr(req, "ipp-attribute-fidelity").and_then(as_bool) == Some(true) {
            return Err(Failure(
                StatusCode::ClientErrorAttributesOrValuesNotSupported,
                format!("unsupported: {}", t.unsupported.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")),
            ));
        }
        Ok((StatusCode::SuccessfulOkIgnoredOrSubstitutedAttributes, Some(g)))
    }

    fn validate_job(&self, req: &IppRequestResponse) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        self.document_params(req)?;
        let t = self.template(req)?;
        let (status, unsupported) = Self::check_fidelity(req, &t)?;
        Ok((status, unsupported.into_iter().collect()))
    }

    /// Decompresses the request's document into a file under the spool, size-capped.
    fn receive(&self, req: IppRequestResponse, compression: Option<&str>) -> Result<PathBuf, Failure> {
        let dir = self.spool_dir.join("incoming");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("doc-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let payload = req.into_payload();
        let mut reader: Box<dyn Read> = match compression {
            Some("gzip") => Box::new(flate2::read::MultiGzDecoder::new(payload)),
            Some("deflate") => Box::new(flate2::read::DeflateDecoder::new(payload)),
            _ => Box::new(payload),
        };
        let mut f = std::fs::File::create(&path)?;
        let limit = self.cfg.max_document_bytes;
        let n = std::io::copy(&mut (&mut reader).take(limit + 1), &mut f);
        let cleanup = |e: Failure| {
            let _ = std::fs::remove_file(&path);
            e
        };
        let n = n.map_err(|e| cleanup(Failure(StatusCode::ClientErrorDocumentFormatError, format!("reading the document: {e}"))))?;
        if n > limit {
            return Err(cleanup(Failure(StatusCode::ClientErrorRequestEntityTooLong, format!("documents are limited to {limit} bytes"))));
        }
        if n == 0 {
            return Err(cleanup(Failure(StatusCode::ClientErrorBadRequest, "no document data".into())));
        }
        Ok(path)
    }

    fn print_job(&self, req: IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let (format, compression) = self.document_params(&req)?;
        let t = self.template(&req)?;
        let (status, unsupported) = Self::check_fidelity(&req, &t)?;
        let user = self.user(&req);
        let title = op_attr(&req, "job-name").or_else(|| op_attr(&req, "document-name")).and_then(as_str).unwrap_or("untitled").to_string();
        let mut attrs = t.attrs.clone();
        attrs.insert("document-format".into(), format.into());
        let doc = self.receive(req, compression.as_deref())?;
        let mut spool = self.spool()?;
        let id = spool.submit(&NewJob { user, title, options: t.options, copies: t.copies, attrs }, &doc);
        let _ = std::fs::remove_file(&doc);
        let id = id?;
        tracing::info!(job = id, "Print-Job queued");
        let job = spool.get(id)?;
        let mut groups: Vec<IppAttributeGroup> = unsupported.into_iter().collect();
        groups.push(self.job_group(&job, origin, &["job-id", "job-uri", "job-state", "job-state-reasons", "job-state-message"].map(String::from)));
        Ok((status, groups))
    }

    fn create_job(&self, req: &IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let t = self.template(req)?;
        let (status, unsupported) = Self::check_fidelity(req, &t)?;
        let user = self.user(req);
        let title = op_attr(req, "job-name").and_then(as_str).unwrap_or("untitled").to_string();
        let mut spool = self.spool()?;
        spool.expire_incoming(MULTIPLE_OPERATION_TIMEOUT)?;
        let id = spool.create(&NewJob { user, title, options: t.options, copies: t.copies, attrs: t.attrs })?;
        let job = spool.get(id)?;
        let mut groups: Vec<IppAttributeGroup> = unsupported.into_iter().collect();
        groups.push(self.job_group(&job, origin, &["job-id", "job-uri", "job-state", "job-state-reasons", "job-state-message"].map(String::from)));
        Ok((status, groups))
    }

    /// The job a job operation names (job-uri, or printer-uri + job-id).
    fn target_job(&self, req: &IppRequestResponse, spool: &Spool) -> Result<Job, Failure> {
        let id = match op_attr(req, "job-id").and_then(as_int) {
            Some(id) => id as i64,
            None => match op_attr(req, "job-uri").and_then(as_str).and_then(|u| u.rsplit('/').next()?.parse::<i64>().ok()) {
                Some(id) => id,
                None => return fail(StatusCode::ClientErrorBadRequest, "missing job-id"),
            },
        };
        spool.get(id).map_err(|_| Failure(StatusCode::ClientErrorNotFound, format!("no job {id}")))
    }

    fn send_document(&self, req: IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let mut spool = self.spool()?;
        let job = self.target_job(&req, &spool)?;
        if !job.incoming || job.state != State::Pending {
            return if job.state == State::Pending || job.state == State::Processing {
                fail(StatusCode::ServerErrorMultipleDocumentJobsNotSupported, "this printer takes one document per job")
            } else {
                fail(StatusCode::ClientErrorNotPossible, format!("job {} is {}", job.id, job.state))
            };
        }
        if op_attr(&req, "last-document").and_then(as_bool).is_none() {
            return fail(StatusCode::ClientErrorBadRequest, "missing last-document");
        }
        let (format, compression) = self.document_params(&req)?;
        let doc = self.receive(req, compression.as_deref());
        let doc = match doc {
            Ok(d) => d,
            // last-document=true with no data closes a job that never got a document.
            Err(Failure(StatusCode::ClientErrorBadRequest, _)) => {
                spool.cancel(job.id, "closed without a document")?;
                let job = spool.get(job.id)?;
                return Ok((StatusCode::SuccessfulOk, vec![self.job_group(&job, origin, &[])]));
            }
            Err(e) => return Err(e),
        };
        let mut attrs = serde_json::Map::new();
        attrs.insert("document-format".into(), format.into());
        let r = spool.attach(job.id, &doc, &attrs);
        let _ = std::fs::remove_file(&doc);
        r?;
        tracing::info!(job = job.id, "Send-Document queued");
        let job = spool.get(job.id)?;
        Ok((
            StatusCode::SuccessfulOk,
            vec![self.job_group(&job, origin, &["job-id", "job-uri", "job-state", "job-state-reasons", "job-state-message"].map(String::from))],
        ))
    }

    fn close_job(&self, req: &IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let mut spool = self.spool()?;
        let job = self.target_job(req, &spool)?;
        if job.incoming && job.state == State::Pending {
            // Closed with no document: nothing to print.
            spool.cancel(job.id, "closed without a document")?;
        }
        let job = spool.get(job.id)?;
        Ok((StatusCode::SuccessfulOk, vec![self.job_group(&job, origin, &["job-id", "job-uri", "job-state", "job-state-reasons"].map(String::from))]))
    }

    fn cancel_job(&self, req: &IppRequestResponse) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let mut spool = self.spool()?;
        let job = self.target_job(req, &spool)?;
        match spool.cancel(job.id, &format!("canceled by {}", self.user(req)))? {
            CancelResult::Canceled | CancelResult::Requested => Ok((StatusCode::SuccessfulOk, vec![])),
            CancelResult::AlreadyEnded(s) => fail(StatusCode::ClientErrorNotPossible, format!("job {} is already {s}", job.id)),
        }
    }

    fn release_job(&self, req: &IppRequestResponse) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let spool = self.spool()?;
        let job = self.target_job(req, &spool)?;
        if spool.release(job.id)? {
            tracing::info!(job = job.id, user = self.user(req), "Release-Job");
            Ok((StatusCode::SuccessfulOk, vec![]))
        } else {
            fail(StatusCode::ClientErrorNotPossible, format!("job {} is not held", job.id))
        }
    }

    fn cancel_my_jobs(&self, req: &IppRequestResponse) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let user = self.user(req);
        let mut spool = self.spool()?;
        let mine: Vec<i64> = spool.list(1000)?.into_iter().filter(|j| j.user == user && !j.state.is_terminal()).map(|j| j.id).collect();
        for id in mine {
            spool.cancel(id, &format!("canceled by {user}"))?;
        }
        Ok((StatusCode::SuccessfulOk, vec![]))
    }

    // ---- job attributes ----

    fn job_group(&self, job: &Job, origin: &Origin, requested: &[String]) -> IppAttributeGroup {
        let base = origin.base(&self.cfg.path);
        let mut g = IppAttributeGroup::new(DelimiterTag::JobAttributes);
        let live = self.live();
        let printer_stopped = live.state == PrinterState::Stopped;
        let mut reasons: Vec<&str> = match job.state {
            State::Pending if job.incoming => vec!["job-incoming"],
            State::Pending => vec!["job-queued"],
            State::Processing if job.cancel_requested => vec!["processing-to-stop-point"],
            State::Processing if job.held.is_some() => vec!["job-suspended-by-system"],
            State::Processing => vec!["job-printing"],
            State::Completed if job.message.is_some() => vec!["job-completed-with-warnings"],
            State::Completed => vec!["job-completed-successfully"],
            State::Canceled => vec!["job-canceled-by-user"],
            State::Aborted => vec![job.reason.as_deref().unwrap_or("aborted-by-system"), "job-completed-with-errors"],
        };
        // A job that cannot go on because of the printer says so (PWG 5100.11 printer-stopped).
        if !job.state.is_terminal() && printer_stopped {
            reasons.push("printer-stopped");
        }
        let state = match job.state {
            State::Pending => 3,
            State::Processing if job.held.is_some() && !job.cancel_requested => 6,
            State::Processing => 5,
            State::Completed => 9,
            State::Canceled => 7,
            State::Aborted => 8,
        };
        // While it runs, what it does now; queued behind a stopped printer, why it waits.
        let live_message = match job.state {
            State::Processing => job.held.clone().or_else(|| job.progress.clone()),
            State::Pending if printer_stopped && !live.message.is_empty() => Some(format!("waiting for the printer: {}", live.message)),
            _ => None,
        };
        let none = IppValue::new_no_value;
        let t = |o: Option<i64>| o.map(|v| int(v as i32)).unwrap_or_else(none);
        let s = |k: &str| job.attrs.get(k).and_then(|v| v.as_str());
        let mut list: Vec<(&str, IppValue)> = vec![
            ("job-id", int(job.id as i32)),
            ("job-uri", uri(&format!("{base}/{}", job.id))),
            ("job-uuid", uri(&format!("urn:uuid:{}", uuid_from(&format!("{}:job:{}:{}", self.st.uuid, job.id, job.created))))),
            ("job-printer-uri", uri(&base)),
            ("job-name", name(&job.title)),
            ("job-originating-user-name", name(&job.user)),
            ("job-state", enm(state)),
            ("job-state-reasons", kws(&reasons)),
            (
                "job-state-message",
                text(live_message.as_deref().or(job.message.as_deref()).unwrap_or(match state {
                    3 => "pending",
                    5 => "printing",
                    6 => "waiting",
                    9 => "completed",
                    7 => "canceled",
                    _ => "aborted",
                })),
            ),
            ("job-printer-up-time", int(now() as i32)),
            ("time-at-creation", int(job.created as i32)),
            ("time-at-processing", t(job.started)),
            ("time-at-completed", t(job.finished)),
            ("number-of-documents", int(if job.incoming { 0 } else { 1 })),
            ("job-impressions-completed", int(job.pages.unwrap_or(0) as i32 * job.copies as i32)),
            ("job-media-sheets-completed", int(job.pages.unwrap_or(0) as i32 * job.copies as i32)),
            ("copies", int(job.copies as i32)),
        ];
        if let Some(f) = s("document-format") {
            list.push(("document-format", mime(f)));
        }
        for k in ["media", "print-color-mode", "sides", "print-scaling", "output-bin"] {
            if let Some(v) = s(k) {
                list.push((k, kw(v)));
            }
        }
        if let Some(q) = s("print-quality").and_then(|q| q.parse().ok()) {
            list.push(("print-quality", enm(q)));
        }
        for (n, v) in list {
            if requested.is_empty() || requested.iter().any(|r| r == n || r == "all" || r == "job-description" || r == "job-template") {
                g.attributes_mut().push(IppAttribute::with_name(n, v).unwrap());
            }
        }
        g
    }

    fn get_job_attributes(&self, req: &IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let spool = self.spool()?;
        let job = self.target_job(req, &spool)?;
        Ok((StatusCode::SuccessfulOk, vec![self.job_group(&job, origin, &Self::requested(req))]))
    }

    fn get_jobs(&self, req: &IppRequestResponse, origin: &Origin) -> Result<(StatusCode, Vec<IppAttributeGroup>), Failure> {
        let which = op_attr(req, "which-jobs").and_then(as_str).unwrap_or("not-completed");
        if !["completed", "not-completed", "all"].contains(&which) {
            return fail(StatusCode::ClientErrorAttributesOrValuesNotSupported, format!("which-jobs={which} is not supported"));
        }
        let mine = op_attr(req, "my-jobs").and_then(as_bool).unwrap_or(false);
        let limit = op_attr(req, "limit").and_then(as_int).filter(|&l| l > 0).unwrap_or(1000) as usize;
        let user = self.user(req);
        let mut requested = Self::requested(req);
        if requested.is_empty() {
            requested = vec!["job-id".into(), "job-uri".into()];
        }
        let spool = self.spool()?;
        let groups = spool
            .list(1000)?
            .into_iter()
            .filter(|j| match which {
                "completed" => j.state.is_terminal(),
                "not-completed" => !j.state.is_terminal(),
                _ => true,
            })
            .filter(|j| !mine || j.user == user)
            .take(limit)
            .map(|j| self.job_group(&j, origin, &requested))
            .collect();
        Ok((StatusCode::SuccessfulOk, groups))
    }
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Parses a request from a reader (the HTTP body, already on disk) and answers it.
pub fn handle_stream(printer: &Printer, body: impl Read + Send + 'static, origin: &Origin) -> Vec<u8> {
    match ipp::parser::IppParser::new(ipp::reader::IppReader::new(body)).parse() {
        Ok(req) => printer.handle(req, origin).to_bytes().to_vec(),
        Err(e) => {
            tracing::info!("unparsable IPP request: {e}");
            let mut resp = IppRequestResponse::new_response(IppVersion::v2_0(), StatusCode::ClientErrorBadRequest, 0).expect("response");
            resp.attributes_mut()
                .add(DelimiterTag::OperationAttributes, IppAttribute::with_name("status-message", text(&format!("bad request: {e}"))).unwrap());
            resp.to_bytes().to_vec()
        }
    }
}

#[cfg(test)]
mod tests;
