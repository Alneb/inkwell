//! The PPD's page sizes as IPP media: PWG self-describing names (PWG 5101.1) and sizes in
//! hundredths of millimetres. Standard sizes get their PWG names; anything else a `custom_` name
//! built from its dimensions. Several PPD sizes of the same dimensions (e.g. `Card4x6`,
//! `Photo4x6`, `Photo10x15`) become one IPP medium, mapped back to the first of them.

use inkwell_ppd::Ppd;

/// PPD names (as HPLIP writes them) → PWG names, for sizes PWG 5101.1 names.
const KNOWN: &[(&str, &str)] = &[
    ("A4", "iso_a4_210x297mm"),
    ("A5", "iso_a5_148x210mm"),
    ("A6", "iso_a6_105x148mm"),
    ("B5", "iso_b5_176x250mm"),
    ("JB5", "jis_b5_182x257mm"),
    ("Letter", "na_letter_8.5x11in"),
    ("Legal", "na_legal_8.5x14in"),
    ("Executive", "na_executive_7.25x10.5in"),
    ("Statement", "na_invoice_5.5x8.5in"),
    ("FLSA", "na_foolscap_8.5x13in"),
    ("8x10", "na_govt-letter_8x10in"),
    ("Card4x6", "na_index-4x6_4x6in"),
    ("Photo4x6", "na_index-4x6_4x6in"),
    ("Card5x8", "na_index-5x8_5x8in"),
    ("Photo5x7", "na_5x7_5x7in"),
    ("Hagaki", "jpn_hagaki_100x148mm"),
    ("Oufuku", "jpn_oufuku_148x200mm"),
    ("EnvDL", "iso_dl_110x220mm"),
    ("EnvC6", "iso_c6_114x162mm"),
    ("EnvC5", "iso_c5_162x229mm"),
    ("Env10", "na_number-10_4.125x9.5in"),
    ("EnvChou3", "jpn_chou3_120x235mm"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Medium {
    /// PWG self-describing name.
    pub pwg: String,
    /// The PPD `PageSize` choice it prints with.
    pub ppd: String,
    /// Width and length, hundredths of mm.
    pub size: (i32, i32),
}

/// Points → hundredths of a millimetre.
pub fn pt_to_hmm(pt: f64) -> i32 {
    (pt * 2540.0 / 72.0).round() as i32
}

fn custom_name(ppd: &str, size: (i32, i32)) -> String {
    let clean: String = ppd.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let mm = |v: i32| {
        let s = format!("{:.2}", v as f64 / 100.0);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    format!("custom_{clean}_{}x{}mm", mm(size.0), mm(size.1))
}

/// Every PageSize choice of the PPD with dimensions, in PPD order, deduplicated by size.
pub fn media(ppd: &Ppd) -> Vec<Medium> {
    let mut out: Vec<Medium> = Vec::new();
    let Some(opt) = ppd.option("PageSize") else { return out };
    for c in &opt.choices {
        let Some(m) = ppd.media(&c.name) else { continue };
        let size = (pt_to_hmm(m.size.0), pt_to_hmm(m.size.1));
        if out.iter().any(|o| (o.size.0 - size.0).abs() <= 50 && (o.size.1 - size.1).abs() <= 50) {
            continue; // same paper under another name (within 0.5 mm)
        }
        let pwg = KNOWN.iter().find(|(n, _)| *n == c.name).map(|(_, p)| p.to_string()).unwrap_or_else(|| custom_name(&c.name, size));
        out.push(Medium { pwg, ppd: c.name.clone(), size });
    }
    out
}

/// The medium a client asked for, by PWG name or by size (media-col's media-size), within 1 mm
/// either way round.
pub fn find<'a>(media: &'a [Medium], pwg: Option<&str>, size: Option<(i32, i32)>) -> Option<&'a Medium> {
    if let Some(name) = pwg
        && let Some(m) = media.iter().find(|m| m.pwg == name || m.ppd == name)
    {
        return Some(m);
    }
    let (w, h) = size?;
    let near = |a: i32, b: i32| (a - b).abs() <= 100;
    media.iter().find(|m| (near(m.size.0, w) && near(m.size.1, h)) || (near(m.size.0, h) && near(m.size.1, w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hplip_ppd_media() {
        let p = std::path::Path::new("/usr/share/ppd/HP/hp-deskjet_2050_j510_series.ppd.gz");
        if !p.exists() {
            eprintln!("skipped: HPLIP PPD missing");
            return;
        }
        let ppd = Ppd::open(p).unwrap();
        let m = media(&ppd);
        let a4 = m.iter().find(|m| m.ppd == "A4").unwrap();
        assert_eq!((a4.pwg.as_str(), a4.size), ("iso_a4_210x297mm", (21006, 29693)));
        // 4x6 in under three names: one medium, the first name.
        assert_eq!(m.iter().filter(|m| m.size == (10160, 15240)).count(), 1);
        assert_eq!(find(&m, Some("na_index-4x6_4x6in"), None).unwrap().ppd, "Card4x6");
        assert!(m.iter().any(|m| m.pwg == "custom_6x8_152.4x203.2mm"), "{:?}", m.iter().map(|m| &m.pwg).collect::<Vec<_>>());
        assert_eq!(find(&m, None, Some((21000, 29700))).unwrap().ppd, "A4");
        assert_eq!(find(&m, None, Some((29700, 21000))).unwrap().ppd, "A4", "landscape media-size");
        assert!(find(&m, Some("iso_a3_297x420mm"), Some((29700, 42000))).is_none());
    }
}
