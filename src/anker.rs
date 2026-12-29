//! AnkerMake / eufyMake printers (M5, M5C) via eufymake2mqtt.
//!
//! eufymake2mqtt mirrors the decoded cloud notices of each printer to the local broker,
//! by default on `eufymake2mqtt/printers/<serial>/data`, as a JSON array of messages
//! like `{"commandType":1001, ...}`. This module turns them into the same state shape
//! snapmaker2mqtt publishes, so the normal tracking (jobs, spools, costs) applies:
//!
//! | commandType | content                                   | used for                         |
//! |-------------|-------------------------------------------|----------------------------------|
//! | 1000        | `value`: 0 idle, 1 printing, 2 paused, 3 resumed, 8 aborted / preparing | print state |
//! | 1001        | `name`, `progress` (0–10000), `time` (remaining s), `totalTime` (elapsed s), optional `filamentUsed` + `filamentUnit` | job, progress, filament |
//! | 1003 / 1004 | `currentTemp`, `targetTemp` in 1/100 °C   | nozzle / bed temperature         |
//! | 1052        | `real_print_layer`, `total_layer`         | layers                           |
//!
//! The printers have one toolhead and no RFID: the spool is assigned by hand.
//! A switched-off printer sends nothing at all (there is no availability topic), so a
//! printer counts as offline after [`OFFLINE_AFTER`] without messages, and a print that
//! stops reporting for [`ABANDON_AFTER`] is closed.

use crate::db::Db;
use crate::tracker::{self, Live, LivePrinter};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

/// No message for this long: shown as offline.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(10 * 60);
/// A running print without messages for this long is closed (printer switched off).
pub const ABANDON_AFTER: Duration = Duration::from_secs(20 * 60);

/// Marker in the synthetic state.
pub const SOURCE: &str = "ankermake";

/// Subscription pattern and serial position for a topic template like
/// `eufymake2mqtt/printers/{serial}/data`.
pub fn topic_pattern(template: &str) -> String {
    template.replace("{serial}", "+")
}

/// Extract the serial from a topic matching the template.
pub fn serial_from_topic<'a>(template: &str, topic: &'a str) -> Option<&'a str> {
    let t: Vec<&str> = template.split('/').collect();
    let p: Vec<&str> = topic.split('/').collect();
    if t.len() != p.len() {
        return None;
    }
    let mut serial = None;
    for (a, b) in t.iter().zip(&p) {
        if *a == "{serial}" {
            if b.is_empty() {
                return None;
            }
            serial = Some(*b);
        } else if a != b {
            return None;
        }
    }
    serial
}

fn num(v: &Value, key: &str) -> Option<f64> {
    let n: Option<f64> = match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite())
}

fn is_active(state: &Map<String, Value>) -> bool {
    matches!(state.get("printState").and_then(Value::as_str), Some("printing" | "paused"))
}

fn progress_pct(state: &Map<String, Value>) -> f64 {
    state.get("progress").and_then(Value::as_f64).unwrap_or(0.0)
}

/// Clear everything that belongs to one job.
fn reset_job(state: &mut Map<String, Value>) {
    for k in ["filename", "progress", "remaining", "printDuration", "filamentUsed", "currentLayer", "totalLayers",
        "_filamentFirst", "_filamentGrowing", "_filamentValue", "_progressScale", "lastJob"]
    {
        state.remove(k);
    }
}

/// Apply one notice of the printer to the state.
fn apply(state: &mut Map<String, Value>, m: &Value) {
    let Some(ct) = num(m, "commandType").map(|c| c as i64) else { return };
    match ct {
        1000 => {
            let Some(value) = num(m, "value").map(|v| v as i64) else { return };
            // subType 2 / value 6 is a filament runout notice, not a state
            if num(m, "subType").is_some_and(|s| s as i64 != 0) {
                return;
            }
            let active = is_active(state);
            let ps = match value {
                1 | 3 => {
                    if !active {
                        reset_job(state);
                    }
                    "printing"
                }
                2 if active => "paused",
                0 if active => {
                    if progress_pct(state) >= 99.0 {
                        "complete"
                    } else {
                        "cancelled"
                    }
                }
                8 if active => "cancelled",
                _ if active => return,
                _ => "standby",
            };
            state.insert("printState".into(), json!(ps));
        }
        1001 => {
            let active = is_active(state);
            if let Some(name) = m.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
                if active && state.get("filename").and_then(Value::as_str).is_some_and(|f| !f.is_empty() && f != name) {
                    // a new file while the old one was still running: the end was missed
                    reset_job(state);
                }
                state.insert("filename".into(), json!(name));
            }
            if let Some(p) = num(m, "progress") {
                // firmware reports 0–10000; some messages 0–100
                let scale = if p > 100.0 || state.get("_progressScale").is_some() {
                    state.insert("_progressScale".into(), json!(100));
                    100.0
                } else {
                    1.0
                };
                let pct = (p / scale).clamp(0.0, 100.0);
                state.insert("progress".into(), json!(pct));
                // Layra started during a print: the 1000 message with value 1 was missed
                if !active && pct > 0.0 && pct < 100.0 && state.get("printState").is_none() {
                    state.insert("printState".into(), json!("printing"));
                }
            }
            if let Some(t) = num(m, "time") {
                state.insert("remaining".into(), json!(t.max(0.0)));
            }
            if let Some(t) = num(m, "totalTime") {
                state.insert("printDuration".into(), json!(t.max(0.0)));
            }
            if let Some(f) = num(m, "filamentUsed").filter(|f| *f > 0.0) {
                let unit = m.get("filamentUnit").and_then(Value::as_str).unwrap_or("mm").to_ascii_lowercase();
                let mm = match unit.as_str() {
                    "m" => f * 1000.0,
                    "cm" => f * 10.0,
                    "g" => f / crate::calc::mm_to_grams(1.0, crate::db::DEFAULT_DIAMETER, crate::db::DEFAULT_DENSITY),
                    _ => f,
                };
                let first = state.get("_filamentFirst").and_then(Value::as_f64);
                match first {
                    None => {
                        state.insert("_filamentFirst".into(), json!(mm));
                    }
                    Some(first) if (mm - first).abs() > first.max(1.0) * 0.01 => {
                        state.insert("_filamentGrowing".into(), json!(true));
                    }
                    _ => {}
                }
                state.insert("_filamentValue".into(), json!(mm));
            }
        }
        1003 | 1004 => {
            let (cur, tgt) = if ct == 1003 {
                ("toolhead0Temperature", "toolhead0Target")
            } else {
                ("bedTemperature", "bedTarget")
            };
            if let Some(t) = num(m, "currentTemp") {
                state.insert(cur.into(), json!(t / 100.0));
            }
            if let Some(t) = num(m, "targetTemp") {
                state.insert(tgt.into(), json!(t / 100.0));
            }
        }
        1052 => {
            if let Some(l) = num(m, "real_print_layer") {
                state.insert("currentLayer".into(), json!(l));
            }
            if let Some(l) = num(m, "total_layer") {
                state.insert("totalLayers".into(), json!(l));
            }
        }
        _ => {}
    }
}

/// Filament used so far by the current job, in mm.
///
/// It is not documented whether `filamentUsed` is the slicer's total for the file or
/// the length used so far. A value that stays the same during the print is taken as
/// the total and booked along the progress; a value that grows is taken as is.
fn filament_so_far(state: &Map<String, Value>) -> Option<f64> {
    let v = state.get("_filamentValue").and_then(Value::as_f64)?;
    if state.get("_filamentGrowing").is_some() {
        return Some(v);
    }
    let ps = state.get("printState").and_then(Value::as_str).unwrap_or("");
    let pct = if ps == "complete" { 100.0 } else { progress_pct(state) };
    Some(v * pct / 100.0)
}

/// Process one mirrored message (a JSON array of notices, or a single notice).
pub fn handle(db: &Db, live: &Live, serial: &str, payload: &[u8], now: f64) {
    let Ok(v) = serde_json::from_slice::<Value>(payload) else {
        tracing::warn!("{serial}: eufymake2mqtt message is not JSON");
        return;
    };
    let msgs = match v {
        Value::Array(a) => a,
        other => vec![other],
    };

    let state = {
        let mut l = live.write().unwrap_or_else(|p| p.into_inner());
        let e = l.entry(serial.to_string()).or_insert_with(|| LivePrinter::new(true));
        let mut state = match &e.state {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        for m in &msgs {
            apply(&mut state, m);
        }
        state.insert("source".into(), json!(SOURCE));
        state.insert("toolheadCount".into(), json!(1));
        state.entry("printState").or_insert(json!("standby"));
        match filament_so_far(&state) {
            Some(mm) => state.insert("filamentUsed".into(), json!(mm)),
            None => state.remove("filamentUsed"),
        };
        if is_active(&state) {
            state.insert("activeToolhead".into(), json!(0));
        }
        e.state = Value::Object(state.clone());
        e.online = true;
        e.updated = Instant::now();
        Value::Object(state)
    };
    if let Err(e) = db.touch_printer(serial, Some(1), Some(SOURCE)) {
        tracing::error!("database: {e}");
    }
    tracker::process_state_at(db, serial, &state, now);

    // after a finished / cancelled print the next one starts from a clean state
    let ps = state.get("printState").and_then(Value::as_str).unwrap_or("");
    if matches!(ps, "complete" | "cancelled") {
        let mut l = live.write().unwrap_or_else(|p| p.into_inner());
        if let Some(Value::Object(m)) = l.get_mut(serial).map(|e| &mut e.state) {
            m.insert("printState".into(), json!("standby"));
            m.insert("lastJob".into(), json!(ps));
        }
    }
}

/// Mark silent printers offline and close prints of printers that were switched off.
pub fn check_silent(db: &Db, live: &Live) {
    check_silent_after(db, live, OFFLINE_AFTER, ABANDON_AFTER);
    if crate::status::mqtt_connected().is_some_and(|s| s >= ABANDON_AFTER.as_secs() as i64) {
        close_unknown(db, live);
    }
}

/// Layra was started again during a print, and the printer has been silent ever since: switched
/// off in the meantime.
fn close_unknown(db: &Db, live: &Live) {
    let running = match db.printing() {
        Ok(p) => p,
        Err(e) => return tracing::error!("database: {e}"),
    };
    let silent: Vec<String> = {
        let l = live.read().unwrap_or_else(|p| p.into_inner());
        running.into_iter().filter(|p| !l.contains_key(p)).collect()
    };
    for name in silent {
        tracing::info!("{name}: no messages since the start of Layra, closing the print as interrupted");
        if let Err(e) = tracker::finish(db, &name, &json!({}), "interrupted") {
            tracing::error!("closing job on {name}: {e}");
        }
    }
}

pub fn check_silent_after(db: &Db, live: &Live, offline_after: Duration, abandon_after: Duration) {
    let mut close = Vec::new();
    {
        let mut l = live.write().unwrap_or_else(|p| p.into_inner());
        for (name, e) in l.iter_mut() {
            if e.state.get("source").and_then(Value::as_str) != Some(SOURCE) {
                continue;
            }
            let silent = e.updated.elapsed();
            if silent >= offline_after {
                e.online = false;
            }
            if silent >= abandon_after {
                if let Value::Object(m) = &mut e.state {
                    if is_active(m) {
                        let status = if progress_pct(m) >= 99.0 { "finished" } else { "interrupted" };
                        close.push((name.clone(), Value::Object(m.clone()), status));
                        m.insert("printState".into(), json!("standby"));
                    }
                }
            }
        }
    }
    for (name, state, status) in close {
        tracing::info!("{name}: no messages for {} min, closing the print as {status}", abandon_after.as_secs() / 60);
        if let Err(e) = tracker::finish(db, &name, &state, status) {
            tracing::error!("closing job on {name}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;

    const T: &str = "eufymake2mqtt/printers/{serial}/data";

    fn send(db: &Db, live: &Live, msgs: Value) {
        handle(db, live, "AK7", msgs.to_string().as_bytes(), 0.0);
    }

    #[test]
    fn topics() {
        assert_eq!(topic_pattern(T), "eufymake2mqtt/printers/+/data");
        assert_eq!(serial_from_topic(T, "eufymake2mqtt/printers/AK7ABC/data"), Some("AK7ABC"));
        assert_eq!(serial_from_topic(T, "eufymake2mqtt/printers/AK7ABC/other"), None);
        assert_eq!(serial_from_topic(T, "snapmaker2mqtt/u1/state"), None);
    }

    #[test]
    fn print_with_total_filament_is_booked_along_progress() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        let spool = db
            .create_spools(&SpoolInput { material: "PLA".into(), initial_g: 1000.0, price: 20.0, ..SpoolInput::default() })
            .unwrap()[0];
        db.assign("AK7", 0, Some(spool), true).unwrap();

        send(&db, &live, json!([{"commandType":1000,"value":1}]));
        send(&db, &live, json!([{"commandType":1001,"name":"box.gcode","progress":2500,"time":3000,"totalTime":1000,
            "filamentUsed":10000,"filamentUnit":"mm"}]));
        let job = db.running_job("AK7").unwrap().unwrap();
        assert_eq!(job.filename, "box.gcode");
        assert!((job.last_used_mm - 2500.0).abs() < 1e-6);
        send(&db, &live, json!([{"commandType":1001,"name":"box.gcode","progress":10000,"time":0,"totalTime":4000,
            "filamentUsed":10000}, {"commandType":1000,"value":0}]));
        assert!(db.running_job("AK7").unwrap().is_none());
        let job = &db.jobs(1).unwrap()[0];
        assert_eq!(job.status, "finished");
        assert_eq!(job.print_duration, 4000.0);
        let u = db.usages(job.id).unwrap();
        assert!((u[0].mm - 10000.0).abs() < 1e-6);
        assert_eq!(u[0].spool_id, Some(spool));
        // the next print starts fresh
        send(&db, &live, json!([{"commandType":1000,"value":1},{"commandType":1001,"name":"lid.gcode","progress":100}]));
        assert_eq!(db.running_job("AK7").unwrap().unwrap().filename, "lid.gcode");
    }

    #[test]
    fn growing_filament_value_is_taken_as_is() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        send(&db, &live, json!([{"commandType":1000,"value":1},{"commandType":1001,"name":"a.gcode","progress":1000,"filamentUsed":500}]));
        send(&db, &live, json!([{"commandType":1001,"name":"a.gcode","progress":2000,"filamentUsed":1200}]));
        let job = db.running_job("AK7").unwrap().unwrap();
        assert!((job.last_used_mm - 1200.0).abs() < 1e-6, "{}", job.last_used_mm);
    }

    #[test]
    fn cancelled_and_temperatures() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        send(&db, &live, json!([{"commandType":1000,"value":1},{"commandType":1001,"name":"a.gcode","progress":3000},
            {"commandType":1003,"currentTemp":21050,"targetTemp":21000},{"commandType":1004,"currentTemp":6000,"targetTemp":6000},
            {"commandType":1052,"real_print_layer":12,"total_layer":80}]));
        let st = live.read().unwrap()["AK7"].state.clone();
        assert_eq!(st["toolhead0Temperature"], json!(210.5));
        assert_eq!(st["bedTarget"], json!(60.0));
        assert_eq!(st["currentLayer"], json!(12.0));
        assert_eq!(st["progress"], json!(30.0));
        send(&db, &live, json!([{"commandType":1000,"value":0}]));
        assert_eq!(db.jobs(1).unwrap()[0].status, "cancelled");
    }

    #[test]
    fn switched_off_printer_closes_the_print() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        send(&db, &live, json!([{"commandType":1000,"value":1},{"commandType":1001,"name":"a.gcode","progress":4000}]));
        check_silent_after(&db, &live, Duration::from_secs(3600), Duration::from_secs(3600));
        assert!(db.running_job("AK7").unwrap().is_some());
        check_silent_after(&db, &live, Duration::ZERO, Duration::ZERO);
        assert!(db.running_job("AK7").unwrap().is_none());
        assert_eq!(db.jobs(1).unwrap()[0].status, "interrupted");
        assert!(!live.read().unwrap()["AK7"].online);
    }

    #[test]
    fn print_of_a_printer_that_was_switched_off_while_layra_was_not_running() {
        let (db, live) = (Db::open_memory(), Live::default());
        let gone = db.create_job("ak7", "vase.gcode", None).unwrap();
        let on = db.create_job("u1", "box.gcode", None).unwrap();
        live.write().unwrap().insert("u1".into(), tracker::LivePrinter::new(true));
        close_unknown(&db, &live);
        assert_eq!((db.job(gone).unwrap().unwrap().status.as_str(), db.job(on).unwrap().unwrap().status.as_str()), ("interrupted", "running"));
        assert!(num(&json!({ "a": "NaN" }), "a").is_none() && num(&json!({ "a": "inf" }), "a").is_none());
    }
}
