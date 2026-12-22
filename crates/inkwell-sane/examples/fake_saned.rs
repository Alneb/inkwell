//! A SANE net daemon on a fake device, for trying frontends: `fake_saned ADDR:PORT [DELAY_MS]`.
use std::sync::Arc;
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let addr = a.get(1).cloned().unwrap_or("127.0.0.1:16566".into());
    let delay = a.get(2).and_then(|d| d.parse().ok()).unwrap_or(0);
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/deskjet2050/scan-caps.http")).unwrap();
    let r = inkwell_ledm::http::ResponseParser::new().feed(&raw).unwrap().unwrap();
    let caps = inkwell_ledm::ScanCaps::parse(&r.text()).unwrap();
    // 75 dpi colour, the whole platen.
    let dev =
        Arc::new(inkwell_device::FakeScanner { piece: 637 * 3 * 8, delay: Duration::from_millis(delay), ..inkwell_device::FakeScanner::new(637, 877, 3) });
    let scanner = Arc::new(inkwell_scan::Scanner::new(dev, caps));
    let info =
        inkwell_sane::DeviceInfo { name: "inkwell".into(), vendor: "HP".into(), model: "Deskjet 2050 J510 (fake)".into(), kind: "flatbed scanner".into() };
    let srv = Arc::new(inkwell_sane::Server::new(scanner, info, inkwell_sane::Config { allow: inkwell_sane::Net::local(), data_ports: None }));
    srv.serve(std::net::TcpListener::bind(&addr).unwrap());
}
