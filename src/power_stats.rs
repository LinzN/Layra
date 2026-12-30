//! Learned power draw from earlier prints.
//!
//! Prints whose energy was measured (power meter of the printer and/or own meter of the
//! chamber heater) tell how much power a printer really draws with a material. The
//! material decides the temperatures (nozzle, bed, chamber), so the average power per
//! printer and material is a good guess for the next print, only the print time differs.
//! The calculator and the shop estimate use it instead of the configured power.
//!
//! Averages are weighted by print time (total Wh ÷ total hours). Fallback order:
//! printer + material → material (all printers) → printer → configured power. The chamber
//! heater is learned per material only (printer + material → material); until then a material
//! that needs it (ABS, ASA) counts with the heater's rated power.

use crate::db::{Db, DbResult, Printer};
use serde::Serialize;
use std::collections::BTreeMap;

/// Fewer measured prints than this are not trusted.
pub const MIN_PRINTS: usize = 3;
/// Shorter prints are skipped (heat-up dominates them).
const MIN_SECONDS: f64 = 900.0;
/// Only the most recent prints count, so changes (new hotend, enclosure) are learned.
const MAX_PRINTS: usize = 500;

/// One finished print with measured energy.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub printer: String,
    /// Material with the most grams in this print (empty = unknown).
    pub material: String,
    pub hours: f64,
    /// Energy of the printer alone (heater already subtracted), `None` = not measured.
    pub printer_wh: Option<f64>,
    /// Energy of the chamber heater, `None` = not measured (estimate or no heater meter).
    pub heater_wh: Option<f64>,
    /// Printed with the active cover.
    pub cover: bool,
}

/// Learned average for one group.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Learned {
    /// Average printer power in W (`None` = too few measured prints).
    pub printer_w: Option<f64>,
    pub printer_prints: usize,
    /// Average chamber heater power in W over the whole print (0 = heater was off).
    pub heater_w: Option<f64>,
    pub heater_prints: usize,
}

#[derive(Default)]
struct Acc {
    p_wh: f64,
    p_h: f64,
    p_n: usize,
    h_wh: f64,
    h_h: f64,
    h_n: usize,
}

impl Acc {
    fn add(&mut self, s: &Sample) {
        if let Some(wh) = s.printer_wh {
            self.p_wh += wh;
            self.p_h += s.hours;
            self.p_n += 1;
        }
        if let Some(wh) = s.heater_wh {
            self.h_wh += wh;
            self.h_h += s.hours;
            self.h_n += 1;
        }
    }

    fn learned(&self) -> Learned {
        Learned {
            printer_w: (self.p_n >= MIN_PRINTS && self.p_h > 0.0).then_some(self.p_wh / self.p_h),
            printer_prints: self.p_n,
            heater_w: (self.h_n >= MIN_PRINTS && self.h_h > 0.0).then_some(self.h_wh / self.h_h),
            heater_prints: self.h_n,
        }
    }
}

/// Group of prints: printer, material and active cover, each `None` = any.
type Key = (Option<String>, Option<String>, Option<bool>);

/// Averages per printer, material and cover, and their combinations.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    #[serde(skip)]
    groups: BTreeMap<Key, Learned>,
    /// For the UI: one row per printer + material + cover.
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Row {
    pub printer: String,
    /// Empty = all materials.
    pub material: String,
    pub cover: bool,
    #[serde(flatten)]
    pub learned: Learned,
}

impl Stats {
    pub fn from_samples(samples: &[Sample]) -> Self {
        let mut acc: BTreeMap<Key, Acc> = BTreeMap::new();
        for s in samples {
            let mat = (!s.material.is_empty()).then(|| s.material.to_uppercase());
            // every sample counts for each combination of "this value" and "any"
            for p in [Some(s.printer.clone()), None] {
                for m in [mat.clone(), None].into_iter().collect::<std::collections::BTreeSet<_>>() {
                    for c in [Some(s.cover), None] {
                        acc.entry((p.clone(), m.clone(), c)).or_default().add(s);
                    }
                }
            }
        }
        let rows = acc
            .iter()
            // per printer + material + cover, and per printer + cover over all materials
            .filter_map(|((p, m, c), a)| {
                Some(Row { printer: p.clone()?, material: m.clone().unwrap_or_default(), cover: (*c)?, learned: a.learned() })
            })
            .collect();
        Stats { groups: acc.iter().map(|(k, a)| (k.clone(), a.learned())).collect(), rows }
    }

    /// Best learned printer power and chamber heater power for a print.
    /// `cover`: printed with the active cover (`None` = any). Each value comes with a
    /// short German description of its basis.
    pub fn lookup(&self, printer: Option<&str>, material: Option<&str>, cover: Option<bool>) -> Guess {
        let printer = printer.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let material = material.map(str::trim).filter(|s| !s.is_empty()).map(str::to_uppercase);
        let suffix = match cover {
            Some(true) => ", mit Cover",
            Some(false) => "",
            None => "",
        };
        // (key, description, usable for the heater)
        let mut order: Vec<(Key, String, bool)> = Vec::new();
        if let (Some(p), Some(m)) = (&printer, &material) {
            order.push(((Some(p.clone()), Some(m.clone()), cover), format!("{p}, {m}{suffix}"), true));
        }
        if let Some(m) = &material {
            order.push(((None, Some(m.clone()), cover), format!("{m}{suffix}"), true));
        }
        if let Some(p) = &printer {
            // the heater depends on the material (PLA: off, ABS: hot), never on the printer alone
            order.push(((Some(p.clone()), None, cover), format!("{p}{suffix}"), false));
        }
        let mut g = Guess::default();
        if let Some((l, basis)) = order.iter().find_map(|(k, b, _)| self.groups.get(k).filter(|l| l.printer_w.is_some()).map(|l| (l, b))) {
            g.printer_w = l.printer_w;
            g.printer_basis = format!("{basis}, {} Drucke", l.printer_prints);
        }
        // the heater barely depends on the cover: without data for this cover setting, take any
        let mut heater_order: Vec<(Key, String)> = order.iter().filter(|(_, _, h)| *h).map(|(k, b, _)| (k.clone(), b.clone())).collect();
        if cover.is_some() {
            let any: Vec<(Key, String)> = heater_order
                .iter()
                .map(|((p, m, _), b)| ((p.clone(), m.clone(), None), b.trim_end_matches(suffix).to_string()))
                .collect();
            heater_order.extend(any);
        }
        if let Some((l, basis)) =
            heater_order.iter().find_map(|(k, b)| self.groups.get(k).filter(|l| l.heater_w.is_some()).map(|l| (l, b)))
        {
            g.heater_w = l.heater_w;
            g.heater_basis = format!("{basis}, {} Drucke", l.heater_prints);
        }
        g
    }
}

/// Learned values for one print (`None` = keep the configured value).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guess {
    pub printer_w: Option<f64>,
    pub printer_basis: String,
    pub heater_w: Option<f64>,
    pub heater_basis: String,
    /// The material needs the heater, but nothing is learned and no rated power is set.
    pub heater_missing: bool,
}

/// Materials of a list of prints.
pub struct Materials {
    spools: BTreeMap<i64, String>,
    known: Vec<String>,
}

impl Materials {
    pub fn of_jobs(db: &Db, ids: impl IntoIterator<Item = i64>) -> DbResult<Self> {
        let known = db.materials()?.into_iter().map(|m| m.name.to_uppercase()).collect();
        Ok(Self { spools: db.job_main_materials(ids)?, known })
    }

    /// From the spool, else what the printer `reported`, else the file name ("Box_PLA_34m.gcode"),
    /// empty if nobody knows.
    pub fn of(&self, id: i64, reported: &str, filename: &str) -> String {
        let spool = self.spools.get(&id).cloned();
        spool.or_else(|| (!reported.is_empty()).then(|| reported.to_string())).or_else(|| material_from_name(filename, &self.known)).unwrap_or_default()
    }
}

/// Measured prints from the database.
pub fn samples(db: &Db) -> DbResult<Vec<Sample>> {
    let printers: BTreeMap<String, bool> =
        db.printers()?.into_iter().map(|p| (p.name.clone(), p.meter.includes_heater)).collect();
    let rows = db.measured_jobs(MIN_SECONDS, MAX_PRINTS)?;
    let materials = Materials::of_jobs(db, rows.iter().map(|j| j.id))?;
    Ok(rows
        .into_iter()
        .map(|j| {
            let hours = j.seconds / 3600.0;
            let includes = printers.get(&j.printer).copied().unwrap_or(false);
            let heater_wh = j.heater_measured.then_some(j.heater_wh);
            // a shared plug measures the heater too: only a measured heater can be taken off
            let printer_wh = match j.meter_wh {
                Some(m) if includes => heater_wh.map(|h| (m - h).max(0.0)),
                m => m,
            };
            Sample {
                material: materials.of(j.id, &j.material, &j.filename),
                printer: j.printer,
                hours,
                printer_wh,
                heater_wh,
                cover: j.cover,
            }
        })
        .collect())
}

/// Material named in a file name like `Platte_PLA_4h18m.gcode` (whole words only;
/// the longest match wins, so "PLA+" or "PETG-CF" beat "PLA" and "PETG").
pub fn material_from_name(filename: &str, known: &[String]) -> Option<String> {
    let words: Vec<String> = filename
        .rsplit_once('.')
        .map_or(filename, |(stem, _)| stem)
        .split(['_', ' ', '.'])
        .map(|w| w.to_uppercase())
        .collect();
    let mut found: Option<&String> = None;
    for m in known {
        let hit = words.iter().any(|w| w == m || w.starts_with(&format!("{m}-")));
        if hit && found.is_none_or(|f| m.len() > f.len()) {
            found = Some(m);
        }
    }
    found.cloned()
}

/// Highest rated power of the chamber heaters: on the given printer, else on any.
fn rated_heater(db: &Db, printer: Option<&Printer>) -> DbResult<Option<f64>> {
    let rated = |p: &Printer| p.heater_w.filter(|w| *w > 0.0);
    Ok(match printer {
        Some(p) => rated(p),
        None => db.printers()?.iter().filter_map(rated).max_by(f64::total_cmp),
    })
}

/// Learned values for a print. While nothing is learned about the heater, a material that
/// needs it counts with the rated power.
pub fn guess(db: &Db, printer: Option<&str>, material: Option<&str>, cover: Option<bool>) -> Guess {
    let mut g = stats(db).lookup(printer, material, cover);
    let Some(m) = material.map(str::trim).filter(|m| !m.is_empty() && g.heater_w.is_none()) else { return g };
    let known = printer.and_then(|p| db.printer(p).ok().flatten());
    match db.needs_heater(m).and_then(|needed| Ok((needed, rated_heater(db, known.as_ref())?))) {
        Ok((true, Some(w))) => {
            g.heater_w = Some(w);
            g.heater_basis = format!("Nennleistung, für {m} noch nichts gelernt");
        }
        Ok((true, None)) => g.heater_missing = true,
        Ok((false, _)) => {}
        Err(e) => tracing::error!("chamber heater: {e}"),
    }
    g
}

/// Materials on the shelf that need the heater while nobody knows its power.
pub fn heater_gaps(db: &Db) -> DbResult<Vec<String>> {
    if db.printers()?.is_empty() || rated_heater(db, None)?.is_some() {
        return Ok(Vec::new());
    }
    let mut seen: Vec<String> = Vec::new();
    let mut found = Vec::new();
    for s in db.spools(false)?.into_iter().filter(|s| s.remaining_g() > 0.0) {
        if seen.iter().any(|m| m.eq_ignore_ascii_case(&s.material)) {
            continue;
        }
        if db.needs_heater(&s.material)? {
            found.push(s.material.clone());
        }
        seen.push(s.material);
    }
    if !found.is_empty() {
        let st = stats(db);
        found.retain(|m| st.lookup(None, Some(m), None).heater_w.is_none());
    }
    Ok(found)
}

/// Calculator request with learned power filled in, and the result with its basis.
/// A power given in the request wins; the printer's own configured power comes next only
/// when nothing was learned.
pub fn calculate(db: &Db, req: &crate::calc::CalcRequest, settings: &crate::calc::Settings) -> crate::calc::CalcResult {
    let printer = req.printer.as_deref().and_then(|p| db.printer(p).ok().flatten());
    // with a printer chosen and no answer, its current cover setting counts
    let cover = req.cover.or(printer.as_ref().map(|p| p.cover));
    let g = guess(db, req.printer.as_deref(), req.material.as_deref(), cover);
    let mut r = req.clone();
    let mut printer_basis = String::new();
    if r.power_w.is_none() {
        if let Some(w) = g.printer_w {
            r.power_w = Some(w);
            printer_basis = g.printer_basis.clone();
        } else if let Some(p) = &printer {
            // configured power plus the cover's extra power
            let cover_w = if cover == Some(true) { p.cover_w.unwrap_or(0.0) } else { 0.0 };
            r.power_w = Some(p.power_w.unwrap_or(settings.default_power_w) + cover_w);
            if cover_w > 0.0 {
                printer_basis = format!("Einstellungen + Cover {cover_w:.0} W");
            }
        }
    }
    let mut heater_basis = String::new();
    if r.heater_w.is_none() {
        r.learned_heater_w = g.heater_w;
        if g.heater_w.is_some() {
            heater_basis = g.heater_basis.clone();
        }
    }
    let mut res = crate::calc::calculate(&r, settings);
    // show the printer's display name instead of its topic name
    let shown = |b: String| match printer.clone() {
        Some(p) if !p.display_name.is_empty() => match b.strip_prefix(&format!("{},", p.name)) {
            Some(rest) => format!("{},{rest}", p.display_name),
            None => b,
        },
        _ => b,
    };
    res.printer_basis = shown(printer_basis);
    res.heater_basis = shown(heater_basis);
    res.heater_missing = req.heater_w.is_none() && g.heater_missing;
    res
}

pub fn stats(db: &Db) -> Stats {
    match samples(db) {
        Ok(s) => Stats::from_samples(&s),
        Err(e) => {
            tracing::error!("power stats: {e}");
            Stats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(printer: &str, material: &str, hours: f64, p: Option<f64>, h: Option<f64>) -> Sample {
        Sample { printer: printer.into(), material: material.into(), hours, printer_wh: p, heater_wh: h, cover: false }
    }

    #[test]
    fn learned_from_database() {
        use crate::db::{MeterConfig, SpoolInput};
        let db = Db::open_memory();
        let meter = |t: &str| MeterConfig { topic: t.into(), energy_unit: "Wh".into(), ..MeterConfig::default() };
        // shared plug for the printer ("inkl. Heizung") plus an own heater meter
        let shared = MeterConfig { includes_heater: true, ..meter("plug") };
        db.update_printer("u1", "U1", Some(150.0), Some(300.0), &shared, &meter("panda")).unwrap();
        let petg = db.create_spools(&SpoolInput { material: "PETG".into(), initial_g: 1000.0, price: 20.0, ..SpoolInput::default() }).unwrap()[0];
        for _ in 0..3 {
            let id = db.create_job("u1", "box.gcode", Some(0)).unwrap();
            db.add_usage(id, 0, Some(petg), 5000.0).unwrap();
            db.update_job_progress(id, 5000.0, 7200.0, Some(0)).unwrap();
            db.add_meter_energy(id, 700.0).unwrap(); // printer + heater
            db.add_heater_meter_energy(id, 400.0).unwrap();
            db.finish_job(id, "finished").unwrap();
        }
        // a short print and a running one do not count
        let id = db.create_job("u1", "tiny.gcode", Some(0)).unwrap();
        db.update_job_progress(id, 0.0, 300.0, Some(0)).unwrap();
        db.add_meter_energy(id, 50.0).unwrap();
        db.finish_job(id, "finished").unwrap();
        let st = stats(&db);
        let g = st.lookup(Some("u1"), Some("petg"), None);
        // 3 × (700 − 400) Wh / 6 h = 150 W, heater 1200 Wh / 6 h = 200 W
        assert!((g.printer_w.unwrap() - 150.0).abs() < 1e-6, "{g:?}");
        assert!((g.heater_w.unwrap() - 200.0).abs() < 1e-6, "{g:?}");

        // calculator: 3 h PETG on u1 → (150 + 200) W × 3 h = 1.05 kWh
        let req = crate::calc::CalcRequest { hours: 3.0, printer: Some("u1".into()), material: Some("PETG".into()), ..Default::default() };
        let r = calculate(&db, &req, &crate::calc::Settings::default());
        assert!((r.energy_kwh - 1.05).abs() < 1e-6, "{r:?}");
        assert_eq!(r.printer_basis, "U1, PETG, 3 Drucke");
        // archived and private prints still count, and their filament stays booked
        let used = db.spools(true).unwrap()[0].used_g;
        let ids: Vec<i64> = db.jobs(10).unwrap().iter().map(|j| j.id).collect();
        db.set_jobs_archived(&ids, true).unwrap();
        crate::article_prints::set_private(&db, &ids, true).unwrap();
        assert_eq!(calculate(&db, &req, &crate::calc::Settings::default()).printer_basis, "U1, PETG, 3 Drucke");
        assert!((calculate(&db, &req, &crate::calc::Settings::default()).energy_kwh - 1.05).abs() < 1e-6);
        assert_eq!(db.spools(true).unwrap()[0].used_g, used);
        // a heater power given by hand wins
        let r = calculate(&db, &crate::calc::CalcRequest { heater_w: Some(0.0), ..req }, &crate::calc::Settings::default());
        assert!((r.energy_kwh - 0.45).abs() < 1e-6, "{r:?}");
    }

    #[test]
    fn rated_heater_until_learned() {
        use crate::db::{MeterConfig, SpoolInput};
        let db = Db::open_memory();
        let panda = MeterConfig { topic: "panda".into(), energy_unit: "Wh".into(), ..MeterConfig::default() };
        let set = |w: Option<f64>| db.update_printer("u1", "U1", Some(100.0), w, &MeterConfig::default(), &panda).unwrap();
        let calc = |material: &str, heater_w: Option<f64>| {
            let req = crate::calc::CalcRequest { hours: 1.0, material: Some(material.into()), heater_w, ..Default::default() };
            calculate(&db, &req, &crate::calc::Settings::default())
        };
        set(None);
        db.create_spools(&SpoolInput { material: "asa".into(), initial_g: 1000.0, ..SpoolInput::default() }).unwrap();
        // needed, but nobody knows the power
        let r = calc("ASA", None);
        assert!(r.heater_missing && r.heater_w == 0.0, "{r:?}");
        assert!(!calc("ASA", Some(0.0)).heater_missing && !calc("PLA", None).heater_missing);
        assert_eq!(heater_gaps(&db).unwrap(), ["asa"]);
        set(Some(300.0));
        assert!(heater_gaps(&db).unwrap().is_empty());
        for m in ["ABS", "asa", "ABS+", "PC-ABS"] {
            let r = calc(m, None);
            assert_eq!((r.heater_w, r.heater_missing), (300.0, false), "{m}");
        }
        assert_eq!((calc("PLA", None).heater_w, calc("ABS", Some(50.0)).heater_w), (0.0, 50.0));
        // a printer without a heater
        db.update_printer("m5", "M5", None, None, &MeterConfig::default(), &MeterConfig::default()).unwrap();
        assert!(guess(&db, Some("m5"), Some("ABS"), None).heater_missing);
        // set per material, saving only the density keeps it
        db.upsert_material("PC", 1.2, Some(true)).unwrap();
        db.upsert_material("abs", 1.04, Some(false)).unwrap();
        db.upsert_material("PC", 1.21, None).unwrap();
        assert_eq!((calc("PC", None).heater_w, calc("ABS", None).heater_w), (300.0, 0.0));
        // from the third measured print on only the learned value counts
        for n in 1..=3 {
            assert_eq!(calc("ASA", None).heater_w, 300.0, "{n}");
            let id = db.create_job("u1", "box_ASA_1h.gcode", Some(0)).unwrap();
            db.update_job_progress(id, 0.0, 3600.0, Some(0)).unwrap();
            db.add_heater_meter_energy(id, 120.0).unwrap();
            db.finish_job(id, "finished").unwrap();
        }
        let r = calc("ASA", None);
        assert!((r.heater_w - 120.0).abs() < 1e-9, "{r:?}");
        assert_eq!(r.heater_basis, "ASA, 3 Drucke");
        set(None);
        assert!(heater_gaps(&db).unwrap().is_empty());
    }

    #[test]
    fn cover_is_learned_separately() {
        let db = Db::open_memory();
        db.update_printer("u1", "U1", Some(150.0), None, &Default::default(), &Default::default()).unwrap();
        let wh = |id: i64, w: f64| {
            db.update_job_progress(id, 0.0, 3600.0, Some(0)).unwrap();
            db.add_meter_energy(id, w).unwrap();
            db.finish_job(id, "finished").unwrap();
        };
        for _ in 0..3 {
            let id = db.create_job("u1", "a.gcode", Some(0)).unwrap();
            wh(id, 120.0);
        }
        db.set_printer_cover("u1", true, Some(40.0)).unwrap();
        let id = db.create_job("u1", "b.gcode", Some(0)).unwrap();
        assert!(db.job(id).unwrap().unwrap().cover, "new jobs take the printer's cover");
        wh(id, 170.0);
        let st = stats(&db);
        assert!((st.lookup(Some("u1"), None, Some(false)).printer_w.unwrap() - 120.0).abs() < 1e-9);
        // with cover: only one print yet → nothing learned, the calculator adds the cover power
        assert_eq!(st.lookup(Some("u1"), None, Some(true)).printer_w, None);
        let req = crate::calc::CalcRequest { hours: 1.0, printer: Some("u1".into()), ..Default::default() };
        let r = calculate(&db, &req, &crate::calc::Settings::default());
        assert!((r.printer_w - 190.0).abs() < 1e-9, "{r:?}");
        assert_eq!(r.printer_basis, "Einstellungen + Cover 40 W");
        let r = calculate(&db, &crate::calc::CalcRequest { cover: Some(false), ..req }, &crate::calc::Settings::default());
        assert!((r.printer_w - 120.0).abs() < 1e-9, "{r:?}");
        assert_eq!(r.printer_basis, "U1, 3 Drucke");
    }

    #[test]
    fn material_in_file_names() {
        let known: Vec<String> = ["PLA", "PLA+", "PETG", "TPU"].iter().map(|s| s.to_string()).collect();
        assert_eq!(material_from_name("Platte_PLA_4h18m.gcode", &known).as_deref(), Some("PLA"));
        assert_eq!(material_from_name("sh2_PETG_3h10m.gcode", &known).as_deref(), Some("PETG"));
        assert_eq!(material_from_name("halter_pla+_1h.3mf", &known).as_deref(), Some("PLA+"));
        assert_eq!(material_from_name("Cereal Dry Box for round.gcode", &known), None);
        assert_eq!(material_from_name("Gemini_Generatemaqdnh.gcode", &known), None);
    }

    #[test]
    fn prints_without_spool_still_count() {
        let db = Db::open_memory();
        db.update_printer("u1", "U1", None, None, &Default::default(), &Default::default()).unwrap();
        for name in ["Box_PLA_1h.gcode", "Platte_PLA_2h.gcode", "Cereal Box.gcode"] {
            let id = db.create_job("u1", name, Some(0)).unwrap();
            db.add_usage(id, 0, None, 1000.0).unwrap();
            db.update_job_progress(id, 1000.0, 3600.0, Some(0)).unwrap();
            db.add_meter_energy(id, 90.0).unwrap();
            db.finish_job(id, "finished").unwrap();
        }
        let st = stats(&db);
        // the printer's average counts all three, PLA only the two named ones
        assert!((st.lookup(Some("u1"), Some("PETG"), None).printer_w.unwrap() - 90.0).abs() < 1e-9);
        assert!(st.rows.iter().any(|r| r.printer == "u1" && r.material.is_empty() && r.learned.printer_prints == 3));
        assert!(st.rows.iter().any(|r| r.material == "PLA" && r.learned.printer_prints == 2));
    }

    #[test]
    fn averages_and_fallbacks() {
        let samples = vec![
            s("u1", "PETG", 2.0, Some(260.0), Some(400.0)),
            s("u1", "PETG", 4.0, Some(520.0), Some(800.0)),
            s("u1", "petg", 1.0, Some(130.0), Some(200.0)),
            s("u1", "PLA", 2.0, Some(200.0), Some(0.0)),
            s("u1", "PLA", 1.0, Some(100.0), None),
            s("m5", "PLA", 3.0, Some(450.0), None),
        ];
        let st = Stats::from_samples(&samples);
        // printer + material, weighted by time: 910 Wh / 7 h = 130 W, heater 1400 / 7 = 200 W
        let g = st.lookup(Some("u1"), Some("PETG"), None);
        assert!((g.printer_w.unwrap() - 130.0).abs() < 1e-9);
        assert!((g.heater_w.unwrap() - 200.0).abs() < 1e-9);
        assert_eq!(g.printer_basis, "u1, PETG, 3 Drucke");
        // u1 + PLA has only 2 prints → material over all printers: 750 Wh / 6 h = 125 W
        let g = st.lookup(Some("u1"), Some("pla"), None);
        assert!((g.printer_w.unwrap() - 125.0).abs() < 1e-9);
        assert_eq!(g.printer_basis, "PLA, 3 Drucke");
        // heater for PLA: only one measured print → nothing learned (not the printer's average)
        assert_eq!(g.heater_w, None);
        // unknown everything → nothing learned
        assert_eq!(st.lookup(Some("x"), Some("ABS"), None), Guess::default());
        assert_eq!(st.lookup(None, None, None), Guess::default());
    }
}
