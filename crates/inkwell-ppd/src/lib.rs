//! A minimal PPD reader: enough to drive Ghostscript's `cups` device and hpcups from the
//! driver's own PPD, so option values are data from the PPD, never constants in inkwell.
//!
//! Grammar handled (PPD 4.3 §3): `*Keyword[ Spec[/Text]]: Value`, values quoted (may span lines,
//! closed by `"`; a following `*End` is skipped), unquoted to end of line, `*%` comments.
//! `*OpenUI *Name/Text: PickOne` declares an option; entries `*Name Choice/Text: "code"` are its
//! choices. Everything else is an attribute.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("not a PPD (no *PPD-Adobe line)")]
    NotPpd,
    #[error("line {line}: unterminated quoted value")]
    Unterminated { line: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub keyword: String,
    pub spec: Option<String>,
    pub text: Option<String>,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub name: String,
    pub text: String,
    /// PostScript (or JCL) code, verbatim.
    pub code: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UiOption {
    pub keyword: String,
    pub text: String,
    pub default: Option<String>,
    pub choices: Vec<Choice>,
    /// From `*OrderDependency: <order> <section> *Keyword`; None if the PPD gives none.
    pub order: Option<f64>,
}

impl UiOption {
    pub fn choice(&self, name: &str) -> Option<&Choice> {
        self.choices.iter().find(|c| c.name == name)
    }
}

/// A paper size as the PPD states it, in points.
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub name: String,
    pub size: (f64, f64),
    /// llx, lly, urx, ury.
    pub imageable: [f64; 4],
}

#[derive(Clone, Debug)]
pub struct Ppd {
    entries: Vec<Entry>,
    options: Vec<UiOption>,
}

fn parse_numbers<const N: usize>(s: &str) -> Option<[f64; N]> {
    let v: Vec<f64> = s.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
    v.try_into().ok()
}

/// Splits `*Keyword Spec/Text: Value` (after the leading `*`) into its parts; the value is raw.
fn split_entry(line: &str) -> Option<(String, Option<String>, Option<String>, &str)> {
    let colon = line.find(':')?;
    let (head, rest) = (&line[..colon], &line[colon + 1..]);
    let (keyword, spec_part) = match head.find(char::is_whitespace) {
        Some(i) => (&head[..i], Some(head[i..].trim())),
        None => (head, None),
    };
    let (spec, text) = match spec_part.filter(|s| !s.is_empty()) {
        Some(sp) => match sp.split_once('/') {
            Some((s, t)) => (Some(s.trim().to_string()), Some(t.trim().to_string())),
            None => (Some(sp.to_string()), None),
        },
        None => (None, None),
    };
    Some((keyword.to_string(), spec, text, rest.trim_start()))
}

impl Ppd {
    /// Opens a PPD, gzip-compressed or not.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let io = |source| Error::Io { path: path.display().to_string(), source };
        let raw = std::fs::read(path).map_err(io)?;
        let bytes = if raw.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&raw[..]).read_to_end(&mut out).map_err(io)?;
            out
        } else {
            raw
        };
        // PPDs are ASCII or Latin-1; option code is ASCII in practice.
        Self::parse(&String::from_utf8_lossy(&bytes))
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        if !text.trim_start().starts_with("*PPD-Adobe") {
            return Err(Error::NotPpd);
        }
        let mut entries = Vec::new();
        let mut lines = text.lines().enumerate();
        while let Some((n, line)) = lines.next() {
            let Some(body) = line.strip_prefix('*') else { continue };
            if body.starts_with('%') || body.starts_with("End") {
                continue;
            }
            let Some((keyword, spec, text, raw)) = split_entry(body) else { continue };
            let value = if let Some(q) = raw.strip_prefix('"') {
                let mut acc = String::new();
                let mut cur = q.to_string();
                loop {
                    if let Some(end) = cur.find('"') {
                        acc.push_str(&cur[..end]);
                        break;
                    }
                    acc.push_str(&cur);
                    acc.push('\n');
                    match lines.next() {
                        Some((_, l)) => cur = l.to_string(),
                        None => return Err(Error::Unterminated { line: n + 1 }),
                    }
                }
                acc
            } else {
                raw.trim_end().to_string()
            };
            entries.push(Entry { keyword, spec, text, value });
        }
        let options = Self::collect_options(&entries);
        Ok(Self { entries, options })
    }

    fn collect_options(entries: &[Entry]) -> Vec<UiOption> {
        let mut order: HashMap<String, f64> = HashMap::new();
        for e in entries.iter().filter(|e| e.keyword == "OrderDependency") {
            let mut it = e.value.split_whitespace();
            if let (Some(o), Some(_section), Some(kw)) = (it.next(), it.next(), it.next())
                && let Ok(o) = o.parse()
            {
                order.insert(kw.trim_start_matches('*').to_string(), o);
            }
        }
        let mut options: Vec<UiOption> = entries
            .iter()
            .filter(|e| e.keyword == "OpenUI")
            .filter_map(|e| {
                let kw = e.spec.as_deref()?.trim_start_matches('*').to_string();
                Some(UiOption {
                    text: e.text.clone().unwrap_or_else(|| kw.clone()),
                    default: None,
                    choices: Vec::new(),
                    order: order.get(&kw).copied(),
                    keyword: kw,
                })
            })
            .collect();
        for opt in &mut options {
            let default_kw = format!("Default{}", opt.keyword);
            for e in entries {
                if e.keyword == default_kw && opt.default.is_none() {
                    opt.default = Some(e.value.clone());
                } else if e.keyword == opt.keyword
                    && let Some(name) = &e.spec
                {
                    opt.choices.push(Choice { name: name.clone(), text: e.text.clone().unwrap_or_else(|| name.clone()), code: e.value.clone() });
                }
            }
        }
        options
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn options(&self) -> &[UiOption] {
        &self.options
    }
    pub fn option(&self, keyword: &str) -> Option<&UiOption> {
        self.options.iter().find(|o| o.keyword == keyword)
    }

    /// The first attribute with this keyword and no spec.
    pub fn attr(&self, keyword: &str) -> Option<&str> {
        self.entries.iter().find(|e| e.keyword == keyword && e.spec.is_none()).map(|e| e.value.as_str())
    }
    pub fn attr_spec(&self, keyword: &str, spec: &str) -> Option<&str> {
        self.entries.iter().find(|e| e.keyword == keyword && e.spec.as_deref() == Some(spec)).map(|e| e.value.as_str())
    }

    /// `*HWMargins`: left, bottom, right, top in points.
    pub fn hw_margins(&self) -> Option<[f64; 4]> {
        parse_numbers(self.attr("HWMargins")?)
    }

    pub fn media(&self, name: &str) -> Option<Media> {
        Some(Media {
            name: name.to_string(),
            size: {
                let [w, h] = parse_numbers(self.attr_spec("PaperDimension", name)?)?;
                (w, h)
            },
            imageable: parse_numbers(self.attr_spec("ImageableArea", name)?)?,
        })
    }

    /// Code of the chosen choices (option keyword → choice name), sorted by OrderDependency where
    /// the PPD gives one, else in declaration order. Unknown options or choices are errors, so a typo
    /// in the host config fails loudly instead of printing with a default.
    pub fn setup_code(&self, choices: &[(&str, &str)]) -> Result<Vec<String>, String> {
        let mut picked: Vec<(f64, usize, String)> = Vec::new();
        for (i, (kw, name)) in choices.iter().enumerate() {
            let opt = self.option(kw).ok_or_else(|| format!("PPD has no option {kw}"))?;
            let ch = opt.choice(name).ok_or_else(|| {
                let names: Vec<_> = opt.choices.iter().map(|c| c.name.as_str()).collect();
                format!("option {kw} has no choice {name} (choices: {})", names.join(", "))
            })?;
            picked.push((opt.order.unwrap_or(f64::MAX), i, ch.code.clone()));
        }
        picked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        Ok(picked.into_iter().map(|(_, _, c)| c).filter(|c| !c.trim().is_empty()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"*PPD-Adobe: "4.3"
*% comment
*hpPrinterLanguage: "pcl3gui2"
*cupsFilter: "application/vnd.cups-raster 0 hpcups"
*OpenUI *OutputMode/Print Quality: PickOne
*OrderDependency: 10 AnySetup *OutputMode
*DefaultOutputMode: Normal
*OutputMode Normal/Normal: "<</OutputType(0)/HWResolution[600 300]>>setpagedevice"
*OutputMode Best/Best: "<</OutputType(1)
/HWResolution[600 600]>>setpagedevice"
*End
*CloseUI: *OutputMode
*OpenUI *PageSize/Media Size: PickOne
*OrderDependency: 5 AnySetup *PageSize
*DefaultPageSize: Letter
*PageSize A4/A4 210x297mm: "<</cupsInteger0 26/PageSize[595.44 841.68]/ImagingBBox null>>setpagedevice"
*CloseUI: *PageSize
*ImageableArea A4/A4 210x297mm: "9 41.04 586.44 837.36"
*PaperDimension A4/A4 210x297mm: "595.44 841.68"
*HWMargins: 9 41.04 9 4.32
"#;

    #[test]
    fn parses_options_attrs_and_media() {
        let p = Ppd::parse(SAMPLE).unwrap();
        assert_eq!(p.attr("hpPrinterLanguage"), Some("pcl3gui2"));
        let om = p.option("OutputMode").unwrap();
        assert_eq!(om.default.as_deref(), Some("Normal"));
        assert_eq!(om.order, Some(10.0));
        assert_eq!(om.choice("Best").unwrap().code, "<</OutputType(1)\n/HWResolution[600 600]>>setpagedevice");
        assert_eq!(p.hw_margins(), Some([9.0, 41.04, 9.0, 4.32]));
        let a4 = p.media("A4").unwrap();
        assert_eq!(a4.size, (595.44, 841.68));
        assert_eq!(a4.imageable, [9.0, 41.04, 586.44, 837.36]);
    }

    #[test]
    fn setup_code_orders_and_rejects_typos() {
        let p = Ppd::parse(SAMPLE).unwrap();
        let code = p.setup_code(&[("OutputMode", "Best"), ("PageSize", "A4")]).unwrap();
        assert!(code[0].contains("PageSize[595.44"), "PageSize (order 5) first: {code:?}");
        assert!(p.setup_code(&[("OutputMode", "Bestt")]).unwrap_err().contains("choices: Normal, Best"));
        assert!(p.setup_code(&[("Nope", "x")]).is_err());
    }

    #[test]
    fn rejects_non_ppd() {
        assert!(matches!(Ppd::parse("%PDF-1.7"), Err(Error::NotPpd)));
    }

    /// The real HPLIP PPD for our printer, when installed on this machine.
    #[test]
    fn reads_installed_deskjet_ppd() {
        let path = Path::new("/usr/share/ppd/HP/hp-deskjet_2050_j510_series.ppd.gz");
        if !path.exists() {
            eprintln!("skipped: {} not present", path.display());
            return;
        }
        let p = Ppd::open(path).unwrap();
        assert_eq!(p.attr("hpPrinterLanguage"), Some("pcl3gui2"));
        for (opt, choice) in [("OutputMode", "Best"), ("ColorModel", "KGray"), ("MediaType", "Plain"), ("PageSize", "A4")] {
            assert!(p.option(opt).and_then(|o| o.choice(choice)).is_some(), "{opt}={choice}");
        }
        assert!(p.option("ColorModel").unwrap().choice("KGray").unwrap().code.contains("cupsRowStep 2"));
        assert_eq!(p.media("A4").unwrap().size, (595.440002441406, 841.679992675781));
        assert!(p.hw_margins().is_some());
    }
}
