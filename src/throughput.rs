//! Learned print throughput (grams per hour) for the shop's print time estimate.
//!
//! The shop guesses the print time as grams ÷ throughput. How much a printer gets done depends
//! mostly on the layer height and the material, so every finished print is compared with the value
//! set by hand for the quality with its layer height: 28 g/h where 14 were expected is a factor of
//! two. The factor for a quality and a material comes from the first group with enough prints:
//!
//! 1. this material and this layer height,
//! 2. this material,
//! 3. this layer height,
//! 4. all prints.
//!
//! So a quality only keeps the ratio to the others that was set by hand until there are prints with
//! its own layer height. A print whose layer height nobody knows counts as "standard", as long as
//! there are not enough others.
//!
//! Only finished prints count (cancelled ones stop early), at least 30 minutes and
//! 20 g (the first layer dominates small prints), and with at most one toolhead doing real work
//! (tool changes of multi-color prints cost time without grams).

use crate::db::{Db, DbResult};
use crate::shop::{Quality, ShopSettings};
use crate::sql::params;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Layer height of a print, 0 = not known.
pub const MIGRATIONS: &[(&str, &str, &str)] = &[("jobs", "layer_mm", "REAL NOT NULL DEFAULT 0")];

/// Fewer prints than this are not trusted.
pub const MIN_PRINTS: usize = 3;
const MIN_SECONDS: f64 = 1800.0;
const MIN_GRAMS: f64 = 20.0;
/// A second toolhead with this share of the grams makes a print multi-color.
const MULTI_COLOR_SHARE: f64 = 0.1;
/// Only the latest prints of a group count, so a new slicer profile is learned soon.
const MAX_PRINTS: usize = 50;
/// Only the latest prints are looked at.
const NEWEST: i64 = 1000;
/// Layer heights that differ by less (mm) are the same quality.
const SAME_LAYER: f64 = 0.021;
/// Most g/h of materials that melt or feed slowly: the slicer profiles limit their flow (TPU to
/// about 3 mm³/s, ABS and ASA to 8), whatever other materials reach.
const SLOW: [(&str, f64); 4] = [("TPU", 14.0), ("TPE", 14.0), ("ABS", 26.0), ("ASA", 26.0)];

/// One finished print.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Print {
    /// Without heating up and pauses, as the printer counts it.
    pub seconds: f64,
    pub grams_per_toolhead: Vec<f64>,
    /// Empty = not known.
    pub material: String,
    /// 0 = not known.
    pub layer_mm: f64,
}

impl Print {
    fn grams(&self) -> f64 {
        self.grams_per_toolhead.iter().sum()
    }

    fn usable(&self) -> bool {
        let total = self.grams();
        let busy = self.grams_per_toolhead.iter().filter(|g| **g >= total * MULTI_COLOR_SHARE).count();
        self.seconds >= MIN_SECONDS && total >= MIN_GRAMS && busy <= 1
    }
}

/// Throughput of a quality with a material.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Speed {
    pub g_h: f64,
    /// How many prints it was learned from, 0 = set by hand.
    pub prints: usize,
    /// They had this material and this layer height, else it is worked out from others.
    pub exact: bool,
}

/// What the values set by hand say for a layer height: the closest quality ("standard" first), in
/// proportion to the height of the layer. A height nobody knows counts as "standard".
fn by_hand(shop: &ShopSettings, layer_mm: f64) -> Option<f64> {
    let mut all = shop.qualities.iter().filter(|q| q.key.eq_ignore_ascii_case("standard")).chain(&shop.qualities);
    if layer_mm <= 0.0 {
        return all.next().map(|q| q.speed_g_h);
    }
    let off = |q: &Quality| (q.layer_mm - layer_mm).abs();
    all.filter(|q| q.layer_mm > 0.0).min_by(|a, b| off(a).total_cmp(&off(b))).map(|q| q.speed_g_h * layer_mm / q.layer_mm)
}

/// Throughput that applies to a quality with a material: learned if the quality has "learn" on
/// and there are enough prints, else the value set by hand.
pub fn speed(shop: &ShopSettings, prints: &[Print], q: &Quality, material: &str) -> Speed {
    if !q.learn {
        return Speed { g_h: q.speed_g_h, prints: 0, exact: false };
    }
    let own = |p: &Print| p.material.eq_ignore_ascii_case(material.trim());
    let known = |p: &Print| p.layer_mm > 0.0;
    let layer = |p: &Print| known(p) && (p.layer_mm - q.layer_mm).abs() < SAME_LAYER;
    let groups: [&dyn Fn(&Print) -> bool; 6] =
        [&|p| own(p) && layer(p), &|p| own(p) && known(p), &own, &layer, &known, &|_| true];
    let learned = groups.iter().position(|group| prints.iter().filter(|p| p.usable() && group(p)).nth(MIN_PRINTS - 1).is_some());
    let mut s = Speed { g_h: q.speed_g_h, prints: 0, exact: learned == Some(0) };
    if let Some(group) = learned {
        let (mut expected, mut real) = (0.0, 0.0);
        for p in prints.iter().filter(|p| p.usable() && groups[group](p)).take(MAX_PRINTS) {
            expected += p.grams() / by_hand(shop, p.layer_mm).unwrap_or(q.speed_g_h);
            real += p.seconds / 3600.0;
            s.prints += 1;
        }
        s.g_h *= expected / real;
    }
    if learned.is_none_or(|group| group > 2) {
        let name = material.trim().to_uppercase();
        let most = SLOW.iter().find(|(m, _)| name.starts_with(m)).map_or(f64::INFINITY, |(_, g_h)| *g_h);
        s.g_h = s.g_h.min(most);
    }
    s
}

/// Shop settings with the throughput that applies to a material, for the estimate.
pub fn apply(shop: &ShopSettings, prints: &[Print], material: &str) -> ShopSettings {
    let mut s = shop.clone();
    for q in &mut s.qualities {
        q.speed_g_h = speed(shop, prints, q, material).g_h;
    }
    s
}

/// What Layra has learned, for the settings.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Overview {
    /// Per material the throughput of each quality.
    pub materials: Vec<Row>,
    /// Prints to learn from, and how many of them have no known layer height.
    pub prints: usize,
    pub without_layer: usize,
    pub min_prints: usize,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Row {
    pub material: String,
    pub qualities: BTreeMap<String, Speed>,
}

/// The throughput of all qualities for these materials and those that were printed.
pub fn overview(shop: &ShopSettings, prints: &[Print], materials: Vec<String>) -> Overview {
    let used: Vec<&Print> = prints.iter().filter(|p| p.usable()).collect();
    let mut names = materials;
    names.extend(used.iter().map(|p| p.material.clone()).filter(|m| !m.is_empty()));
    names.sort_by_key(|m| m.to_uppercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let row = |material: String| Row {
        qualities: shop.qualities.iter().map(|q| (q.key.clone(), speed(shop, prints, q, &material))).collect(),
        material,
    };
    Overview {
        materials: names.into_iter().map(row).collect(),
        prints: used.len(),
        without_layer: used.iter().filter(|p| p.layer_mm <= 0.0).count(),
        min_prints: MIN_PRINTS,
    }
}

/// Finished prints to learn from; without them the values set by hand apply.
pub fn prints(db: &Db) -> Vec<Print> {
    db.finished_prints().unwrap_or_else(|e| {
        tracing::error!("throughput: {e}");
        Vec::new()
    })
}

/// Layer height named in a file name like `Box_0.4n_0.2mm_PLA_MK4S_1h.gcode`.
fn layer_from_name(filename: &str) -> Option<f64> {
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let height = |w: &str| w.strip_suffix("mm")?.replace(',', ".").parse::<f64>().ok();
    stem.split(['_', ' ']).filter_map(height).find(|mm| (0.04..=0.4).contains(mm))
}

impl Db {
    pub fn set_job_layer(&self, id: i64, layer_mm: f64) -> DbResult<()> {
        self.c().execute("UPDATE jobs SET layer_mm = ?2 WHERE id = ?1", params![id, layer_mm]).map_err(err)?;
        Ok(())
    }

    /// The latest finished, tracked prints that took long enough, newest first.
    fn finished_prints(&self) -> DbResult<Vec<Print>> {
        let rows = self
            .c()
            .query_all(
                "SELECT j.id, j.print_duration, j.layer_mm, j.material, j.filename, u.toolhead, SUM(u.grams)
                 FROM (SELECT id, print_duration, layer_mm, material, filename FROM jobs
                       WHERE status = 'finished' AND manual = 0 AND print_duration >= ?1 ORDER BY id DESC LIMIT ?2) j
                 JOIN job_usage u ON u.job_id = j.id
                 GROUP BY j.id, j.print_duration, j.layer_mm, j.material, j.filename, u.toolhead ORDER BY j.id DESC, u.toolhead",
                params![MIN_SECONDS, NEWEST],
            )
            .map_err(err)?;
        // material as the printer reported it, and the file
        let mut out: Vec<(i64, String, Print)> = Vec::new();
        for r in rows {
            let id: i64 = r.get(0).map_err(err)?;
            let grams: f64 = r.get(6).map_err(err)?;
            match out.last_mut() {
                Some((last, _, p)) if *last == id => p.grams_per_toolhead.push(grams),
                _ => {
                    let (seconds, layer_mm) = (r.get(1).map_err(err)?, r.get(2).map_err(err)?);
                    let print = Print { seconds, grams_per_toolhead: vec![grams], material: r.get(3).map_err(err)?, layer_mm };
                    out.push((id, r.get(4).map_err(err)?, print));
                }
            }
        }
        let materials = crate::power_stats::Materials::of_jobs(self, out.iter().map(|(id, ..)| *id))?;
        // another print of the same file has the same layers
        let files: HashMap<String, f64> = out.iter().filter(|(_, _, p)| p.layer_mm > 0.0).map(|(_, f, p)| (f.clone(), p.layer_mm)).collect();
        Ok(out
            .into_iter()
            .map(|(id, file, mut p)| {
                p.material = materials.of(id, &p.material, &file);
                if p.layer_mm <= 0.0 {
                    p.layer_mm = files.get(&file).copied().or_else(|| layer_from_name(&file)).unwrap_or(0.0);
                }
                p
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A print of one color: what it weighs and how many grams it made per hour.
    fn p(material: &str, layer_mm: f64, grams: f64, g_h: f64) -> Print {
        Print { seconds: grams / g_h * 3600.0, grams_per_toolhead: vec![grams], material: material.into(), layer_mm }
    }

    fn of(prints: &[Print], quality: &str, material: &str) -> (f64, usize, bool) {
        let shop = ShopSettings::default();
        let s = speed(&shop, prints, shop.qualities.iter().find(|q| q.key == quality).unwrap(), material);
        ((s.g_h * 10.0).round() / 10.0, s.prints, s.exact)
    }

    #[test]
    fn learns_from_usable_prints_only() {
        let print = |min: f64, g: &[f64]| Print { seconds: min * 60.0, grams_per_toolhead: g.to_vec(), ..Default::default() };
        let mut prints = vec![
            print(250.0, &[125.0]),
            print(258.0, &[57.0, 31.0]), // two colors → skipped
            print(10.0, &[5.0]),         // too short
            print(37.0, &[13.0]),        // too few grams
            print(136.0, &[66.0, 1.0]),  // 1 g on a second head is no color change
        ];
        assert_eq!(of(&prints, "standard", "PLA"), (14.0, 0, false), "too few usable prints");
        prints.push(print(208.0, &[95.0]));
        let g_h: f64 = (125.0 + 67.0 + 95.0) / ((250.0 + 136.0 + 208.0) / 60.0);
        assert_eq!(of(&prints, "standard", "PLA"), ((g_h * 10.0).round() / 10.0, 3, false));
    }

    #[test]
    fn material_and_layer_height_count() {
        // nobody knows the layer height: all count as standard, the qualities keep their ratio
        let mut prints = vec![p("PLA", 0.0, 50.0, 28.0); 3];
        assert_eq!(of(&prints, "standard", "PLA"), (28.0, 3, false));
        assert_eq!(of(&prints, "fine", "PLA"), (16.0, 3, false)); // 28 × 8 / 14
        assert_eq!(of(&prints, "fine", "PETG"), (16.0, 3, false), "nothing better for PETG");
        // with a few fine prints the real value counts, and standard no longer learns from them
        prints.extend(vec![p("PLA", 0.12, 50.0, 10.0); 3]);
        assert_eq!(of(&prints, "fine", "pla "), (10.0, 3, true));
        assert_eq!(of(&prints, "fine", "PETG"), (10.0, 3, false));
        prints.extend(vec![p("PLA", 0.2, 50.0, 35.0); 3]);
        assert_eq!((of(&prints, "standard", "PLA"), of(&prints, "strong", "PLA")), ((35.0, 3, true), (30.0, 3, true)));
        // another material gets its own values
        prints.extend(vec![p("PETG", 0.2, 50.0, 21.0); 3]);
        assert_eq!((of(&prints, "standard", "PETG"), of(&prints, "standard", "PLA")), ((21.0, 3, true), (35.0, 3, true)));
        assert_eq!(of(&prints, "fine", "PETG"), (12.0, 3, false)); // 21 × 8 / 14
        // a height between two qualities counts in proportion
        assert_eq!(of(&vec![p("PLA", 0.16, 50.0, 22.4); 3], "standard", "PLA").0, 28.0);
        // a value set by hand stays
        let mut shop = ShopSettings::default();
        shop.qualities[1].learn = false;
        assert_eq!((apply(&shop, &prints, "PLA").qualities[1].speed_g_h, apply(&shop, &prints, "PLA").qualities[2].speed_g_h), (14.0, 10.0));
        assert_eq!(apply(&shop, &[], "PLA"), shop);
    }

    #[test]
    fn some_materials_are_slow() {
        let mut prints = vec![p("PLA", 0.2, 50.0, 35.0); 3];
        assert_eq!((of(&prints, "standard", "TPU").0, of(&prints, "fine", "TPU").0, of(&[], "draft", "TPU 95A").0), (14.0, 14.0, 14.0));
        assert_eq!((of(&prints, "standard", "ABS").0, of(&prints, "fine", "ABS+").0, of(&prints, "standard", "PETG").0), (26.0, 20.0, 35.0));
        prints.extend(vec![p("TPU", 0.0, 50.0, 17.5); 3]);
        assert_eq!(of(&prints, "standard", "TPU"), (17.5, 3, false), "own prints know better");
    }

    #[test]
    fn only_the_latest_prints_count() {
        let mut prints = vec![p("PLA", 0.2, 50.0, 40.0); MAX_PRINTS];
        prints.extend(vec![p("PLA", 0.2, 50.0, 20.0); 100]);
        assert_eq!(of(&prints, "standard", "PLA"), (40.0, MAX_PRINTS, true));
    }

    #[test]
    fn prints_from_the_database() {
        let db = Db::open_memory();
        let job = |file: &str, layer_mm: f64, status: &str| {
            let id = db.create_job("u1", file, Some(0)).unwrap();
            db.add_usage(id, 0, None, 1000.0).unwrap();
            db.c().execute("UPDATE job_usage SET grams = 60.0 WHERE job_id = ?1", params![id]).unwrap();
            db.update_job_progress(id, 1000.0, 7200.0, Some(0)).unwrap();
            db.set_job_layer(id, layer_mm).unwrap();
            db.finish_job(id, status).unwrap();
            id
        };
        let first = job("a_PLA_2h.gcode", 0.0, "finished");
        job("a_PLA_2h.gcode", 0.12, "cancelled");
        job("b_0.4n_0.28mm_PETG_MK4S_2h.gcode", 0.0, "finished");
        let reported = job("c.gcode", 0.2, "finished");
        db.set_job_material(reported, "ABS").unwrap();
        let known = |db: &Db| db.finished_prints().unwrap().into_iter().map(|p| (p.material, p.layer_mm)).collect::<Vec<_>>();
        assert_eq!(known(&db), [("ABS".to_string(), 0.2), ("PETG".into(), 0.28), ("PLA".into(), 0.0)]);
        assert_eq!(db.finished_prints().unwrap()[0].grams_per_toolhead, [60.0]);
        job("a_PLA_2h.gcode", 0.12, "finished");
        assert_eq!(known(&db)[3], ("PLA".into(), 0.12), "the same file has the same layers");
        // archived and private prints still count
        db.set_jobs_archived(&[first, reported], true).unwrap();
        crate::article_prints::set_private(&db, &[first, reported], true).unwrap();
        assert_eq!(known(&db).len(), 4);
        let o = overview(&ShopSettings::default(), &prints(&db), vec!["TPU".into(), "pla".into()]);
        assert_eq!(o.materials.iter().map(|r| r.material.as_str()).collect::<Vec<_>>(), ["ABS", "PETG", "pla", "TPU"]);
        assert_eq!((o.prints, o.without_layer), (4, 0));
    }

    #[test]
    fn layer_height_in_file_names() {
        assert_eq!(layer_from_name("Box_0.4n_0.2mm_PLA_MK4S_1h.gcode"), Some(0.2));
        assert_eq!(layer_from_name("Halter 0,12mm.gcode"), Some(0.12));
        assert_eq!(layer_from_name("Rohr_20mm_PLA_1h2m.gcode"), None, "a size");
        assert_eq!(layer_from_name("Platte_PLA_4h18m.gcode"), None);
    }
}
