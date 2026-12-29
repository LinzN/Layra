//! Learned print throughput (grams per hour) for the shop's print time estimate.
//!
//! The shop guesses the print time as grams ÷ throughput of the quality + 0.1 h. Layra
//! does not know layer height or infill of a tracked print, so it learns one value from
//! finished prints and treats it as the reference quality ("standard"). The other
//! qualities keep their configured ratio to it: with standard 14 g/h and fine 8 g/h set
//! by hand and 25 g/h learned, fine becomes 25 × 8 ÷ 14 ≈ 14.3 g/h.
//!
//! Only finished prints count (cancelled ones stop early), at least 30 minutes and
//! 20 g (heat-up and the first layer dominate small prints), and with at most one
//! toolhead doing real work (tool changes of multi-color prints cost time without grams).

use crate::db::{Db, DbResult};
use crate::shop::{Quality, ShopSettings};
use serde::Serialize;

pub const MIN_PRINTS: usize = 5;
const MIN_SECONDS: f64 = 1800.0;
const MIN_GRAMS: f64 = 20.0;
/// A second toolhead with this share of the grams makes a print multi-color.
const MULTI_COLOR_SHARE: f64 = 0.1;
const MAX_PRINTS: usize = 200;
/// Only the latest prints are looked at.
const NEWEST: i64 = 1000;
/// Fixed share of the shop's estimate (preparation, heat-up) in hours.
pub const OVERHEAD_H: f64 = 0.1;

/// One finished print: duration and grams per toolhead.
#[derive(Clone, Debug, PartialEq)]
pub struct Print {
    pub seconds: f64,
    pub grams_per_toolhead: Vec<f64>,
}

impl Print {
    fn usable(&self) -> bool {
        let total: f64 = self.grams_per_toolhead.iter().sum();
        let busy = self.grams_per_toolhead.iter().filter(|g| **g >= total * MULTI_COLOR_SHARE).count();
        self.seconds >= MIN_SECONDS && total >= MIN_GRAMS && busy <= 1
    }
}

/// The learned throughput and what it is based on.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Learned {
    /// g/h, `None` = fewer than [`MIN_PRINTS`] usable prints.
    pub g_h: Option<f64>,
    pub prints: usize,
    /// Key of the reference quality the value belongs to.
    pub reference: String,
}

/// Grams ÷ (hours − overhead) over all usable prints, weighted by time.
pub fn learn(prints: &[Print]) -> (Option<f64>, usize) {
    let used: Vec<&Print> = prints.iter().filter(|p| p.usable()).take(MAX_PRINTS).collect();
    let grams: f64 = used.iter().map(|p| p.grams_per_toolhead.iter().sum::<f64>()).sum();
    let hours: f64 = used.iter().map(|p| (p.seconds / 3600.0 - OVERHEAD_H).max(0.1)).sum();
    let g_h = (used.len() >= MIN_PRINTS && hours > 0.0).then_some(grams / hours);
    (g_h, used.len())
}

/// The quality the learned value stands for: "standard", else the first.
pub fn reference(shop: &ShopSettings) -> Option<&Quality> {
    shop.qualities.iter().find(|q| q.key.eq_ignore_ascii_case("standard")).or(shop.qualities.first())
}

pub fn learned(db: &Db, shop: &ShopSettings) -> Learned {
    let (g_h, prints) = match db.finished_prints_grams(MIN_SECONDS) {
        Ok(p) => learn(&p),
        Err(e) => {
            tracing::error!("throughput: {e}");
            (None, 0)
        }
    };
    Learned { g_h, prints, reference: reference(shop).map(|q| q.key.clone()).unwrap_or_default() }
}

/// Throughput that applies to a quality: learned (scaled by the configured ratio to the
/// reference quality) if the quality has "learn" on and enough prints exist, else the
/// value set by hand.
pub fn effective(shop: &ShopSettings, learned: &Learned, q: &Quality) -> f64 {
    match (learned.g_h, reference(shop)) {
        (Some(g), Some(r)) if q.learn && r.speed_g_h > 0.0 => g * q.speed_g_h / r.speed_g_h,
        _ => q.speed_g_h,
    }
}

/// Shop settings with the throughput that applies, for the estimate.
pub fn apply(shop: &ShopSettings, learned: &Learned) -> ShopSettings {
    let mut s = shop.clone();
    for q in &mut s.qualities {
        q.speed_g_h = effective(shop, learned, q);
    }
    s
}

impl Db {
    /// The latest finished, tracked prints of at least `min_seconds`, newest first, with grams per
    /// toolhead.
    pub fn finished_prints_grams(&self, min_seconds: f64) -> DbResult<Vec<Print>> {
        let c = self.c();
        let rows = c
            .query_all(
                "SELECT j.id, j.print_duration, u.toolhead, SUM(u.grams)
                 FROM (SELECT id, print_duration FROM jobs WHERE status = 'finished' AND manual = 0 AND print_duration >= ?1 ORDER BY id DESC LIMIT ?2) j
                 JOIN job_usage u ON u.job_id = j.id
                 GROUP BY j.id, j.print_duration, u.toolhead ORDER BY j.id DESC, u.toolhead",
                crate::sql::params![min_seconds, NEWEST],
            )
            .map_err(|e| e.to_string())?;
        let mut out: Vec<(i64, Print)> = Vec::new();
        for r in rows {
            let id: i64 = r.get(0).map_err(|e| e.to_string())?;
            let seconds: f64 = r.get(1).map_err(|e| e.to_string())?;
            let grams: f64 = r.get(3).map_err(|e| e.to_string())?;
            match out.last_mut() {
                Some((last, p)) if *last == id => p.grams_per_toolhead.push(grams),
                _ => out.push((id, Print { seconds, grams_per_toolhead: vec![grams] })),
            }
        }
        Ok(out.into_iter().map(|(_, p)| p).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(min: f64, g: &[f64]) -> Print {
        Print { seconds: min * 60.0, grams_per_toolhead: g.to_vec() }
    }

    #[test]
    fn learns_from_usable_prints_only() {
        let prints = vec![
            p(250.0, &[125.0]),
            p(258.0, &[57.0, 31.0]), // two colors → skipped
            p(10.0, &[5.0]),         // too short
            p(37.0, &[13.0]),        // too few grams
            p(136.0, &[66.0, 1.0]),  // 1 g on a second head is no color change
            p(208.0, &[95.0]),
            p(120.0, &[50.0]),
            p(90.0, &[40.0]),
        ];
        let (g, n) = learn(&prints);
        assert_eq!(n, 5);
        let hours = (250.0 + 136.0 + 208.0 + 120.0 + 90.0) / 60.0 - 5.0 * OVERHEAD_H;
        assert!((g.unwrap() - (125.0 + 67.0 + 95.0 + 50.0 + 40.0) / hours).abs() < 1e-9);
        assert_eq!(learn(&prints[..4]).0, None, "fewer than 5 usable prints");
    }

    #[test]
    fn qualities_keep_their_ratio() {
        let shop = ShopSettings::default();
        let l = Learned { g_h: Some(28.0), prints: 9, reference: "standard".into() };
        let get = |s: &ShopSettings, k: &str| s.qualities.iter().find(|q| q.key == k).unwrap().speed_g_h;
        let s = apply(&shop, &l);
        assert!((get(&s, "standard") - 28.0).abs() < 1e-9);
        assert!((get(&s, "fine") - 16.0).abs() < 1e-9); // 28 × 8 / 14
        // a quality set to "by hand" keeps its value
        let mut hand = shop.clone();
        hand.qualities.iter_mut().find(|q| q.key == "fine").unwrap().learn = false;
        assert!((get(&apply(&hand, &l), "fine") - 8.0).abs() < 1e-9);
        // nothing learned → configured values
        assert_eq!(apply(&shop, &Learned::default()), shop);
    }

    #[test]
    fn prints_from_the_database() {
        let db = Db::open_memory();
        for (g, status) in [(60.0, "finished"), (60.0, "finished"), (60.0, "cancelled")] {
            let id = db.create_job("u1", "a.gcode", Some(0)).unwrap();
            db.add_usage(id, 0, None, 1000.0).unwrap();
            db.c().execute("UPDATE job_usage SET grams = ?1 WHERE job_id = ?2", crate::sql::params![g, id]).unwrap();
            db.update_job_progress(id, 1000.0, 7200.0, Some(0)).unwrap();
            db.finish_job(id, status).unwrap();
        }
        let p = db.finished_prints_grams(1800.0).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], Print { seconds: 7200.0, grams_per_toolhead: vec![60.0] });
        // archived and private prints still count
        let ids: Vec<i64> = db.jobs(10).unwrap().iter().map(|j| j.id).collect();
        db.set_jobs_archived(&ids, true).unwrap();
        crate::article_prints::set_private(&db, &ids, true).unwrap();
        assert_eq!(db.finished_prints_grams(1800.0).unwrap(), p);
    }
}
