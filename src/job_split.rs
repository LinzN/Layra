//! One print with several articles on the plate: which pieces of which article it gave, and which
//! part of its filament, time and cost each article takes. The next print of the same file is
//! split the same way.

use crate::article_prints::{Ware, AUTO};
use crate::db::{Db, DbResult, Job};
use crate::inventory::Move;
use crate::orders::{round2, ProductInput};
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const MIGRATIONS: &[(&str, &str, &str)] = &[("jobs", "split", "TEXT NOT NULL DEFAULT ''")];

/// Two prints of a file with the same name are the same plate if they take about as long.
const SAME_TIME: f64 = 0.1;
/// Shares typed in may miss the whole print by this much, they are rounded.
const ROUNDED: f64 = 0.005;

/// What an article got of a print.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Part {
    pub product_id: i64,
    pub variant_id: Option<i64>,
    pub pieces: i64,
    /// Part of the print, 0 to 1.
    pub share: f64,
    /// The owner typed the share in.
    pub fixed: bool,
}

impl Part {
    fn ware(&self) -> Ware {
        (self.product_id, self.variant_id)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PartInput {
    /// None makes a new article with the name, price and location.
    pub product_id: Option<i64>,
    pub variant_id: Option<i64>,
    pub pieces: i64,
    /// In percent, None lets Layra work it out.
    pub share: Option<f64>,
    pub name: String,
    pub price: f64,
    pub location: String,
}

impl Db {
    fn job_split(&self, job_id: i64) -> DbResult<Vec<Part>> {
        let raw: Option<String> =
            self.c().query_row("SELECT split FROM jobs WHERE id = ?1", params![job_id], |r| r.get(0)).optional().map_err(err)?;
        Ok(raw.map(|s| parse(&s)).unwrap_or_default())
    }

    pub(crate) fn set_job_split(&self, job_id: i64, parts: &[Part]) -> DbResult<()> {
        let json = if parts.is_empty() { String::new() } else { serde_json::to_string(parts).map_err(err)? };
        self.c().execute("UPDATE jobs SET split = ?2 WHERE id = ?1", params![job_id, json]).map_err(err)?;
        Ok(())
    }

    /// All split prints, newest first: id, file and parts.
    pub fn job_splits(&self) -> DbResult<Vec<(i64, String, Vec<Part>)>> {
        let rows = self.c().query_all("SELECT id, filename, split FROM jobs WHERE split <> '' ORDER BY id DESC", []).map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0).map_err(err)?, r.get(1).map_err(err)?, parse(&r.get::<_, String>(2).map_err(err)?)))).collect()
    }

    /// The id of a deleted article may go to the next one, which was not in these prints.
    pub(crate) fn forget_in_splits(&self, product_id: i64) -> DbResult<()> {
        for (job, _, mut parts) in self.job_splits()? {
            let before = parts.len();
            parts.retain(|p| p.product_id != product_id);
            if parts.len() != before {
                self.set_job_split(job, &parts)?;
            }
        }
        Ok(())
    }

    /// Part of a print that articles on stock have taken, 0 if it was not split.
    pub(crate) fn split_off(&self, job_id: i64) -> DbResult<f64> {
        Ok(self.job_split(job_id)?.iter().map(|p| p.share).sum::<f64>().clamp(0.0, 1.0))
    }
}

fn parse(s: &str) -> Vec<Part> {
    serde_json::from_str(s).unwrap_or_default()
}

fn check_ware(db: &Db, a: Ware) -> DbResult<()> {
    let p = db.product(a.0)?.ok_or("Artikel nicht gefunden")?;
    match a.1 {
        Some(v) if db.variant(v)?.map(|v| v.product_id) != Some(a.0) => Err("Variante nicht gefunden".into()),
        None if db.has_variants(a.0) => Err(format!("Wähle die Variante von „{}“", p.name)),
        v => db.no_set(v),
    }
}

/// Net pieces a print brought on stock.
fn booked(db: &Db, job_id: i64) -> DbResult<BTreeMap<Ware, i64>> {
    let rows = db
        .c()
        .query_all(
            "SELECT product_id, variant_id, SUM(delta) FROM stock_moves WHERE job_id = ?1 AND reason = 'druck'
             GROUP BY product_id, variant_id HAVING SUM(delta) > 0",
            params![job_id],
        )
        .map_err(err)?;
    let mut out = BTreeMap::new();
    for r in &rows {
        let ware: Ware = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
        // the article or its variant may be gone
        if check_ware(db, ware).is_ok() {
            out.insert(ware, r.get(2).map_err(err)?);
        }
    }
    Ok(out)
}

/// Is the print one of several that make an object together?
fn part_of_object(db: &Db, job_id: i64) -> DbResult<bool> {
    db.c()
        .query_row(
            "SELECT COUNT(*) FROM stock_move_jobs j JOIN stock_moves m ON m.id = j.move_id
             WHERE (j.job_id = ?1 OR m.job_id = ?1) AND m.product_id IN (SELECT id FROM products)",
            params![job_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .map_err(err)
}

/// The print, if it can be split.
fn job_to_split(db: &Db, job_id: i64) -> DbResult<Job> {
    let job = db.job(job_id)?.ok_or("Druck nicht gefunden")?;
    if job.private {
        return Err(crate::workflow::PRIVATE.into());
    }
    if job.status == "running" {
        return Err("Der Druck läuft noch. Aufteilen geht, sobald er fertig ist.".into());
    }
    let position: Option<i64> = db
        .c()
        .query_row("SELECT order_id FROM order_items WHERE job_id = ?1", params![job_id], |r| r.get(0))
        .optional()
        .map_err(err)?;
    if let Some(o) = position {
        return Err(format!("Der Druck ist eine Position von Auftrag {}. Lösch die Position dort, dann lässt er sich aufteilen.", crate::orders::order_number(o)));
    }
    if part_of_object(db, job_id)? {
        return Err("Der Druck ist mit anderen zusammen als ein Objekt eingelagert und lässt sich nicht aufteilen.".into());
    }
    Ok(job)
}

fn grams_of(db: &Db, job_id: i64) -> DbResult<f64> {
    Ok(db.usages(job_id)?.iter().map(|u| u.grams).sum())
}

/// Something that takes a part of the print.
struct Claim {
    pieces: i64,
    /// Filament of one piece, if it is known.
    grams: Option<f64>,
    share: Option<f64>,
}

/// Splits the print: shares typed in stay, the others divide the rest by the filament of their
/// pieces. What is not known gets what the known ones leave, the same for each piece.
fn shares(claims: &[Claim], print_grams: f64) -> DbResult<Vec<f64>> {
    let fixed: f64 = claims.iter().filter_map(|c| c.share).sum();
    if claims.iter().any(|c| c.share.is_some_and(|s| !(0.0..=1.0).contains(&s))) || fixed > 1.0 + ROUNDED {
        return Err(format!("Die Anteile ergeben zusammen {} %, das ist mehr als der ganze Druck.", (fixed * 100.0).round()));
    }
    let open = || claims.iter().filter(|c| c.share.is_none());
    if open().next().is_none() {
        if (fixed - 1.0).abs() > ROUNDED {
            return Err(format!("Die Anteile ergeben zusammen {} %, es müssen 100 % sein.", (fixed * 100.0).round()));
        }
        return Ok(claims.iter().filter_map(|c| c.share).map(|s| s / fixed).collect());
    }
    let rest = (1.0 - fixed).max(0.0);
    let known: f64 = open().filter_map(|c| Some(c.grams? * c.pieces as f64)).sum();
    let known_pieces: i64 = open().filter(|c| c.grams.is_some()).map(|c| c.pieces).sum();
    let unknown_pieces: i64 = open().filter(|c| c.grams.is_none()).map(|c| c.pieces).sum();
    let left = print_grams * rest - known;
    let guess = if known <= 0.0 {
        1.0
    } else if left > 0.0 {
        left / unknown_pieces.max(1) as f64
    } else {
        known / known_pieces as f64
    };
    let weight = |c: &Claim| c.grams.unwrap_or(guess) * c.pieces as f64;
    let all: f64 = open().map(weight).sum();
    Ok(claims.iter().map(|c| c.share.unwrap_or_else(|| rest * weight(c) / all)).collect())
}

/// Checks the input and works out the shares.
fn plan(db: &Db, job: &Job, input: &[PartInput]) -> DbResult<Vec<f64>> {
    let mut seen: HashSet<Ware> = HashSet::new();
    let mut claims = Vec::new();
    for i in input {
        if !(1..=10_000).contains(&i.pieces) {
            return Err("Gib bei jedem Artikel an, wie viele Stück es sind".into());
        }
        let mut grams = None;
        match i.product_id {
            Some(id) => {
                check_ware(db, (id, i.variant_id))?;
                if !seen.insert((id, i.variant_id)) {
                    return Err("Ein Artikel steht zweimal in der Liste. Zähl die Stück zusammen.".into());
                }
                // what this very print has taught is no help here
                if let Some(c) = db.ware_calc((id, i.variant_id))?.filter(|c| !crate::article_prints::learned_from(c, job)) {
                    grams = Some(c.filaments.iter().map(|f| f.grams).sum::<f64>() / c.quantity.max(1) as f64).filter(|g| *g > 0.0);
                }
            }
            None if i.name.trim().is_empty() => return Err("Der neue Artikel braucht einen Namen".into()),
            None => {}
        }
        claims.push(Claim { pieces: i.pieces, grams, share: i.share.map(|s| s / 100.0) });
    }
    // the order the print was made for takes what the articles leave
    if db.job_order(job.id)?.is_some() {
        claims.push(Claim { pieces: 1, grams: None, share: None });
    }
    let mut out = shares(&claims, grams_of(db, job.id)?)?;
    out.truncate(input.len());
    Ok(out)
}

fn cost_of(db: &Db, job: &Job) -> DbResult<crate::calc::JobCost> {
    let filament = db.usages(job.id)?.iter().map(|u| u.cost).sum();
    Ok(crate::web::cost_of(db, job, filament, &db.settings()))
}

/// What a split would give, nothing is stored.
pub fn preview(db: &Db, job_id: i64, input: &[PartInput]) -> DbResult<Value> {
    let job = job_to_split(db, job_id)?;
    let (grams, cost) = (grams_of(db, job_id)?, cost_of(db, &job)?);
    let list = match plan(db, &job, input) {
        Ok(l) => l,
        Err(e) => return Ok(json!({ "error": e })),
    };
    let part = |share: f64| json!({ "share": share * 100.0, "grams": grams * share, "seconds": job.print_duration * share, "cost": cost.total * share });
    let parts: Vec<Value> = input
        .iter()
        .zip(&list)
        .map(|(i, s)| {
            let mut v = part(*s);
            v["cost_per_piece"] = json!(cost.total * s / i.pieces as f64);
            v["price_per_piece"] = json!(cost.suggested_price * s / i.pieces as f64);
            v
        })
        .collect();
    let order = db.job_order(job_id)?.map(|_| part((1.0 - list.iter().sum::<f64>()).max(0.0)));
    Ok(json!({ "parts": parts, "order": order }))
}

/// The last split of another print of the same file, if all of its articles are still there.
fn last_split(db: &Db, job: &Job, same_time: bool) -> DbResult<Vec<Part>> {
    for (id, file, parts) in db.job_splits()? {
        if id == job.id || file != job.filename || file.is_empty() || parts.iter().any(|p| check_ware(db, p.ware()).is_err()) {
            continue;
        }
        let Some(other) = db.job(id)? else { continue };
        let (a, b) = (job.print_duration, other.print_duration);
        if !same_time || (a - b).abs() <= SAME_TIME * a.max(b) {
            return Ok(parts);
        }
    }
    Ok(Vec::new())
}

/// What the dialog starts with: the split of the print, else what is on stock from it, else the
/// split of the last print of the same file.
pub fn proposal(db: &Db, job_id: i64) -> DbResult<Value> {
    let job = job_to_split(db, job_id)?;
    let order = db.job_order(job_id)?;
    let percent = |p: &Part, keep: bool| json!({ "product_id": p.product_id, "variant_id": p.variant_id, "pieces": p.pieces, "share": keep.then_some(p.share * 100.0) });
    let own = db.job_split(job_id)?;
    let (from, parts): (&str, Vec<Value>) = if !own.is_empty() {
        ("druck", own.iter().map(|p| percent(p, p.fixed)).collect())
    } else {
        let stock = booked(db, job_id)?;
        if !stock.is_empty() {
            ("lager", stock.iter().map(|(w, n)| json!({ "product_id": w.0, "variant_id": w.1, "pieces": n, "share": null })).collect())
        } else {
            let last = last_split(db, &job, false)?;
            (if last.is_empty() { "" } else { "datei" }, last.iter().map(|p| percent(p, order.is_none())).collect())
        }
    };
    Ok(json!({ "from": from, "parts": parts, "order_id": order }))
}

/// Splits a print. Its pieces replace what was on stock from it before; no parts take the split
/// back. Returns the orders that got their pieces.
pub fn split(db: &Db, job_id: i64, input: &[PartInput]) -> DbResult<Vec<i64>> {
    let job = job_to_split(db, job_id)?;
    let list = if input.is_empty() { Vec::new() } else { plan(db, &job, input)? };
    let total = cost_of(db, &job)?.total;
    let mut parts = Vec::new();
    for (i, share) in input.iter().zip(list) {
        let product_id = match i.product_id {
            Some(id) => id,
            None => db.create_product(&ProductInput {
                name: i.name.trim().into(),
                price: i.price.max(0.0),
                cost: round2(total * share / i.pieces as f64),
                location: Some(i.location.clone()),
                ..Default::default()
            })?,
        };
        parts.push(Part { product_id, variant_id: i.variant_id, pieces: i.pieces, share, fixed: i.share.is_some() });
    }
    apply(db, &job, &parts, "aufgeteilter Druck")
}

/// Pieces and share by article, its variants together if they are not printed from other models.
fn by_article(db: &Db, parts: &[Part]) -> DbResult<BTreeMap<Ware, (i64, f64)>> {
    let mut out = BTreeMap::new();
    for p in parts {
        let e = out.entry(db.printed_ware(p.ware())?).or_insert((0, 0.0));
        e.0 += p.pieces;
        e.1 += p.share;
    }
    Ok(out)
}

fn apply(db: &Db, job: &Job, parts: &[Part], note: &str) -> DbResult<Vec<i64>> {
    let before = booked(db, job.id)?;
    let mut old = db.job_split(job.id)?;
    if old.is_empty() {
        old = before.iter().map(|(w, n)| Part { product_id: w.0, variant_id: w.1, pieces: *n, share: 1.0, fixed: false }).collect();
    }
    let old = by_article(db, &old)?;
    let total = cost_of(db, job)?.total;
    for (id, (pieces, share)) in by_article(db, parts)? {
        let was = old.get(&id).map(|(n, s)| round2(total * s / *n as f64));
        crate::article_prints::learn_part(db, id, job, share, pieces, round2(total * share / pieces as f64), was)?;
    }
    db.set_job_split(job.id, parts)?;

    let order_id = db.job_order(job.id)?;
    let mut change: BTreeMap<Ware, i64> = before.into_iter().map(|(w, n)| (w, -n)).collect();
    for p in parts {
        *change.entry(p.ware()).or_default() += p.pieces;
    }
    change.retain(|_, n| *n != 0);
    for (ware, n) in &change {
        db.book_pieces(*ware, *n, &Move { job_id: Some(job.id), order_id, note, ..Move::new("druck") })?;
    }
    let mut orders = Vec::new();
    for (ware, _) in change.iter().filter(|(_, n)| **n > 0) {
        orders.extend(crate::workflow::serve_waiting(db, ware.0, ware.1)?);
    }
    orders.sort();
    orders.dedup();
    if order_id.is_some() {
        // the order pays only for its part
        crate::workflow::print_ended(db, job.id);
    }
    if !change.is_empty() {
        crate::ebay_products::STOCK_CHANGED.notify_one();
    }
    Ok(orders)
}

/// A print ended whose file was split before: books it the same way. Returns its articles, none
/// if the file is not known.
pub(crate) fn book_again(db: &Db, job: &Job) -> DbResult<Vec<i64>> {
    if db.job_order(job.id)?.is_some() {
        return Ok(Vec::new());
    }
    let parts = last_split(db, job, true)?;
    if parts.is_empty() || (parts.iter().map(|p| p.share).sum::<f64>() - 1.0).abs() > ROUNDED {
        return Ok(Vec::new());
    }
    apply(db, job, &parts, AUTO)?;
    tracing::info!("Druck #{}: wie beim letzten Mal auf {} Artikel aufgeteilt", job.id, parts.len());
    Ok(parts.iter().map(|p| p.product_id).collect::<std::collections::BTreeSet<_>>().into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_calc::{Filament, ItemCalc};
    use crate::orders::ItemInput;

    fn article(db: &Db, name: &str) -> i64 {
        db.create_product(&ProductInput { name: name.into(), price: 9.0, ..Default::default() }).unwrap()
    }

    fn spool(db: &Db) -> i64 {
        db.create_spools(&crate::db::SpoolInput { material: "PLA".into(), color_name: "Rot".into(), color_hex: "#FF0000".into(), initial_g: 1000.0, price: 20.0, count: 1, ..Default::default() }).unwrap()[0]
    }

    fn print(db: &Db, spool: i64, file: &str, seconds: f64) -> i64 {
        let job = db.create_job("u1", file, None).unwrap();
        db.update_job_progress(job, 0.0, seconds, None).unwrap();
        db.add_usage(job, 0, Some(spool), 20_000.0).unwrap();
        db.finish_job(job, "finished").unwrap();
        crate::article_prints::ended(db, job);
        job
    }

    fn part(id: i64, pieces: i64, share: Option<f64>) -> PartInput {
        PartInput { product_id: Some(id), pieces, share, ..Default::default() }
    }

    fn stock(db: &Db, id: i64) -> i64 {
        db.product(id).unwrap().unwrap().stock
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn shares_of_a_print() {
        let c = |pieces, grams, share| Claim { pieces, grams, share };
        let of = |l: &[Claim], g: f64| shares(l, g).unwrap().iter().map(|s| (s * 1000.0).round() / 10.0).collect::<Vec<_>>();
        // nothing is known: the same for each piece
        assert_eq!(of(&[c(3, None, None), c(1, None, None)], 80.0), [75.0, 25.0]);
        assert_eq!(of(&[c(2, Some(10.0), None), c(1, Some(60.0), None)], 100.0), [25.0, 75.0]);
        // the other one gets what is left, or as much as a known piece if nothing is
        assert_eq!(of(&[c(2, Some(10.0), None), c(4, None, None)], 100.0), [20.0, 80.0]);
        assert_eq!(of(&[c(2, Some(60.0), None), c(2, None, None)], 100.0), [50.0, 50.0]);
        // typed in
        assert_eq!(of(&[c(2, Some(10.0), Some(0.4)), c(1, None, None), c(1, None, None)], 100.0), [40.0, 30.0, 30.0]);
        assert_eq!(of(&[c(1, None, Some(0.333)), c(1, None, Some(0.666))], 0.0), [33.3, 66.7]);
        assert!(shares(&[c(1, None, Some(0.4)), c(1, None, Some(0.5))], 0.0).unwrap_err().contains("90 %"));
        assert!(shares(&[c(1, None, Some(0.8)), c(1, None, Some(0.5)), c(1, None, None)], 0.0).is_err());
        assert!(shares(&[c(1, None, Some(-0.1)), c(1, None, None)], 0.0).is_err());
    }

    #[test]
    fn a_split_keeps_the_working_time() {
        let db = Db::open_memory();
        let s = spool(&db);
        let guess = ItemCalc { source: "modell".into(), hours: 2.0, labor_minutes: 15.0, ..Default::default() };
        let labor = crate::item_calc::compute(&db, &guess).labor;
        let guess = ItemCalc { result: Some(crate::item_calc::compute(&db, &guess)), ..guess };
        let halter = db.create_product(&ProductInput { name: "Halter".into(), calc: Some(guess), print_pieces: Some(1), ..Default::default() }).unwrap();
        let other = article(&db, "Clip");
        let job = print(&db, s, "Halter_PLA_1h.gcode", 3600.0);
        let total = cost_of(&db, &db.job(job).unwrap().unwrap()).unwrap().total;
        for share in [50.0, 25.0] {
            split(&db, job, &[part(halter, 1, Some(share)), part(other, 1, None)]).unwrap();
            let cost = db.product(halter).unwrap().unwrap().cost;
            assert!((cost - total * share / 100.0 - labor).abs() < 0.011, "{share}: {cost} {total} {labor}");
        }
    }

    #[test]
    fn split_changed_and_taken_back() {
        let db = Db::open_memory();
        let (s, halter) = (spool(&db), article(&db, "Halter"));
        // Layra took the whole plate for one article
        let job = print(&db, s, "Halter_PLA_1h.gcode", 3600.0);
        assert_eq!(stock(&db, halter), 1);
        let whole = db.product(halter).unwrap().unwrap().cost;
        assert_eq!(proposal(&db, job).unwrap()["from"], "lager");

        let new = PartInput { pieces: 3, share: Some(75.0), name: "Clip".into(), price: 4.0, location: "Regal 1".into(), ..Default::default() };
        let input = [part(halter, 2, None), new];
        let p = preview(&db, job, &input).unwrap();
        let total = cost_of(&db, &db.job(job).unwrap().unwrap()).unwrap().total;
        assert!(near(p["parts"][0]["share"].as_f64().unwrap(), 25.0) && near(p["parts"][1]["cost_per_piece"].as_f64().unwrap(), total * 0.25));
        assert_eq!((db.products().unwrap().len(), stock(&db, halter)), (1, 1), "only a preview");
        split(&db, job, &input).unwrap();
        let clip = db.products().unwrap().into_iter().find(|p| p.name == "Clip").unwrap();
        assert_eq!((stock(&db, halter), clip.stock, clip.location.as_str(), clip.cost), (2, 3, "Regal 1", round2(total * 0.25)));
        // the cost and the values learned from the whole plate are put right
        let h = db.product(halter).unwrap().unwrap();
        assert!(h.cost < whole && h.cost == round2(total * 0.125), "{} {whole}", h.cost);
        let c = db.product_calc(halter).unwrap().unwrap();
        assert!(near(c.hours, 0.125) && c.files.is_empty() && c.quantity == 1, "{c:?}");
        let grams = grams_of(&db, job).unwrap();
        assert!(near(db.product_calc(clip.id).unwrap().unwrap().filaments[0].grams, grams * 0.25));

        // other numbers replace the first ones
        split(&db, job, &[part(halter, 1, Some(50.0)), part(clip.id, 4, None)]).unwrap();
        assert_eq!((stock(&db, halter), stock(&db, clip.id)), (1, 4));
        assert_eq!(db.product(halter).unwrap().unwrap().cost, round2(total * 0.5));
        let p = proposal(&db, job).unwrap();
        assert_eq!((p["from"].as_str(), p["parts"][0]["share"].as_f64(), p["parts"][1]["share"].is_null()), (Some("druck"), Some(50.0), true));

        // refused, and nothing changes
        for bad in [vec![part(halter, 0, None)], vec![part(halter, 1, None), part(halter, 2, None)], vec![part(999, 1, None)], vec![PartInput { pieces: 1, ..Default::default() }]] {
            assert!(split(&db, job, &bad).is_err());
            assert!(preview(&db, job, &bad).unwrap()["error"].is_string());
        }
        assert_eq!((stock(&db, halter), stock(&db, clip.id)), (1, 4));

        split(&db, job, &[]).unwrap();
        assert_eq!((stock(&db, halter), stock(&db, clip.id), db.job_splits().unwrap().len()), (0, 0, 0));
    }

    #[test]
    fn next_print_of_the_file() {
        let db = Db::open_memory();
        let (s, a, b) = (spool(&db), article(&db, "Halter"), article(&db, "Clip"));
        let job = print(&db, s, "Platte.gcode", 3600.0);
        split(&db, job, &[part(a, 2, Some(70.0)), part(b, 5, None)]).unwrap();
        let second = print(&db, s, "Platte.gcode", 3700.0);
        assert_eq!((stock(&db, a), stock(&db, b)), (4, 10));
        // another plate with the same name is only proposed
        let other = print(&db, s, "Platte.gcode", 9000.0);
        assert_eq!((stock(&db, a), stock(&db, b)), (4, 10));
        let p = proposal(&db, other).unwrap();
        assert_eq!((p["from"].as_str(), p["parts"].as_array().unwrap().len()), (Some("datei"), 2));
        assert!(near(p["parts"][1]["share"].as_f64().unwrap(), 30.0));

        // for an order after all: what Layra booked itself goes out again
        let order = db.create_order(&Default::default()).unwrap();
        crate::workflow::link_print(&db, second, Some(order)).unwrap();
        assert_eq!((stock(&db, a), stock(&db, b), db.job_split(second).unwrap().len()), (2, 5, 0));
        crate::workflow::link_print(&db, second, None).unwrap();
        assert_eq!((stock(&db, a), stock(&db, b)), (4, 10));

        // without one of the articles the file is not known any more
        db.delete_product(b).unwrap();
        assert_eq!(db.job_split(job).unwrap().len(), 1);
        print(&db, s, "Platte.gcode", 3600.0);
        assert_eq!(stock(&db, a), 4);
    }

    #[test]
    fn variants_and_known_filament() {
        let db = Db::open_memory();
        let (s, a) = (spool(&db), article(&db, "Halter"));
        let variants = ["Rot", "Blau"].map(|c| crate::variants::VariantInput { values: vec![c.into()], ..Default::default() }).to_vec();
        let v: Vec<i64> = db.set_variants(a, &crate::variants::VariantsInput { attrs: "Farbe".into(), variants }).unwrap().iter().map(|v| v.id).collect();
        let calc = ItemCalc { quantity: 2, filaments: vec![Filament { grams: 12.0, ..Default::default() }], ..Default::default() };
        let b = db.create_product(&ProductInput { name: "Clip".into(), calc: Some(calc.clone()), cost: 1.5, ..Default::default() }).unwrap();
        let job = print(&db, s, "Platte.gcode", 3600.0);
        assert!(split(&db, job, &[part(a, 1, None), part(b, 1, None)]).unwrap_err().contains("Variante"));
        let of = |i: usize, n| PartInput { variant_id: Some(v[i]), ..part(a, n, None) };
        split(&db, job, &[of(0, 1), of(1, 3), part(b, 2, None)]).unwrap();
        let on = |i: usize| db.variant(v[i]).unwrap().unwrap().stock;
        assert_eq!((on(0), on(1), stock(&db, a), stock(&db, b)), (1, 3, 4, 2));
        let grams = grams_of(&db, job).unwrap();
        assert!(near(db.job_split(job).unwrap()[2].share, 12.0 / grams));
        // what the owner knows about the article stays
        let p = db.product(b).unwrap().unwrap();
        assert_eq!((p.cost, db.product_calc(b).unwrap().unwrap().filaments), (1.5, calc.filaments));
    }

    #[test]
    fn prints_that_cannot_be_split_and_orders() {
        let db = Db::open_memory();
        let (s, a, b) = (spool(&db), article(&db, "Halter"), article(&db, "Clip"));
        let running = db.create_job("u1", "x.gcode", None).unwrap();
        assert!(split(&db, running, &[part(a, 1, None)]).unwrap_err().contains("läuft"));
        db.finish_job(running, "finished").unwrap();
        let (one, two) = (print(&db, s, "k.gcode", 3600.0), print(&db, s, "s.gcode", 3600.0));
        db.adjust_product_stock(a, 1, &Move { job_id: Some(one), more_jobs: &[one, two], ..Move::new("druck") }).unwrap();
        for j in [one, two] {
            assert!(split(&db, j, &[part(a, 1, None)]).unwrap_err().contains("Objekt"));
        }

        // made for an order, with a clip on the same plate
        let order = db.create_order(&Default::default()).unwrap();
        db.set_order_status(order, "offen").unwrap();
        let item = db.add_item(order, &ItemInput { description: "Sonderteil".into(), quantity: Some(1.0), unit_price: 20.0, ..Default::default() }).unwrap();
        db.save_item_calc(item, ItemCalc { hours: 1.0, prints: 1, ..Default::default() }).unwrap();
        let job = print(&db, s, "teil.gcode", 3600.0);
        crate::workflow::link_print(&db, job, Some(order)).unwrap();
        let cost = || db.items(order).unwrap()[0].cost;
        let whole = cost();
        assert!(whole > 0.0);
        split(&db, job, &[part(b, 4, Some(25.0))]).unwrap();
        assert!((cost() - whole * 0.75).abs() < 0.011, "{} {whole}", cost());
        assert_eq!(stock(&db, b), 4);
        assert!(near(preview(&db, job, &[part(b, 4, Some(25.0))]).unwrap()["order"]["share"].as_f64().unwrap(), 75.0));
        split(&db, job, &[]).unwrap();
        assert_eq!((cost(), stock(&db, b)), (whole, 0));
    }
}
