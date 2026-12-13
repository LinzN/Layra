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
//! heater is learned per material only (printer + material → material).

use crate::db::{Db, DbResult};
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
            printer_w: (self.p_n >= MIN_PRINTS && self.p_h > 0.0).then(|| self.p_wh / self.p_h),
            printer_prints: self.p_n,
            heater_w: (self.h_n >= MIN_PRINTS && self.h_h > 0.0).then(|| self.h_wh / self.h_h),
            heater_prints: self.h_n,
        }
    }
}

/// Averages per printer, per material and per printer + material.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub by_printer: BTreeMap<String, Learned>,
    pub by_material: BTreeMap<String, Learned>,
    /// Key "printer\u{1f}material".
    #[serde(skip)]
    pub by_both: BTreeMap<String, Learned>,
    /// For the UI: one row per printer + material.
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Row {
    pub printer: String,
    pub material: String,
    #[serde(flatten)]
    pub learned: Learned,
}

fn key(printer: &str, material: &str) -> String {
    format!("{printer}\u{1f}{}", material.to_uppercase())
}

impl Stats {
    pub fn from_samples(samples: &[Sample]) -> Self {
        let mut p: BTreeMap<String, Acc> = BTreeMap::new();
        let mut m: BTreeMap<String, Acc> = BTreeMap::new();
        let mut b: BTreeMap<(String, String), Acc> = BTreeMap::new();
        for s in samples {
            p.entry(s.printer.clone()).or_default().add(s);
            if !s.material.is_empty() {
                let mat = s.material.to_uppercase();
                m.entry(mat.clone()).or_default().add(s);
                b.entry((s.printer.clone(), mat)).or_default().add(s);
            }
        }
        Stats {
            by_printer: p.iter().map(|(k, a)| (k.clone(), a.learned())).collect(),
            by_material: m.iter().map(|(k, a)| (k.clone(), a.learned())).collect(),
            by_both: b.iter().map(|((pr, mat), a)| (key(pr, mat), a.learned())).collect(),
            rows: b
                .iter()
                .map(|((pr, mat), a)| Row { printer: pr.clone(), material: mat.clone(), learned: a.learned() })
                .collect(),
        }
    }

    /// Best learned printer power and chamber heater power for a print.
    /// Each value comes with a short German description of its basis.
    pub fn lookup(&self, printer: Option<&str>, material: Option<&str>) -> Guess {
        let printer = printer.map(str::trim).filter(|s| !s.is_empty());
        let material = material.map(str::trim).filter(|s| !s.is_empty()).map(str::to_uppercase);
        let mut cands: Vec<(String, &Learned)> = Vec::new();
        if let (Some(p), Some(m)) = (printer, material.as_deref()) {
            if let Some(l) = self.by_both.get(&key(p, m)) {
                cands.push((format!("{p}, {m}"), l));
            }
        }
        if let Some(m) = material.as_deref() {
            if let Some(l) = self.by_material.get(m) {
                cands.push((m.to_string(), l));
            }
        }
        if let Some(p) = printer {
            if let Some(l) = self.by_printer.get(p) {
                cands.push((p.to_string(), l));
            }
        }
        let mut g = Guess::default();
        if let Some((basis, l)) = cands.iter().find(|(_, l)| l.printer_w.is_some()) {
            g.printer_w = l.printer_w;
            g.printer_basis = format!("{basis}, {} Drucke", l.printer_prints);
        }
        // the heater depends on the material (PLA: off, ABS: hot), never on the printer alone
        let n = cands.len() - usize::from(printer.is_some() && self.by_printer.contains_key(printer.unwrap_or("")));
        if let Some((basis, l)) = cands[..n].iter().find(|(_, l)| l.heater_w.is_some()) {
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
}

/// Measured prints from the database.
pub fn samples(db: &Db) -> DbResult<Vec<Sample>> {
    let printers: BTreeMap<String, bool> =
        db.printers()?.into_iter().map(|p| (p.name.clone(), p.meter.includes_heater)).collect();
    let rows = db.measured_jobs(MIN_SECONDS, MAX_PRINTS)?;
    let materials = db.job_main_materials()?;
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
            Sample { material: materials.get(&j.id).cloned().unwrap_or_default(), printer: j.printer, hours, printer_wh, heater_wh }
        })
        .collect())
}

/// Calculator request with learned power filled in, and the result with its basis.
/// A power given in the request wins; the printer's own configured power comes next only
/// when nothing was learned.
pub fn calculate(db: &Db, req: &crate::calc::CalcRequest, settings: &crate::calc::Settings) -> crate::calc::CalcResult {
    let g = stats(db).lookup(req.printer.as_deref(), req.material.as_deref());
    let mut r = req.clone();
    let mut printer_basis = String::new();
    if r.power_w.is_none() {
        if let Some(w) = g.printer_w {
            r.power_w = Some(w);
            printer_basis = g.printer_basis.clone();
        } else if let Some(p) = req.printer.as_deref().and_then(|p| db.printer(p).ok().flatten()) {
            r.power_w = p.power_w;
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
    let shown = |b: String| match req.printer.as_deref().and_then(|p| db.printer(p).ok().flatten()) {
        Some(p) if !p.display_name.is_empty() => match b.strip_prefix(&format!("{},", p.name)) {
            Some(rest) => format!("{},{rest}", p.display_name),
            None => b,
        },
        _ => b,
    };
    res.printer_basis = shown(printer_basis);
    res.heater_basis = shown(heater_basis);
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
        Sample { printer: printer.into(), material: material.into(), hours, printer_wh: p, heater_wh: h }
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
        let g = st.lookup(Some("u1"), Some("petg"));
        // 3 × (700 − 400) Wh / 6 h = 150 W, heater 1200 Wh / 6 h = 200 W
        assert!((g.printer_w.unwrap() - 150.0).abs() < 1e-6, "{g:?}");
        assert!((g.heater_w.unwrap() - 200.0).abs() < 1e-6, "{g:?}");

        // calculator: 3 h PETG on u1 → (150 + 200) W × 3 h = 1.05 kWh
        let req = crate::calc::CalcRequest { hours: 3.0, printer: Some("u1".into()), material: Some("PETG".into()), ..Default::default() };
        let r = calculate(&db, &req, &crate::calc::Settings::default());
        assert!((r.energy_kwh - 1.05).abs() < 1e-6, "{r:?}");
        assert_eq!(r.printer_basis, "U1, PETG, 3 Drucke");
        // a heater power given by hand wins
        let r = calculate(&db, &crate::calc::CalcRequest { heater_w: Some(0.0), ..req }, &crate::calc::Settings::default());
        assert!((r.energy_kwh - 0.45).abs() < 1e-6, "{r:?}");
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
        let g = st.lookup(Some("u1"), Some("PETG"));
        assert!((g.printer_w.unwrap() - 130.0).abs() < 1e-9);
        assert!((g.heater_w.unwrap() - 200.0).abs() < 1e-9);
        assert_eq!(g.printer_basis, "u1, PETG, 3 Drucke");
        // u1 + PLA has only 2 prints → material over all printers: 750 Wh / 6 h = 125 W
        let g = st.lookup(Some("u1"), Some("pla"));
        assert!((g.printer_w.unwrap() - 125.0).abs() < 1e-9);
        assert_eq!(g.printer_basis, "PLA, 3 Drucke");
        // heater for PLA: only one measured print → nothing learned (not the printer's average)
        assert_eq!(g.heater_w, None);
        // unknown everything → nothing learned
        assert_eq!(st.lookup(Some("x"), Some("ABS")), Guess::default());
        assert_eq!(st.lookup(None, None), Guess::default());
    }
}
