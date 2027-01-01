//! Filament dryers (e.g. Sunlu FilaDryer S4): devices with a number of spool places.
//!
//! A drying run ("Trocknung") belongs to one dryer and lists the spools in it. Runs are
//! started and stopped by hand (with an optional planned duration, after which Layra ends
//! the run), or automatically by an optional power meter on any MQTT topic, like the meter
//! of a printer: above [`ON_W`] a run starts (with the spools of the dryer's previous run),
//! after [`IDLE_END_S`] below it the run ends. The energy of a run is the meter's counter
//! difference (or its power over time); without meter data it is estimated from the dryer's
//! power. The cost of a finished run is stored with the electricity price of that moment.
//!
//! A place of the dryer can be coupled with a toolhead of a printer whose filament runs
//! through the dryer (e.g. two toolheads of each Snapmaker): the spool in that place is
//! always the spool assigned to the toolhead, runs take it over, and a spool assigned there
//! during a run is added to the run.
//!
//! The meter's last reading lives in the `dryers` row, so a restart of Layra loses nothing.

use crate::db::{now, Db, DbResult, MeterConfig};
use crate::many::{Of, IN_LIST};
use crate::sql::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS dryers (
    id                INTEGER PRIMARY KEY,
    name              TEXT NOT NULL,
    model             TEXT NOT NULL DEFAULT '',
    slots             INTEGER NOT NULL DEFAULT 4,
    power_w           REAL,
    max_temp          REAL,
    meter_topic       TEXT NOT NULL DEFAULT '',
    meter_power_key   TEXT NOT NULL DEFAULT '',
    meter_energy_key  TEXT NOT NULL DEFAULT '',
    meter_energy_unit TEXT NOT NULL DEFAULT 'kWh',
    position          INTEGER NOT NULL DEFAULT 0,
    note              TEXT NOT NULL DEFAULT '',
    created           TEXT NOT NULL,
    meter_power       REAL,
    meter_seen        REAL,
    meter_prev_time   REAL,
    meter_prev_energy REAL,
    meter_prev_power  REAL,
    idle_since        REAL
);
CREATE TABLE IF NOT EXISTS dryer_runs (
    id          INTEGER PRIMARY KEY,
    dryer_id    INTEGER NOT NULL,
    started     TEXT NOT NULL,
    ended       TEXT,
    minutes     INTEGER,
    temperature REAL,
    meter_wh    REAL,
    energy_wh   REAL NOT NULL DEFAULT 0,
    cost        REAL NOT NULL DEFAULT 0,
    auto        INTEGER NOT NULL DEFAULT 0,
    note        TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS dryer_runs_dryer ON dryer_runs(dryer_id, ended);
CREATE TABLE IF NOT EXISTS dryer_slots (
    dryer_id INTEGER NOT NULL,
    slot     INTEGER NOT NULL,
    printer  TEXT NOT NULL,
    toolhead INTEGER NOT NULL,
    PRIMARY KEY (dryer_id, slot)
);
CREATE TABLE IF NOT EXISTS dryer_run_spools (
    run_id   INTEGER NOT NULL,
    spool_id INTEGER NOT NULL,
    PRIMARY KEY (run_id, spool_id)
);
"#;

/// Power estimate of a dryer without own value or measured runs (W). A dryer's heater
/// cycles, so the average is far below the rated power (Sunlu S4: 320 W rated).
pub const DEFAULT_DRYER_W: f64 = 150.0;
/// From this power on, a dryer with meter counts as running.
pub const ON_W: f64 = 15.0;
/// A run with meter ends after this long below [`ON_W`].
pub const IDLE_END_S: f64 = 600.0;
/// A meter without messages for this long counts as stale.
pub const METER_STALE_S: f64 = 1800.0;
const MAX_METER_GAP_S: f64 = 900.0;
const MAX_METER_STEP_WH: f64 = 5000.0;
/// Measured runs needed for the learned power, and their minimum length.
const LEARN_RUNS: i64 = 2;
const LEARN_MIN_S: f64 = 1800.0;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DryerInput {
    pub name: String,
    pub model: String,
    pub slots: i64,
    pub power_w: Option<f64>,
    pub max_temp: Option<f64>,
    pub meter: MeterConfig,
    pub note: String,
    /// Places coupled with printer toolheads.
    pub links: Vec<SlotLink>,
}

impl Default for DryerInput {
    fn default() -> Self {
        Self {
            name: String::new(),
            model: String::new(),
            slots: 4,
            power_w: None,
            max_temp: None,
            meter: MeterConfig::default(),
            note: String::new(),
            links: Vec::new(),
        }
    }
}

/// A place of a dryer (0-based) coupled with a printer's toolhead (0-based).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SlotLink {
    pub slot: i64,
    pub printer: String,
    pub toolhead: i64,
}

/// One place of a dryer: its spool and, if coupled, the toolhead.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Place {
    pub spool_id: Option<i64>,
    pub link: Option<SlotLink>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Dryer {
    pub id: i64,
    pub name: String,
    pub model: String,
    pub slots: i64,
    pub power_w: Option<f64>,
    pub max_temp: Option<f64>,
    pub meter: MeterConfig,
    pub note: String,
    pub position: i64,
    /// Last power reading of the meter and seconds since its last message.
    pub meter_power: Option<f64>,
    pub meter_seconds: Option<f64>,
    /// Average power learned from measured runs.
    pub learned_w: Option<f64>,
    /// Power used for estimates (own value, else learned, else default).
    pub estimate_w: f64,
    pub running: Option<DryerRun>,
    /// Spools in the dryer: coupled places show the toolhead's spool, the others those of
    /// the running run, else of the last run.
    pub spool_ids: Vec<i64>,
    pub places: Vec<Place>,
    pub links: Vec<SlotLink>,
    #[serde(skip)]
    meter_seen: Option<f64>,
    #[serde(skip)]
    idle_since: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DryerRun {
    pub id: i64,
    pub dryer_id: i64,
    pub started: String,
    pub ended: Option<String>,
    /// Planned duration in minutes (the run ends by itself after it, unless a meter runs it).
    pub minutes: Option<i64>,
    pub temperature: Option<f64>,
    /// Energy counted by the meter (`None` = no meter data).
    pub meter_wh: Option<f64>,
    /// Energy of the run in Wh (for a running run: so far).
    pub energy_wh: f64,
    /// Electricity cost (for a running run: so far, at today's price).
    pub cost: f64,
    /// Started by the power meter.
    pub auto: bool,
    pub note: String,
    pub spool_ids: Vec<i64>,
    /// Duration in seconds (so far).
    pub seconds: f64,
    /// The energy comes from the meter.
    pub measured: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RunInput {
    pub spool_ids: Vec<i64>,
    pub minutes: Option<i64>,
    pub temperature: Option<f64>,
    pub note: String,
    /// Start time (ISO 8601), empty = now. A past run whose planned time is over is
    /// stored finished at once.
    pub started: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DryerSummary {
    pub month_runs: i64,
    pub month_kwh: f64,
    pub month_cost: f64,
    pub year_kwh: f64,
    pub year_cost: f64,
}

pub fn unix(iso: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(iso).map(|d| d.timestamp() as f64).unwrap_or(0.0)
}

pub fn iso(t: f64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

const DRYER_COLS: &str = "id, name, model, slots, power_w, max_temp, meter_topic, meter_power_key, meter_energy_key, \
     meter_energy_unit, position, note, meter_power, meter_seen, idle_since";

fn row_dryer(r: &Row) -> crate::sql::Result<Dryer> {
    Ok(Dryer {
        id: r.get(0)?,
        name: r.get(1)?,
        model: r.get(2)?,
        slots: r.get(3)?,
        power_w: r.get(4)?,
        max_temp: r.get(5)?,
        meter: MeterConfig {
            topic: r.get(6)?,
            power_key: r.get(7)?,
            energy_key: r.get(8)?,
            energy_unit: r.get(9)?,
            includes_heater: false,
        },
        position: r.get(10)?,
        note: r.get(11)?,
        meter_power: r.get(12)?,
        meter_seen: r.get(13)?,
        idle_since: r.get(14)?,
        meter_seconds: None,
        learned_w: None,
        estimate_w: DEFAULT_DRYER_W,
        running: None,
        spool_ids: Vec::new(),
        places: Vec::new(),
        links: Vec::new(),
    })
}

const RUN_COLS: &str = "id, dryer_id, started, ended, minutes, temperature, meter_wh, energy_wh, cost, auto, note";

fn row_run(r: &Row) -> crate::sql::Result<DryerRun> {
    Ok(DryerRun {
        id: r.get(0)?,
        dryer_id: r.get(1)?,
        started: r.get(2)?,
        ended: r.get(3)?,
        minutes: r.get(4)?,
        temperature: r.get(5)?,
        meter_wh: r.get(6)?,
        energy_wh: r.get(7)?,
        cost: r.get(8)?,
        auto: r.get(9)?,
        note: r.get(10)?,
        spool_ids: Vec::new(),
        seconds: 0.0,
        measured: false,
    })
}

fn dedup(ids: &[i64]) -> Vec<i64> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn check(d: &DryerInput) -> DbResult<()> {
    if d.name.trim().is_empty() {
        return Err("Name fehlt".into());
    }
    if !(1..=16).contains(&d.slots) {
        return Err("Spulenplätze: 1 bis 16".into());
    }
    if d.power_w.is_some_and(|w| !(0.0..=5000.0).contains(&w)) || d.max_temp.is_some_and(|t| !(0.0..=150.0).contains(&t)) {
        return Err("Ungültige Werte".into());
    }
    for (i, l) in d.links.iter().enumerate() {
        if !(0..d.slots).contains(&l.slot) || !(0..8).contains(&l.toolhead) || l.printer.trim().is_empty() {
            return Err("Ungültige Kopplung".into());
        }
        if d.links[..i].iter().any(|o| o.slot == l.slot) {
            return Err(format!("Platz {} ist doppelt gekoppelt", l.slot + 1));
        }
        if d.links[..i].iter().any(|o| o.printer == l.printer && o.toolhead == l.toolhead) {
            return Err(format!("{} T{} ist doppelt gekoppelt", l.printer, l.toolhead + 1));
        }
    }
    d.meter.validate()
}

impl Db {
    fn dryer_raw(&self, id: i64) -> DbResult<Option<Dryer>> {
        self.c()
            .query_row(&format!("SELECT {DRYER_COLS} FROM dryers WHERE id = ?1"), params![id], row_dryer)
            .optional()
            .map_err(err)
    }

    pub fn dryer_links(&self, dryer_id: Option<i64>) -> DbResult<Vec<(i64, SlotLink)>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT dryer_id, slot, printer, toolhead FROM dryer_slots WHERE ?1 = 0 OR dryer_id = ?1 ORDER BY dryer_id, slot")
            .map_err(err)?;
        let rows = st
            .query_map(params![dryer_id.unwrap_or(0)], |r| Ok((r.get(0)?, SlotLink { slot: r.get(1)?, printer: r.get(2)?, toolhead: r.get(3)? })))
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    fn set_dryer_links(&self, dryer_id: i64, links: &[SlotLink]) -> DbResult<()> {
        for l in links {
            if let Some((other, _)) = self.dryer_links(None)?.into_iter().find(|(d, o)| *d != dryer_id && o.printer == l.printer && o.toolhead == l.toolhead) {
                let n = self.dryer_raw(other)?.map(|d| d.name).unwrap_or_default();
                return Err(format!("{} T{} ist schon mit {n} gekoppelt", l.printer, l.toolhead + 1));
            }
        }
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM dryer_slots WHERE dryer_id = ?1", params![dryer_id]).map_err(err)?;
        for l in links {
            tx.execute(
                "INSERT INTO dryer_slots (dryer_id, slot, printer, toolhead) VALUES (?1, ?2, ?3, ?4)",
                params![dryer_id, l.slot, l.printer.trim(), l.toolhead],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Spools of the coupled places of a dryer (assigned to their toolheads).
    fn coupled_spools(&self, dryer_id: i64) -> DbResult<Vec<i64>> {
        let mut out = Vec::new();
        for (_, l) in self.dryer_links(Some(dryer_id))? {
            if let Some(a) = self.assignment(&l.printer, l.toolhead)? {
                out.push(a.spool_id);
            }
        }
        Ok(out)
    }

    /// Spools that are in no printer's toolhead.
    fn unassigned(&self, ids: &[i64]) -> DbResult<Vec<i64>> {
        let assigned: Vec<i64> = self.assignments()?.into_iter().map(|a| a.spool_id).collect();
        Ok(ids.iter().copied().filter(|id| !assigned.contains(id)).collect())
    }

    /// A spool was assigned to a toolhead: a running run of the coupled dryer gets it too.
    pub fn dryer_toolhead_changed(&self, printer: &str, toolhead: i64, spool_id: Option<i64>) -> DbResult<()> {
        let Some(spool) = spool_id else { return Ok(()) };
        for (dryer, l) in self.dryer_links(None)? {
            if l.printer == printer && l.toolhead == toolhead {
                if let Some(r) = self.running_dryer_run(dryer)? {
                    let mut ids = self.run_spools(r.id)?;
                    if !ids.contains(&spool) {
                        ids.push(spool);
                        self.set_run_spools(r.id, &ids)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn run_spools(&self, run_id: i64) -> DbResult<Vec<i64>> {
        let sql = format!("SELECT spool_id, run_id FROM dryer_run_spools WHERE run_id {IN_LIST} ORDER BY spool_id");
        self.select_of(Of::DryerRun, "run_spools", run_id, &sql, |r| r.get(0))
    }

    fn set_run_spools(&self, run_id: i64, ids: &[i64]) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM dryer_run_spools WHERE run_id = ?1", params![run_id]).map_err(err)?;
        for id in ids {
            tx.execute("INSERT OR IGNORE INTO dryer_run_spools (run_id, spool_id) VALUES (?1, ?2)", params![run_id, id]).map_err(err)?;
            // nobody dries a spool in its packaging
            tx.execute("UPDATE spools SET sealed = 0 WHERE id = ?1", params![id]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Learned average power of a dryer from finished runs with meter data.
    fn dryer_learned_w(&self, id: i64) -> Option<f64> {
        let runs = self.stored_runs(Some(id), 200).ok()?;
        let measured: Vec<(f64, f64)> = runs
            .iter()
            .filter_map(|r| Some((r.meter_wh?, unix(r.ended.as_deref()?) - unix(&r.started))))
            .filter(|(_, seconds)| *seconds >= LEARN_MIN_S)
            .collect();
        if (measured.len() as i64) < LEARN_RUNS {
            return None;
        }
        let wh: f64 = measured.iter().map(|r| r.0).sum();
        let h: f64 = measured.iter().map(|r| r.1 / 3600.0).sum();
        (h > 0.0).then_some(wh / h)
    }

    fn estimate_w(&self, d: &Dryer) -> (Option<f64>, f64) {
        let learned = self.dryer_learned_w(d.id);
        (learned, d.power_w.or(learned).unwrap_or(DEFAULT_DRYER_W))
    }

    /// Fill in energy, cost and duration of a run (running runs: so far).
    fn complete_run(&self, mut r: DryerRun, estimate_w: f64, price: f64, now_s: f64) -> DbResult<DryerRun> {
        r.spool_ids = self.run_spools(r.id)?;
        let end = r.ended.as_deref().map(unix).unwrap_or(now_s);
        r.seconds = (end - unix(&r.started)).max(0.0);
        r.measured = r.meter_wh.is_some();
        if r.ended.is_none() {
            r.energy_wh = r.meter_wh.unwrap_or(estimate_w * r.seconds / 3600.0);
            r.cost = r.energy_wh / 1000.0 * price;
        }
        Ok(r)
    }

    /// The newest runs without what `complete_run` adds.
    fn stored_runs(&self, dryer_id: Option<i64>, limit: i64) -> DbResult<Vec<DryerRun>> {
        let sql = format!("SELECT {RUN_COLS} FROM dryer_runs WHERE ?1 = 0 OR dryer_id = ?1 ORDER BY started DESC, id DESC LIMIT ?2");
        self.c().query_all(&sql, params![dryer_id.unwrap_or(0), limit]).map_err(err)?.iter().map(|r| row_run(r).map_err(err)).collect()
    }

    pub fn dryer_runs(&self, dryer_id: Option<i64>, limit: i64) -> DbResult<Vec<DryerRun>> {
        let list = self.stored_runs(dryer_id, limit)?;
        let ids: Vec<i64> = list.iter().map(|r| r.id).collect();
        self.many(&[(Of::DryerRun, &ids)], || self.complete_runs(list))
    }

    fn complete_runs(&self, list: Vec<DryerRun>) -> DbResult<Vec<DryerRun>> {
        let price = self.settings().electricity_price_kwh;
        let now_s = unix_now();
        let mut out = Vec::with_capacity(list.len());
        let mut est: BTreeMap<i64, f64> = BTreeMap::new();
        for r in list {
            let w = if r.ended.is_none() {
                match est.get(&r.dryer_id) {
                    Some(w) => *w,
                    None => {
                        let w = self.dryer_raw(r.dryer_id)?.map(|d| d.power_w.unwrap_or(DEFAULT_DRYER_W)).unwrap_or(DEFAULT_DRYER_W);
                        est.insert(r.dryer_id, w);
                        w
                    }
                }
            } else {
                0.0
            };
            out.push(self.complete_run(r, w, price, now_s)?);
        }
        Ok(out)
    }

    fn running_dryer_run(&self, dryer_id: i64) -> DbResult<Option<DryerRun>> {
        self.c()
            .query_row(
                &format!("SELECT {RUN_COLS} FROM dryer_runs WHERE dryer_id = ?1 AND ended IS NULL ORDER BY id DESC LIMIT 1"),
                params![dryer_id],
                row_run,
            )
            .optional()
            .map_err(err)
    }

    fn dryer_run(&self, id: i64) -> DbResult<Option<DryerRun>> {
        self.c().query_row(&format!("SELECT {RUN_COLS} FROM dryer_runs WHERE id = ?1"), params![id], row_run).optional().map_err(err)
    }

    pub fn dryers(&self) -> DbResult<Vec<Dryer>> {
        let list: Vec<Dryer> = {
            let c = self.c();
            let mut st = c.prepare(&format!("SELECT {DRYER_COLS} FROM dryers ORDER BY position, name COLLATE NOCASE, id")).map_err(err)?;
            let rows = st.query_map([], row_dryer).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let price = self.settings().electricity_price_kwh;
        let now_s = unix_now();
        let mut out = Vec::with_capacity(list.len());
        for mut d in list {
            let (learned, w) = self.estimate_w(&d);
            d.learned_w = learned;
            d.estimate_w = w;
            d.meter_seconds = d.meter_seen.map(|t| (now_s - t).max(0.0));
            let mut loose = Vec::new();
            if let Some(r) = self.running_dryer_run(d.id)? {
                let r = self.complete_run(r, w, price, now_s)?;
                loose = r.spool_ids.clone();
                d.running = Some(r);
            } else if let Some(last) = self.dryer_runs(Some(d.id), 1)?.into_iter().next() {
                loose = last.spool_ids;
            }
            // coupled places: the toolhead's spool; the others: spools not in any printer
            d.links = self.dryer_links(Some(d.id))?.into_iter().map(|(_, l)| l).collect();
            let mut loose = self.unassigned(&loose)?.into_iter();
            for slot in 0..d.slots {
                let link = d.links.iter().find(|l| l.slot == slot).cloned();
                let spool_id = match &link {
                    Some(l) => self.assignment(&l.printer, l.toolhead)?.map(|a| a.spool_id),
                    None => loose.next(),
                };
                d.places.push(Place { spool_id, link });
            }
            d.spool_ids = d.places.iter().filter_map(|p| p.spool_id).collect();
            out.push(d);
        }
        Ok(out)
    }

    pub fn create_dryer(&self, d: &DryerInput) -> DbResult<i64> {
        check(d)?;
        let unit = if d.meter.energy_unit == "Wh" { "Wh" } else { "kWh" };
        let c = self.c();
        let pos: i64 = c.query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM dryers", [], |r| r.get(0)).map_err(err)?;
        c.execute(
            "INSERT INTO dryers (name, model, slots, power_w, max_temp, meter_topic, meter_power_key, meter_energy_key,
                 meter_energy_unit, position, note, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                d.name.trim(),
                d.model.trim(),
                d.slots,
                d.power_w,
                d.max_temp,
                d.meter.topic.trim(),
                d.meter.power_key.trim(),
                d.meter.energy_key.trim(),
                unit,
                pos,
                d.note.trim(),
                now()
            ],
        )
        .map_err(err)?;
        let id = c.last_insert_rowid();
        drop(c);
        self.set_dryer_links(id, &d.links)?;
        Ok(id)
    }

    pub fn update_dryer(&self, id: i64, d: &DryerInput) -> DbResult<()> {
        check(d)?;
        let old = self.dryer_raw(id)?.ok_or("Trockner nicht gefunden")?;
        let unit = if d.meter.energy_unit == "Wh" { "Wh" } else { "kWh" };
        let reset = old.meter.topic != d.meter.topic.trim();
        self.c()
            .execute(
                "UPDATE dryers SET name = ?2, model = ?3, slots = ?4, power_w = ?5, max_temp = ?6, meter_topic = ?7,
                     meter_power_key = ?8, meter_energy_key = ?9, meter_energy_unit = ?10, note = ?11 WHERE id = ?1",
                params![
                    id,
                    d.name.trim(),
                    d.model.trim(),
                    d.slots,
                    d.power_w,
                    d.max_temp,
                    d.meter.topic.trim(),
                    d.meter.power_key.trim(),
                    d.meter.energy_key.trim(),
                    unit,
                    d.note.trim()
                ],
            )
            .map_err(err)?;
        self.set_dryer_links(id, &d.links)?;
        if reset {
            self.c()
                .execute(
                    "UPDATE dryers SET meter_power = NULL, meter_seen = NULL, meter_prev_time = NULL, meter_prev_energy = NULL,
                         meter_prev_power = NULL, idle_since = NULL WHERE id = ?1",
                    params![id],
                )
                .map_err(err)?;
        }
        Ok(())
    }

    /// Deletes the dryer with all its runs.
    pub fn delete_dryer(&self, id: i64) -> DbResult<()> {
        for r in self.dryer_runs(Some(id), 100_000)? {
            self.unallocate_run(r.id)?;
        }
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM dryer_run_spools WHERE run_id IN (SELECT id FROM dryer_runs WHERE dryer_id = ?1)", params![id]).map_err(err)?;
        tx.execute("DELETE FROM dryer_runs WHERE dryer_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM dryer_slots WHERE dryer_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM dryers WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn set_dryer_order(&self, ids: &[i64]) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute("UPDATE dryers SET position = ?2 WHERE id = ?1", params![id, i as i64 + 1]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    fn check_spools_exist(&self, dryer: &Dryer, ids: &[i64]) -> DbResult<Vec<i64>> {
        if ids.len() as i64 > dryer.slots {
            return Err(format!("{} hat nur {} Spulenplätze", dryer.name, dryer.slots));
        }
        for id in ids {
            if self.spool(*id)?.is_none() {
                return Err(format!("Spule #{id} gibt es nicht"));
            }
        }
        Ok(ids.to_vec())
    }

    /// Checks the spools of a run: places, existence, and not in another running dryer.
    fn check_run_spools(&self, dryer: &Dryer, ids: &[i64], run_id: Option<i64>) -> DbResult<Vec<i64>> {
        let ids = self.check_spools_exist(dryer, &dedup(ids))?;
        for id in &ids {
            let busy: Option<String> = self
                .c()
                .query_row(
                    "SELECT d.name FROM dryer_run_spools s JOIN dryer_runs r ON r.id = s.run_id JOIN dryers d ON d.id = r.dryer_id
                     WHERE s.spool_id = ?1 AND r.ended IS NULL AND r.id != ?2 LIMIT 1",
                    params![id, run_id.unwrap_or(0)],
                    |r| r.get(0),
                )
                .optional()
                .map_err(err)?;
            if let Some(n) = busy {
                return Err(format!("Spule #{id} trocknet gerade in {n}"));
            }
        }
        Ok(ids)
    }

    /// Start a drying run by hand (or enter a past one).
    pub fn start_dryer_run(&self, dryer_id: i64, input: &RunInput) -> DbResult<i64> {
        self.start_dryer_run_at(dryer_id, input, unix_now())
    }

    pub fn start_dryer_run_at(&self, dryer_id: i64, input: &RunInput, now_s: f64) -> DbResult<i64> {
        let dryer = self.dryer_raw(dryer_id)?.ok_or("Trockner nicht gefunden")?;
        if input.minutes.is_some_and(|m| !(1..=14 * 24 * 60).contains(&m)) {
            return Err("Dauer: 1 Minute bis 14 Tage".into());
        }
        let started = match input.started.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => {
                let t = chrono::DateTime::parse_from_rfc3339(s).map_err(|_| "Ungültige Startzeit".to_string())?.timestamp() as f64;
                if t > now_s + 60.0 {
                    return Err("Die Startzeit liegt in der Zukunft".into());
                }
                t
            }
            None => now_s,
        };
        // a run that is already over (entered afterwards) may overlap a running one
        let past = input.minutes.is_some_and(|m| started + m as f64 * 60.0 <= now_s);
        if !past && self.running_dryer_run(dryer_id)?.is_some() {
            return Err(format!("{} trocknet schon", dryer.name));
        }
        let ids = if past {
            self.check_spools_exist(&dryer, &dedup(&input.spool_ids))?
        } else {
            // coupled places bring the spools of their toolheads
            let all: Vec<i64> = input.spool_ids.iter().copied().chain(self.coupled_spools(dryer_id)?).collect();
            self.check_run_spools(&dryer, &all, None)?
        };
        let id = {
            let c = self.c();
            c.execute(
                "INSERT INTO dryer_runs (dryer_id, started, minutes, temperature, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![dryer_id, iso(started), input.minutes, input.temperature, input.note.trim()],
            )
            .map_err(err)?;
            c.last_insert_rowid()
        };
        self.set_run_spools(id, &ids)?;
        if let Some(m) = input.minutes {
            let end = started + m as f64 * 60.0;
            if end <= now_s {
                self.finish_dryer_run(id, end)?;
            }
        }
        Ok(id)
    }

    /// Ends a run at `end` (unix s): stores its energy and cost.
    pub fn finish_dryer_run(&self, id: i64, end: f64) -> DbResult<()> {
        let r = self.dryer_run(id)?.ok_or("Trocknung nicht gefunden")?;
        if r.ended.is_some() {
            return Ok(());
        }
        let d = self.dryer_raw(r.dryer_id)?.ok_or("Trockner nicht gefunden")?;
        let (_, w) = self.estimate_w(&d);
        let end = end.max(unix(&r.started));
        let wh = r.meter_wh.unwrap_or(w * (end - unix(&r.started)) / 3600.0);
        let cost = wh / 1000.0 * self.settings().electricity_price_kwh;
        self.c()
            .execute("UPDATE dryer_runs SET ended = ?2, energy_wh = ?3, cost = ?4 WHERE id = ?1", params![id, iso(end), wh, cost])
            .map_err(err)?;
        self.allocate_run(id)?;
        tracing::info!("{}: Trocknung #{id} beendet, {:.0} Wh", d.name, wh);
        Ok(())
    }

    /// Stop the running run of a dryer by hand.
    pub fn stop_dryer(&self, dryer_id: i64) -> DbResult<()> {
        let r = self.running_dryer_run(dryer_id)?.ok_or("Der Trockner läuft gerade nicht")?;
        let mut end = unix_now();
        // without meter the run is over at its planned end at the latest
        let d = self.dryer_raw(dryer_id)?.ok_or("Trockner nicht gefunden")?;
        if let Some(m) = r.minutes.filter(|_| d.meter.topic.is_empty()) {
            end = end.min(unix(&r.started) + m as f64 * 60.0);
        }
        self.finish_dryer_run(r.id, end)
    }

    pub fn update_dryer_run(&self, id: i64, input: &RunInput) -> DbResult<()> {
        let r = self.dryer_run(id)?.ok_or("Trocknung nicht gefunden")?;
        let d = self.dryer_raw(r.dryer_id)?.ok_or("Trockner nicht gefunden")?;
        if input.minutes.is_some_and(|m| !(1..=14 * 24 * 60).contains(&m)) {
            return Err("Dauer: 1 Minute bis 14 Tage".into());
        }
        let ids = if r.ended.is_some() {
            self.check_spools_exist(&d, &dedup(&input.spool_ids))?
        } else {
            let all: Vec<i64> = input.spool_ids.iter().copied().chain(self.coupled_spools(d.id)?).collect();
            self.check_run_spools(&d, &all, Some(id))?
        };
        let minutes = if r.ended.is_some() { r.minutes } else { input.minutes };
        if r.ended.is_some() {
            self.unallocate_run(id)?;
        }
        self.c()
            .execute(
                "UPDATE dryer_runs SET minutes = ?2, temperature = ?3, note = ?4 WHERE id = ?1",
                params![id, minutes, input.temperature, input.note.trim()],
            )
            .map_err(err)?;
        self.set_run_spools(id, &ids)?;
        self.allocate_run(id)
    }

    /// Spreads the cost of a finished run over its spools: each spool gets an equal share,
    /// divided by the filament it had left, on its price per gram (used by later prints).
    fn allocate_run(&self, run_id: i64) -> DbResult<()> {
        let Some(r) = self.dryer_run(run_id)? else { return Ok(()) };
        if r.ended.is_none() {
            return Ok(());
        }
        let ids = self.run_spools(run_id)?;
        let share = if ids.is_empty() { 0.0 } else { r.cost / ids.len() as f64 };
        for id in ids {
            let rem = self.spool(id)?.map(|s| s.remaining_g()).unwrap_or(0.0);
            let per_g = if rem >= 1.0 { share / rem } else { 0.0 };
            let c = self.c();
            c.execute("UPDATE dryer_run_spools SET per_g = ?3 WHERE run_id = ?1 AND spool_id = ?2", params![run_id, id, per_g]).map_err(err)?;
            c.execute("UPDATE spools SET dry_cost_g = dry_cost_g + ?2 WHERE id = ?1", params![id, per_g]).map_err(err)?;
        }
        Ok(())
    }

    /// Takes the cost of a run off its spools again (before a change or delete).
    fn unallocate_run(&self, run_id: i64) -> DbResult<()> {
        let c = self.c();
        c.execute(
            "UPDATE spools SET dry_cost_g = MAX(0, dry_cost_g - COALESCE((SELECT per_g FROM dryer_run_spools s WHERE s.run_id = ?1 AND s.spool_id = spools.id), 0))
             WHERE id IN (SELECT spool_id FROM dryer_run_spools WHERE run_id = ?1)",
            params![run_id],
        )
        .map_err(err)?;
        c.execute("UPDATE dryer_run_spools SET per_g = NULL WHERE run_id = ?1", params![run_id]).map_err(err)?;
        Ok(())
    }

    /// Finished runs from before 2.35 (or whose spools were added later) get their costs spread.
    pub fn allocate_pending_runs(&self) -> DbResult<()> {
        let runs: Vec<i64> = {
            let c = self.c();
            let mut st = c
                .prepare(
                    "SELECT DISTINCT r.id FROM dryer_runs r JOIN dryer_run_spools s ON s.run_id = r.id
                     WHERE r.ended IS NOT NULL AND s.per_g IS NULL ORDER BY r.id",
                )
                .map_err(err)?;
            let rows = st.query_map([], |r| r.get(0)).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        for id in runs {
            self.unallocate_run(id)?;
            self.allocate_run(id)?;
        }
        Ok(())
    }

    pub fn delete_dryer_run(&self, id: i64) -> DbResult<()> {
        self.unallocate_run(id)?;
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM dryer_run_spools WHERE run_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM dryer_runs WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    /// When each spool was dried last (end of its last run, or start of a running one).
    pub fn spools_dried(&self) -> DbResult<BTreeMap<i64, String>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT s.spool_id, MAX(COALESCE(r.ended, r.started)) FROM dryer_run_spools s JOIN dryer_runs r ON r.id = s.run_id
                 GROUP BY s.spool_id",
            )
            .map_err(err)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn dryer_summary(&self) -> DbResult<DryerSummary> {
        let today = chrono::Utc::now();
        let month = today.format("%Y-%m").to_string();
        let year = today.format("%Y").to_string();
        let mut s = DryerSummary::default();
        let sql = format!("SELECT {RUN_COLS} FROM dryer_runs WHERE started >= ?1 ORDER BY id");
        let runs: Vec<DryerRun> = self.c().query_all(&sql, params![year]).map_err(err)?.iter().map(|r| row_run(r).map_err(err)).collect::<DbResult<_>>()?;
        let ids: Vec<i64> = runs.iter().map(|r| r.id).collect();
        for r in self.many(&[(Of::DryerRun, &ids)], || self.complete_runs(runs))? {
            if r.started.starts_with(&year) {
                s.year_kwh += r.energy_wh / 1000.0;
                s.year_cost += r.cost;
            }
            if r.started.starts_with(&month) {
                s.month_runs += 1;
                s.month_kwh += r.energy_wh / 1000.0;
                s.month_cost += r.cost;
            }
        }
        Ok(s)
    }

    /// Dryers whose meter publishes on `topic`.
    pub fn dryers_with_meter(&self, topic: &str) -> DbResult<Vec<i64>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id FROM dryers WHERE ?1 != '' AND meter_topic = ?1").map_err(err)?;
        let rows = st.query_map(params![topic], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }
}

/// Process one message of a dryer's power meter.
pub fn process_meter_at(db: &Db, dryer_id: i64, payload: &[u8], now_s: f64) -> DbResult<()> {
    use crate::tracker::read_number;
    let Some(d) = db.dryer_raw(dryer_id)? else { return Ok(()) };
    let m = &d.meter;
    let text = String::from_utf8_lossy(payload);
    let power = if m.power_key.trim().is_empty() && !m.energy_key.trim().is_empty() {
        None
    } else {
        read_number(&text, &m.power_key).map(|w| w.max(0.0))
    };
    let energy = (!m.energy_key.trim().is_empty()).then(|| read_number(&text, &m.energy_key)).flatten().map(|e| e * m.energy_factor());
    if power.is_none() && energy.is_none() {
        tracing::debug!("{}: no meter value in message on {}", d.name, m.topic);
        return Ok(());
    }
    let (prev_time, prev_energy, prev_power): (Option<f64>, Option<f64>, Option<f64>) = db
        .c()
        .query_row("SELECT meter_prev_time, meter_prev_energy, meter_prev_power FROM dryers WHERE id = ?1", params![dryer_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(err)?;
    let wh = match (energy, prev_energy, prev_time) {
        (Some(e), Some(pe), Some(_)) if e >= pe && e - pe <= MAX_METER_STEP_WH => e - pe,
        (Some(_), Some(_), Some(_)) => 0.0,
        (_, _, Some(pt)) => prev_power.map(|w| w * (now_s - pt).clamp(0.0, MAX_METER_GAP_S) / 3600.0).unwrap_or(0.0),
        _ => 0.0,
    };
    // power from the counter when the meter sends no watts
    let current = power.or_else(|| {
        let pt = prev_time?;
        (energy.is_some() && now_s - pt > 1.0).then_some(wh * 3600.0 / (now_s - pt))
    });
    db.c()
        .execute(
            "UPDATE dryers SET meter_power = COALESCE(?2, meter_power), meter_seen = ?3, meter_prev_time = ?3,
                 meter_prev_energy = COALESCE(?4, meter_prev_energy), meter_prev_power = COALESCE(?2, meter_prev_power) WHERE id = ?1",
            params![dryer_id, current, now_s, energy],
        )
        .map_err(err)?;

    let running = db.running_dryer_run(dryer_id)?;
    if let Some(r) = &running {
        db.c()
            .execute("UPDATE dryer_runs SET meter_wh = COALESCE(meter_wh, 0) + ?2 WHERE id = ?1", params![r.id, wh])
            .map_err(err)?;
    }
    let Some(p) = current else { return Ok(()) };
    if p >= ON_W {
        db.c().execute("UPDATE dryers SET idle_since = NULL WHERE id = ?1", params![dryer_id]).map_err(err)?;
        if running.is_none() {
            // the dryer was switched on: new run with the spools of the last run
            let last = db.dryer_runs(Some(dryer_id), 1)?.into_iter().next().map(|r| r.spool_ids).unwrap_or_default();
            let coupled = db.coupled_spools(dryer_id)?;
            let mut spools = coupled.clone();
            for id in db.unassigned(&last)? {
                if (spools.len() as i64) < d.slots && !spools.contains(&id) {
                    spools.push(id);
                }
            }
            let id = {
                let c = db.c();
                c.execute(
                    "INSERT INTO dryer_runs (dryer_id, started, meter_wh, auto) VALUES (?1, ?2, 0, 1)",
                    params![dryer_id, iso(now_s)],
                )
                .map_err(err)?;
                c.last_insert_rowid()
            };
            // a spool that is in another running dryer stays there
            let free = db.check_run_spools(&d, &spools, Some(id)).unwrap_or_default();
            db.set_run_spools(id, &free)?;
            tracing::info!("{}: Trocknung #{id} automatisch gestartet ({p:.0} W)", d.name);
        }
    } else if let Some(r) = running {
        let since = d.idle_since.unwrap_or(now_s);
        if d.idle_since.is_none() {
            db.c().execute("UPDATE dryers SET idle_since = ?2 WHERE id = ?1", params![dryer_id, now_s]).map_err(err)?;
        }
        // a run started by hand ends only after the dryer was actually on
        let was_on = r.auto || r.meter_wh.unwrap_or(0.0) + wh > 2.0;
        if was_on && now_s - since >= IDLE_END_S {
            db.finish_dryer_run(r.id, since)?;
            db.c().execute("UPDATE dryers SET idle_since = NULL WHERE id = ?1", params![dryer_id]).map_err(err)?;
        }
    }
    Ok(())
}

/// Ends runs whose planned time is over (dryers without working meter) and runs of a meter
/// that stopped sending. Called every minute.
pub fn tick_at(db: &Db, now_s: f64) -> DbResult<()> {
    db.allocate_pending_runs()?;
    for d in db.dryers()? {
        let Some(r) = d.running else { continue };
        let meter_fresh = !d.meter.topic.is_empty() && d.meter_seen.is_some_and(|t| now_s - t < METER_STALE_S);
        if meter_fresh {
            continue;
        }
        if let Some(m) = r.minutes {
            let end = unix(&r.started) + m as f64 * 60.0;
            if end <= now_s {
                db.finish_dryer_run(r.id, end)?;
                continue;
            }
        }
        if r.auto {
            // the meter went silent (unplugged, network): the run ended with its last message
            if let Some(seen) = d.meter_seen.filter(|t| now_s - t >= METER_STALE_S) {
                db.finish_dryer_run(r.id, seen)?;
            }
        }
    }
    Ok(())
}

pub async fn scheduler(db: std::sync::Arc<Db>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        let db = db.clone();
        let res = tokio::task::spawn_blocking(move || tick_at(&db, unix_now())).await;
        if let Ok(Err(e)) = res {
            tracing::error!("Trockner: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;

    fn s4(db: &Db, meter: bool) -> i64 {
        let meter = if meter {
            MeterConfig {
                topic: "shelly-s4/status/pm1:0".into(),
                power_key: "apower".into(),
                energy_key: "aenergy.total".into(),
                energy_unit: "Wh".into(),
                includes_heater: false,
            }
        } else {
            MeterConfig::default()
        };
        db.create_dryer(&DryerInput { name: "S4".into(), model: "Sunlu FilaDryer S4".into(), slots: 4, power_w: Some(120.0), meter, ..Default::default() })
            .unwrap()
    }

    fn spools(db: &Db, n: u32) -> Vec<i64> {
        db.create_spools(&SpoolInput { material: "PETG".into(), initial_g: 1000.0, count: n, ..Default::default() }).unwrap()
    }

    #[test]
    fn manual_run_with_planned_time() {
        let db = Db::open_memory();
        let id = s4(&db, false);
        let sp = spools(&db, 5);
        assert!(db.start_dryer_run_at(id, &RunInput { spool_ids: sp.clone(), ..Default::default() }, 1_000_000.0).is_err(), "only 4 places");
        let t0 = unix_now() - 3600.0;
        let run = db
            .start_dryer_run_at(id, &RunInput { spool_ids: sp[..2].to_vec(), minutes: Some(240), temperature: Some(65.0), started: Some(iso(t0)), ..Default::default() }, unix_now())
            .unwrap();
        assert!(db.start_dryer_run(id, &RunInput::default()).is_err(), "already running");
        let other = db.create_dryer(&DryerInput { name: "Zweiter".into(), ..Default::default() }).unwrap();
        assert!(db.start_dryer_run(other, &RunInput { spool_ids: vec![sp[0]], ..Default::default() }).is_err(), "spool is busy");
        let d = &db.dryers().unwrap()[0];
        let r = d.running.as_ref().unwrap();
        assert_eq!(r.id, run);
        assert_eq!(d.spool_ids, sp[..2].to_vec());
        assert!((r.energy_wh - 120.0).abs() < 2.0, "{}", r.energy_wh);
        // planned time over → the tick ends the run at its planned end
        tick_at(&db, t0 + 5.0 * 3600.0).unwrap();
        let r = &db.dryer_runs(Some(id), 10).unwrap()[0];
        assert_eq!(r.ended.as_deref(), Some(iso(t0 + 4.0 * 3600.0).as_str()));
        assert!((r.energy_wh - 480.0).abs() < 1e-6);
        assert!((r.cost - 0.48 * 0.35).abs() < 1e-9);
        assert!(db.spools_dried().unwrap().contains_key(&sp[0]));
        // the cost is spread over both spools (1000 g left each) and raises their price per gram
        let s0 = db.spool(sp[0]).unwrap().unwrap();
        assert!((s0.dry_cost_g - r.cost / 2.0 / 1000.0).abs() < 1e-12, "{}", s0.dry_cost_g);
        assert!((s0.price_per_g() - s0.purchase_per_g() - s0.dry_cost_g).abs() < 1e-12);
        assert_eq!(db.spool(sp[2]).unwrap().unwrap().dry_cost_g, 0.0);
        // changing the spools of a finished run moves the cost, deleting it takes it off
        let run_id = r.id;
        db.update_dryer_run(run_id, &RunInput { spool_ids: vec![sp[0]], ..Default::default() }).unwrap();
        assert!((db.spool(sp[0]).unwrap().unwrap().dry_cost_g - r.cost / 1000.0).abs() < 1e-12);
        assert!(db.spool(sp[1]).unwrap().unwrap().dry_cost_g.abs() < 1e-12);
        db.delete_dryer_run(run_id).unwrap();
        assert!(db.spool(sp[0]).unwrap().unwrap().dry_cost_g.abs() < 1e-12);
        db.start_dryer_run_at(id, &RunInput { spool_ids: vec![sp[3]], minutes: Some(60), started: Some(iso(t0 - 7200.0)), ..Default::default() }, unix_now()).unwrap();
        assert!(db.spool(sp[3]).unwrap().unwrap().dry_cost_g > 0.0);
        let s = db.dryer_summary().unwrap();
        // on New Year's Day the run may have started last year
        let this_year = iso(t0 - 7200.0)[..4] == iso(unix_now())[..4];
        assert!((s.year_kwh - if this_year { 0.12 } else { 0.0 }).abs() < 1e-9, "{}", s.year_kwh);
        db.delete_dryer(id).unwrap();
        assert!(db.dryer_runs(None, 10).unwrap().is_empty());
    }

    #[test]
    fn past_run_is_stored_finished() {
        let db = Db::open_memory();
        let id = s4(&db, false);
        let now_s = unix_now();
        db.start_dryer_run_at(id, &RunInput { minutes: Some(360), started: Some(iso(now_s - 86_400.0)), ..Default::default() }, now_s).unwrap();
        let r = &db.dryer_runs(Some(id), 10).unwrap()[0];
        assert!(r.ended.is_some());
        assert!((r.energy_wh - 720.0).abs() < 1e-6);
        // entered afterwards while the dryer runs, with a spool that is in it now
        let sp = spools(&db, 1);
        db.start_dryer_run_at(id, &RunInput { spool_ids: sp.clone(), ..Default::default() }, now_s).unwrap();
        db.start_dryer_run_at(id, &RunInput { spool_ids: sp, minutes: Some(60), started: Some(iso(now_s - 7200.0)), ..Default::default() }, now_s).unwrap();
        assert_eq!(db.dryer_runs(Some(id), 10).unwrap().iter().filter(|r| r.ended.is_none()).count(), 1);
    }

    #[test]
    fn meter_starts_and_ends_runs() {
        let db = Db::open_memory();
        let id = s4(&db, true);
        let sp = spools(&db, 2);
        assert_eq!(db.dryers_with_meter("shelly-s4/status/pm1:0").unwrap(), vec![id]);
        assert!(db.meter_topics().unwrap().contains(&"shelly-s4/status/pm1:0".to_string()));
        let msg = |w: f64, wh: f64| format!(r#"{{"id":0,"apower":{w},"aenergy":{{"total":{wh}}}}}"#);
        let t = 1_800_000_000.0;
        // routed like every MQTT message
        let live: crate::tracker::Live = Default::default();
        crate::tracker::handle_message_at(&db, &live, "snapmaker", "shelly-s4/status/pm1:0", msg(1.0, 1000.0).as_bytes(), t);
        assert!(db.dryers().unwrap()[0].meter_power == Some(1.0));
        assert!(live.read().unwrap().is_empty(), "a dryer is not a printer");
        assert!(db.dryers().unwrap()[0].running.is_none(), "standby is not a run");
        process_meter_at(&db, id, msg(300.0, 1000.5).as_bytes(), t + 60.0).unwrap();
        let d = db.dryers().unwrap().remove(0);
        let r = d.running.unwrap();
        assert!(r.auto);
        db.update_dryer_run(r.id, &RunInput { spool_ids: sp.clone(), temperature: Some(50.0), ..Default::default() }).unwrap();
        process_meter_at(&db, id, msg(100.0, 1150.5).as_bytes(), t + 3660.0).unwrap(); // +150 Wh
        process_meter_at(&db, id, msg(1.0, 1200.5).as_bytes(), t + 7260.0).unwrap(); // +50 Wh, off
        assert!(db.dryers().unwrap()[0].running.is_some(), "not yet idle long enough");
        process_meter_at(&db, id, msg(1.0, 1200.5).as_bytes(), t + 7260.0 + IDLE_END_S).unwrap();
        let r = &db.dryer_runs(Some(id), 10).unwrap()[0];
        assert_eq!(r.ended.as_deref(), Some(iso(t + 7260.0).as_str()));
        assert!(r.measured);
        assert!((r.energy_wh - 200.0).abs() < 1e-6, "{}", r.energy_wh);
        assert_eq!(r.spool_ids, sp);
        // switched on again: the new run takes over the spools
        process_meter_at(&db, id, msg(250.0, 1201.0).as_bytes(), t + 9000.0).unwrap();
        assert_eq!(db.dryers().unwrap()[0].running.as_ref().unwrap().spool_ids, sp);
        // the meter goes silent → the run ends with its last message
        tick_at(&db, t + 9000.0 + METER_STALE_S + 1.0).unwrap();
        let r = &db.dryer_runs(Some(id), 10).unwrap()[0];
        assert_eq!(r.ended.as_deref(), Some(iso(t + 9000.0).as_str()));
    }

    #[test]
    fn coupled_places_follow_the_printer() {
        let db = Db::open_memory();
        let sp = spools(&db, 4);
        let links = vec![
            SlotLink { slot: 0, printer: "u1".into(), toolhead: 2 },
            SlotLink { slot: 1, printer: "u1".into(), toolhead: 3 },
        ];
        let id = db.create_dryer(&DryerInput { name: "S4".into(), links: links.clone(), ..Default::default() }).unwrap();
        let bad = DryerInput { name: "B".into(), links: vec![links[0].clone()], ..Default::default() };
        assert!(db.create_dryer(&bad).is_err(), "a toolhead belongs to one place only");
        db.assign("u1", 2, Some(sp[0]), true).unwrap();
        let d = db.dryers().unwrap().remove(0);
        assert_eq!(d.places[0].spool_id, Some(sp[0]));
        assert_eq!(d.places[1].spool_id, None);
        assert_eq!(d.places[0].link, Some(links[0].clone()));
        // a run takes the coupled spool plus the chosen one
        db.start_dryer_run(id, &RunInput { spool_ids: vec![sp[2]], ..Default::default() }).unwrap();
        let d = db.dryers().unwrap().remove(0);
        assert_eq!(d.running.as_ref().unwrap().spool_ids, vec![sp[0], sp[2]]);
        assert_eq!(d.places[2].spool_id, Some(sp[2]));
        // assigned at the printer during the run → in the run, and shown in its place
        db.assign("u1", 3, Some(sp[1]), true).unwrap();
        let d = db.dryers().unwrap().remove(0);
        assert_eq!(d.running.as_ref().unwrap().spool_ids, vec![sp[0], sp[1], sp[2]]);
        assert_eq!(d.places[1].spool_id, Some(sp[1]));
        db.update_dryer(id, &DryerInput { name: "S4".into(), ..Default::default() }).unwrap();
        assert!(db.dryers().unwrap()[0].links.is_empty());
    }

    #[test]
    fn manual_start_waits_for_power() {
        let db = Db::open_memory();
        let id = s4(&db, true);
        let msg = |w: f64, wh: f64| format!(r#"{{"apower":{w},"aenergy":{{"total":{wh}}}}}"#);
        let t = unix_now();
        db.start_dryer_run_at(id, &RunInput::default(), t).unwrap();
        process_meter_at(&db, id, msg(0.5, 10.0).as_bytes(), t + 10.0).unwrap();
        process_meter_at(&db, id, msg(0.5, 10.0).as_bytes(), t + 10.0 + 2.0 * IDLE_END_S).unwrap();
        assert!(db.dryers().unwrap()[0].running.is_some(), "the dryer was never on");
    }
}
