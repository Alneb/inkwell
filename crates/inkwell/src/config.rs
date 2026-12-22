//! The configuration (JSON). Everything about a printer and its site lives here, never in code:
//! the PPD, the driver binary, the default choices, the scripted filters.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use inkwell_pipeline::filter::FilterSpec;
use inkwell_pipeline::render::Scaling;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The driver's PPD (gzip or plain).
    pub ppd: PathBuf,
    pub hpcups: PathBuf,
    #[serde(default = "default_gs")]
    pub gs: PathBuf,
    /// PPD option → choice used when a job does not say otherwise. Order is the PPD's.
    pub defaults: BTreeMap<String, String>,
    #[serde(default = "default_scaling")]
    pub scaling: Scaling,
    #[serde(default)]
    pub filters: Vec<FilterSpec>,
    /// Working files of jobs in progress.
    pub spool_dir: PathBuf,
    /// The printer as `lsusb` names it, e.g. "03f0:8711"; absent = the first suitable HP printer.
    #[serde(default)]
    pub usb_id: Option<String>,
    /// Optional: pick the printer by serial when several are attached.
    #[serde(default)]
    pub usb_serial: Option<String>,
    /// The IPP printer `inkwell serve` runs; absent = no IPP.
    #[serde(default)]
    pub ipp: Option<inkwell_ipp::IppConfig>,
    /// How this printer takes a stack back for its second side; absent = no two-sided jobs.
    #[serde(default)]
    pub manual_duplex: Option<inkwell_pipeline::sheets::ManualDuplex>,
    /// The SANE network scanner `inkwell serve` runs (saned-compatible); absent = none.
    #[serde(default)]
    pub sane: Option<SaneConfig>,
    /// The web app (served by `inkwell serve` on the IPP port); absent = defaults.
    #[serde(default)]
    pub web: WebConfig,
    /// Text recognition for searchable scanned PDFs; absent = scans are saved as pictures only.
    #[serde(default)]
    pub ocr: Option<OcrConfig>,
    /// Where scans may be sent from the web app (Paperless, folders); absent = nowhere.
    #[serde(default)]
    pub send: SendConfig,
}

/// Where scans may be sent. Secrets come from files, read at each send (so a rotated token
/// needs no restart). `{user}` in a folder's address becomes the sender's name (signed-in
/// user, or `guests`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SendConfig {
    pub paperless: Option<PaperlessConfig>,
    pub folders: Vec<FolderConfig>,
}

/// Paperless-ngx: a scan becomes a new document there. Either dropped in its consume folder
/// (`inbox`: no token, no tags) or posted to its API (`url` + `token_file`: with the tags chosen,
/// and the app follows it until it is filed).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperlessConfig {
    /// Its consume folder (`PAPERLESS_CONSUMPTION_DIR`, not recursive): the file is written in a
    /// hidden subfolder, then linked in whole, so Paperless never sees half a file.
    #[serde(default)]
    pub inbox: Option<PathBuf>,
    /// Its address as this machine reaches it, e.g. `http://paperless:8000`.
    #[serde(default)]
    pub url: Option<String>,
    /// Its address for people (the link to the new document); absent = `url`.
    #[serde(default)]
    pub public_url: Option<String>,
    /// A file holding an API token (Paperless: My profile → API auth token).
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// Tags (by name) every scan gets besides the ones chosen; created when missing (API only).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether guests (not signed in) may send here.
    #[serde(default = "yes")]
    pub guests: bool,
}

impl PaperlessConfig {
    /// The API's address and token file, when it is used.
    pub fn api(&self) -> Option<(&str, &Path)> {
        Some((self.url.as_deref()?.trim_end_matches('/'), self.token_file.as_deref()?))
    }
}

/// A folder scans are stored in: an HTTP(S) folder that takes `PUT` (fileparty, WebDAV) or
/// a directory on this machine.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderConfig {
    /// Shown in the app ("Files", "Family share").
    pub name: String,
    /// The folder's URL; files are `PUT` inside it.
    #[serde(default)]
    pub url: Option<String>,
    /// Or a directory here.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    /// For `url`: a file holding the secret, sent as `auth` says.
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub auth: FolderAuth,
    /// The folder for people (a link after sending).
    #[serde(default)]
    pub public_url: Option<String>,
    /// Whether guests (not signed in) may send here.
    #[serde(default = "yes")]
    pub guests: bool,
}

/// How a folder's secret is sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderAuth {
    /// `Authorization: Bearer <file>` (a fileparty token).
    #[default]
    Bearer,
    /// `Authorization: Basic`, the file holding `user:password` (WebDAV servers).
    Basic,
}

fn yes() -> bool {
    true
}

impl SendConfig {
    pub fn check(&self) -> Result<(), String> {
        let http = |what: &str, u: &str| {
            if u.starts_with("http://") || u.starts_with("https://") { Ok(()) } else { Err(format!("send.{what}: {u:?} is not an http(s) URL")) }
        };
        if let Some(p) = &self.paperless {
            match (&p.inbox, &p.url, &p.token_file) {
                (Some(d), None, None) if d.is_absolute() => {
                    if !p.tags.is_empty() {
                        return Err("send.paperless.tags need the API (url + token_file), not inbox".into());
                    }
                }
                (None, Some(u), Some(_)) => http("paperless.url", u)?,
                _ => return Err("send.paperless: give either an absolute inbox, or url and token_file".into()),
            }
            if let Some(u) = &p.public_url {
                http("paperless.public_url", u)?;
            }
        }
        let mut names = std::collections::BTreeSet::new();
        for f in &self.folders {
            if f.name.trim().is_empty() || f.name == "paperless" {
                return Err(format!("send.folders: bad name {:?}", f.name));
            }
            if !names.insert(f.name.as_str()) {
                return Err(format!("send.folders: {:?} twice", f.name));
            }
            match (&f.url, &f.dir) {
                (Some(u), None) => http(&format!("folders.{}.url", f.name), u)?,
                (None, Some(d)) if d.is_absolute() => {}
                _ => return Err(format!("send.folders.{}: give either url or an absolute dir", f.name)),
            }
        }
        Ok(())
    }
}

/// Tesseract, run as `tesseract <page list> <out> -l <languages> <args…> pdf`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OcrConfig {
    pub tesseract: PathBuf,
    /// Tesseract language codes joined with `+`.
    #[serde(default = "default_ocr_languages")]
    pub languages: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Its environment (it runs with an empty one), e.g. TESSDATA_PREFIX.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_ocr_languages() -> String {
    "eng".into()
}

/// Who may use the web app. Guests on the local networks print and scan without signing in;
/// from the internet, a reverse proxy signs people in and names them in a header.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebConfig {
    /// The header the reverse proxy names the signed-in user in.
    pub user_header: String,
    /// Addresses of the reverse proxy: only requests from these may name a user (and their
    /// client's address comes from X-Forwarded-For).
    pub trusted_proxies: Vec<std::net::IpAddr>,
    /// Networks guests may use the app from without signing in (CIDR); absent = loopback and
    /// the private ranges.
    pub guest_networks: Option<Vec<String>>,
    /// Signed-in users who may change settings and cancel anyone's jobs.
    pub admins: Vec<String>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            user_header: "Remote-User".into(),
            trusted_proxies: vec![[127, 0, 0, 1].into(), std::net::Ipv6Addr::LOCALHOST.into()],
            guest_networks: None,
            admins: vec![],
        }
    }
}

impl WebConfig {
    pub fn guest_nets(&self) -> Result<Vec<inkwell_sane::Net>, String> {
        match &self.guest_networks {
            None => Ok(inkwell_sane::Net::local()),
            Some(v) => v.iter().map(|s| inkwell_sane::Net::parse(s).ok_or_else(|| format!("web.guest_networks: bad network {s:?}"))).collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaneConfig {
    /// Clients (the net backend) only use port 6566.
    #[serde(default = "default_sane_listen")]
    pub listen: std::net::SocketAddr,
    /// Data connections take a port from this range (inclusive), for the firewall; absent = any.
    #[serde(default)]
    pub data_ports: Option<(u16, u16)>,
    /// Networks clients may come from (CIDR); absent = loopback and the private ranges.
    #[serde(default)]
    pub allow: Option<Vec<String>>,
}

fn default_sane_listen() -> std::net::SocketAddr {
    ([0, 0, 0, 0], inkwell_sane::DEFAULT_PORT).into()
}

impl SaneConfig {
    pub fn server_config(&self) -> Result<inkwell_sane::Config, String> {
        let allow = match &self.allow {
            None => inkwell_sane::Net::local(),
            Some(v) => v.iter().map(|s| inkwell_sane::Net::parse(s).ok_or_else(|| format!("sane.allow: bad network {s:?}"))).collect::<Result<_, _>>()?,
        };
        Ok(inkwell_sane::Config { allow, data_ports: self.data_ports })
    }
}

fn default_gs() -> PathBuf {
    "gs".into()
}
fn default_scaling() -> Scaling {
    Scaling::Auto
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("{0}: {1}")]
    Parse(PathBuf, serde_json::Error),
    #[error("{0}: {1}")]
    Invalid(PathBuf, String),
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Read(path.into(), e))?;
        let cfg: Config = serde_json::from_str(&text).map_err(|e| ConfigError::Parse(path.into(), e))?;
        cfg.check().map_err(|e| ConfigError::Invalid(path.into(), e))?;
        Ok(cfg)
    }

    /// Fails at start-up, not at the first job: the PPD must parse and know every default.
    pub fn check(&self) -> Result<(), String> {
        let ppd = inkwell_ppd::Ppd::open(&self.ppd).map_err(|e| e.to_string())?;
        if let Some(id) = &self.usb_id
            && inkwell_device::UsbSelector::parse_id(id).is_none()
        {
            return Err(format!("usb_id: {id:?} is not like \"03f0:8711\""));
        }
        if !self.defaults.contains_key("PageSize") {
            return Err("defaults must choose a PageSize".into());
        }
        ppd.setup_code(&self.choices(&[])).map(|_| ())?;
        if let Some(ipp) = &self.ipp {
            for (what, map) in [("color_modes", &ipp.color_modes), ("qualities", &ipp.qualities), ("media_types", &ipp.media_types)] {
                for (k, choices) in map {
                    let mut c = self.choices(&[]);
                    c.extend(choices.iter().map(|(a, b)| (a.as_str(), b.as_str())));
                    ppd.setup_code(&c).map_err(|e| format!("ipp.{what}.{k}: {e}"))?;
                }
            }
            if ipp.color_modes.is_empty() || ipp.qualities.is_empty() {
                return Err("ipp: color_modes and qualities must not be empty".into());
            }
        }
        if let Some(sane) = &self.sane {
            sane.server_config()?;
        }
        self.web.guest_nets()?;
        self.send.check()?;
        for f in &self.filters {
            if f.command.is_empty() {
                return Err(format!("filter {}: empty command", f.name));
            }
        }
        Ok(())
    }

    pub fn usb(&self) -> inkwell_device::UsbSelector {
        inkwell_device::UsbSelector { id: self.usb_id.as_deref().and_then(inkwell_device::UsbSelector::parse_id), serial: self.usb_serial.clone() }
    }

    /// Defaults overridden by a job's own choices.
    pub fn choices<'a>(&'a self, overrides: &'a [(String, String)]) -> Vec<(&'a str, &'a str)> {
        let mut m: BTreeMap<&str, &str> = self.defaults.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        for (k, v) in overrides {
            m.insert(k, v);
        }
        m.into_iter().collect()
    }
}
