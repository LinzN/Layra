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
//!
//! Optional power meter per printer (smart plug via Tasmota, Shelly, Zigbee2MQTT, …):
//! any MQTT topic, the power (W) and/or an energy counter are read from the payload
//! by a configurable JSON path. While a job runs, the counter difference (or the
//! integrated power) is booked on the job and replaces the estimated printer power.

use crate::config::{EufyMakeConfig, MqttConfig};
use crate::db::{normalize_color, Db, Printer};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Most recent data of one printer, for the live view.
#[derive(Clone, Debug)]
pub struct LivePrinter {
    pub state: Value,
    pub online: bool,
    pub updated: Instant,
    last_touch: Option<Instant>,
    /// Last power reading of the printer's power meter.
    pub meter_power: Option<f64>,
    pub meter_updated: Option<Instant>,
    meter_prev: Option<MeterSample>,
    /// Last power reading of the chamber heater's own power meter.
    pub heater_meter_power: Option<f64>,
    pub heater_meter_updated: Option<Instant>,
    heater_meter_prev: Option<MeterSample>,
}

/// Which meter of a printer a message belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterKind {
    /// The printer's meter (smart plug of the printer).
    Printer,
    /// The own meter of the chamber heater.
    Heater,
}

impl LivePrinter {
    pub(crate) fn new(online: bool) -> Self {
        Self {
            state: Value::Null,
            online,
            updated: Instant::now(),
            last_touch: None,
            meter_power: None,
            meter_updated: None,
            meter_prev: None,
            heater_meter_power: None,
            heater_meter_updated: None,
            heater_meter_prev: None,
        }
    }
}

/// Previous meter message, to compute the energy between two messages.
#[derive(Clone, Copy, Debug)]
struct MeterSample {
    time: f64,
    power_w: Option<f64>,
    energy_wh: Option<f64>,
}

pub type Live = Arc<RwLock<HashMap<String, LivePrinter>>>;

/// U1 has 4 toolheads; accept a few more in case of future models.
const MAX_TOOLHEADS: i64 = 8;
/// Toolheads of the Snapmaker U1.
const U1_TOOLHEADS: i64 = 4;

/// Route one MQTT message. `base` is the bridge's base topic.
#[cfg(test)]
pub fn handle_message(db: &Db, live: &Live, base: &str, topic: &str, payload: &[u8]) {
    handle_message_at(db, live, base, topic, payload, unix_now());
}

/// Route a message: AnkerMake printers (eufymake2mqtt), then the snapmaker2mqtt topics.
pub fn route(db: &Db, live: &Live, base: &str, anker: Option<&str>, topic: &str, payload: &[u8], now: f64) {
    if let Some(serial) = anker.and_then(|t| crate::anker::serial_from_topic(t, topic)) {
        crate::anker::handle(db, live, serial, payload, now);
        return;
    }
    handle_message_at(db, live, base, topic, payload, now);
}

/// Like [`handle_message`] with an explicit receive time (unix seconds).
pub fn handle_message_at(db: &Db, live: &Live, base: &str, topic: &str, payload: &[u8], now: f64) {
    match db.dryers_with_meter(topic) {
        Ok(ids) if !ids.is_empty() => {
            for id in ids {
                if let Err(e) = crate::dryers::process_meter_at(db, id, payload, now) {
                    tracing::error!("database: {e}");
                }
            }
            if db.printers_with_meter(topic).is_ok_and(|p| p.is_empty()) {
                return;
            }
        }
        Ok(_) => {}
        Err(e) => tracing::error!("database: {e}"),
    }
    match db.printers_with_meter(topic) {
        Ok(printers) if !printers.is_empty() => {
            for p in &printers {
                if p.meter.topic == topic {
                    process_meter_at(db, live, p, MeterKind::Printer, payload, now);
                }
                if p.heater_meter.topic == topic {
                    process_meter_at(db, live, p, MeterKind::Heater, payload, now);
                }
            }
            return;
        }
        Ok(_) => {}
        Err(e) => tracing::error!("database: {e}"),
    }
    let Some(rest) = topic.strip_prefix(base).and_then(|r| r.strip_prefix('/')) else { return };
    let Some((printer, kind)) = rest.split_once('/') else { return };
    let text = String::from_utf8_lossy(payload);
    if printer == "bridge" {
        // the broker reports it when the bridge died; its printers' own topics still say online
        if kind == "status" && text.trim() == "offline" {
            let mut l = live.write().unwrap_or_else(|p| p.into_inner());
            for e in l.values_mut().filter(|e| e.state.get("klippyState").is_some()) {
                e.online = false;
            }
        }
        return;
    }
    match kind {
        "availability" => {
            let online = text.trim() == "online";
            let mut l = live.write().unwrap_or_else(|p| p.into_inner());
            let e = l.entry(printer.to_string()).or_insert_with(|| LivePrinter::new(online));
            e.online = online;
        }
        "state" => {
            let Ok(mut v) = serde_json::from_str::<Value>(&text) else {
                tracing::warn!("invalid state JSON from {printer}");
                return;
            };
            clean_unknown_filament(&mut v);
            // Printers always report `printState`. Other devices of the bridge, such as a
            // chamber heater (`<base>/<heater>/state`), are not printers: their data arrives
            // through the printer's own state (`chamberHeater*`).
            if v.get("printState").is_none() {
                let mut l = live.write().unwrap_or_else(|p| p.into_inner());
                if l.get(printer).is_some_and(|e| e.meter_updated.is_none() && e.heater_meter_updated.is_none()) {
                    l.remove(printer);
                }
                return;
            }
            let touch = {
                let mut l = live.write().unwrap_or_else(|p| p.into_inner());
                let e = l.entry(printer.to_string()).or_insert_with(|| LivePrinter::new(true));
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
                log_err(db.touch_printer(printer, Some(snapmaker_toolheads(&v)), Some("snapmaker")));
            }
            process_state_at(db, printer, &v, now);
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
#[cfg(test)]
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

fn spool_matches(db: &Db, spool_id: i64, ftype: &str, color: Option<&str>) -> Result<bool, String> {
    let Some(s) = db.spool(spool_id)? else { return Ok(false) };
    if s.archived || !s.material.eq_ignore_ascii_case(ftype.trim()) {
        return Ok(false);
    }
    Ok(match color.and_then(normalize_color) {
        Some(c) => normalize_color(&s.color_hex).as_deref() == Some(c.as_str()),
        None => true,
    })
}

/// Auto-assign spools from the filament the printer reports (RFID or touchscreen).
///
/// - nothing loaded → assignment removed
/// - loaded, no assignment → best matching opened spool from the inventory; a sealed one is
///   only assigned by hand
/// - automatic assignment that no longer matches (spool swapped) → re-matched
/// - manual assignments are kept until the filament is unloaded
fn sync_assignments(db: &Db, printer: &str, v: &Value) {
    for t in 0..MAX_TOOLHEADS {
        if let Err(e) = sync_assignment(db, printer, t, v) {
            tracing::error!("{printer} T{t}: {e}");
        }
    }
}

fn sync_assignment(db: &Db, printer: &str, t: i64, v: &Value) -> Result<(), String> {
    let key = |k: &str| format!("toolhead{t}{k}");
    let Some(loaded) = v.get(key("FilamentLoaded")).and_then(Value::as_bool) else { return Ok(()) };
    let current = db.assignment(printer, t)?;
    if !loaded {
        if current.is_some() {
            tracing::info!("{printer} T{t}: filament unloaded, assignment removed");
            db.assign(printer, t, None, false)?;
        }
        return Ok(());
    }
    let text = |k: &str| v.get(key(k)).and_then(Value::as_str);
    let ftype = text("FilamentType").unwrap_or("");
    let color = text("FilamentColor");
    if let Some(a) = &current {
        if a.manual || ftype.is_empty() || spool_matches(db, a.spool_id, ftype, color)? {
            return Ok(());
        }
    }
    let mut q = crate::db::SpoolQuery {
        ftype,
        subtype: text("FilamentSubType"),
        color,
        vendor: text("FilamentVendor"),
        last_spool: db.last_spool_on(printer, t),
        // a similar shade is still the same spool as long as no other one fits better
        current: current.map(|a| a.spool_id),
    };
    if q.current.is_some() {
        if db.match_spool(&q)? == q.current {
            return Ok(());
        }
        q.current = None;
        tracing::info!("{printer} T{t}: loaded filament changed, re-matching");
        db.assign(printer, t, None, false)?;
    }
    if ftype.is_empty() {
        // unknown spool (no RFID, "NONE"): the spool has to be chosen by hand
        return Ok(());
    }
    if let Some(id) = db.match_spool(&q)? {
        tracing::info!("{printer} T{t}: auto-assigned spool #{id} ({ftype} {})", color.unwrap_or("-"));
        db.assign(printer, t, Some(id), false)?;
        backfill(db, printer, t, id);
    }
    Ok(())
}

fn spool_for(db: &Db, printer: &str, toolhead: i64) -> Option<i64> {
    db.assignment(printer, toolhead).ok().flatten().map(|a| a.spool_id)
}

/// Book filament used without a spool onto the spool that was just assigned.
pub(crate) fn backfill(db: &Db, printer: &str, toolhead: i64, spool: i64) {
    match db.backfill_usage(printer, toolhead, spool) {
        Ok(g) if g > 0.0 => tracing::info!("{printer} T{toolhead}: {g:.1} g used without spool booked onto spool #{spool}"),
        Ok(_) => {}
        Err(e) => tracing::error!("backfill: {e}"),
    }
}

/// Printers that do not report the loaded filament (AnkerMake): when a print runs without a
/// spool, take the spool that was last used on this toolhead, if it is still in stock and not
/// loaded elsewhere.
fn ensure_spool(db: &Db, printer: &str, toolhead: i64, v: &Value) {
    if v.get(format!("toolhead{toolhead}FilamentLoaded")).is_some() || spool_for(db, printer, toolhead).is_some() {
        return;
    }
    let Some(id) = db.last_spool_on(printer, toolhead) else { return };
    let usable = db.spool(id).ok().flatten().is_some_and(|s| !s.archived && !s.sealed && s.remaining_g() > 0.0);
    let free = db.assignments().map(|a| a.iter().all(|a| a.spool_id != id)).unwrap_or(false);
    if usable && free {
        tracing::info!("{printer} T{toolhead}: no spool assigned, using spool #{id} from the last print");
        log_err(db.assign(printer, toolhead, Some(id), false));
    }
}

/// The U1 reports "NONE" as vendor/type of a spool it does not know (no RFID tag, nothing
/// set on the touchscreen). Such placeholders are dropped, so the filament counts as unknown;
/// the color of an unknown spool is meaningless too.
fn clean_unknown_filament(v: &mut Value) {
    let Some(m) = v.as_object_mut() else { return };
    let placeholder = |x: &Value| x.as_str().is_some_and(|s| matches!(s.trim().to_ascii_uppercase().as_str(), "" | "NONE" | "NULL" | "UNKNOWN" | "N/A"));
    for t in 0..MAX_TOOLHEADS {
        let mut unknown = 0;
        for k in ["FilamentVendor", "FilamentType", "FilamentSubType"] {
            let key = format!("toolhead{t}{k}");
            if m.get(&key).is_some_and(placeholder) {
                m.remove(&key);
            }
            if !m.contains_key(&key) && k != "FilamentSubType" {
                unknown += 1;
            }
        }
        if unknown == 2 {
            m.remove(&format!("toolhead{t}FilamentColor"));
        }
    }
}

/// Toolheads of a snapmaker2mqtt printer. The bridge sends no count, and the keys of an
/// empty toolhead can be missing from a message, so the U1's four are the minimum.
pub(crate) fn snapmaker_toolheads(v: &Value) -> i64 {
    if let Some(n) = v.get("toolheadCount").and_then(Value::as_i64) {
        return n.clamp(1, MAX_TOOLHEADS);
    }
    let highest = v
        .as_object()
        .map(|m| {
            m.keys()
                .filter_map(|k| k.strip_prefix("toolhead")?.chars().next()?.to_digit(10))
                .map(|d| d as i64 + 1)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    highest.clamp(U1_TOOLHEADS, MAX_TOOLHEADS)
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
    match v.get("printState").and_then(Value::as_str) {
        // booked filament and counter belong together, otherwise it is booked twice after a crash
        Some("printing" | "paused") => db.atomic(|| track_running(db, printer, v, now)),
        Some("complete") => finish(db, printer, v, "finished"),
        Some("cancelled") => finish(db, printer, v, "cancelled"),
        Some("error") => finish(db, printer, v, "failed"),
        Some("standby") => finish(db, printer, v, "ended"),
        _ => Ok(()),
    }
}

fn track_running(db: &Db, printer: &str, v: &Value, now: f64) -> Result<(), String> {
    let used = v.get("filamentUsed").and_then(Value::as_f64);
    let duration_opt = v.get("printDuration").and_then(Value::as_f64);
    let duration = duration_opt.unwrap_or(0.0);
    let filename = v.get("filename").and_then(Value::as_str).unwrap_or("");
    let toolhead = v.get("activeToolhead").and_then(Value::as_i64);

    let job = match db.running_job(printer)? {
        // a job started before its file name was known keeps going under that name
        Some(j) if j.filename.is_empty() && !filename.is_empty() && !new_print_started(&j, used, duration_opt) => {
            db.set_job_filename(j.id, filename)?;
            crate::workflow::print_started(db, j.id, filename);
            j
        }
        Some(j) if j.filename == filename && !new_print_started(&j, used, duration_opt) => j,
        Some(j) => {
            tracing::warn!("{printer}: job #{} ended unnoticed, closing it", j.id);
            db.finish_job(j.id, "interrupted")?;
            start_job(db, printer, filename, toolhead)?
        }
        None => start_job(db, printer, filename, toolhead)?,
    };
    let mut last = job.last_used_mm;
    ensure_spool(db, printer, job.active_toolhead.or(toolhead).unwrap_or(0), v);
    if let Some(u) = used {
        let delta = u - job.last_used_mm;
        if delta > 0.0 {
            let th = job.active_toolhead.or(toolhead).unwrap_or(0);
            db.add_usage(job.id, th, spool_for(db, printer, th), delta)?;
            last = u;
        } else if delta < -COUNTER_RESET_MM {
            // the printer restarted its counter within the same print: continue from there
            tracing::info!("{printer}: filament counter of job #{} went back from {:.0} to {u:.0} mm", job.id, job.last_used_mm);
            last = u;
        }
        // small dips (retraction while sampling, pause/resume moves) are ignored:
        // only what goes beyond the highest value so far is booked
    }
    db.update_job_progress(job.id, last, duration, toolhead)?;
    // the material the printer reports (RFID / touchscreen), for the learned power of
    // prints without an assigned spool
    if let Some(m) = toolhead.or(job.active_toolhead).and_then(|t| v.get(format!("toolhead{t}FilamentType"))).and_then(Value::as_str) {
        if !m.trim().is_empty() {
            db.set_job_material(job.id, &m.trim().to_uppercase())?;
        }
    }
    if let Some(mm) = v.get("layerHeight").and_then(Value::as_f64).filter(|mm| *mm > 0.0 && *mm != job.layer_mm) {
        db.set_job_layer(job.id, mm)?;
    }
    // with an own meter of the heater, its energy is booked by process_meter_at
    let heater_metered = db.printer(printer)?.is_some_and(|p| !p.heater_meter.topic.is_empty());
    if let Some(w) = heater_power(db, printer, v).filter(|_| !heater_metered) {
        let dt = job.last_sample.map_or(0.0, |t| (now - t).clamp(0.0, MAX_SAMPLE_GAP_S));
        db.add_heater_energy(job.id, w * dt / 3600.0, now)?;
    }
    Ok(())
}

/// Retraction, wipe and pause moves let the printer's filament counter dip by a few mm;
/// a larger drop means the counter was reset.
const COUNTER_RESET_MM: f64 = 50.0;
/// Slack for the printer's print time before it counts as reset (new print of the same file).
const DURATION_RESET_S: f64 = 60.0;

/// Whether a printing/paused message with the same file belongs to a new print rather than
/// the running job. The print time is reset by every new print and never goes back within one
/// (pauses only stop it), so it is the reliable signal. Without a print time, only a big drop of
/// the filament counter counts; a retraction or pause must never split a print.
fn new_print_started(job: &crate::db::Job, used: Option<f64>, duration: Option<f64>) -> bool {
    match duration {
        Some(d) => d + DURATION_RESET_S < job.print_duration,
        None => used.is_some_and(|u| u + COUNTER_RESET_MM < job.last_used_mm && u < job.last_used_mm / 2.0),
    }
}

fn start_job(db: &Db, printer: &str, filename: &str, toolhead: Option<i64>) -> Result<crate::db::Job, String> {
    let id = db.create_job(printer, filename, toolhead)?;
    tracing::info!("{printer}: print started: {filename} (job #{id})");
    crate::workflow::print_started(db, id, filename);
    db.running_job(printer)?.ok_or_else(|| "job vanished".into())
}

/// Book the remaining filament (if the final value is known) and close the job.
pub(crate) fn finish(db: &Db, printer: &str, v: &Value, status: &str) -> Result<(), String> {
    let Some(job) = db.running_job(printer)? else { return Ok(()) };
    let filename = v.get("filename").and_then(Value::as_str);
    let same_job = filename.is_none_or(|f| f.is_empty() || f == job.filename || job.filename.is_empty());
    db.atomic(|| {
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
        db.finish_job(job.id, status)
    })?;
    tracing::info!("{printer}: job #{} {status}", job.id);
    crate::workflow::print_ended(db, job.id);
    crate::article_prints::ended(db, job.id);
    Ok(())
}

/// Longest gap between two meter messages over which the power is integrated.
/// (Tasmota sends its telemetry every 300 s by default.)
const MAX_METER_GAP_S: f64 = 900.0;
/// Larger jumps of an energy counter between two messages are treated as a reset.
const MAX_METER_STEP_WH: f64 = 5000.0;

/// Read a number at a dot-separated path (`ENERGY.Power`, `aenergy.total`, `0.power`).
/// An empty path reads the whole payload. Numbers in strings are accepted.
pub fn read_number(payload: &str, path: &str) -> Option<f64> {
    let path = path.trim();
    let text = payload.trim();
    let root: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) if path.is_empty() => return text.replace(',', ".").parse().ok().filter(|x: &f64| x.is_finite()),
        Err(_) => return None,
    };
    let mut v = &root;
    for part in path.split('.').filter(|p| !p.is_empty()) {
        v = match v {
            Value::Object(m) => m.get(part).or_else(|| {
                m.iter().find(|(k, _)| k.eq_ignore_ascii_case(part)).map(|(_, x)| x)
            })?,
            Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().replace(',', ".").parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
    .filter(|x| x.is_finite())
}

/// Process one message of a printer's power meter or of its chamber heater's meter.
pub fn process_meter_at(db: &Db, live: &Live, printer: &Printer, kind: MeterKind, payload: &[u8], now: f64) {
    let text = String::from_utf8_lossy(payload);
    let m = match kind {
        MeterKind::Printer => &printer.meter,
        MeterKind::Heater => &printer.heater_meter,
    };
    let power = if m.power_key.trim().is_empty() && !m.energy_key.trim().is_empty() {
        None
    } else {
        read_number(&text, &m.power_key).map(|w| w.max(0.0))
    };
    let energy = (!m.energy_key.trim().is_empty())
        .then(|| read_number(&text, &m.energy_key))
        .flatten()
        .map(|e| e * m.energy_factor());
    if power.is_none() && energy.is_none() {
        // e.g. a Tasmota STATE message on another key, or a wrong path
        tracing::debug!("{}: no meter value in message on {}", printer.name, m.topic);
        return;
    }

    let prev = {
        let mut l = live.write().unwrap_or_else(|p| p.into_inner());
        let e = l.entry(printer.name.clone()).or_insert_with(|| LivePrinter::new(false));
        let (power_slot, updated, prev_slot) = match kind {
            MeterKind::Printer => (&mut e.meter_power, &mut e.meter_updated, &mut e.meter_prev),
            MeterKind::Heater => (&mut e.heater_meter_power, &mut e.heater_meter_updated, &mut e.heater_meter_prev),
        };
        if power.is_some() {
            *power_slot = power;
        }
        *updated = Some(Instant::now());
        let prev = *prev_slot;
        *prev_slot = Some(MeterSample {
            time: now,
            // keep the last known power when a message only carries the counter
            power_w: power.or(prev.and_then(|p| p.power_w)),
            energy_wh: energy.or(prev.and_then(|p| p.energy_wh)),
        });
        prev
    };

    let Some(prev) = prev else { return };
    let wh = match (energy, prev.energy_wh) {
        (Some(e), Some(pe)) if e >= pe && e - pe <= MAX_METER_STEP_WH => e - pe,
        (Some(_), Some(_)) => 0.0, // counter reset or implausible jump
        _ => match prev.power_w {
            Some(w) => w * (now - prev.time).clamp(0.0, MAX_METER_GAP_S) / 3600.0,
            None => 0.0,
        },
    };
    match db.running_job(&printer.name) {
        Ok(Some(job)) => {
            let res = match kind {
                MeterKind::Printer => db.add_meter_energy(job.id, wh),
                MeterKind::Heater => db.add_heater_meter_energy(job.id, wh),
            };
            if let Err(e) = res {
                tracing::error!("database: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => tracing::error!("database: {e}"),
    }
}

/// Subscribe the meter topics from the database and drop removed ones.
async fn sync_meter_subscriptions(client: &AsyncClient, db: &Db, subscribed: &tokio::sync::Mutex<BTreeSet<String>>, fresh: bool) {
    let wanted: BTreeSet<String> = match db.meter_topics() {
        Ok(t) => t.into_iter().collect(),
        Err(e) => {
            tracing::error!("database: {e}");
            return;
        }
    };
    let mut sub = subscribed.lock().await;
    if fresh {
        sub.clear();
    }
    for t in wanted.difference(&sub) {
        tracing::info!("subscribing power meter topic {t}");
        if let Err(e) = client.subscribe(t.clone(), QoS::AtMostOnce).await {
            tracing::error!("subscribe {t}: {e}");
        }
    }
    for t in sub.difference(&wanted) {
        let _ = client.unsubscribe(t.clone()).await;
    }
    *sub = wanted;
}

/// Connect to the broker and process messages forever (reconnects automatically).
///
/// `meters_changed` is notified when a meter topic was edited in the web UI.
pub async fn run(cfg: MqttConfig, eufy: EufyMakeConfig, db: Arc<Db>, live: Live, meters_changed: Arc<Notify>) {
    let mut opts = MqttOptions::new(cfg.client_id.clone(), cfg.host.clone(), cfg.port);
    opts.set_keep_alive(Duration::from_secs(30));
    // by default a message over 10 KB ends the connection, again and again when it is retained
    opts.set_max_packet_size(4 * 1024 * 1024, 64 * 1024);
    if !cfg.username.is_empty() {
        opts.set_credentials(cfg.username.clone(), cfg.password.clone());
    }
    let (client, mut eventloop) = AsyncClient::new(opts, 64);
    let base = cfg.base_topic.trim_end_matches('/').to_string();
    let mut topics: Vec<String> = ["state", "event", "availability"].iter().map(|k| format!("{base}/+/{k}")).collect();
    topics.push(format!("{base}/bridge/status"));
    let anker: Option<String> = (eufy.enabled && !eufy.topic.trim().is_empty()).then(|| eufy.topic.trim().to_string());
    if let Some(t) = &anker {
        topics.push(crate::anker::topic_pattern(t));
    }
    let silent = async {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let (db, live) = (db.clone(), live.clone());
            let _ = tokio::task::spawn_blocking(move || crate::anker::check_silent(&db, &live)).await;
        }
    };
    let subscribed: tokio::sync::Mutex<BTreeSet<String>> = Default::default();
    let meters = async {
        loop {
            meters_changed.notified().await;
            sync_meter_subscriptions(&client, &db, &subscribed, false).await;
        }
    };
    let messages = async { loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                tracing::info!("MQTT connected to {}:{}", cfg.host, cfg.port);
                crate::status::mqtt_up(&format!("{}:{}", cfg.host, cfg.port));
                for t in &topics {
                    if let Err(e) = client.subscribe(t.clone(), QoS::AtLeastOnce).await {
                        tracing::error!("subscribe {t}: {e}");
                    }
                }
                sync_meter_subscriptions(&client, &db, &subscribed, true).await;
            }
            Ok(Event::Incoming(Packet::Publish(p))) => {
                let db = db.clone();
                let live = live.clone();
                let base = base.clone();
                let anker = anker.clone();
                let res = tokio::task::spawn_blocking(move || {
                    route(&db, &live, &base, anker.as_deref(), &p.topic, &p.payload, unix_now());
                })
                .await;
                if let Err(e) = res {
                    tracing::error!("message handler panicked: {e}");
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("MQTT connection error: {e}; retrying in 5 s");
                crate::status::mqtt_down(&format!("{}:{}", cfg.host, cfg.port), &e.to_string());
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    } };
    tokio::join!(silent, meters, messages);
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
            sealed: Some(false),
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
    fn the_layer_height_of_the_file_is_kept() {
        let db = Db::open_memory();
        process_state(&db, "u1", &state("printing", 0.0, 0));
        assert_eq!(db.running_job("u1").unwrap().unwrap().layer_mm, 0.0);
        let mut s = state("printing", 100.0, 0);
        s["layerHeight"] = json!(0.12);
        process_state(&db, "u1", &s);
        assert_eq!(db.running_job("u1").unwrap().unwrap().layer_mm, 0.12);
        // states without it (older bridge, file details gone) do not clear it
        process_state(&db, "u1", &state("printing", 200.0, 0));
        s["layerHeight"] = json!(0.0);
        process_state(&db, "u1", &s);
        process_state(&db, "u1", &state("complete", 200.0, 0));
        let job = &db.jobs(10).unwrap()[0];
        assert_eq!((job.status.as_str(), job.layer_mm), ("finished", 0.12));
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
    fn retraction_and_pause_do_not_split_a_print() {
        let db = Db::open_memory();
        let mut s = state("printing", 0.0, 0);
        for (ps, used, dur) in [
            ("printing", 5.0, 60.0),
            ("printing", 2.5, 70.0),   // start code retracts
            ("printing", 4000.0, 1800.0),
            ("printing", 3996.0, 1801.0), // sampled during a long retraction
            ("paused", 3990.0, 1802.0),   // pause retracts, print time stands still
            ("paused", 3990.0, 1802.0),
            ("printing", 4100.0, 1900.0),
            ("printing", 11000.0, 5400.0),
            ("printing", 10994.0, 5410.0), // end code retracts before "complete"
        ] {
            s["printState"] = json!(ps);
            s["filamentUsed"] = json!(used);
            s["printDuration"] = json!(dur);
            process_state(&db, "u1", &s);
        }
        s["printState"] = json!("complete");
        process_state(&db, "u1", &s);
        let jobs = db.jobs(10).unwrap();
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0].status, "finished");
        let mm: f64 = db.usages(jobs[0].id).unwrap().iter().map(|u| u.mm).sum();
        assert!((mm - 11000.0).abs() < 1e-9, "{mm}");
    }

    #[test]
    fn same_file_printed_again_is_a_new_job() {
        let db = Db::open_memory();
        let mut s = state("printing", 9000.0, 0);
        s["printDuration"] = json!(5000.0);
        process_state(&db, "u1", &s);
        // "complete" was missed, the same file starts again
        s["filamentUsed"] = json!(3.0);
        s["printDuration"] = json!(10.0);
        process_state(&db, "u1", &s);
        let jobs = db.jobs(10).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].status, "interrupted");
        assert_eq!(jobs[0].status, "running");
    }

    #[test]
    fn counter_reset_within_a_print_keeps_counting() {
        let db = Db::open_memory();
        let mut s = state("printing", 2000.0, 0);
        s["printDuration"] = json!(600.0);
        process_state(&db, "u1", &s);
        s["filamentUsed"] = json!(0.0);
        s["printDuration"] = json!(610.0);
        process_state(&db, "u1", &s);
        s["filamentUsed"] = json!(300.0);
        s["printDuration"] = json!(700.0);
        process_state(&db, "u1", &s);
        let jobs = db.jobs(10).unwrap();
        assert_eq!(jobs.len(), 1);
        let mm: f64 = db.usages(jobs[0].id).unwrap().iter().map(|u| u.mm).sum();
        assert!((mm - 2300.0).abs() < 1e-9, "{mm}");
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
    fn sealed_spool_is_never_assigned_automatically() {
        let db = Db::open_memory();
        let sealed = db
            .create_spools(&SpoolInput { color_hex: "#ff0000".into(), vendor: "Snapmaker".into(), price: 20.0, ..SpoolInput::default() })
            .unwrap()[0];
        let open = spool(&db, "#ff0000", "Rot");
        db.set_remaining(open, 600.0).unwrap();
        process_state(&db, "u1", &state("printing", 0.0, 0));
        process_state(&db, "u1", &state("printing", 1000.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, open);
        let s = db.spool(sealed).unwrap().unwrap();
        assert!(s.sealed && s.used_g == 0.0, "nothing is taken from the sealed one");
        // the opened one is used up and another one is loaded
        let mut empty = state("standby", 1000.0, 0);
        empty["toolhead0FilamentLoaded"] = json!(false);
        process_state(&db, "u1", &empty);
        db.set_remaining(open, 0.0).unwrap();
        process_state(&db, "u1", &state("printing", 0.0, 0));
        process_state(&db, "u1", &state("printing", 1000.0, 0));
        assert!(db.assignment("u1", 0).unwrap().is_none());
        assert_eq!(db.spool(sealed).unwrap().unwrap(), s);
        // chosen by hand it is opened and stays, and gets what was printed so far
        db.assign("u1", 0, Some(sealed), true).unwrap();
        backfill(&db, "u1", 0, sealed);
        process_state(&db, "u1", &state("printing", 1500.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, sealed);
        let s = db.spool(sealed).unwrap().unwrap();
        assert!(!s.sealed && s.used_g > 4.0, "{}", s.used_g);
    }

    #[test]
    fn similar_shade_keeps_its_spool() {
        let db = Db::open_memory();
        let first = spool(&db, "#C12E1F", "Rot");
        process_state(&db, "u1", &state("standby", 0.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, first);
        // an equal one is no reason to switch, a better one is
        spool(&db, "#C12E1F", "Rot");
        process_state(&db, "u1", &state("standby", 0.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, first);
        let exact = spool(&db, "#FF0000", "Rot");
        process_state(&db, "u1", &state("standby", 0.0, 0));
        assert_eq!(db.assignment("u1", 0).unwrap().unwrap().spool_id, exact);
    }

    #[test]
    fn chamber_heater_energy() {
        let db = Db::open_memory();
        db.update_printer("u1", "U1", None, Some(300.0), &Default::default(), &Default::default()).unwrap();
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
    fn snapmaker_has_four_toolheads_even_if_keys_are_missing() {
        assert_eq!(snapmaker_toolheads(&json!({"toolhead0Temperature": 20, "toolhead2Temperature": 20})), 4);
        assert_eq!(snapmaker_toolheads(&json!({"toolheadCount": 2})), 2);
        let db = Db::open_memory();
        let live: Live = Default::default();
        let mut s = state("idle", 0.0, 0);
        s.as_object_mut().unwrap().retain(|k, _| !k.starts_with("toolhead3"));
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/u1/state", s.to_string().as_bytes());
        assert_eq!(db.printer("u1").unwrap().unwrap().toolheads, Some(4));
    }

    #[test]
    fn none_placeholders_are_unknown_filament() {
        let mut v = json!({"toolhead3FilamentLoaded": true, "toolhead3FilamentVendor": "NONE", "toolhead3FilamentType": "NONE",
            "toolhead3FilamentSubType": "NONE", "toolhead3FilamentColor": "#FFFFFF",
            "toolhead1FilamentVendor": "Generic", "toolhead1FilamentType": "PLA", "toolhead1FilamentSubType": "NONE", "toolhead1FilamentColor": "#0000FF"});
        clean_unknown_filament(&mut v);
        assert_eq!(v, json!({"toolhead3FilamentLoaded": true,
            "toolhead1FilamentVendor": "Generic", "toolhead1FilamentType": "PLA", "toolhead1FilamentColor": "#0000FF"}));
    }

    #[test]
    fn meter_paths() {
        let tasmota = r#"{"Time":"2026-12-05T21:00:00","ENERGY":{"Total":12.345,"Power":87,"Voltage":230}}"#;
        assert_eq!(read_number(tasmota, "ENERGY.Power"), Some(87.0));
        assert_eq!(read_number(tasmota, "energy.total"), Some(12.345));
        assert_eq!(read_number("123.4", ""), Some(123.4));
        assert_eq!(read_number(r#"{"a":[{"w":"5,5"}]}"#, "a.0.w"), Some(5.5));
        assert_eq!(read_number(tasmota, "ENERGY.Missing"), None);
        assert_eq!(read_number("on", ""), None);
    }

    fn meter_printer(db: &Db, energy_key: &str, includes_heater: bool) -> Printer {
        use crate::db::MeterConfig;
        let meter = MeterConfig {
            topic: "tele/u1plug/SENSOR".into(),
            power_key: "ENERGY.Power".into(),
            energy_key: energy_key.into(),
            energy_unit: "kWh".into(),
            includes_heater,
        };
        db.update_printer("u1", "U1", None, None, &meter, &Default::default()).unwrap();
        db.printer("u1").unwrap().unwrap()
    }

    #[test]
    fn meter_power_is_integrated_during_job() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        let base = "snapmaker2mqtt";
        meter_printer(&db, "", false);
        let msg = |w: f64| format!(r#"{{"ENERGY":{{"Power":{w}}}}}"#);
        let topic = "tele/u1plug/SENSOR";
        // idle before the print: not booked
        handle_message_at(&db, &live, base, topic, msg(10.0).as_bytes(), 0.0);
        handle_message_at(&db, &live, base, "snapmaker2mqtt/u1/state", state("printing", 0.0, 0).to_string().as_bytes(), 50.0);
        handle_message_at(&db, &live, base, topic, msg(200.0).as_bytes(), 60.0); // 60 s at 10 W
        handle_message_at(&db, &live, base, topic, msg(100.0).as_bytes(), 60.0 + 1800.0); // gap capped to 900 s at 200 W
        handle_message_at(&db, &live, base, topic, msg(100.0).as_bytes(), 60.0 + 1800.0 + 3600.0); // capped 900 s at 100 W
        let job = db.running_job("u1").unwrap().unwrap();
        let expected = 10.0 * 60.0 / 3600.0 + 200.0 * 900.0 / 3600.0 + 100.0 * 900.0 / 3600.0;
        assert!((job.meter_wh.unwrap() - expected).abs() < 1e-9, "{:?} != {expected}", job.meter_wh);
        assert_eq!(live.read().unwrap()["u1"].meter_power, Some(100.0));
    }

    #[test]
    fn meter_counter_is_preferred_and_resets_ignored() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        let p = meter_printer(&db, "ENERGY.Total", true);
        let msg = |w: f64, kwh: f64| format!(r#"{{"ENERGY":{{"Power":{w},"Total":{kwh}}}}}"#);
        process_state(&db, "u1", &state("printing", 0.0, 0));
        process_meter_at(&db, &live, &p, MeterKind::Printer, msg(150.0, 10.000).as_bytes(), 0.0);
        process_meter_at(&db, &live, &p, MeterKind::Printer, msg(150.0, 10.150).as_bytes(), 3600.0); // +150 Wh
        process_meter_at(&db, &live, &p, MeterKind::Printer, msg(150.0, 0.010).as_bytes(), 3700.0); // reset → ignored
        process_meter_at(&db, &live, &p, MeterKind::Printer, msg(150.0, 0.060).as_bytes(), 99_000.0); // +50 Wh, any gap
        let job = db.running_job("u1").unwrap().unwrap();
        assert!((job.meter_wh.unwrap() - 200.0).abs() < 1e-6, "{:?}", job.meter_wh);
        // after the job nothing is booked
        process_state(&db, "u1", &state("complete", 0.0, 0));
        process_meter_at(&db, &live, &p, MeterKind::Printer, msg(150.0, 0.500).as_bytes(), 100_000.0);
        let job = &db.jobs(1).unwrap()[0];
        assert!((job.meter_wh.unwrap() - 200.0).abs() < 1e-6);
    }

    #[test]
    fn heater_meter_replaces_heater_estimate() {
        use crate::db::MeterConfig;
        let db = Db::open_memory();
        let live: Live = Default::default();
        let base = "snapmaker2mqtt";
        let printer_meter = MeterConfig {
            topic: "shelly-u1/status/pm1:0".into(),
            power_key: "apower".into(),
            energy_key: "aenergy.total".into(),
            energy_unit: "Wh".into(),
            includes_heater: false,
        };
        let heater_meter = MeterConfig { topic: "shelly-panda/status/pm1:0".into(), ..printer_meter.clone() };
        // same device for both is refused (that is what "inkl. Heizung" is for)
        assert!(db.update_printer("u1", "U1", None, Some(300.0), &printer_meter, &printer_meter).is_err());
        db.update_printer("u1", "U1", None, Some(300.0), &printer_meter, &heater_meter).unwrap();
        let mut topics = db.meter_topics().unwrap();
        topics.sort();
        assert_eq!(topics, vec!["shelly-panda/status/pm1:0", "shelly-u1/status/pm1:0"]);

        let shelly = |w: f64, wh: f64| format!(r#"{{"id":0,"voltage":230.1,"apower":{w},"aenergy":{{"total":{wh},"by_minute":[0,0,0]}}}}"#);
        let mut s = state("printing", 0.0, 0);
        s["chamberHeaterOn"] = json!(true);
        handle_message_at(&db, &live, base, "snapmaker2mqtt/u1/state", s.to_string().as_bytes(), 0.0);
        handle_message_at(&db, &live, base, "shelly-panda/status/pm1:0", shelly(250.0, 1000.0).as_bytes(), 10.0);
        handle_message_at(&db, &live, base, "shelly-u1/status/pm1:0", shelly(120.0, 5000.0).as_bytes(), 10.0);
        for i in 1..=60 {
            // the estimate (300 W while chamberHeaterOn) must not be booked
            handle_message_at(&db, &live, base, "snapmaker2mqtt/u1/state", s.to_string().as_bytes(), i as f64 * 60.0);
        }
        handle_message_at(&db, &live, base, "shelly-panda/status/pm1:0", shelly(250.0, 1250.0).as_bytes(), 3610.0);
        handle_message_at(&db, &live, base, "shelly-u1/status/pm1:0", shelly(120.0, 5120.0).as_bytes(), 3610.0);
        let job = db.running_job("u1").unwrap().unwrap();
        assert!((job.heater_wh - 250.0).abs() < 1e-6, "{}", job.heater_wh);
        assert!((job.meter_wh.unwrap() - 120.0).abs() < 1e-6, "{:?}", job.meter_wh);
        let l = live.read().unwrap();
        assert_eq!(l["u1"].heater_meter_power, Some(250.0));
        assert_eq!(l["u1"].meter_power, Some(120.0));
    }

    #[test]
    fn chamber_heater_topics_are_no_printer() {
        let db = Db::open_memory();
        let live: Live = Default::default();
        let heater = json!({"available": true, "device": "ACEBE6913ABC", "printer": "u1", "printerState": "printing",
            "active": true, "activeFor": "u1", "heating": true, "temperature": 38.5});
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/panda-01/availability", b"online");
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/panda-01/state", heater.to_string().as_bytes());
        handle_message(&db, &live, "snapmaker2mqtt", "snapmaker2mqtt/panda-01/event",
            br#"{"event":"activated","heater":"panda-01","printer":"u1"}"#);
        assert!(live.read().unwrap().is_empty());
        assert!(db.printers().unwrap().is_empty());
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
