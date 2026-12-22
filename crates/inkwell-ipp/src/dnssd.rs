//! The DNS-SD advertisement of the printer (PWG 5100.14 §4.2, after PAPPL's `dnssd.c`), as an
//! Avahi static service file: published by avahi-daemon,
//! so inkwell has no mDNS code. Clients on wg0 do not see mDNS; they use the printer URI directly.

use crate::{IppConfig, Static};

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// TXT records for `_ipp._tcp`.
pub fn txt(cfg: &IppConfig, st: &Static, admin_url: &str) -> Vec<(String, String)> {
    let color = if cfg.color_modes.contains_key("color") { "T" } else { "F" };
    let largest = st.media.iter().map(|m| m.size.0.max(m.size.1)).max().unwrap_or(0);
    let paper_max = if largest > 35560 {
        "isoC-A2"
    } else if largest > 29700 {
        "legal-A4"
    } else {
        "<legal-A4"
    };
    vec![
        ("txtvers".into(), "1".into()),
        ("qtotal".into(), "1".into()),
        ("rp".into(), cfg.path.trim_start_matches('/').into()),
        ("ty".into(), st.make_and_model.clone()),
        ("product".into(), format!("({})", st.make_and_model)),
        ("adminurl".into(), admin_url.into()),
        ("note".into(), cfg.location.clone().unwrap_or_default()),
        ("pdl".into(), "application/pdf,image/jpeg,image/pwg-raster".into()),
        ("kind".into(), "document,envelope,photo".into()),
        ("UUID".into(), st.uuid.clone()),
        ("Color".into(), color.into()),
        ("Duplex".into(), if st.two_sided { "T" } else { "F" }.into()),
        ("PaperMax".into(), paper_max.into()),
        ("TLS".into(), String::new()),
        ("priority".into(), "50".into()),
    ]
    .into_iter()
    .filter(|(k, _)| k != "TLS") // no IPPS yet
    .collect()
}

/// The Avahi service file: `_ipp._tcp` with the `_print` subtype (IPP Everywhere), and with
/// `scanner` `_uscan._tcp` for eSCL. No port-0 `_printer._tcp` ("no LPD here", as PAPPL does):
/// desktop CUPS on Linux lists it as a printer and fails to add it ("This feature is not available").
pub fn avahi_service(cfg: &IppConfig, st: &Static, admin_url: &str, scanner: bool) -> String {
    let port = cfg.listen.port();
    let records: String = txt(cfg, st, admin_url).iter().map(|(k, v)| format!("    <txt-record>{}={}</txt-record>\n", esc(k), esc(v))).collect();
    format!(
        r#"<?xml version="1.0" standalone="no"?>
<!DOCTYPE service-group SYSTEM "avahi-service.dtd">
<!-- Written by inkwell; the printer's DNS-SD advertisement. -->
<service-group>
  <name>{name}</name>
  <service>
    <type>_ipp._tcp</type>
    <subtype>_print._sub._ipp._tcp</subtype>
    <port>{port}</port>
{records}  </service>
{scan}</service-group>
"#,
        name = esc(&cfg.name),
        scan = if scanner { uscan(cfg, st, admin_url) } else { String::new() },
    )
}

/// `_uscan._tcp` (eSCL) on the same port: the scanner half of the device.
fn uscan(cfg: &IppConfig, st: &Static, admin_url: &str) -> String {
    let txt = [
        ("txtvers", "1".to_string()),
        ("vers", "2.63".into()),
        ("rs", "eSCL".into()),
        ("ty", st.make_and_model.clone()),
        ("adminurl", admin_url.into()),
        ("representation", format!("{}/icon-128.png", cfg.path)),
        ("pdl", "image/jpeg,application/pdf".into()),
        ("cs", "color,grayscale".into()),
        ("is", "platen".into()),
        ("duplex", "F".into()),
        ("UUID", st.uuid.clone()),
        ("note", cfg.location.clone().unwrap_or_default()),
    ];
    let records: String = txt.iter().map(|(k, v)| format!("    <txt-record>{}={}</txt-record>\n", esc(k), esc(v))).collect();
    format!("  <service>\n    <type>_uscan._tcp</type>\n    <port>{}</port>\n{records}  </service>\n", cfg.listen.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_file() {
        let cfg: IppConfig = serde_json::from_value(serde_json::json!({
            "name": "Deskjet & co", "location": "office", "listen": "0.0.0.0:8631",
            "color_modes": {"monochrome": {}, "color": {}}, "qualities": {"4": {}}
        }))
        .unwrap();
        let st = Static {
            make_and_model: "HP Deskjet 2050 J510 series".into(),
            device_id: String::new(),
            uuid: "5a4e9be3-4be4-833a-a025-5ea51dc4bf1a".into(),
            media: vec![crate::media::Medium { pwg: "iso_a4_210x297mm".into(), ppd: "A4".into(), size: (21006, 29693) }],
            margins: [0; 4],
            defaults: Default::default(),
            config_time: 0,
            two_sided: false,
        };
        let x = avahi_service(&cfg, &st, "http://printer:8631/", true);
        assert!(x.contains("<type>_uscan._tcp</type>") && x.contains("<txt-record>rs=eSCL</txt-record>"));
        assert!(!avahi_service(&cfg, &st, "http://printer:8631/", false).contains("_uscan"));
        assert!(x.contains("<name>Deskjet &amp; co</name>"));
        assert!(x.contains("<subtype>_print._sub._ipp._tcp</subtype>"));
        assert!(x.contains("<port>8631</port>"));
        assert!(x.contains("<txt-record>rp=ipp/print</txt-record>"));
        assert!(x.contains("<txt-record>Color=T</txt-record>"));
        assert!(x.contains("<txt-record>PaperMax=&lt;legal-A4</txt-record>"));
        assert!(x.contains("<txt-record>UUID=5a4e9be3-4be4-833a-a025-5ea51dc4bf1a</txt-record>"));
    }
}
