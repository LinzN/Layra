//! SQLite persistence: settings, materials, spools, printers, toolhead
//! assignments and tracked print jobs.

use crate::calc::{mm_to_grams, Settings};
use crate::many::{id_list, Of, IN_LIST};
use crate::sql::{params, Conn, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

pub type DbResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Default filament diameter in mm.
pub const DEFAULT_DIAMETER: f64 = 1.75;
/// Density used when a material is unknown (PLA).
pub const DEFAULT_DENSITY: f64 = 1.24;

const DEFAULT_MATERIALS: &[(&str, f64)] = &[
    ("PLA", 1.24),
    ("PETG", 1.27),
    ("TPU", 1.21),
    ("ABS", 1.04),
    ("ASA", 1.07),
    ("PA", 1.14),
    ("PC", 1.20),
    ("PVA", 1.23),
    ("HIPS", 1.04),
];

/// Indexes on columns that may come from a migration, so they are created after it.
const INDEXES: &str = r#"
CREATE INDEX IF NOT EXISTS mail_log_order ON mail_log(order_id);
CREATE INDEX IF NOT EXISTS mail_log_message ON mail_log(message_id);
CREATE INDEX IF NOT EXISTS inbox_message ON inbox(message_id);
CREATE INDEX IF NOT EXISTS invoices_order ON invoices(order_id);
CREATE INDEX IF NOT EXISTS order_items_job ON order_items(job_id);
CREATE INDEX IF NOT EXISTS stock_moves_order ON stock_moves(order_id);
CREATE INDEX IF NOT EXISTS stock_move_jobs_job ON stock_move_jobs(job_id);
CREATE INDEX IF NOT EXISTS job_usage_spool ON job_usage(spool_id);
"#;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS materials (
    name    TEXT PRIMARY KEY COLLATE NOCASE,
    density REAL NOT NULL,
    -- needs a heated chamber, empty = from the name (ABS, ASA)
    heater  INTEGER
);
CREATE TABLE IF NOT EXISTS spools (
    id            INTEGER PRIMARY KEY,
    material      TEXT NOT NULL,
    subtype       TEXT NOT NULL DEFAULT '',
    vendor        TEXT NOT NULL DEFAULT '',
    color_name    TEXT NOT NULL DEFAULT '',
    color_hex     TEXT NOT NULL DEFAULT '#888888',
    diameter      REAL NOT NULL DEFAULT 1.75,
    initial_g     REAL NOT NULL,
    used_g        REAL NOT NULL DEFAULT 0,
    price         REAL NOT NULL DEFAULT 0,
    empty_spool_g REAL NOT NULL DEFAULT 0,
    purchased     TEXT,
    location      TEXT NOT NULL DEFAULT '',
    note          TEXT NOT NULL DEFAULT '',
    archived      INTEGER NOT NULL DEFAULT 0,
    created       TEXT NOT NULL,
    sealed        INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS printers (
    name         TEXT PRIMARY KEY,
    display_name TEXT NOT NULL DEFAULT '',
    power_w      REAL,
    last_seen    TEXT,
    heater_w     REAL,
    meter_topic           TEXT NOT NULL DEFAULT '',
    meter_power_key       TEXT NOT NULL DEFAULT '',
    meter_energy_key      TEXT NOT NULL DEFAULT '',
    meter_energy_unit     TEXT NOT NULL DEFAULT 'kWh',
    meter_includes_heater INTEGER NOT NULL DEFAULT 0,
    heater_meter_topic       TEXT NOT NULL DEFAULT '',
    heater_meter_power_key   TEXT NOT NULL DEFAULT '',
    heater_meter_energy_key  TEXT NOT NULL DEFAULT '',
    heater_meter_energy_unit TEXT NOT NULL DEFAULT 'kWh'
);
CREATE TABLE IF NOT EXISTS assignments (
    printer  TEXT NOT NULL,
    toolhead INTEGER NOT NULL,
    spool_id INTEGER NOT NULL,
    manual   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (printer, toolhead)
);
CREATE TABLE IF NOT EXISTS jobs (
    id              INTEGER PRIMARY KEY,
    printer         TEXT NOT NULL,
    filename        TEXT NOT NULL DEFAULT '',
    status          TEXT NOT NULL,
    started         TEXT NOT NULL,
    ended           TEXT,
    print_duration  REAL NOT NULL DEFAULT 0,
    last_used_mm    REAL NOT NULL DEFAULT 0,
    active_toolhead INTEGER,
    note            TEXT NOT NULL DEFAULT '',
    heater_wh       REAL NOT NULL DEFAULT 0,
    last_sample     REAL,
    meter_wh        REAL
);
CREATE INDEX IF NOT EXISTS jobs_printer_status ON jobs(printer, status);
CREATE TABLE IF NOT EXISTS job_usage (
    id       INTEGER PRIMARY KEY,
    job_id   INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    toolhead INTEGER NOT NULL,
    spool_id INTEGER,
    mm       REAL NOT NULL DEFAULT 0,
    grams    REAL NOT NULL DEFAULT 0,
    cost     REAL NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS job_usage_job ON job_usage(job_id);
"#;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Spool {
    pub id: i64,
    pub material: String,
    pub subtype: String,
    pub vendor: String,
    pub color_name: String,
    pub color_hex: String,
    pub diameter: f64,
    pub initial_g: f64,
    pub used_g: f64,
    pub price: f64,
    pub empty_spool_g: f64,
    pub purchased: Option<String>,
    pub location: String,
    pub note: String,
    pub archived: bool,
    pub created: String,
    /// Drying costs spread over the filament that was left at each drying (€ per gram).
    pub dry_cost_g: f64,
    /// Still in its packaging. It is opened as soon as it goes into a printer or dryer or
    /// filament is taken from it.
    pub sealed: bool,
}

impl Spool {
    pub fn remaining_g(&self) -> f64 {
        (self.initial_g - self.used_g).max(0.0)
    }
    /// Purchase price per gram plus the drying costs per gram.
    pub fn price_per_g(&self) -> f64 {
        self.purchase_per_g() + self.dry_cost_g
    }
    pub fn purchase_per_g(&self) -> f64 {
        if self.initial_g > 0.0 {
            self.price / self.initial_g
        } else {
            0.0
        }
    }
    /// Short human-readable label, e.g. "PLA Basic Rot (Snapmaker) #3".
    pub fn label(&self) -> String {
        let mut s = self.material.clone();
        for part in [&self.subtype, &self.color_name] {
            if !part.is_empty() {
                s.push(' ');
                s.push_str(part);
            }
        }
        if !self.vendor.is_empty() {
            s.push_str(&format!(" ({})", self.vendor));
        }
        format!("{s} #{}", self.id)
    }
}

/// Fields the user can set when creating or editing a spool.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SpoolInput {
    pub material: String,
    pub subtype: String,
    pub vendor: String,
    pub color_name: String,
    pub color_hex: String,
    pub diameter: f64,
    pub initial_g: f64,
    pub price: f64,
    pub empty_spool_g: f64,
    pub purchased: Option<String>,
    pub location: String,
    pub note: String,
    pub archived: bool,
    /// Missing = new spools are sealed, existing ones stay as they are.
    pub sealed: Option<bool>,
    /// Filament left on an opened spool, `initial_g` is the full one. Missing = new spools are
    /// full, existing ones keep what was taken from them.
    pub remaining_g: Option<f64>,
    /// Create several identical spools at once (create only).
    pub count: u32,
}

impl Default for SpoolInput {
    fn default() -> Self {
        Self {
            material: "PLA".into(),
            subtype: String::new(),
            vendor: String::new(),
            color_name: String::new(),
            color_hex: "#888888".into(),
            diameter: DEFAULT_DIAMETER,
            initial_g: 1000.0,
            price: 0.0,
            empty_spool_g: 0.0,
            purchased: None,
            location: String::new(),
            note: String::new(),
            archived: false,
            sealed: None,
            remaining_g: None,
            count: 1,
        }
    }
}

impl SpoolInput {
    fn validate(&self) -> DbResult<()> {
        if self.material.trim().is_empty() {
            return Err("Material darf nicht leer sein".into());
        }
        if self.initial_g <= 0.0 {
            return Err("Gewicht muss größer als 0 sein".into());
        }
        if self.remaining_g.is_some_and(|g| !(0.0..=self.initial_g).contains(&g)) {
            return Err("Der Rest muss zwischen 0 und dem Gewicht der vollen Spule liegen".into());
        }
        if self.diameter <= 0.0 || self.price < 0.0 {
            return Err("Ungültiger Durchmesser oder Preis".into());
        }
        Ok(())
    }

    fn used_g(&self) -> Option<f64> {
        self.remaining_g.map(|g| self.initial_g - g)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Material {
    pub name: String,
    pub density: f64,
    /// Only prints well in a heated chamber.
    pub heater: bool,
}

/// ABS and ASA with all their variants ("ABS+", "ASA-CF", "PC-ABS") need a heated chamber.
fn heater_by_name(material: &str) -> bool {
    material.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case("ABS") || w.eq_ignore_ascii_case("ASA"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Printer {
    pub name: String,
    pub display_name: String,
    pub power_w: Option<f64>,
    pub last_seen: Option<String>,
    /// Rated power of the chamber heater, used when the heater reports no watts.
    pub heater_w: Option<f64>,
    /// Optional power meter (smart plug) of this printer.
    pub meter: MeterConfig,
    /// Optional own power meter of the chamber heater (e.g. Panda Breath on a Shelly).
    /// Replaces the heater's estimate (`chamberHeaterOn` × rated power); `includes_heater` is unused.
    pub heater_meter: MeterConfig,
    /// Number of toolheads, as last reported (known also while the printer is off).
    pub toolheads: Option<i64>,
    /// Bridge the printer comes from ("snapmaker", "ankermake").
    pub source: String,
    /// Place in the overview (set by the user), then by name.
    pub position: i64,
    /// An active cover (enclosure with electronics, e.g. Snapmaker) is installed.
    pub cover: bool,
    /// Extra power of the cover in W, added to the estimate (meters measure it anyway).
    pub cover_w: Option<f64>,
}

/// Power meter of a printer, read from any MQTT topic (Tasmota, Shelly, Zigbee2MQTT, …).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MeterConfig {
    /// MQTT topic of the meter; empty = no meter.
    pub topic: String,
    /// Path of the current power (W) in the JSON payload, e.g. `ENERGY.Power`.
    /// Empty: the payload itself is the number.
    pub power_key: String,
    /// Optional path of an energy counter, e.g. `ENERGY.Total`. Preferred over the
    /// power value because it does not depend on the message interval.
    pub energy_key: String,
    /// Unit of the energy counter: `kWh` or `Wh`.
    pub energy_unit: String,
    /// The meter also measures the chamber heater.
    pub includes_heater: bool,
}

impl MeterConfig {
    pub(crate) fn validate(&self) -> DbResult<()> {
        let t = self.topic.trim();
        if t.contains('+') || t.contains('#') {
            return Err("Das Topic des Strommessgeräts darf keine Platzhalter (+, #) enthalten".into());
        }
        if !matches!(self.energy_unit.as_str(), "" | "kWh" | "Wh") {
            return Err("Einheit des Zählers muss kWh oder Wh sein".into());
        }
        Ok(())
    }

    /// Factor from the counter unit to Wh.
    pub fn energy_factor(&self) -> f64 {
        if self.energy_unit == "Wh" {
            1.0
        } else {
            1000.0
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Assignment {
    pub printer: String,
    pub toolhead: i64,
    pub spool_id: i64,
    pub manual: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Job {
    pub id: i64,
    pub printer: String,
    pub filename: String,
    pub status: String,
    pub started: String,
    pub ended: Option<String>,
    pub print_duration: f64,
    pub last_used_mm: f64,
    pub active_toolhead: Option<i64>,
    pub note: String,
    /// Energy of the chamber heater during this job in Wh.
    pub heater_wh: f64,
    /// Unix time (s) of the last state sample, for integrating heater power.
    pub last_sample: Option<f64>,
    /// Energy measured by the printer's power meter in Wh (`None` = no meter data).
    pub meter_wh: Option<f64>,
    /// Entered by hand (not tracked over MQTT).
    pub manual: bool,
    /// Printed with the active cover (enclosure) of the printer.
    pub cover: bool,
    /// Only hidden from the lists: costs, stock and learned values still count it.
    pub archived: bool,
    /// Printed for the owner: no cost of the business, no order, no stock. The filament and the
    /// learned values still count it.
    pub private: bool,
    /// Layer height in mm, 0 = not known.
    pub layer_mm: f64,
}

/// A finished print with measured energy (for the learned power, see `power_stats`).
#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredJob {
    pub id: i64,
    pub printer: String,
    pub seconds: f64,
    pub meter_wh: Option<f64>,
    pub heater_wh: f64,
    /// `heater_wh` comes from the heater's own meter (not from the estimate).
    pub heater_measured: bool,
    pub cover: bool,
    /// Material the printer reported during the print (empty = unknown).
    pub material: String,
    pub filename: String,
}

/// A print entered by hand, e.g. from a printer without MQTT or from before Layra.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ManualJob {
    /// Printer name (a known printer or free text, empty = "manuell").
    pub printer: String,
    /// Name of the print (file or object).
    pub name: String,
    /// YYYY-MM-DD, default today.
    pub date: Option<String>,
    /// Print time in hours (fractional).
    pub hours: f64,
    pub filaments: Vec<ManualFilament>,
    pub note: String,
    /// Model from the library that was printed.
    pub model_id: Option<i64>,
    /// Printed for the owner, see [`Job::private`].
    pub private: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ManualFilament {
    /// Spool to deduct from (its price is used), or none.
    pub spool_id: Option<i64>,
    pub grams: f64,
    /// Price per kg when no spool is given.
    pub price_per_kg: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Usage {
    pub id: i64,
    pub job_id: i64,
    pub toolhead: i64,
    pub spool_id: Option<i64>,
    pub mm: f64,
    pub grams: f64,
    pub cost: f64,
}

pub struct Db {
    conn: Mutex<Conn>,
    /// Thread that is inside [`Db::atomic`], 0 = none. Only changed while `conn` is locked.
    owner: AtomicU64,
    /// Wakes the threads that wait for the end of an [`Db::atomic`].
    released: Condvar,
    /// The settings as they were read last, see [`Db::setting`].
    known: Mutex<HashMap<String, Option<String>>>,
    source: Source,
}

/// Where the database is.
enum Source {
    #[cfg(test)]
    Memory,
    File(String),
    Postgres(String),
}

/// Number of the running thread, never 0.
fn thread_no() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local!(static NO: u64 = NEXT.fetch_add(1, Ordering::Relaxed));
    NO.with(|n| *n)
}

/// Ends an [`Db::atomic`], also when it returns early or panics.
struct Atomic<'a> {
    db: &'a Db,
    /// Part of an outer one.
    nested: bool,
    saved: bool,
}

impl Drop for Atomic<'_> {
    fn drop(&mut self) {
        let c = self.db.c();
        if !self.saved {
            let _ = c.execute_batch(if self.nested { crate::sql::ROLLBACK_PART } else { "ROLLBACK" });
        }
        if !self.nested {
            self.db.owner.store(0, Ordering::Relaxed);
            drop(c);
            self.db.released.notify_all();
        }
    }
}

fn row_spool(r: &crate::sql::Row) -> crate::sql::Result<Spool> {
    Ok(Spool {
        id: r.get(0)?,
        material: r.get(1)?,
        subtype: r.get(2)?,
        vendor: r.get(3)?,
        color_name: r.get(4)?,
        color_hex: r.get(5)?,
        diameter: r.get(6)?,
        initial_g: r.get(7)?,
        used_g: r.get(8)?,
        price: r.get(9)?,
        empty_spool_g: r.get(10)?,
        purchased: r.get(11)?,
        location: r.get(12)?,
        note: r.get(13)?,
        archived: r.get::<_, i64>(14)? != 0,
        created: r.get(15)?,
        dry_cost_g: r.get(16)?,
        sealed: r.get::<_, i64>(17)? != 0,
    })
}

const SPOOL_COLS: &str = "id, material, subtype, vendor, color_name, color_hex, diameter, initial_g, used_g, \
     price, empty_spool_g, purchased, location, note, archived, created, dry_cost_g, sealed";

fn row_job(r: &crate::sql::Row) -> crate::sql::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        printer: r.get(1)?,
        filename: r.get(2)?,
        status: r.get(3)?,
        started: r.get(4)?,
        ended: r.get(5)?,
        print_duration: r.get(6)?,
        last_used_mm: r.get(7)?,
        active_toolhead: r.get(8)?,
        note: r.get(9)?,
        heater_wh: r.get(10)?,
        last_sample: r.get(11)?,
        meter_wh: r.get(12)?,
        manual: r.get::<_, i64>(13)? != 0,
        cover: r.get::<_, i64>(14)? != 0,
        archived: r.get::<_, i64>(15)? != 0,
        private: r.get::<_, i64>(16)? != 0,
        layer_mm: r.get(17)?,
    })
}

const JOB_COLS: &str =
    "id, printer, filename, status, started, ended, print_duration, last_used_mm, active_toolhead, note, heater_wh, last_sample, meter_wh, manual, cover, archived, private, layer_mm";

const PRINTER_COLS: &str = "name, display_name, power_w, last_seen, heater_w, meter_topic, meter_power_key, \
     meter_energy_key, meter_energy_unit, meter_includes_heater, toolheads, source, position, \
     heater_meter_topic, heater_meter_power_key, heater_meter_energy_key, heater_meter_energy_unit, cover, cover_w";

fn row_printer(r: &crate::sql::Row) -> crate::sql::Result<Printer> {
    Ok(Printer {
        name: r.get(0)?,
        display_name: r.get(1)?,
        power_w: r.get(2)?,
        last_seen: r.get(3)?,
        heater_w: r.get(4)?,
        meter: MeterConfig {
            topic: r.get(5)?,
            power_key: r.get(6)?,
            energy_key: r.get(7)?,
            energy_unit: r.get(8)?,
            includes_heater: r.get::<_, i64>(9)? != 0,
        },
        toolheads: r.get(10)?,
        source: r.get(11)?,
        position: r.get(12)?,
        heater_meter: MeterConfig {
            topic: r.get(13)?,
            power_key: r.get(14)?,
            energy_key: r.get(15)?,
            energy_unit: r.get(16)?,
            includes_heater: false,
        },
        cover: r.get::<_, i64>(17)? != 0,
        cover_w: r.get(18)?,
    })
}

fn row_usage(r: &crate::sql::Row) -> crate::sql::Result<Usage> {
    Ok(Usage {
        id: r.get(0)?,
        job_id: r.get(1)?,
        toolhead: r.get(2)?,
        spool_id: r.get(3)?,
        mm: r.get(4)?,
        grams: r.get(5)?,
        cost: r.get(6)?,
    })
}

/// Prints that ended up to this many hours ago get filament booked onto a spool that is
/// assigned afterwards.
pub const BACKFILL_HOURS: i64 = 6;

/// What a printer reports about the loaded filament.
#[derive(Default)]
pub struct SpoolQuery<'a> {
    pub ftype: &'a str,
    pub subtype: Option<&'a str>,
    pub color: Option<&'a str>,
    pub vendor: Option<&'a str>,
    /// Spool last used on this toolhead (preferred).
    pub last_spool: Option<i64>,
    /// Spool that is assigned to this toolhead right now, a candidate as well.
    pub current: Option<i64>,
}

/// Perceptual distance of two "#RRGGBB" colors ("redmean" weighted RGB).
pub fn color_distance(a: &str, b: &str) -> f64 {
    let rgb = |h: &str| {
        let v = u32::from_str_radix(h.trim_start_matches('#'), 16).unwrap_or(0);
        [((v >> 16) & 255) as f64, ((v >> 8) & 255) as f64, (v & 255) as f64]
    };
    let (x, y) = (rgb(a), rgb(b));
    let rm = (x[0] + y[0]) / 2.0;
    let (dr, dg, db) = (x[0] - y[0], x[1] - y[1], x[2] - y[2]);
    ((2.0 + rm / 256.0) * dr * dr + 4.0 * dg * dg + (2.0 + (255.0 - rm) / 256.0) * db * db).sqrt()
}

/// Normalize a color to "#RRGGBB" (upper case). Accepts "#rgb", "rrggbb", "#RRGGBBAA".
pub fn normalize_color(c: &str) -> Option<String> {
    let h = c.trim().trim_start_matches('#');
    if !h.is_ascii() {
        return None;
    }
    let h = match h.len() {
        3 => h.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 | 8 => h[..6].to_string(),
        _ => return None,
    };
    if h.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", h.to_ascii_uppercase()))
    } else {
        None
    }
}

impl Db {
    /// SQLite database file.
    pub fn open(path: &str) -> DbResult<Self> {
        let conn = Conn::open_sqlite(path).map_err(err)?;
        Self::init(conn, Source::File(path.into()))
    }

    /// PostgreSQL. If the database is still empty and `import` names an existing SQLite
    /// file (the database of an older Layra installation), its data is copied over once
    /// and the file is renamed to `….imported`.
    pub fn open_postgres(url: &str, import: Option<&str>) -> DbResult<Self> {
        let mut conn = Conn::open_postgres(url).map_err(|e| format!("PostgreSQL: {e}"))?;
        Self::setup(&conn)?;
        // nobody has used it yet: also after an import that failed half way
        let mut fresh = true;
        for t in ["users", "spools", "jobs", "orders", "products"] {
            fresh &= conn.query_all(&format!("SELECT 1 FROM {t} LIMIT 1"), []).map_err(err)?.is_empty();
        }
        if let Some(path) = import.filter(|p| fresh && std::path::Path::new(p).is_file()) {
            let src = Conn::open_sqlite(path).map_err(err)?;
            Self::prepare(&src)?;
            let rows = crate::sql::copy_all(&src, &mut conn).map_err(|e| format!("Übernahme aus {path} fehlgeschlagen: {e}"))?;
            drop(src);
            let done = format!("{path}.imported");
            std::fs::rename(path, &done).map_err(|e| format!("{path} übernommen, aber nicht umbenannt: {e}"))?;
            for ext in ["-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{path}{ext}"));
            }
            tracing::warn!("SQLite-Datenbank {path} nach PostgreSQL übernommen ({rows} Zeilen), alte Datei heißt jetzt {done}");
        }
        Ok(Self::with(conn, Source::Postgres(url.into())))
    }

    fn with(conn: Conn, source: Source) -> Self {
        Self { conn: Mutex::new(conn), owner: AtomicU64::new(0), released: Condvar::new(), known: Mutex::default(), source }
    }

    /// Another connection to the database for something that takes long, so nobody has to wait
    /// for it. There is none to a database in memory.
    pub(crate) fn second(&self) -> crate::sql::Result<Option<Conn>> {
        match &self.source {
            #[cfg(test)]
            Source::Memory => Ok(None),
            Source::File(path) => Conn::open_sqlite(path).map(Some),
            Source::Postgres(url) => Conn::open_postgres(url).map(Some),
        }
    }

    /// In-memory SQLite, or a fresh schema in PostgreSQL when `LAYRA_TEST_PG` is set
    /// (e.g. `host=/tmp user=postgres dbname=postgres`): runs the whole test suite on it.
    #[cfg(test)]
    pub fn open_memory() -> Self {
        match std::env::var("LAYRA_TEST_PG") {
            Ok(url) if !url.is_empty() => {
                static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let conn = Conn::open_postgres(&url).unwrap();
                let schema = format!("t{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
                conn.execute_batch(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path TO {schema}")).unwrap();
                Self::setup(&conn).unwrap();
                Self::with(conn, Source::Postgres(format!("{url} options='-c search_path={schema}'")))
            }
            _ => Self::init(Conn::open_sqlite_memory().unwrap(), Source::Memory).unwrap(),
        }
    }

    fn init(conn: Conn, source: Source) -> DbResult<Self> {
        Self::setup(&conn)?;
        Ok(Self::with(conn, source))
    }

    pub fn is_postgres(&self) -> bool {
        self.c().is_postgres()
    }

    /// Connection settings, then [`Db::prepare`].
    fn setup(conn: &Conn) -> DbResult<()> {
        if conn.is_postgres() {
            // case-insensitive comparisons like SQLite's COLLATE NOCASE
            let exists = !conn
                .query_all("SELECT 1 FROM pg_collation WHERE collname = 'nocase' AND collnamespace = current_schema()::regnamespace", [])
                .map_err(err)?
                .is_empty();
            if !exists {
                conn.execute_batch("CREATE COLLATION nocase (provider = icu, locale = 'und-u-ks-level2', deterministic = false)")
                    .map_err(|e| format!("PostgreSQL braucht ICU-Unterstützung (Kollation nocase): {e}"))?;
            }
        } else {
            conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;").map_err(err)?;
        }
        Self::prepare(conn)
    }

    /// Creates missing tables and columns and the default materials. Runs at start-up and
    /// after a backup was restored (the backup may come from an older version).
    pub(crate) fn prepare(conn: &Conn) -> DbResult<()> {
        conn.execute_batch(SCHEMA).map_err(err)?;
        conn.execute_batch(crate::orders::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::mail::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::inbox::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::invoice_mail::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::customer_mails::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::order_notice::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::spool_notice::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::print_notice::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::filament_types::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::ebay::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::ebay_products::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::description::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::ebay_orders::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::auth::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::two_factor::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::inventory::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::discounts::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::shipping::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::article_requests::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::library::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::variants::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::etsy_products::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::etsy_orders::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::dryers::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::ship_labels::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::workflow::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::finance::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::packaging::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::piece_packaging::SCHEMA).map_err(err)?;
        conn.execute_batch(crate::shop_colors::SCHEMA).map_err(err)?;
        // Migrations for databases created by older versions.
        for (table, column, def) in [
            ("printers", "heater_w", "REAL"),
            ("materials", "heater", "INTEGER"),
            ("jobs", "heater_wh", "REAL NOT NULL DEFAULT 0"),
            ("jobs", "last_sample", "REAL"),
            ("printers", "meter_topic", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "meter_power_key", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "meter_energy_key", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "meter_energy_unit", "TEXT NOT NULL DEFAULT 'kWh'"),
            ("printers", "meter_includes_heater", "INTEGER NOT NULL DEFAULT 0"),
            ("printers", "heater_meter_topic", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "heater_meter_power_key", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "heater_meter_energy_key", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "heater_meter_energy_unit", "TEXT NOT NULL DEFAULT 'kWh'"),
            ("jobs", "meter_wh", "REAL"),
            ("spools", "dry_cost_g", "REAL NOT NULL DEFAULT 0"),
            ("dryer_run_spools", "per_g", "REAL"),
            ("jobs", "manual", "INTEGER NOT NULL DEFAULT 0"),
            ("jobs", "heater_measured", "INTEGER NOT NULL DEFAULT 0"),
            ("jobs", "cover", "INTEGER NOT NULL DEFAULT 0"),
            ("jobs", "material", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "cover", "INTEGER NOT NULL DEFAULT 0"),
            ("printers", "cover_w", "REAL"),
            ("printers", "toolheads", "INTEGER"),
            ("printers", "source", "TEXT NOT NULL DEFAULT ''"),
            ("printers", "position", "INTEGER NOT NULL DEFAULT 0"),
            ("products", "stock", "INTEGER NOT NULL DEFAULT 0"),
            ("products", "location", "TEXT NOT NULL DEFAULT ''"),
            ("product_images", "position", "INTEGER NOT NULL DEFAULT 0"),
            ("ebay_products", "pushed", "TEXT NOT NULL DEFAULT ''"),
            ("jobs", "archived", "INTEGER NOT NULL DEFAULT 0"),
            ("jobs", "private", "INTEGER NOT NULL DEFAULT 0"),
            ("mail_log", "message_id", "TEXT NOT NULL DEFAULT ''"),
            ("spools", "sealed", "INTEGER NOT NULL DEFAULT 1"),
        ]
        .into_iter()
        .chain(crate::orders::MIGRATIONS.iter().copied())
        .chain(crate::item_calc::MIGRATIONS.iter().copied())
        .chain(crate::throughput::MIGRATIONS.iter().copied())
        .chain(crate::ebay_orders::MIGRATIONS.iter().copied())
        .chain(crate::discounts::MIGRATIONS.iter().copied())
        .chain(crate::shipping::MIGRATIONS.iter().copied())
        .chain(crate::ship_labels::MIGRATIONS.iter().copied())
        .chain(crate::parcel::MIGRATIONS.iter().copied())
        .chain(crate::workflow::MIGRATIONS.iter().copied())
        .chain(crate::letter::MIGRATIONS.iter().copied())
        .chain(crate::library::MIGRATIONS.iter().copied())
        .chain(crate::variants::MIGRATIONS.iter().copied())
        .chain(crate::ebay_products::MIGRATIONS.iter().copied())
        .chain(crate::article_prints::MIGRATIONS.iter().copied())
        .chain(crate::shop_articles::MIGRATIONS.iter().copied())
        .chain(crate::job_split::MIGRATIONS.iter().copied())
        .chain(crate::auth::MIGRATIONS.iter().copied())
        .chain(crate::two_factor::MIGRATIONS.iter().copied())
        {
            let exists = conn.has_column(table, column).map_err(err)?;
            if !exists {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {def}")).map_err(err)?;
                if (table, column) == ("products", "stock") {
                    // until 2.11 the stock only lived in the eBay settings of an article
                    conn.execute_batch(
                        "UPDATE products SET stock = COALESCE((SELECT quantity FROM ebay_products e WHERE e.product_id = products.id), 0)",
                    )
                    .map_err(err)?;
                }
                if (table, column) == ("spools", "sealed") {
                    // spools that were in use before are open
                    conn.execute_batch(
                        "UPDATE spools SET sealed = 0 WHERE used_g > 0 OR archived = 1
                            OR id IN (SELECT spool_id FROM assignments)
                            OR id IN (SELECT spool_id FROM job_usage WHERE spool_id IS NOT NULL)
                            OR id IN (SELECT spool_id FROM dryer_run_spools)",
                    )
                    .map_err(err)?;
                }
            }
        }
        conn.execute_batch(INDEXES).map_err(err)?;
        for (name, density) in DEFAULT_MATERIALS {
            conn.execute(
                "INSERT OR IGNORE INTO materials (name, density) VALUES (?1, ?2)",
                params![name, density],
            )
            .map_err(err)?;
        }
        crate::orders::date_invoice_prefix(conn)?;
        Ok(())
    }

    pub(crate) fn c(&self) -> MutexGuard<'_, Conn> {
        let me = thread_no();
        let mut c = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        while ![0, me].contains(&self.owner.load(Ordering::Relaxed)) {
            c = self.released.wait(c).unwrap_or_else(|p| p.into_inner());
        }
        c
    }

    /// Runs several calls as one: either everything is saved or nothing. All other threads wait until
    /// `f` is done, so it must not wait for anything itself (network, other threads).
    ///
    /// Within another one it is a part that can fail alone. Whatever may fail without undoing the rest
    /// needs that: PostgreSQL gives up the whole transaction after a failed statement.
    pub fn atomic<T, E: From<String>>(&self, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let me = thread_no();
        let nested = {
            let c = self.c();
            let nested = self.owner.load(Ordering::Relaxed) == me;
            c.execute_batch(if nested { crate::sql::BEGIN_PART } else { "BEGIN" }).map_err(err)?;
            self.owner.store(me, Ordering::Relaxed);
            nested
        };
        let mut open = Atomic { db: self, nested, saved: false };
        let v = f()?;
        self.c().execute_batch(if nested { crate::sql::COMMIT_PART } else { "COMMIT" }).map_err(err)?;
        open.saved = true;
        Ok(v)
    }

    // ---------- settings ----------

    pub fn settings(&self) -> Settings {
        self.setting_json("settings").unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> DbResult<()> {
        self.set_setting("settings", &serde_json::to_string(s).map_err(err)?)
    }

    pub(crate) fn last_setting(&self, key: &str, read: DbResult<Option<String>>) -> Option<String> {
        let mut known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        match read {
            Ok(v) => {
                if known.get(key) != Some(&v) {
                    known.insert(key.into(), v.clone());
                }
                v
            }
            Err(e) => {
                tracing::warn!("Einstellung {key} nicht lesbar: {e}");
                known.get(key).cloned().flatten()
            }
        }
    }

    // ---------- materials ----------

    pub fn materials(&self) -> DbResult<Vec<Material>> {
        let c = self.c();
        let mut st = c.prepare("SELECT name, density, heater FROM materials ORDER BY name").map_err(err)?;
        let rows = st
            .query_map([], |r| {
                let name: String = r.get(0)?;
                let heater = r.get::<_, Option<i64>>(2)?.map_or_else(|| heater_by_name(&name), |h| h != 0);
                Ok(Material { name, density: r.get(1)?, heater })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Whether a material needs a heated chamber (set in the settings, else from its name).
    pub fn needs_heater(&self, material: &str) -> DbResult<bool> {
        self.once("needs_heater", material.trim(), || {
            let c = self.c();
            let set: Option<Option<i64>> = c.query_row("SELECT heater FROM materials WHERE name = ?1", params![material.trim()], |r| r.get(0)).optional().map_err(err)?;
            Ok(set.flatten().map_or_else(|| heater_by_name(material), |h| h != 0))
        })
    }

    /// `heater`: `None` = leave it as it is.
    pub fn upsert_material(&self, name: &str, density: f64, heater: Option<bool>) -> DbResult<()> {
        if name.trim().is_empty() || density <= 0.0 {
            return Err("Ungültiges Material".into());
        }
        self.c()
            .execute(
                "INSERT INTO materials (name, density, heater) VALUES (?1, ?2, ?3)
                 ON CONFLICT(name) DO UPDATE SET density = excluded.density, heater = COALESCE(excluded.heater, materials.heater)",
                params![name.trim(), density, heater.map(i64::from)],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn delete_material(&self, name: &str) -> DbResult<()> {
        if self.shop_colors()?.iter().any(|c| c.material.eq_ignore_ascii_case(name)) {
            return Err(format!("{name} hat noch Farben für den Shop. Lösch sie zuerst unter Lager → Farben im Shop"));
        }
        self.c().execute("DELETE FROM materials WHERE name = ?1", params![name]).map_err(err)?;
        Ok(())
    }

    fn density_of(c: &Conn, material: &str) -> f64 {
        c.query_row("SELECT density FROM materials WHERE name = ?1", params![material], |r| r.get(0))
            .unwrap_or(DEFAULT_DENSITY)
    }

    // ---------- spools ----------

    pub fn spools(&self, include_archived: bool) -> DbResult<Vec<Spool>> {
        let which = if include_archived { "" } else { "WHERE archived = 0" };
        self.once("spools", which, || {
            let rows = self.c().query_all(&format!("SELECT {SPOOL_COLS} FROM spools {which} ORDER BY archived, material, color_name, id"), []).map_err(err)?;
            rows.iter().map(row_spool).collect::<Result<_, _>>().map_err(err)
        })
    }

    pub fn spool(&self, id: i64) -> DbResult<Option<Spool>> {
        Self::spool_c(&self.c(), id)
    }

    fn spool_c(c: &Conn, id: i64) -> DbResult<Option<Spool>> {
        c.query_row(&format!("SELECT {SPOOL_COLS} FROM spools WHERE id = ?1"), params![id], row_spool)
            .optional()
            .map_err(err)
    }

    /// Creates `count` spools and returns their ids.
    pub fn create_spools(&self, input: &SpoolInput) -> DbResult<Vec<i64>> {
        input.validate()?;
        let color = normalize_color(&input.color_hex).unwrap_or_else(|| "#888888".into());
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let mut ids = Vec::new();
        let used = input.used_g().unwrap_or(0.0);
        for _ in 0..input.count.clamp(1, 100) {
            tx.execute(
                "INSERT INTO spools (material, subtype, vendor, color_name, color_hex, diameter, initial_g, price,
                     empty_spool_g, purchased, location, note, archived, created, sealed, used_g)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15)",
                params![
                    input.material.trim(),
                    input.subtype.trim(),
                    input.vendor.trim(),
                    input.color_name.trim(),
                    color,
                    input.diameter,
                    input.initial_g,
                    input.price,
                    input.empty_spool_g,
                    input.purchased,
                    input.location.trim(),
                    input.note,
                    now(),
                    (used <= 0.0 && input.sealed.unwrap_or(true)) as i64,
                    used
                ],
            )
            .map_err(err)?;
            ids.push(tx.last_insert_rowid());
        }
        tx.execute(
            "INSERT OR IGNORE INTO materials (name, density) VALUES (?1, ?2)",
            params![input.material.trim(), DEFAULT_DENSITY],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(ids)
    }

    pub fn update_spool(&self, id: i64, input: &SpoolInput) -> DbResult<()> {
        input.validate()?;
        let color = normalize_color(&input.color_hex).unwrap_or_else(|| "#888888".into());
        let mut c = self.c();
        let c = c.transaction().map_err(err)?;
        if input.sealed == Some(true) && !input.archived {
            let loaded: i64 =
                c.query_row("SELECT COUNT(*) FROM assignments WHERE spool_id = ?1", params![id], |r| r.get(0)).map_err(err)?;
            if loaded > 0 {
                return Err("Die Spule steckt in einem Drucker und kann nicht geschlossen sein".into());
            }
        }
        let n = c
            .execute(
                "UPDATE spools SET material=?1, subtype=?2, vendor=?3, color_name=?4, color_hex=?5, diameter=?6,
                     initial_g=?7, price=?8, empty_spool_g=?9, purchased=?10, location=?11, note=?12, archived=?13, sealed=COALESCE(?14, sealed),
                     used_g=COALESCE(?15, used_g)
                 WHERE id=?16",
                params![
                    input.material.trim(),
                    input.subtype.trim(),
                    input.vendor.trim(),
                    input.color_name.trim(),
                    color,
                    input.diameter,
                    input.initial_g,
                    input.price,
                    input.empty_spool_g,
                    input.purchased,
                    input.location.trim(),
                    input.note,
                    input.archived as i64,
                    if input.used_g().is_some_and(|u| u > 0.0) { Some(0) } else { input.sealed.map(i64::from) },
                    input.used_g(),
                    id
                ],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Spule nicht gefunden".into());
        }
        if input.archived {
            c.execute("DELETE FROM assignments WHERE spool_id = ?1", params![id]).map_err(err)?;
        }
        c.execute(
            "INSERT OR IGNORE INTO materials (name, density) VALUES (?1, ?2)",
            params![input.material.trim(), DEFAULT_DENSITY],
        )
        .map_err(err)?;
        c.commit().map_err(err)
    }

    /// Weight of the spool without filament.
    pub fn set_empty_weight(&self, id: i64, grams: f64) -> DbResult<()> {
        if !grams.is_finite() || grams < 0.0 {
            return Err("Ungültiges Gewicht der leeren Rolle".into());
        }
        self.c().execute("UPDATE spools SET empty_spool_g = ?1 WHERE id = ?2", params![grams, id]).map_err(err)?;
        Ok(())
    }

    /// Correct the remaining weight (e.g. after weighing the spool).
    pub fn set_remaining(&self, id: i64, remaining_g: f64) -> DbResult<()> {
        let c = self.c();
        let n = c
            .execute(
                "UPDATE spools SET used_g = MAX(0, initial_g - ?1), sealed = CASE WHEN initial_g > ?1 THEN 0 ELSE sealed END
                 WHERE id = ?2",
                params![remaining_g.max(0.0), id],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Spule nicht gefunden".into());
        }
        Ok(())
    }

    /// Corrects the weight of the full spool if the rest was entered there: what is left stays,
    /// the price per gram and the costs of the prints from this spool are worked out again.
    pub fn set_full_weight(&self, id: i64, initial_g: f64) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let mut s = Self::spool_c(&tx, id)?.ok_or("Spule nicht gefunden")?;
        let left = s.remaining_g();
        if !initial_g.is_finite() || initial_g <= 0.0 || initial_g < left {
            return Err("Die volle Spule kann nicht leichter sein als der Rest".into());
        }
        s.initial_g = initial_g;
        tx.execute("UPDATE spools SET initial_g = ?1, used_g = ?2 WHERE id = ?3", params![initial_g, initial_g - left, id]).map_err(err)?;
        tx.execute("UPDATE job_usage SET cost = grams * ?1 WHERE spool_id = ?2", params![s.price_per_g(), id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    /// Deletes a spool. Past usage stays in the print history (as "unknown spool").
    pub fn delete_spool(&self, id: i64) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("UPDATE job_usage SET spool_id = NULL WHERE spool_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM assignments WHERE spool_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM spools WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    // ---------- printers ----------

    /// Record that a printer sent data, with its number of toolheads and its bridge if known.
    pub fn touch_printer(&self, name: &str, toolheads: Option<i64>, source: Option<&str>) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO printers (name, display_name, last_seen, toolheads, source, position)
                 VALUES (?1, ?1, ?2, ?3, COALESCE(?4, ''), (SELECT COALESCE(MAX(position), 0) + 1 FROM printers))
                 ON CONFLICT(name) DO UPDATE SET last_seen = excluded.last_seen,
                     toolheads = COALESCE(?3, printers.toolheads), source = COALESCE(?4, printers.source)",
                params![name, now(), toolheads.map(|t| t.clamp(1, 8)), source],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn printers(&self) -> DbResult<Vec<Printer>> {
        let c = self.c();
        let mut st = c
            .prepare(&format!("SELECT {PRINTER_COLS} FROM printers ORDER BY position, name COLLATE NOCASE"))
            .map_err(err)?;
        let rows = st.query_map([], row_printer).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn printer(&self, name: &str) -> DbResult<Option<Printer>> {
        self.once("printer", name, || {
            self.c().query_row(&format!("SELECT {PRINTER_COLS} FROM printers WHERE name = ?1"), params![name], row_printer).optional().map_err(err)
        })
    }

    /// Printers whose power meter publishes on `topic`.
    pub fn printers_with_meter(&self, topic: &str) -> DbResult<Vec<Printer>> {
        let c = self.c();
        let mut st = c
            .prepare(&format!(
                "SELECT {PRINTER_COLS} FROM printers WHERE ?1 != '' AND (meter_topic = ?1 OR heater_meter_topic = ?1)"
            ))
            .map_err(err)?;
        let rows = st.query_map(params![topic], row_printer).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// All configured meter topics.
    pub fn meter_topics(&self) -> DbResult<Vec<String>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT t FROM (SELECT meter_topic AS t FROM printers UNION SELECT heater_meter_topic AS t FROM printers \
                 UNION SELECT meter_topic AS t FROM dryers) m \
                 WHERE t != '' ORDER BY t",
            )
            .map_err(err)?;
        let rows = st.query_map([], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn printer_heater_power(&self, name: &str) -> Option<f64> {
        self.c()
            .query_row("SELECT heater_w FROM printers WHERE name = ?1", params![name], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .flatten()
    }

    /// Sets the display order: printers in `names` get positions 1, 2, …; others keep theirs.
    pub fn set_printer_order(&self, names: &[String]) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        for (i, n) in names.iter().enumerate() {
            tx.execute("UPDATE printers SET position = ?2 WHERE name = ?1", params![n, i as i64 + 1]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(())
    }

    pub fn update_printer(
        &self,
        name: &str,
        display_name: &str,
        power_w: Option<f64>,
        heater_w: Option<f64>,
        meter: &MeterConfig,
        heater_meter: &MeterConfig,
    ) -> DbResult<()> {
        meter.validate()?;
        heater_meter.validate()?;
        if !heater_meter.topic.trim().is_empty() && heater_meter.topic.trim() == meter.topic.trim() {
            return Err("Heizung und Drucker haben dasselbe Messgerät: trag es nur beim Drucker ein und setze „inkl. Heizung“".into());
        }
        let unit = if meter.energy_unit == "Wh" { "Wh" } else { "kWh" };
        let heater_unit = if heater_meter.energy_unit == "Wh" { "Wh" } else { "kWh" };
        self.c()
            .execute(
                "INSERT INTO printers (name, display_name, power_w, heater_w, meter_topic, meter_power_key,
                     meter_energy_key, meter_energy_unit, meter_includes_heater, heater_meter_topic,
                     heater_meter_power_key, heater_meter_energy_key, heater_meter_energy_unit)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(name) DO UPDATE SET display_name = excluded.display_name,
                     power_w = excluded.power_w, heater_w = excluded.heater_w,
                     meter_topic = excluded.meter_topic, meter_power_key = excluded.meter_power_key,
                     meter_energy_key = excluded.meter_energy_key, meter_energy_unit = excluded.meter_energy_unit,
                     meter_includes_heater = excluded.meter_includes_heater,
                     heater_meter_topic = excluded.heater_meter_topic,
                     heater_meter_power_key = excluded.heater_meter_power_key,
                     heater_meter_energy_key = excluded.heater_meter_energy_key,
                     heater_meter_energy_unit = excluded.heater_meter_energy_unit",
                params![
                    name,
                    display_name.trim(),
                    power_w,
                    heater_w,
                    meter.topic.trim(),
                    meter.power_key.trim(),
                    meter.energy_key.trim(),
                    unit,
                    meter.includes_heater as i64,
                    heater_meter.topic.trim(),
                    heater_meter.power_key.trim(),
                    heater_meter.energy_key.trim(),
                    heater_unit
                ],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Active cover of a printer (applies to prints started from now on).
    pub fn set_printer_cover(&self, name: &str, cover: bool, cover_w: Option<f64>) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE printers SET cover = ?2, cover_w = ?3 WHERE name = ?1",
                params![name, cover as i64, cover_w.filter(|w| *w > 0.0)],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Remember the material the printer reports for a print, once (first value wins).
    pub fn set_job_material(&self, id: i64, material: &str) -> DbResult<()> {
        self.c()
            .execute("UPDATE jobs SET material = ?2 WHERE id = ?1 AND material = ''", params![id, material])
            .map_err(err)?;
        Ok(())
    }

    /// Material the printer reported for a print (empty = unknown).
    pub fn job_material(&self, id: i64) -> DbResult<String> {
        self.c().query_row("SELECT material FROM jobs WHERE id = ?1", params![id], |r| r.get(0)).map_err(err)
    }

    /// Finished prints of at least `min_seconds` (for the learned power hint).
    pub fn finished_jobs_count(&self, min_seconds: f64) -> DbResult<i64> {
        self.c()
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE status != 'running' AND manual = 0 AND print_duration >= ?1",
                params![min_seconds],
                |r| r.get(0),
            )
            .map_err(err)
    }

    /// Change whether a print ran with the active cover (wrongly set at the start).
    pub fn set_job_cover(&self, id: i64, cover: bool) -> DbResult<()> {
        self.c().execute("UPDATE jobs SET cover = ?2 WHERE id = ?1", params![id, cover as i64]).map_err(err)?;
        Ok(())
    }

    pub fn delete_printer(&self, name: &str) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM assignments WHERE printer = ?1", params![name]).map_err(err)?;
        tx.execute("DELETE FROM printers WHERE name = ?1", params![name]).map_err(err)?;
        tx.commit().map_err(err)
    }

    // ---------- assignments ----------

    pub fn assignments(&self) -> DbResult<Vec<Assignment>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT printer, toolhead, spool_id, manual FROM assignments ORDER BY printer, toolhead")
            .map_err(err)?;
        let rows = st
            .query_map([], |r| {
                Ok(Assignment {
                    printer: r.get(0)?,
                    toolhead: r.get(1)?,
                    spool_id: r.get(2)?,
                    manual: r.get::<_, i64>(3)? != 0,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn assignment(&self, printer: &str, toolhead: i64) -> DbResult<Option<Assignment>> {
        self.c()
            .query_row(
                "SELECT printer, toolhead, spool_id, manual FROM assignments WHERE printer = ?1 AND toolhead = ?2",
                params![printer, toolhead],
                |r| {
                    Ok(Assignment {
                        printer: r.get(0)?,
                        toolhead: r.get(1)?,
                        spool_id: r.get(2)?,
                        manual: r.get::<_, i64>(3)? != 0,
                    })
                },
            )
            .optional()
            .map_err(err)
    }

    /// Assign a spool to a toolhead. A spool can only sit in one toolhead at a time, and a
    /// sealed one is opened by it.
    pub fn assign(&self, printer: &str, toolhead: i64, spool_id: Option<i64>, manual: bool) -> DbResult<()> {
        self.atomic(|| {
            let c = self.c();
            match spool_id {
                None => {
                    c.execute(
                        "DELETE FROM assignments WHERE printer = ?1 AND toolhead = ?2",
                        params![printer, toolhead],
                    )
                    .map_err(err)?;
                }
                Some(id) => {
                    if Self::spool_c(&c, id)?.is_none() {
                        return Err("Spule nicht gefunden".into());
                    }
                    c.execute("DELETE FROM assignments WHERE spool_id = ?1", params![id]).map_err(err)?;
                    c.execute(
                        "INSERT INTO assignments (printer, toolhead, spool_id, manual) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(printer, toolhead) DO UPDATE SET spool_id = excluded.spool_id, manual = excluded.manual",
                        params![printer, toolhead, id, manual as i64],
                    )
                    .map_err(err)?;
                    c.execute("UPDATE spools SET sealed = 0 WHERE id = ?1", params![id]).map_err(err)?;
                }
            }
            drop(c);
            self.dryer_toolhead_changed(printer, toolhead, spool_id)
        })
    }

    /// Best spool in the inventory for the filament a printer reports.
    ///
    /// Material must match. The color may differ slightly (colors typed on the touchscreen or
    /// picked by hand are rarely identical to the RFID value): the closest shade
    /// of the same basic color wins, see `colors::distance`. Then the reported variant (Matte, Silk …) and vendor narrow it down.
    /// The spool that was last used on this toolhead is preferred.
    ///
    /// Only opened spools are returned, a sealed one has to be chosen by hand. If a sealed spool
    /// has exactly the reported color or is the only one of the reported variant, nothing is
    /// returned: most likely it was just unpacked, and an opened one with a similar color would
    /// be wrong.
    #[cfg(test)]
    pub fn find_matching_spool(&self, ftype: &str, color: Option<&str>, vendor: Option<&str>) -> DbResult<Option<i64>> {
        self.match_spool(&SpoolQuery { ftype, color, vendor, ..SpoolQuery::default() })
    }

    pub fn match_spool(&self, q: &SpoolQuery) -> DbResult<Option<i64>> {
        let (ftype, vendor) = (q.ftype, q.vendor);
        if ftype.trim().is_empty() {
            return Ok(None);
        }
        let color = q.color.and_then(normalize_color);
        let c = self.c();
        let mut st = c
            .prepare(&format!(
                "SELECT {SPOOL_COLS} FROM spools
                 WHERE archived = 0 AND material = ?1 COLLATE NOCASE
                   AND (id = ?2 OR used_g < initial_g AND id NOT IN (SELECT spool_id FROM assignments))
                 ORDER BY id"
            ))
            .map_err(err)?;
        let mut candidates: Vec<Spool> = st
            .query_map(params![ftype.trim(), q.current.unwrap_or(0)], row_spool)
            .map_err(err)?
            .collect::<Result<_, _>>()
            .map_err(err)?;
        drop(st);
        drop(c);
        let last = q.current.or(q.last_spool);
        let subtype = q.subtype.map(str::trim).filter(|v| !v.is_empty());
        let dist = |s: &Spool| match &color {
            Some(col) => crate::colors::distance(&s.color_name, &s.color_hex, col),
            None => 0.0,
        };
        // Without color information only an unambiguous match (or the spool that was last on
        // this toolhead) is safe.
        if color.is_none() {
            if let Some(l) = last.filter(|l| candidates.iter().any(|s| s.id == *l && !s.sealed)) {
                return Ok(Some(l));
            }
            if candidates.len() != 1 {
                return Ok(None);
            }
        }
        candidates.retain(|s| dist(s) < f64::MAX);
        let pick = |mut list: Vec<&Spool>| -> Option<(i64, bool, f64)> {
            // all spools with the closest color stay candidates
            let best = list.iter().map(|s| dist(s)).fold(f64::MAX, f64::min);
            list.retain(|s| dist(s) <= best + 1.0);
            if let Some(st) = subtype {
                if list.iter().any(|s| s.subtype.eq_ignore_ascii_case(st)) {
                    list.retain(|s| s.subtype.eq_ignore_ascii_case(st));
                }
            }
            if let Some(v) = vendor.map(str::trim).filter(|v| !v.is_empty()) {
                if list.iter().any(|s| s.vendor.eq_ignore_ascii_case(v)) {
                    list.retain(|s| s.vendor.eq_ignore_ascii_case(v));
                }
            }
            let first = list.into_iter().min_by_key(|s| (s.sealed, Some(s.id) != last, s.used_g <= 0.0, s.id))?;
            Some((first.id, first.sealed, dist(first)))
        };
        let Some((id, sealed, d)) = pick(candidates.iter().collect()) else { return Ok(None) };
        if !sealed {
            return Ok(Some(id));
        }
        if d > 1.0 {
            let same_kind = |s: &&Spool| !s.sealed && subtype.is_none_or(|st| s.subtype.eq_ignore_ascii_case(st));
            // a sealed one that is clearly closer is most likely the one that was loaded
            if let Some((open, ..)) = pick(candidates.iter().filter(same_kind).collect()).filter(|o| o.2 <= d + crate::colors::NEAR) {
                return Ok(Some(open));
            }
        }
        Ok(None)
    }

    /// Toolheads a printer has used so far (highest toolhead in its prints or assignments + 1).
    /// Fallback for printers seen before Layra stored the toolhead count.
    pub fn toolheads_used(&self, printer: &str) -> Option<i64> {
        self.c()
            .query_row(
                "SELECT MAX(t) + 1 FROM (
                   SELECT u.toolhead AS t FROM job_usage u JOIN jobs j ON j.id = u.job_id WHERE j.printer = ?1
                   UNION ALL SELECT toolhead FROM assignments WHERE printer = ?1)",
                params![printer],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
    }

    /// Spool that was last used on this printer's toolhead (from the print history).
    pub fn last_spool_on(&self, printer: &str, toolhead: i64) -> Option<i64> {
        self.c()
            .query_row(
                "SELECT u.spool_id FROM job_usage u JOIN jobs j ON j.id = u.job_id
                 WHERE j.printer = ?1 AND u.toolhead = ?2 AND u.spool_id IS NOT NULL
                 ORDER BY u.id DESC LIMIT 1",
                params![printer, toolhead],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Book filament that was used without a spool on this toolhead onto the spool that is
    /// assigned now: in the running print and in prints that ended in the last hours.
    /// Returns the grams moved.
    pub fn backfill_usage(&self, printer: &str, toolhead: i64, spool_id: i64) -> DbResult<f64> {
        let since = (chrono::Utc::now() - chrono::Duration::hours(BACKFILL_HOURS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let ids: Vec<(i64, f64)> = {
            let c = self.c();
            let mut st = c
                .prepare(
                    "SELECT u.id, u.grams FROM job_usage u JOIN jobs j ON j.id = u.job_id
                     WHERE j.printer = ?1 AND u.toolhead = ?2 AND u.spool_id IS NULL AND j.manual = 0
                       AND (j.status = 'running' OR j.ended >= ?3)",
                )
                .map_err(err)?;
            let rows = st.query_map(params![printer, toolhead, since], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        self.atomic(|| {
            let mut grams = 0.0;
            for (id, g) in ids {
                self.reassign_usage(id, Some(spool_id))?;
                grams += g;
            }
            Ok(grams)
        })
    }

    // ---------- jobs ----------

    /// Printers with a print that is not over.
    pub fn printing(&self) -> DbResult<Vec<String>> {
        let rows = self.c().query_all("SELECT DISTINCT printer FROM jobs WHERE status = 'running'", []).map_err(err)?;
        rows.iter().map(|r| r.get(0)).collect::<Result<_, _>>().map_err(err)
    }

    pub fn running_job(&self, printer: &str) -> DbResult<Option<Job>> {
        self.c()
            .query_row(
                &format!("SELECT {JOB_COLS} FROM jobs WHERE printer = ?1 AND status = 'running' ORDER BY id DESC LIMIT 1"),
                params![printer],
                row_job,
            )
            .optional()
            .map_err(err)
    }

    pub fn create_job(&self, printer: &str, filename: &str, toolhead: Option<i64>) -> DbResult<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO jobs (printer, filename, status, started, active_toolhead, cover)
             VALUES (?1, ?2, 'running', ?3, ?4, COALESCE((SELECT cover FROM printers WHERE name = ?1), 0))",
            params![printer, filename, now(), toolhead],
        )
        .map_err(err)?;
        let id = c.last_insert_rowid();
        drop(c);
        // a print of a file from the model library is linked to it
        if let Err(e) = self.atomic(|| self.auto_link_job(id, filename)) {
            tracing::warn!("Modell für Druck {id} nicht zugeordnet: {e}");
        }
        Ok(id)
    }

    pub fn update_job_progress(
        &self,
        id: i64,
        last_used_mm: f64,
        print_duration: f64,
        toolhead: Option<i64>,
    ) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE jobs SET last_used_mm = ?1, print_duration = MAX(print_duration, ?2),
                     active_toolhead = COALESCE(?3, active_toolhead) WHERE id = ?4",
                params![last_used_mm, print_duration, toolhead, id],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Add energy measured by the printer's power meter.
    pub fn add_meter_energy(&self, id: i64, wh: f64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE jobs SET meter_wh = COALESCE(meter_wh, 0) + ?1 WHERE id = ?2",
                params![wh.max(0.0), id],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Finished prints (not manual) of at least `min_seconds` with measured energy, newest first.
    pub fn measured_jobs(&self, min_seconds: f64, limit: usize) -> DbResult<Vec<MeasuredJob>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT id, printer, print_duration, meter_wh, heater_wh, heater_measured, cover, material, filename FROM jobs
                 WHERE status != 'running' AND manual = 0 AND print_duration >= ?1
                   AND (meter_wh IS NOT NULL OR heater_measured = 1)
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![min_seconds, limit as i64], |r| {
                Ok(MeasuredJob {
                    id: r.get(0)?,
                    printer: r.get(1)?,
                    seconds: r.get(2)?,
                    meter_wh: r.get(3)?,
                    heater_wh: r.get(4)?,
                    heater_measured: r.get::<_, i64>(5)? != 0,
                    cover: r.get::<_, i64>(6)? != 0,
                    material: r.get(7)?,
                    filename: r.get(8)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Material with the most grams of each of these jobs (only of those with spools).
    pub fn job_main_materials(&self, jobs: impl IntoIterator<Item = i64>) -> DbResult<std::collections::BTreeMap<i64, String>> {
        let c = self.c();
        let mut st = c
            .prepare(&format!(
                "SELECT u.job_id, s.material, SUM(u.grams) FROM job_usage u JOIN spools s ON s.id = u.spool_id
                 WHERE u.job_id {IN_LIST} GROUP BY u.job_id, s.material"
            ))
            .map_err(err)?;
        let rows = st.query_map(params![id_list(jobs)], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?))).map_err(err)?;
        let mut best: std::collections::BTreeMap<i64, (String, f64)> = Default::default();
        for row in rows {
            let (id, mat, g) = row.map_err(err)?;
            if best.get(&id).is_none_or(|(_, bg)| g > *bg) {
                best.insert(id, (mat, g));
            }
        }
        Ok(best.into_iter().map(|(k, (m, _))| (k, m)).collect())
    }

    /// Add chamber heater energy measured by the heater's own power meter.
    pub fn add_heater_meter_energy(&self, id: i64, wh: f64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE jobs SET heater_wh = heater_wh + ?1, heater_measured = 1 WHERE id = ?2",
                params![wh.max(0.0), id],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Add chamber heater energy and remember the sample time.
    pub fn add_heater_energy(&self, id: i64, wh: f64, sample_time: f64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE jobs SET heater_wh = heater_wh + ?1, last_sample = ?2 WHERE id = ?3",
                params![wh.max(0.0), sample_time, id],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn finish_job(&self, id: i64, status: &str) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE jobs SET status = ?1, ended = ?2 WHERE id = ?3 AND status = 'running'",
                params![status, now(), id],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn set_job_filename(&self, id: i64, filename: &str) -> DbResult<()> {
        self.c().execute("UPDATE jobs SET filename = ?1 WHERE id = ?2", params![filename, id]).map_err(err)?;
        Ok(())
    }

    pub fn set_job_note(&self, id: i64, note: &str) -> DbResult<()> {
        self.c().execute("UPDATE jobs SET note = ?1 WHERE id = ?2", params![note, id]).map_err(err)?;
        Ok(())
    }

    pub fn jobs(&self, limit: u32) -> DbResult<Vec<Job>> {
        self.jobs_where("1 = 1", limit)
    }

    /// The newest prints that fulfil a condition.
    fn jobs_where(&self, condition: &str, limit: u32) -> DbResult<Vec<Job>> {
        let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE {condition} ORDER BY id DESC LIMIT ?1");
        self.c().query_all(&sql, params![limit]).map_err(err)?.iter().map(|r| row_job(r).map_err(err)).collect()
    }

    /// The newest prints of a model.
    pub fn jobs_of_model(&self, model: i64, limit: u32) -> DbResult<Vec<Job>> {
        self.jobs_where(&format!("model_id = {model}"), limit)
    }

    /// The newest prints that can still go into an order.
    pub fn jobs_free(&self, limit: u32) -> DbResult<Vec<Job>> {
        let free = "archived = 0 AND private = 0 AND NOT EXISTS (SELECT 1 FROM order_items i WHERE i.job_id = jobs.id)
                    AND NOT EXISTS (SELECT 1 FROM order_jobs o WHERE o.job_id = jobs.id)";
        self.jobs_where(free, limit)
    }

    /// Prints that started at this time (UTC) or later, without private ones.
    pub fn jobs_since(&self, from: &str) -> DbResult<Vec<Job>> {
        let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE started >= ?1 AND private = 0 ORDER BY id DESC");
        self.c().query_all(&sql, params![from]).map_err(err)?.iter().map(|r| row_job(r).map_err(err)).collect()
    }

    /// The newest prints that are (not) archived.
    pub fn jobs_archived(&self, archived: bool, limit: u32) -> DbResult<Vec<Job>> {
        self.jobs_where(&format!("archived = {}", archived as i64), limit)
    }

    /// Prints that ended too early, without private ones.
    pub fn failed_jobs(&self) -> DbResult<Vec<Job>> {
        let sql = format!("SELECT {JOB_COLS} FROM jobs WHERE status IN ('cancelled', 'failed', 'interrupted') AND private = 0 ORDER BY id DESC");
        self.c().query_all(&sql, []).map_err(err)?.iter().map(|r| row_job(r).map_err(err)).collect()
    }

    pub fn archived_jobs_count(&self) -> DbResult<i64> {
        self.c().query_row("SELECT COUNT(*) FROM jobs WHERE archived = 1", [], |r| r.get(0)).map_err(err)
    }

    /// Move prints to the archive or back. Nothing else about them changes.
    pub fn set_jobs_archived(&self, ids: &[i64], archived: bool) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        for id in ids {
            let status: Option<String> =
                tx.query_row("SELECT status FROM jobs WHERE id = ?1", params![id], |r| r.get(0)).optional().map_err(err)?;
            match status.as_deref() {
                None => return Err("Druck nicht gefunden".into()),
                Some("running") if archived => return Err("Ein laufender Druck lässt sich erst archivieren, wenn er fertig ist".into()),
                _ => {}
            }
            tx.execute("UPDATE jobs SET archived = ?2 WHERE id = ?1", params![id, archived as i64]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    pub fn usages(&self, job_id: i64) -> DbResult<Vec<Usage>> {
        let sql = format!("SELECT id, job_id, toolhead, spool_id, mm, grams, cost, job_id FROM job_usage WHERE job_id {IN_LIST} ORDER BY toolhead, id");
        self.select_of(Of::Job, "usages", job_id, &sql, row_usage)
    }

    /// Book `mm` of filament on a job/toolhead and deduct it from the spool (if any).
    pub fn add_usage(&self, job_id: i64, toolhead: i64, spool_id: Option<i64>, mm: f64) -> DbResult<()> {
        if mm <= 0.0 {
            return Ok(());
        }
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let spool = match spool_id {
            Some(id) => Self::spool_c(&tx, id)?,
            None => None,
        };
        let (grams, cost) = match &spool {
            Some(s) => {
                let g = mm_to_grams(mm, s.diameter, Self::density_of(&tx, &s.material));
                (g, g * s.price_per_g())
            }
            None => (mm_to_grams(mm, DEFAULT_DIAMETER, DEFAULT_DENSITY), 0.0),
        };
        let spool_id = spool.as_ref().map(|s| s.id);
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM job_usage WHERE job_id = ?1 AND toolhead = ?2 AND spool_id IS ?3",
                params![job_id, toolhead, spool_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        match existing {
            Some(uid) => tx.execute(
                "UPDATE job_usage SET mm = mm + ?1, grams = grams + ?2, cost = cost + ?3 WHERE id = ?4",
                params![mm, grams, cost, uid],
            ),
            None => tx.execute(
                "INSERT INTO job_usage (job_id, toolhead, spool_id, mm, grams, cost) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![job_id, toolhead, spool_id, mm, grams, cost],
            ),
        }
        .map_err(err)?;
        if let Some(id) = spool_id {
            tx.execute("UPDATE spools SET used_g = used_g + ?1, sealed = 0 WHERE id = ?2", params![grams, id])
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Move a usage line to another spool (or to none) and fix both spools' weights.
    pub fn reassign_usage(&self, usage_id: i64, spool_id: Option<i64>) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let u = tx
            .query_row(
                "SELECT id, job_id, toolhead, spool_id, mm, grams, cost FROM job_usage WHERE id = ?1",
                params![usage_id],
                row_usage,
            )
            .optional()
            .map_err(err)?
            .ok_or("Verbrauch nicht gefunden")?;
        if let Some(old) = u.spool_id {
            tx.execute("UPDATE spools SET used_g = MAX(0, used_g - ?1) WHERE id = ?2", params![u.grams, old])
                .map_err(err)?;
        }
        let new = match spool_id {
            Some(id) => Some(Self::spool_c(&tx, id)?.ok_or("Spule nicht gefunden")?),
            None => None,
        };
        let (grams, cost) = match &new {
            Some(s) => {
                let g = mm_to_grams(u.mm, s.diameter, Self::density_of(&tx, &s.material));
                (g, g * s.price_per_g())
            }
            None => (mm_to_grams(u.mm, DEFAULT_DIAMETER, DEFAULT_DENSITY), 0.0),
        };
        if let Some(s) = &new {
            tx.execute("UPDATE spools SET used_g = used_g + ?1, sealed = 0 WHERE id = ?2", params![grams, s.id])
                .map_err(err)?;
        }
        tx.execute(
            "UPDATE job_usage SET spool_id = ?1, grams = ?2, cost = ?3 WHERE id = ?4",
            params![new.as_ref().map(|s| s.id), grams, cost, usage_id],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    /// Record a print entered by hand. The filament is deducted from the given spools.
    pub fn create_manual_job(&self, m: &ManualJob) -> DbResult<i64> {
        let model = match m.model_id {
            Some(id) => Some(self.model(id)?.ok_or_else(|| "Modell nicht gefunden".to_string())?),
            None => None,
        };
        let name = match &model {
            Some(md) if m.name.trim().is_empty() => md.name.clone(),
            _ => m.name.trim().to_string(),
        };
        if name.is_empty() {
            return Err("Bitte einen Namen für den Druck angeben".into());
        }
        if !m.hours.is_finite() || m.hours < 0.0 {
            return Err("Ungültige Druckzeit".into());
        }
        let date = match m.date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) => chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|_| format!("Ungültiges Datum: {d}"))?,
            None => chrono::Local::now().date_naive(),
        };
        for f in &m.filaments {
            if !f.grams.is_finite() || f.grams < 0.0 || !f.price_per_kg.is_finite() || f.price_per_kg < 0.0 {
                return Err("Ungültige Filamentmenge oder ungültiger Preis".into());
            }
            if let Some(id) = f.spool_id {
                if self.spool(id)?.is_none() {
                    return Err(format!("Spule #{id} nicht gefunden"));
                }
            }
        }
        let secs = m.hours * 3600.0;
        let start = date.and_hms_opt(12, 0, 0).unwrap_or_default();
        let fmt = |t: chrono::NaiveDateTime| {
            let utc = t.and_local_timezone(chrono::Local).earliest().map_or(t, |l| l.naive_utc());
            utc.format("%Y-%m-%dT%H:%M:%SZ").to_string()
        };
        let printer = if m.printer.trim().is_empty() { "manuell" } else { m.printer.trim() };
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO jobs (printer, filename, status, started, ended, print_duration, note, manual, model_id, private)
             VALUES (?1, ?2, 'finished', ?3, ?4, ?5, ?6, 1, ?7, ?8)",
            params![
                printer,
                name,
                fmt(start),
                fmt(start + chrono::Duration::seconds(secs as i64)),
                secs,
                m.note.trim(),
                m.model_id,
                m.private as i64
            ],
        )
        .map_err(err)?;
        let job = tx.last_insert_rowid();
        for (n, f) in m.filaments.iter().enumerate().filter(|(_, f)| f.grams > 0.0) {
            let spool = match f.spool_id {
                Some(id) => Self::spool_c(&tx, id)?,
                None => None,
            };
            let (spool_id, mm, cost) = match &spool {
                Some(s) => {
                    let mm = f.grams / mm_to_grams(1.0, s.diameter, Self::density_of(&tx, &s.material));
                    (Some(s.id), mm, f.grams * s.price_per_g())
                }
                None => (None, f.grams / mm_to_grams(1.0, DEFAULT_DIAMETER, DEFAULT_DENSITY), f.grams * f.price_per_kg / 1000.0),
            };
            tx.execute(
                "INSERT INTO job_usage (job_id, toolhead, spool_id, mm, grams, cost) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![job, n as i64, spool_id, mm, f.grams, cost],
            )
            .map_err(err)?;
            if let Some(id) = spool_id {
                tx.execute("UPDATE spools SET used_g = used_g + ?1, sealed = 0 WHERE id = ?2", params![f.grams, id])
                    .map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        Ok(job)
    }

    pub fn job(&self, id: i64) -> DbResult<Option<Job>> {
        self.c()
            .query_row(&format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"), params![id], row_job)
            .optional()
            .map_err(err)
    }

    /// Delete a job; the filament it used is credited back to the spools.
    pub fn delete_job(&self, id: i64) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute(
            "UPDATE spools SET used_g = MAX(0, used_g - COALESCE(
                 (SELECT SUM(grams) FROM job_usage WHERE job_usage.spool_id = spools.id AND job_id = ?1), 0))
             WHERE id IN (SELECT spool_id FROM job_usage WHERE job_id = ?1)",
            params![id],
        )
        .map_err(err)?;
        tx.execute("DELETE FROM job_usage WHERE job_id = ?1", params![id]).map_err(err)?;
        // SQLite may give the id to the next print, which must not take over what this one was for
        for sql in [
            "DELETE FROM order_jobs WHERE job_id = ?1",
            "UPDATE order_items SET job_id = NULL WHERE job_id = ?1",
            "UPDATE stock_moves SET job_id = NULL WHERE job_id = ?1",
            "DELETE FROM stock_move_jobs WHERE job_id = ?1",
            "UPDATE piece_packaging SET job_id = NULL WHERE job_id = ?1",
        ] {
            tx.execute(sql, params![id]).map_err(err)?;
        }
        tx.execute("DELETE FROM jobs WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pla_red() -> SpoolInput {
        SpoolInput {
            material: "PLA".into(),
            color_name: "Rot".into(),
            color_hex: "#ff0000".into(),
            vendor: "Snapmaker".into(),
            initial_g: 1000.0,
            price: 20.0,
            ..SpoolInput::default()
        }
    }

    #[test]
    fn atomic_saves_all_or_nothing() {
        let db = std::sync::Arc::new(Db::open_memory());
        let rows = |db: &Db| db.materials().unwrap().iter().filter(|m| m.name.starts_with('X')).map(|m| m.name.clone()).collect::<Vec<_>>();
        let add = |db: &Db, n: &str| db.upsert_material(n, 1.0, None);

        db.atomic(|| {
            add(&db, "X1")?;
            add(&db, "X2")
        })
        .unwrap();
        let r: Result<(), String> = db.atomic(|| {
            add(&db, "X3")?;
            Err("abgebrochen".into())
        });
        assert_eq!(r, Err("abgebrochen".into()));
        assert_eq!(rows(&db), ["X1", "X2"]);

        // a panic ends it as well
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<(), String> = db.atomic(|| {
                add(&db, "X4")?;
                panic!("kaputt")
            });
        }));
        assert!(r.is_err());
        assert_eq!(rows(&db), ["X1", "X2"]);

        // a part with its own transaction can fail alone, the outer one decides about the rest
        let input = |name: &str| SpoolInput { material: name.into(), initial_g: 1000.0, ..SpoolInput::default() };
        db.atomic(|| {
            add(&db, "X5")?;
            {
                let mut c = db.c();
                let tx = c.transaction().map_err(err)?;
                assert!(tx.execute("INSERT INTO materials (name) VALUES ('X6')", []).is_err(), "density is missing");
            }
            db.create_spools(&input("X7")).map(|_| ())?;
            let part: Result<(), String> = db.atomic(|| {
                add(&db, "X6")?;
                db.c().execute("INSERT INTO materials (name) VALUES ('X6b')", []).map_err(err)?;
                Ok(())
            });
            assert!(part.is_err());
            db.atomic(|| add(&db, "X8"))
        })
        .unwrap();
        assert_eq!(rows(&db), ["X1", "X2", "X5", "X7", "X8"]);
        let r: Result<(), String> = db.atomic(|| {
            db.create_spools(&input("X9")).map(|_| ())?;
            Err("abgebrochen".into())
        });
        assert!(r.is_err());
        assert_eq!(rows(&db).len(), 5);

        // other threads wait and see all of it
        let other = {
            let db2 = db.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let r: Result<_, String> = db.atomic(|| {
                add(&db, "XA")?;
                let h = std::thread::spawn(move || {
                    tx.send(()).unwrap();
                    db2.materials().unwrap().iter().filter(|m| m.name.starts_with("XA")).count()
                });
                rx.recv().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                add(&db, "XA2")?;
                Ok(h)
            });
            r.unwrap().join().unwrap()
        };
        assert_eq!(other, 2);
        assert!(!db.c().in_transaction());
    }

    #[test]
    fn a_lost_connection_never_saves_half_a_transaction() {
        let db = Db::open_memory();
        let Ok(url) = std::env::var("LAYRA_TEST_PG") else { return };
        let schema: String = db.c().query_row("SELECT current_schema()::text", [], |r| r.get(0)).unwrap();
        let kill = || {
            let pid: i64 = db.c().query_row("SELECT pg_backend_pid()", [], |r| r.get(0)).unwrap();
            Conn::open_postgres(&url).unwrap().query_all("SELECT pg_terminate_backend(?1::int)", params![pid]).unwrap();
        };
        let count = || db.materials().unwrap().iter().filter(|m| m.name.starts_with('X')).count();
        let r: Result<(), String> = db.atomic(|| {
            db.upsert_material("X1", 1.0, None)?;
            kill();
            for n in ["X2", "X3"] {
                assert!(db.upsert_material(n, 1.0, None).is_err(), "not on its own on a new connection");
            }
            Ok(())
        });
        assert!(r.is_err());
        // outside of a transaction the statement goes to a new connection
        db.c().execute_batch(&format!("SET search_path TO {schema}")).unwrap();
        assert_eq!(count(), 0);
        db.upsert_material("X4", 1.0, None).unwrap();
        kill();
        db.c().execute_batch(&format!("SET search_path TO {schema}")).unwrap();
        assert_eq!(count(), 1);
    }

    #[test]
    fn a_failed_statement_never_saves_half_a_transaction() {
        let db = Db::open_memory();
        let r: Result<(), String> = db.atomic(|| {
            db.upsert_material("X1", 1.0, None)?;
            assert!(db.c().execute("INSERT INTO materials (name, density) VALUES ('X2', ?1)", params![f64::NAN]).is_err());
            let _ = db.c().execute("INSERT INTO materials (name) VALUES ('X3')", []);
            Ok(())
        });
        // SQLite goes on after a failed statement, PostgreSQL gives up the whole transaction
        assert_eq!(r.is_err(), db.is_postgres());
        assert_eq!(db.materials().unwrap().iter().any(|m| m.name == "X1"), r.is_ok());
        db.upsert_material("X4", 1.0, None).unwrap();
    }

    #[test]
    fn colors_normalize() {
        assert_eq!(normalize_color("ff0000").as_deref(), Some("#FF0000"));
        assert_eq!(normalize_color("#F00").as_deref(), Some("#FF0000"));
        assert_eq!(normalize_color("#FF0000FF").as_deref(), Some("#FF0000"));
        assert_eq!(normalize_color("rot"), None);
        assert_eq!(normalize_color("aaaaa€"), None, "8 bytes, but no 6 characters");
    }

    #[test]
    fn prints_go_to_the_archive_and_back() {
        let db = Db::open_memory();
        let test = db.create_job("u1", "test.gcode", None).unwrap();
        db.finish_job(test, "finished").unwrap();
        let running = db.create_job("u1", "vase.gcode", None).unwrap();
        let ids = |a| db.jobs_archived(a, 10).unwrap().iter().map(|j| j.id).collect::<Vec<_>>();
        assert!(db.set_jobs_archived(&[test, running], true).is_err(), "a running print stays in the list");
        assert_eq!(ids(false), [running, test], "nothing is archived if one of them fails");
        db.set_jobs_archived(&[test], true).unwrap();
        assert_eq!((ids(false), ids(true)), (vec![running], vec![test]));
        assert_eq!(db.jobs(10).unwrap().len(), 2);
        assert_eq!(db.archived_jobs_count().unwrap(), 1);
        db.set_jobs_archived(&[test], false).unwrap();
        assert_eq!(ids(false), [running, test]);
    }

    /// An old SQLite database is taken over into an empty PostgreSQL database
    /// (only with `LAYRA_TEST_PG`).
    #[test]
    fn sqlite_is_imported_into_postgres() {
        let Ok(url) = std::env::var("LAYRA_TEST_PG") else { return };
        let dir = std::env::temp_dir().join(format!("layra-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("layra.db");
        let file_s = file.to_string_lossy().to_string();
        let old = Db::open(&file_s).unwrap();
        let spool = old.create_spools(&pla_red()).unwrap()[0];
        let job = old.create_job("u1", "a.gcode", Some(0)).unwrap();
        old.add_usage(job, 0, Some(spool), 1000.0).unwrap();
        let oid = old.create_order(&crate::orders::OrderInput { customer_name: "Erika".into(), ..Default::default() }).unwrap();
        old.add_item(oid, &crate::orders::ItemInput { description: "Vase".into(), unit_price: 12.5, ..Default::default() }).unwrap();
        let inv = old.create_invoice(oid, &Default::default()).unwrap();
        let pid = old.create_product(&crate::orders::ProductInput { name: "Vase".into(), ..Default::default() }).unwrap();
        old.add_product_image(pid, "a.png", "image/png", b"\x89PNG\r\n\x1a\n\0\xff").unwrap();
        let before_spool = old.spool(spool).unwrap().unwrap();
        let before_inv = old.invoice(inv).unwrap().unwrap();
        drop(old);

        let schema = format!("imp{}", std::process::id());
        let admin = Conn::open_postgres(&url).unwrap();
        admin.execute_batch(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}")).unwrap();
        let purl = format!("{url} options='-c search_path={schema}'");
        let db = Db::open_postgres(&purl, Some(&file_s)).unwrap();
        assert!(db.is_postgres());
        assert!(!file.exists() && dir.join("layra.db.imported").exists());
        assert_eq!(db.spool(spool).unwrap().unwrap(), before_spool);
        assert_eq!(db.invoice(inv).unwrap().unwrap(), before_inv);
        // ids go on after the imported ones (orders get random ones)
        let oid2 = db.create_order(&crate::orders::OrderInput { customer_name: "Max".into(), ..Default::default() }).unwrap();
        assert_ne!(oid2, oid);
        let pid2 = db.create_product(&crate::orders::ProductInput { name: "Hase".into(), ..Default::default() }).unwrap();
        assert_eq!(pid2, pid + 1);
        let img = db.product_images(pid).unwrap()[0].id;
        assert_eq!(db.product_image(img).unwrap().unwrap().1, b"\x89PNG\r\n\x1a\n\0\xff");
        // second start: nothing imported again
        drop(db);
        let db = Db::open_postgres(&purl, Some(&file_s)).unwrap();
        assert_eq!(db.orders().unwrap().len(), 2);
        admin.execute_batch(&format!("DROP SCHEMA {schema} CASCADE")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_deducts_and_reverts() {
        let db = Db::open_memory();
        let id = db.create_spools(&pla_red()).unwrap()[0];
        let job = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.add_usage(job, 0, Some(id), 1000.0).unwrap();
        db.add_usage(job, 0, Some(id), 1000.0).unwrap();
        let s = db.spool(id).unwrap().unwrap();
        assert!((s.used_g - 2.0 * mm_to_grams(1000.0, 1.75, 1.24)).abs() < 1e-9);
        let u = db.usages(job).unwrap();
        assert_eq!(u.len(), 1);
        assert!((u[0].cost - u[0].grams * 0.02).abs() < 1e-9);

        db.delete_job(job).unwrap();
        assert!(db.spool(id).unwrap().unwrap().used_g.abs() < 1e-9);
    }

    #[test]
    fn reassign_moves_weight() {
        let db = Db::open_memory();
        let a = db.create_spools(&pla_red()).unwrap()[0];
        let job = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.add_usage(job, 1, None, 500.0).unwrap();
        let uid = db.usages(job).unwrap()[0].id;
        db.reassign_usage(uid, Some(a)).unwrap();
        assert!(db.spool(a).unwrap().unwrap().used_g > 1.0);
        db.reassign_usage(uid, None).unwrap();
        assert!(db.spool(a).unwrap().unwrap().used_g.abs() < 1e-9);
    }

    #[test]
    fn matching_prefers_opened_and_skips_assigned() {
        let db = Db::open_memory();
        let ids = db.create_spools(&SpoolInput { count: 3, sealed: Some(false), ..pla_red() }).unwrap();
        db.set_remaining(ids[2], 400.0).unwrap();
        assert_eq!(db.find_matching_spool("pla", Some("FF0000"), Some("Snapmaker")).unwrap(), Some(ids[2]));
        db.assign("u1", 0, Some(ids[2]), false).unwrap();
        assert_eq!(db.find_matching_spool("PLA", Some("#ff0000"), None).unwrap(), Some(ids[0]));
        assert_eq!(db.find_matching_spool("PETG", Some("#ff0000"), None).unwrap(), None);
        assert_eq!(db.find_matching_spool("PLA", Some("#00ff00"), None).unwrap(), None);
        // ambiguous without color
        assert_eq!(db.find_matching_spool("PLA", None, None).unwrap(), None);
    }

    #[test]
    fn matching_tolerates_close_colors_and_prefers_last_spool() {
        let db = Db::open_memory();
        let red = db.create_spools(&SpoolInput { color_hex: "#D32F2F".into(), sealed: Some(false), ..pla_red() }).unwrap()[0];
        let orange = db.create_spools(&SpoolInput { color_hex: "#FF8C00".into(), color_name: "Orange".into(), sealed: Some(false), ..pla_red() }).unwrap()[0];
        let matte = db.create_spools(&SpoolInput { color_hex: "#F02020".into(), subtype: "Matte".into(), sealed: Some(false), ..pla_red() }).unwrap()[0];
        // touchscreen red is close to both reds, never to orange
        let q = |sub: Option<&'static str>, last: Option<i64>| SpoolQuery { ftype: "PLA", subtype: sub, color: Some("#FF0000"), last_spool: last, ..Default::default() };
        assert_eq!(db.match_spool(&q(Some("Matte"), None)).unwrap(), Some(matte));
        assert_eq!(db.match_spool(&q(None, None)).unwrap(), Some(matte), "closest color wins");
        assert_eq!(db.match_spool(&SpoolQuery { color: Some("#FF8800"), ..q(None, None) }).unwrap(), Some(orange));
        assert_eq!(db.match_spool(&SpoolQuery { color: Some("#0000FF"), ..q(None, None) }).unwrap(), None);
        // the only blue one, much darker than the preset, until a sealed one is clearly closer
        let blue = |hex: &str, sealed| SpoolInput { color_hex: hex.into(), color_name: String::new(), sealed: Some(sealed), ..pla_red() };
        let dark = db.create_spools(&blue("#0A2989", false)).unwrap()[0];
        assert_eq!(db.match_spool(&SpoolQuery { color: Some("#0000FF"), ..q(None, None) }).unwrap(), Some(dark));
        db.create_spools(&blue("#0808F0", true)).unwrap();
        assert_eq!(db.match_spool(&SpoolQuery { color: Some("#0000FF"), ..q(None, None) }).unwrap(), None);
        // without color the spool last used on this toolhead is taken
        assert_eq!(db.match_spool(&SpoolQuery { color: None, ..q(None, Some(red)) }).unwrap(), Some(red));

        // backfill: a print ran without spool, then the spool is assigned
        let job = db.create_job("u1", "a.gcode", Some(1)).unwrap();
        db.add_usage(job, 1, None, 1000.0).unwrap();
        db.assign("u1", 1, Some(red), true).unwrap();
        let g = db.backfill_usage("u1", 1, red).unwrap();
        assert!(g > 2.0);
        assert_eq!(db.usages(job).unwrap()[0].spool_id, Some(red));
        assert!((db.spool(red).unwrap().unwrap().used_g - g).abs() < 1e-6);
        assert_eq!(db.last_spool_on("u1", 1), Some(red));
        assert_eq!(db.toolheads_used("u1"), Some(2));
        assert_eq!(db.toolheads_used("nobody"), None);
        assert_eq!(db.backfill_usage("u1", 1, red).unwrap(), 0.0);
    }

    #[test]
    fn printers_follow_the_chosen_order() {
        let db = Db::open_memory();
        for n in ["u1", "AK7", "b2"] {
            db.touch_printer(n, None, None).unwrap();
        }
        let names = |db: &Db| db.printers().unwrap().into_iter().map(|p| p.name).collect::<Vec<_>>();
        assert_eq!(names(&db), ["u1", "AK7", "b2"], "new printers go to the end");
        db.set_printer_order(&["b2".into(), "u1".into(), "AK7".into()]).unwrap();
        assert_eq!(names(&db), ["b2", "u1", "AK7"]);
        db.touch_printer("u1", None, None).unwrap();
        assert_eq!(names(&db), ["b2", "u1", "AK7"], "seeing a printer again keeps its place");
    }

    #[test]
    fn spool_sits_in_one_toolhead_only() {
        let db = Db::open_memory();
        let id = db.create_spools(&pla_red()).unwrap()[0];
        db.assign("u1", 0, Some(id), true).unwrap();
        db.assign("u2", 3, Some(id), true).unwrap();
        let all = db.assignments().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].printer, "u2");
    }

    #[test]
    fn sealed_spools_are_opened_only_by_hand() {
        let db = Db::open_memory();
        let sealed = |id: i64| db.spool(id).unwrap().unwrap().sealed;
        let ids = db.create_spools(&SpoolInput { count: 2, ..pla_red() }).unwrap();
        let open = db.create_spools(&SpoolInput { sealed: Some(false), ..pla_red() }).unwrap()[0];
        assert!(sealed(ids[0]) && sealed(ids[1]) && !sealed(open), "sealed is the default");
        // the opened one first, even if nothing was printed from it yet
        assert_eq!(db.find_matching_spool("PLA", Some("#FF0000"), None).unwrap(), Some(open));
        db.assign("u1", 0, Some(open), false).unwrap();
        // the opened one is in another toolhead: the sealed ones stay on the shelf
        assert_eq!(db.find_matching_spool("PLA", Some("#FF0000"), None).unwrap(), None);
        db.assign("u1", 1, Some(ids[0]), true).unwrap();
        assert!(!sealed(ids[0]) && sealed(ids[1]));
        // not sealed while it is in a printer; without the field nothing changes
        assert!(db.update_spool(ids[0], &SpoolInput { sealed: Some(true), ..pla_red() }).is_err());
        db.update_spool(ids[0], &pla_red()).unwrap();
        db.update_spool(ids[1], &pla_red()).unwrap();
        assert!(!sealed(ids[0]) && sealed(ids[1]));
        db.assign("u1", 1, None, false).unwrap();
        db.update_spool(ids[0], &SpoolInput { sealed: Some(true), ..pla_red() }).unwrap();
        assert!(sealed(ids[0]));
        // weighing a full one keeps it sealed, taking filament opens it
        db.set_remaining(ids[1], 1000.0).unwrap();
        assert!(sealed(ids[1]));
        db.set_remaining(ids[1], 900.0).unwrap();
        assert!(!sealed(ids[1]));
        let job = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.add_usage(job, 0, Some(ids[0]), 10.0).unwrap();
        assert!(!sealed(ids[0]));
    }

    #[test]
    fn no_similar_spool_if_a_sealed_one_fits_exactly() {
        let db = Db::open_memory();
        let near = db.create_spools(&SpoolInput { color_hex: "#D32F2F".into(), sealed: Some(false), ..pla_red() }).unwrap()[0];
        db.create_spools(&SpoolInput { color_hex: "#F02020".into(), subtype: "Matte".into(), ..pla_red() }).unwrap();
        let q = |color, subtype| db.match_spool(&SpoolQuery { ftype: "PLA", color: Some(color), subtype, ..Default::default() }).unwrap();
        assert_eq!(q("#FF0000", None), Some(near));
        assert_eq!(q("#F02020", None), None, "exactly its color");
        assert_eq!(q("#FF0000", Some("Matte")), None, "another variant");
    }

    #[test]
    fn spools_in_use_are_open_after_the_update() {
        let db = Db::open_memory();
        let ids = db.create_spools(&SpoolInput { count: 3, ..pla_red() }).unwrap();
        db.set_remaining(ids[0], 500.0).unwrap();
        db.assign("u1", 0, Some(ids[1]), true).unwrap();
        let c = db.c();
        c.execute_batch("ALTER TABLE spools DROP COLUMN sealed").unwrap();
        Db::prepare(&c).unwrap();
        drop(c);
        let sealed: Vec<bool> = ids.iter().map(|i| db.spool(*i).unwrap().unwrap().sealed).collect();
        assert_eq!(sealed, [false, false, true]);
    }

    #[test]
    fn opened_spool_with_its_rest() {
        let db = Db::open_memory();
        let get = |id: i64| db.spool(id).unwrap().unwrap();
        let id = db.create_spools(&SpoolInput { initial_g: 1000.0, price: 13.0, remaining_g: Some(23.0), ..pla_red() }).unwrap()[0];
        let s = get(id);
        assert!(!s.sealed && (s.remaining_g() - 23.0).abs() < 1e-9 && (s.price_per_g() - 0.013).abs() < 1e-12);
        assert!(db.create_spools(&SpoolInput { initial_g: 500.0, remaining_g: Some(501.0), ..pla_red() }).is_err());
        db.set_empty_weight(id, 180.0).unwrap();
        assert_eq!(get(id).empty_spool_g, 180.0);
        assert!(db.set_empty_weight(id, -1.0).is_err());
        // editing without the field keeps what was used
        db.update_spool(id, &SpoolInput { initial_g: 1000.0, price: 13.0, ..pla_red() }).unwrap();
        assert!((get(id).remaining_g() - 23.0).abs() < 1e-9);

        // the rest was entered as the full weight
        let wrong = db.create_spools(&SpoolInput { initial_g: 23.0, price: 13.0, sealed: Some(false), ..pla_red() }).unwrap()[0];
        let job = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.add_usage(job, 0, Some(wrong), 1000.0).unwrap();
        let (left, grams) = (get(wrong).remaining_g(), db.usages(job).unwrap()[0].grams);
        assert!(db.set_full_weight(wrong, 5.0).is_err());
        db.set_full_weight(wrong, 1000.0).unwrap();
        assert!((get(wrong).remaining_g() - left).abs() < 1e-9);
        assert!((db.usages(job).unwrap()[0].cost - grams * 0.013).abs() < 1e-9);
    }
}
