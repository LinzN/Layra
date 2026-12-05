//! Tracks prints of Snapmaker U1 printers from the MQTT topics of snapmaker2mqtt.
//!
//! How consumption is measured: the bridge publishes `filamentUsed` (mm, total of
//! the current job) and `activeToolhead` in every state message. The growth of
//! `filamentUsed` since the previous message is booked on the toolhead that was
//! active, and through the toolhead's spool assignment on that spool. This works
//! for multi-color prints and for cancelled prints alike. Running jobs are stored
//! in the database, so a restart of Layra loses nothing.
//!
//! Optional chamber heater (e.g. Panda Breath) in the same state message:
//! `chamberHeaterPower` (current watts) or `chamberHeaterOn` (bool, then the
//! rated power configured for the printer is used). The power is integrated over
//! time while a job runs and added to its energy costs.

use crate::config::MqttConfig;
use crate::db::{normalize_color, Db};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Most recent data of one printer, for the live view.
#[derive(Clone, Debug)]
pub struct LivePrinter {
    pub state: Value,
    pub online: bool,
    pub updated: Instant,
    last_touch: Option<Instant>,
}

pub type Live = Arc<RwLock<HashMap<String, LivePrinter>>>;

/// U1 has 4 toolheads; accept a few more in case of future models.
const MAX_TOOLHEADS: i64 = 8;

/// Route one MQTT message. `base` is the bridge's base topic.
pub fn handle_message(db: &Db, live: &Live, base: &str, topic: &str, payload: &[u8]) {
    let Some(rest) = topic.strip_prefix(base).and_then(|r| r.strip_prefix('/')) else { return };
    let Some((printer, kind)) = rest.split_once('/') else { return };
    if printer == "bridge" {
        return;
    }
    let text = String::from_utf8_lossy(payload);
    match kind {
        "availability" => {
            let online = text.trim() == "online";
            let mut l = live.write().unwrap_or_else(|p| p.into_inner());
            let e = l.entry(printer.to_string()).or_insert_with(|| LivePrinter {
                state: Value::Null,
                online,
                updated: Instant::now(),
                last_touch: None,
            });
            e.online = online;
        }
        "state" => {
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                tracing::warn!("invalid state JSON from {printer}");
                return;
            };
            let touch = {
                let mut l = live.write().unwrap_or_else(|p| p.into_inner());
                let e = l.entry(printer.to_string()).or_insert_with(|| LivePrinter {
                    state: Value::Null,
                    online: true,
                    updated: Instant::now(),
                    last_touch: None,
                });
                if let Some(a) = v.get("available").and_then(Value::as_bool) {
                    e.online = a;
                }
                e.state = v.clone();
                e.updated = Instant::now();
                let due = e.last_touch.is_none_or(|t| t.elapsed() > Duration::from_secs(60));
                if due {
                    e.last_touch = Some(Instant::now());
                }
                due
            };
            if touch {
                log_err(db.touch_printer(printer));
            }
            process_state(db, printer, &v);
        }
        "event" => {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                process_event(db, printer, &v);
            }
        }
        _ => {}
    }
}

fn log_err(r: Result<(), String>) {
    if let Err(e) = r {
        tracing::error!("database: {e}");
    }
}

/// Longest gap between two samples that is still integrated (bridge/Layra offline).
const MAX_SAMPLE_GAP_S: f64 = 120.0;

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Apply one state message: keep toolhead assignments in sync, then track the job.
pub fn process_state(db: &Db, printer: &str, v: &Value) {
    process_state_at(db, printer, v, unix_now());
}

/// Like [`process_state`] with an explicit sample time (unix seconds).
pub fn process_state_at(db: &Db, printer: &str, v: &Value, now: f64) {
    sync_assignments(db, printer, v);
    if let Err(e) = track(db, printer, v, now) {
        tracing::error!("tracking {printer}: {e}");
    }
}

/// Final values from `print_finished` / `print_cancelled` / `print_failed`.
pub fn process_event(db: &Db, printer: &str, v: &Value) {
    let status = match v.get("event").and_then(Value::as_str) {
        Some("print_finished") => "finished",
        Some("print_cancelled") => "cancelled",
        Some("print_failed") => "failed",
        _ => return,
    };
    if let Err(e) = finish(db, printer, v, status) {
        tracing::error!("finishing job on {printer}: {e}");
    }
}

fn spool_matches(db: &Db, spool_id: i64, ftype: &str, color: Option<&str>) -> bool {
    let Ok(Some(s)) = db.spool(spool_id) else { return false };
    if s.archived || !s.material.eq_ignore_ascii_case(ftype.trim()) {
        return false;
    }
    match color.and_then(normalize_color) {
        Some(c) => normalize_color(&s.color_hex).as_deref() == Some(c.as_str()),
        None => true,
    }
}

/// Auto-assign spools from the filament the printer reports (RFID or touchscreen).
///
/// - nothing loaded → assignment removed
/// - loaded, no assignment → best matching spool from the inventory
/// - automatic assignment that no longer matches (spool swapped) → re-matched
/// - manual assignments are kept until the filament is unloaded
fn sync_assignments(db: &Db, printer: &str, v: &Value) {
    for t in 0..MAX_TOOLHEADS {
        let key = |k: &str| format!("toolhead{t}{k}");
        let Some(loaded) = v.get(key("FilamentLoaded")).and_then(Value::as_bool) else { continue };
        let current = db.assignment(printer, t).ok().flatten();
        if !loaded {
            if current.is_some() {
                tracing::info!("{printer} T{t}: filament unloaded, assignment removed");
                log_err(db.assign(printer, t, None, false));
            }
            continue;
        }
        let ftype = v.get(key("FilamentType")).and_then(Value::as_str).unwrap_or("");
        let color = v.get(key("FilamentColor")).and_then(Value::as_str);
        let vendor = v.get(key("FilamentVendor")).and_then(Value::as_str);
        if let Some(a) = &current {
            if a.manual || ftype.is_empty() || spool_matches(db, a.spool_id, ftype, color) {
                continue;
            }
            tracing::info!("{printer} T{t}: loaded filament changed, re-matching");
            log_err(db.assign(printer, t, None, false));
        }
        match db.find_matching_spool(ftype, color, vendor) {
            Ok(Some(id)) => {
                tracing::info!("{printer} T{t}: auto-assigned spool #{id} ({ftype} {})", color.unwrap_or("-"));
                log_err(db.assign(printer, t, Some(id), false));
            }
            Ok(None) => {}
            Err(e) => tracing::error!("matching spool: {e}"),
        }
    }
}

fn spool_for(db: &Db, printer: &str, toolhead: i64) -> Option<i64> {
    db.assignment(printer, toolhead).ok().flatten().map(|a| a.spool_id)
}

/// Current chamber heater power in watts, if the printer reports a heater.
fn heater_power(db: &Db, printer: &str, v: &Value) -> Option<f64> {
    if let Some(w) = v.get("chamberHeaterPower").and_then(Value::as_f64) {
        return Some(w.max(0.0));
    }
    match v.get("chamberHeaterOn").and_then(Value::as_bool)? {
        true => Some(db.printer_heater_power(printer).unwrap_or(0.0)),
        false => Some(0.0),
    }
}

fn track(db: &Db, printer: &str, v: &Value, now: f64) -> Result<(), String> {
    let Some(ps) = v.get("printState").and_then(Value::as_str) else { return Ok(()) };
    let used = v.get("filamentUsed").and_then(Value::as_f64);
    let duration = v.get("printDuration").and_then(Value::as_f64).unwrap_or(0.0);
    let filename = v.get("filename").and_then(Value::as_str).unwrap_or("");
    let toolhead = v.get("activeToolhead").and_then(Value::as_i64);

    match ps {
        "printing" | "paused" => {
            let job = match db.running_job(printer)? {
                // Same job continues (filamentUsed never shrinks within a job).
                Some(j) if j.filename == filename && used.is_none_or(|u| u + 1.0 >= j.last_used_mm) => j,
                Some(j) => {
                    tracing::warn!("{printer}: job #{} ended unnoticed, closing it", j.id);
                    db.finish_job(j.id, "interrupted")?;
                    start_job(db, printer, filename, toolhead)?
                }
                None => start_job(db, printer, filename, toolhead)?,
            };
            let mut last = job.last_used_mm;
            if let Some(u) = used {
                let delta = u - job.last_used_mm;
                if delta > 0.0 {
                    let th = job.active_toolhead.or(toolhead).unwrap_or(0);
                    db.add_usage(job.id, th, spool_for(db, printer, th), delta)?;
                    last = u;
                }
            }
            db.update_job_progress(job.id, last, duration, toolhead)?;
            if let Some(w) = heater_power(db, printer, v) {
                let dt = job.last_sample.map_or(0.0, |t| (now - t).clamp(0.0, MAX_SAMPLE_GAP_S));
                db.add_heater_energy(job.id, w * dt / 3600.0, now)?;
            }
        }
        "complete" => finish(db, printer, v, "finished")?,
        "cancelled" => finish(db, printer, v, "cancelled")?,
        "error" => finish(db, printer, v, "failed")?,
        "standby" => finish(db, printer, v, "ended")?,
        _ => {}
    }
    Ok(())
}

fn start_job(db: &Db, printer: &str, filename: &str, toolhead: Option<i64>) -> Result<crate::db::Job, String> {
    let id = db.create_job(printer, filename, toolhead)?;
    tracing::info!("{printer}: print started: {filename} (job #{id})");
    db.running_job(printer)?.ok_or_else(|| "job vanished".into())
}

/// Book the remaining filament (if the final value is known) and close the job.
fn finish(db: &Db, printer: &str, v: &Value, status: &str) -> Result<(), String> {
    let Some(job) = db.running_job(printer)? else { return Ok(()) };
    let filename = v.get("filename").and_then(Value::as_str);
    let same_job = filename.is_none_or(|f| f.is_empty() || f == job.filename);
    let mut last = job.last_used_mm;
    if same_job {
        if let Some(u) = v.get("filamentUsed").and_then(Value::as_f64) {
            if u > job.last_used_mm {
                let th = job.active_toolhead.unwrap_or(0);
                db.add_usage(job.id, th, spool_for(db, printer, th), u - job.last_used_mm)?;
                last = u;
            }
        }
        let duration = v.get("printDuration").and_then(Value::as_f64).unwrap_or(0.0);
        db.update_job_progress(job.id, last, duration, None)?;
    }
    db.finish_job(job.id, status)?;
    tracing::info!("{printer}: job #{} {status}", job.id);
    Ok(())
}

/// Connect to the broker and process messages forever (reconnects automatically).
pub async fn run(cfg: MqttConfig, db: Arc<Db>, live: Live) {
    let mut opts = MqttOptions::new(cfg.client_id.clone(), cfg.host.clone(), cfg.port);
    opts.set_keep_alive(Duration::from_secs(30));
    if !cfg.username.is_empty() {
        opts.set_credentials(cfg.username.clone(), cfg.password.clone());
    }
    let (client, mut eventloop) = AsyncClient::new(opts, 64);
    let base = cfg.base_topic.trim_end_matches('/').to_string();
    let topics = ["state", "event", "availability"].map(|k| format!("{base}/+/{k}"));

    loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                tracing::info!("MQTT connected to {}:{}", cfg.host, cfg.port);
                for t in &topics {
                    if let Err(e) = client.subscribe(t.clone(), QoS::AtLeastOnce).await {
                        tracing::error!("subscribe {t}: {e}");
                    }
                }
            }
            Ok(Event::Incoming(Packet::Publish(p))) => {
                let db = db.clone();
                let live = live.clone();
                let base = base.clone();
                let res = tokio::task::spawn_blocking(move || {
                    handle_message(&db, &live, &base, &p.topic, &p.payload);
                })
                .await;
                if let Err(e) = res {
                    tracing::error!("message handler panicked: {e}");
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("MQTT connection error: {e}; retrying in 5 s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calc::mm_to_grams;
    use crate::db::SpoolInput;
    use serde_json::json;

    fn spool(db: &Db, hex: &str, name: &str) -> i64 {
        db.create_spools(&SpoolInput {
            material: "PLA".into(),
            color_name: name.into(),
            color_hex: hex.into(),
            vendor: "Snapmaker".into(),
            initial_g: 1000.0,
            price: 20.0,
            ..SpoolInput::default()
        })
        .unwrap()[0]
    }

    fn state(ps: &str, used: f64, th: i64) -> Value {
        json!({
            "printState": ps, "filename": "benchy.gcode", "filamentUsed": used,
            "printDuration": used / 10.0, "activeToolhead": th,
            "toolhead0FilamentLoaded": true, "toolhead0FilamentType": "PLA", "toolhead0FilamentColor": "#FF0000",
            "toolhead0FilamentVendor": "Snapmaker",
            "toolhead1FilamentLoaded": true, "toolhead1FilamentType": "PLA", "toolhead1FilamentColor": "#0000FF",
            "toolhead2FilamentLoaded": false, "toolhead3FilamentLoaded": false
        })
    }

    #[test]
    fn multicolor_print_is_split_per_toolhead() {
        let db = Db::open_memory();
        let red = spool(&db, "#ff0000", "Rot");
        let blue = spool(&db, "#0000ff", "Blau");

        process_state(&db, "u1", &state("standby", 0.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, red);
        assert_eq!(db.assignment("u1", 1).unwrap().unwrap().spool_id, blue);
        assert!(db.running_job("u1").unwrap().is_none());

        process_state(&db, "u1", &state("printing", 0.0, 0));
        process_state(&db, "u1", &state("printing", 1000.0, 0)); // 1000 mm on T0
        process_state(&db, "u1", &state("printing", 1000.0, 1)); // tool change
        process_state(&db, "u1", &state("printing", 3000.0, 1)); // 2000 mm on T1
        process_event(
            &db,
            "u1",
            &json!({"event":"print_finished","filename":"benchy.gcode","filamentUsed":3500.0,"printDuration":400.0}),
        ); // final 500 mm on T1

        assert!(db.running_job("u1").unwrap().is_none());
        let job = &db.jobs(10).unwrap()[0];
        assert_eq!(job.status, "finished");
        assert_eq!(job.print_duration, 400.0);
        let g = |mm| mm_to_grams(mm, 1.75, 1.24);
        let r = db.spool(red).unwrap().unwrap();
        let b = db.spool(blue).unwrap().unwrap();
        assert!((r.used_g - g(1000.0)).abs() < 1e-9);
        assert!((b.used_g - g(2500.0)).abs() < 1e-9);

        // a later "complete" state must not book anything twice
        process_state(&db, "u1", &state("complete", 3500.0, 1));
        assert!((db.spool(blue).unwrap().unwrap().used_g - g(2500.0)).abs() < 1e-9);
    }

    #[test]
    fn cancelled_print_and_unknown_spool() {
        let db = Db::open_memory();
        let mut s = state("printing", 0.0, 0);
        s["toolhead0FilamentColor"] = json!("#123456"); // nothing in stock
        process_state(&db, "u1", &s);
        s["filamentUsed"] = json!(800.0);
        process_state(&db, "u1", &s);
        s["printState"] = json!("cancelled");
        process_state(&db, "u1", &s);
        let job = &db.jobs(10).unwrap()[0];
        assert_eq!(job.status, "cancelled");
        let u = db.usages(job.id).unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].spool_id, None);
        assert_eq!(u[0].mm, 800.0);
    }

    #[test]
    fn new_file_closes_unnoticed_job() {
        let db = Db::open_memory();
        process_state(&db, "u1", &state("printing", 500.0, 0));
        let mut s = state("printing", 10.0, 0);
        s["filename"] = json!("other.gcode");
        process_state(&db, "u1", &s);
        let jobs = db.jobs(10).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].status, "interrupted");
        assert_eq!(jobs[0].filename, "other.gcode");
    }

    #[test]
    fn unload_removes_and_manual_is_kept() {
        let db = Db::open_memory();
        let red = spool(&db, "#ff0000", "Rot");
        let other = spool(&db, "#00ff00", "Grün");
        db.assign("u1", 0, Some(other), true).unwrap();
        process_state(&db, "u1", &state("standby", 0.0, 0));
        // manual assignment wins even though RFID says red
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, other);
        let mut s = state("standby", 0.0, 0);
        s["toolhead0FilamentLoaded"] = json!(false);
        process_state(&db, "u1", &s);
        assert!(db.assignment("u1", 0).unwrap().is_none());
        process_state(&db, "u1", &state("standby", 0.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, red);
    }

    #[test]
    fn chamber_heater_energy() {
        let db = Db::open_memory();
        db.update_printer("u1", "U1", None, Some(300.0)).unwrap();
        let mut s = state("printing", 0.0, 0);
        s["chamberHeaterOn"] = json!(true);
        process_state_at(&db, "u1", &s, 1000.0);
        process_state_at(&db, "u1", &s, 1000.0 + 3600.0 / 2.0 - 1.0); // gap > 120 s is capped
        for i in 0..60 {
            process_state_at(&db, "u1", &s, 3000.0 + i as f64 * 60.0); // 59 min at 300 W
        }
        s["chamberHeaterOn"] = json!(false);
        process_state_at(&db, "u1", &s, 6600.0);
        s["chamberHeaterPower"] = json!(150.0);
        process_state_at(&db, "u1", &s, 6660.0); // 1 min at 150 W (measured)
        let wh = db.running_job("u1").unwrap().unwrap().heater_wh;
        // two capped gaps (2 x 120 s) + 59 min at 300 W + 1 min at 150 W
        let expected = 2.0 * 300.0 * 120.0 / 3600.0 + 300.0 * 59.0 / 60.0 + 150.0 / 60.0;
        assert!((wh - expected).abs() < 1e-6, "{wh} != {expected}");
    }

    #[test]
    fn topic_routing() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/u1/availability", b"online");
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/u1/state", state("standby", 0.0, 0).to_string().as_bytes());
        assert!(live.read().unwrap()["u1"].online);
        assert_eq!(db.printers().unwrap().len(), 1);
    }
}
