//! What the printer says about itself (LEDM), for the printer page: who it is, its lifetime
//! counters, each cartridge, and its own event log. (Not its pages by paper size: this
//! firmware files several sizes under one counter, so Letter and A4 both claim every page.)
//!
//! `GET /api/printer/details`: read from the device on demand (four LEDM pages, about a second),
//! kept for [`KEEP`] so a page left open does not keep the USB busy.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use inkwell_ledm::dom::Element;
use serde_json::{Value, json};

use crate::web::{Web, err};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<SocketAddr>;

const KEEP: Duration = Duration::from_secs(60);
static CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

pub const PATH_CONFIG: &str = "/DevMgmt/ProductConfigDyn.xml";
pub const PATH_USAGE: &str = "/DevMgmt/ProductUsageDyn.xml";
pub const PATH_LOGS: &str = "/DevMgmt/ProductLogsDyn.xml";

fn num(e: Option<&Element>, name: &str) -> Option<i64> {
    e?.text_of(name)?.trim().parse().ok()
}

fn text(e: Option<&Element>, name: &str) -> Option<String> {
    e?.find(name).map(|x| x.text.trim().to_string()).filter(|s| !s.is_empty())
}

/// The four LEDM pages (any may be missing) as the printer page shows them.
pub fn details(config: Option<&str>, usage: Option<&str>, consumables: Option<&str>, logs: Option<&str>) -> Value {
    let parse = |x: Option<&str>| x.and_then(|x| Element::parse(x).ok());
    let (config, usage, cons, logs) = (parse(config), parse(usage), parse(consumables), parse(logs));

    let identity = config.as_ref().map(|c| {
        let ver = c.find("Version");
        json!({
            "model": text(Some(c), "MakeAndModel"),
            "product_number": text(Some(c), "ProductNumber"),
            "serial": text(Some(c), "SerialNumber"),
            "firmware": ver.and_then(|v| v.text_of("Revision")).map(str::to_string),
            "firmware_date": ver.and_then(|v| v.text_of("Date")).map(str::to_string),
            "power_save": text(Some(c), "PowerSaveTimeout"),
        })
    });

    let counters = usage.as_ref().map(|u| {
        let printer = u.child("PrinterSubunit");
        let copy = u.child("CopyApplicationSubunit");
        let scanner = u.child("ScannerEngineSubunit");
        let print_app = u.child("PrintApplicationSubunit");
        let ink = printer.and_then(|p| p.child("UsageByMarkingAgent"));
        let ml = |name: &str| ink.and_then(|i| i.child(name)).and_then(|c| c.text_of("ValueFloat")).and_then(|v| v.parse::<f64>().ok());
        json!({
            "pages": num(printer, "TotalImpressions"),
            "printed": num(print_app, "TotalImpressions"),
            "copies": num(copy, "TotalImpressions"),
            "copies_color": num(copy, "ColorImpressions"),
            "scans": num(scanner, "ScanImages"),
            "jams": num(printer, "JamEvents"),
            "mispicks": num(printer, "MispickEvents"),
            "cancel_presses": num(printer, "TotalFrontPanelCancelPresses"),
            "ink_ml": ml("CumulativeMarkingAgentUsed"),
            "hp_ink_ml": ml("CumulativeHPMarkingAgentUsed"),
        })
    });

    // Per cartridge: its slot as it is now, and its history (installs, refills) by colour.
    let history: Vec<(String, Option<i64>, Option<i64>)> = usage
        .as_ref()
        .and_then(|u| u.child("ConsumableSubunit"))
        .map(|s| {
            s.children_named("Consumable")
                .map(|c| {
                    let refill = c.child("RefilledCount");
                    (c.text_of("MarkerColor").unwrap_or_default().to_string(), num(Some(c), "CumulativeConsumableCount"), num(refill, "GenuineRefilledCount"))
                })
                .collect()
        })
        .unwrap_or_default();
    let cartridges: Vec<Value> = cons
        .as_ref()
        .map(|c| {
            c.children_named("ConsumableInfo")
                .map(|i| {
                    let label = i.text_of("ConsumableLabelCode").unwrap_or_default().to_string();
                    let life = i.child("ConsumableLifeState");
                    // The colour cartridge's history is filed as "unknown" when none is in.
                    let h = history.iter().find(|h| h.0 == label).or_else(|| if label == "CMY" { history.iter().find(|h| h.0 == "unknown") } else { None });
                    json!({
                        "label": label,
                        "state": life.and_then(|l| l.text_of("ConsumableState")),
                        "brand": life.and_then(|l| l.text_of("Brand")).filter(|b| *b != "unknown"),
                        "level": num(Some(i), "ConsumablePercentageLevelRemaining"),
                        "family": i.text_of("ConsumableFamilyName"),
                        "installed_ever": h.and_then(|h| h.1),
                        "refilled": h.and_then(|h| h.2),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let low_at = text(cons.as_ref(), "ConsumableLowThreshold").and_then(|v| v.parse::<i64>().ok());

    let events: Vec<Value> = logs
        .as_ref()
        .map(|l| {
            let mut all = Vec::new();
            l.find_all("Event", &mut all);
            all.iter()
                .map(|e| json!({ "seq": num(Some(e), "SequenceNumber"), "code": num(Some(e), "EventCode"), "times": num(Some(e), "EventOccurrences") }))
                .collect()
        })
        .unwrap_or_default();

    json!({ "identity": identity, "counters": counters, "cartridges": cartridges, "low_at": low_at, "events": events })
}

async fn get_details(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    if let Err(r) = w.who(peer, &h) {
        return r;
    }
    if let Some((at, v)) = CACHE.lock().unwrap().as_ref()
        && at.elapsed() < KEEP
    {
        return Json(v.clone()).into_response();
    }
    let dev = w.device.clone();
    let r = tokio::task::spawn_blocking(move || {
        let get = |p: &str| dev.ledm_get(p).ok().filter(|r| r.status == 200).map(|r| r.text());
        let (c, u, k, l) = (get(PATH_CONFIG), get(PATH_USAGE), get(inkwell_ledm::PATH_CONSUMABLES), get(PATH_LOGS));
        if c.is_none() && u.is_none() && k.is_none() {
            return Err("the printer did not answer".to_string());
        }
        Ok(details(c.as_deref(), u.as_deref(), k.as_deref(), l.as_deref()))
    })
    .await;
    match r {
        Ok(Ok(v)) => {
            *CACHE.lock().unwrap() = Some((Instant::now(), v.clone()));
            Json(v).into_response()
        }
        Ok(Err(e)) => err(StatusCode::BAD_GATEWAY, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> axum::Router<Arc<Web>> {
    axum::Router::new().route("/api/printer/details", axum::routing::get(get_details))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let t = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/deskjet2050").join(name)).unwrap();
        t[t.find("<?xml").unwrap_or(0)..].to_string()
    }

    #[test]
    fn our_printer_in_detail() {
        let d = details(
            Some(&fixture("product-config.http")),
            Some(&fixture("product-usage.xml")),
            Some(&fixture("consumables.http")),
            Some(&fixture("product-logs.xml")),
        );
        assert_eq!(d["identity"]["serial"], "CN00TEST000001");
        assert_eq!(d["identity"]["product_number"], "CH350B");
        let c = &d["counters"];
        assert_eq!((c["pages"].as_i64(), c["copies"].as_i64(), c["scans"].as_i64(), c["jams"].as_i64()), (Some(2536), Some(297), Some(1413), Some(21)));
        assert_eq!(c["ink_ml"].as_f64(), Some(102.0));
        let k = d["cartridges"].as_array().unwrap().iter().find(|c| c["label"] == "K").unwrap();
        assert_eq!((k["installed_ever"].as_i64(), k["refilled"].as_i64()), (Some(12), Some(1)));
        assert!(d["events"].as_array().unwrap().len() >= 3);
        assert_eq!(d["low_at"].as_i64(), Some(20));
    }

    #[test]
    fn missing_pages_are_left_out() {
        let d = details(None, None, None, None);
        assert!(d["identity"].is_null() && d["counters"].is_null());
        assert_eq!(d["cartridges"], json!([]));
    }
}
