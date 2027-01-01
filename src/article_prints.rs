//! Prints of articles: which article a print file makes, how many pieces it gives and what it
//! takes. The pieces of a finished print go to the order it was made for, what is left over to
//! orders that wait for the article and then on stock.

use crate::db::{Db, DbResult, Job};
use crate::many::{Of, IN_LIST};
use crate::inventory::Move;
use crate::item_calc::ItemCalc;
use crate::orders::Product;
use crate::slicer::Sliced;
use crate::sql::{params, OptionalExtension};
use crate::workflow::{same_file, words};
use chrono::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("products", "print_pieces", "INTEGER NOT NULL DEFAULT 1"),
    ("products", "min_stock", "INTEGER NOT NULL DEFAULT 0"),
    ("products", "favorite", "INTEGER NOT NULL DEFAULT 0"),
    ("products", "calc", "TEXT NOT NULL DEFAULT ''"),
    ("jobs", "stock_skip", "INTEGER NOT NULL DEFAULT 0"),
];

/// An article and, if it has variants, which one.
pub(crate) type Ware = (i64, Option<i64>);

/// Note of the bookings Layra makes itself.
pub(crate) const AUTO: &str = "automatisch";
const LABOR_MINUTES: f64 = 10.0;
/// Days a finished print waits on the to-do list for the owner to say what it was.
const ASK_DAYS: i64 = 3;

impl Db {
    /// Calculation of one print of the article; its quantity is the pieces the print gives.
    pub fn product_calc(&self, id: i64) -> DbResult<Option<ItemCalc>> {
        let raw: Vec<String> = self.select_of(Of::Product, "product_calc", id, &format!("SELECT calc, id FROM products WHERE id {IN_LIST}"), |r| r.get(0))?;
        Ok(raw.first().filter(|s| !s.is_empty()).and_then(|s| serde_json::from_str(s).ok()))
    }

    pub fn set_product_calc(&self, id: i64, c: &ItemCalc) -> DbResult<()> {
        let json = serde_json::to_string(c).map_err(err)?;
        self.c().execute("UPDATE products SET calc = ?2 WHERE id = ?1", params![id, json]).map_err(err)?;
        Ok(())
    }

    /// The owner does not want this print on stock.
    pub fn skip_stock(&self, job_id: i64, skip: bool) -> DbResult<()> {
        self.c().execute("UPDATE jobs SET stock_skip = ?2 WHERE id = ?1", params![job_id, skip as i64]).map_err(err)?;
        Ok(())
    }

    /// Minutes of work per print: as in the newest calculated article, else as in the calculator.
    pub(crate) fn usual_labor(&self) -> DbResult<f64> {
        let raw: Option<String> = self
            .c()
            .query_row("SELECT calc FROM products WHERE calc <> '' ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .optional()
            .map_err(err)?;
        let last = raw.and_then(|s| serde_json::from_str::<ItemCalc>(&s).ok()).map(|c| c.labor_minutes);
        Ok(last.filter(|m| *m > 0.0).unwrap_or(LABOR_MINUTES))
    }

    fn stock_skipped(&self, job_id: i64) -> DbResult<bool> {
        self.c().query_row("SELECT stock_skip FROM jobs WHERE id = ?1", params![job_id], |r| r.get::<_, i64>(0)).map(|n| n != 0).map_err(err)
    }

    /// Whether pieces of this print are on stock.
    fn is_stocked(&self, job_id: i64) -> DbResult<bool> {
        Ok(self.stocked_jobs()?.iter().any(|(j, n)| *j == job_id && *n > 0))
    }

    /// Pieces that were left over from prints for this order.
    fn left_over(&self, order_id: i64, product_id: i64) -> DbResult<i64> {
        self.c()
            .query_row(
                "SELECT COALESCE(SUM(delta), 0) FROM stock_moves WHERE order_id = ?1 AND product_id = ?2 AND reason = 'druck'",
                params![order_id, product_id],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub(crate) fn book_pieces(&self, a: Ware, n: i64, m: &Move) -> DbResult<i64> {
        match a.1 {
            Some(v) => self.adjust_variant_stock(v, n, m),
            None => self.adjust_product_stock(a.0, n, m),
        }
    }
}

/// Words a slicer or the owner puts behind the name of a part: material, print time, layer
/// height, plate, version.
fn is_addition(w: &str) -> bool {
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    let time = w.starts_with(|c: char| c.is_ascii_digit()) && w.chars().all(|c| c.is_ascii_digit() || matches!(c, 'd' | 'h' | 'm' | 's' | 'x'));
    time || w.strip_prefix('v').is_some_and(digits)
        || matches!(w, "pla" | "petg" | "pctg" | "abs" | "asa" | "tpu" | "pc" | "pa" | "pva" | "cf" | "gf" | "plate" | "platte" | "kopie" | "copy")
}

/// The articles a print is of: those of the model it is linked to, else those whose sliced file,
/// 3D model or name fits best. `strict`: the file name says nothing else but the article.
pub fn articles_of(db: &Db, model: Option<i64>, filename: &str, strict: bool) -> DbResult<Vec<i64>> {
    if let Some(list) = model.map(|m| db.model_products().map(|mut l| l.remove(&m))).transpose()?.flatten() {
        return Ok(list.into_iter().map(|p| p.0).collect());
    }
    let print = words(filename);
    let mut best: (usize, Vec<i64>) = (0, Vec::new());
    for (id, names) in article_names(db)? {
        let mut score = 0;
        for name in names.iter().filter(|n| same_file(&print, n)) {
            let n = words(name).len();
            let rest: Vec<&String> = print.iter().skip(n).filter(|w| strict && !is_addition(w)).collect();
            if rest.is_empty() || variant_words(db, id).map(|v| rest.iter().all(|w| v.contains(w)))? {
                score = score.max(n);
            }
        }
        if score > best.0 {
            best = (score, vec![id]);
        } else if score > 0 && score == best.0 {
            best.1.push(id);
        }
    }
    Ok(best.1)
}

/// The variants with a model of their own, as (article, variant, names of the model).
fn variant_models(db: &Db) -> DbResult<Vec<(i64, i64, Vec<String>)>> {
    db.once("variant_models", "", || {
        let sql = "SELECT v.product_id, v.id, m.file_name, m.name FROM product_variants v JOIN models m ON m.id = v.model_id";
        let row = |r: &crate::sql::Row| -> crate::sql::Result<_> { Ok((r.get(0)?, r.get(1)?, vec![r.get(2)?, r.get(3)?])) };
        db.c().query_all(sql, []).map_err(err)?.iter().map(|r| row(r).map_err(err)).collect()
    })
}

/// Every article with the names its prints may have: its sliced files, its 3D model and those of its variants, itself.
fn article_names(db: &Db) -> DbResult<Vec<(i64, Vec<String>)>> {
    db.once("article_names", "", || {
        let sql = "SELECT p.id, p.name, p.calc, COALESCE(m.name, '') FROM products p LEFT JOIN product_models m ON m.product_id = p.id";
        let row = |r: &crate::sql::Row| -> crate::sql::Result<_> {
            let mut names = serde_json::from_str::<ItemCalc>(&r.get::<_, String>(2)?).map(|c| c.files).unwrap_or_default();
            names.extend([r.get(3)?, r.get(1)?]);
            Ok((r.get(0)?, names))
        };
        let mut out: Vec<(i64, Vec<String>)> = db.c().query_all(sql, []).map_err(err)?.iter().map(|r| row(r).map_err(err)).collect::<DbResult<_>>()?;
        for (article, _, names) in variant_models(db)? {
            out.iter_mut().filter(|a| a.0 == article).for_each(|a| a.1.extend(names.iter().cloned()));
        }
        Ok(out)
    })
}

fn variant_words(db: &Db, product_id: i64) -> DbResult<Vec<String>> {
    Ok(db.variants(product_id)?.iter().flat_map(|v| &v.values).flat_map(|v| words(v)).collect())
}

/// The variant a print is of: by its model, the words in its file name, else with the color of the
/// filament it used most of.
fn variant_of(db: &Db, product_id: i64, job: &Job) -> DbResult<Option<i64>> {
    let mut variants = db.variants(product_id)?;
    // printed from the model of some of them, the others are out
    if let Some(m) = db.job_model(job.id)? {
        let article = db.product_model_library(product_id)? == Some(m);
        let of = |v: &crate::variants::Variant| v.model_id == Some(m) || (article && v.model_id.is_none());
        if variants.iter().any(of) {
            variants.retain(of);
        }
    } else if variants.iter().any(|v| v.model_id.is_some()) {
        let print = words(&job.filename);
        let score = |names: &[String]| names.iter().filter(|n| same_file(&print, n)).map(|n| words(n).len()).max().unwrap_or(0);
        let models = variant_models(db)?;
        let of = |v: &crate::variants::Variant| models.iter().find(|m| m.1 == v.id).map_or(0, |m| score(&m.2));
        let best = variants.iter().map(of).max().unwrap_or(0);
        let own = [db.product_model(product_id)?.map(|m| m.name), db.product(product_id)?.map(|p| p.name)];
        // the name of the article says nothing about the variant
        if best > score(&own.into_iter().flatten().collect::<Vec<_>>()) {
            variants.retain(|v| of(v) == best);
        }
    }
    if let [only] = &variants[..] {
        return Ok(Some(only.id));
    }
    let find = |have: &[String]| {
        let hits: Vec<(usize, i64)> = variants
            .iter()
            .filter_map(|v| {
                let need: Vec<String> = v.values.iter().flat_map(|x| words(x)).collect();
                (!need.is_empty() && need.iter().all(|w| have.contains(w))).then_some((need.len(), v.id))
            })
            .collect();
        let most = hits.iter().map(|h| h.0).max()?;
        let mut hits = hits.iter().filter(|h| h.0 == most);
        hits.next().filter(|_| hits.next().is_none()).map(|h| h.1)
    };
    let mut have = words(&job.filename);
    if let Some(v) = find(&have) {
        return Ok(Some(v));
    }
    let main = db.usages(job.id)?.into_iter().max_by(|a, b| a.grams.total_cmp(&b.grams)).and_then(|u| u.spool_id);
    if let Some(s) = main.map(|s| db.spool(s)).transpose()?.flatten() {
        have.extend(words(&s.color_name));
    }
    Ok(find(&have))
}

/// The article a print is of, if there is exactly one.
fn only_article(db: &Db, job: &Job) -> DbResult<Option<Product>> {
    let mut list = Vec::new();
    for id in articles_of(db, db.job_model(job.id)?, &job.filename, true)? {
        list.extend(db.product(id)?.filter(|p| !p.archived));
    }
    Ok(list.pop().filter(|p| list.is_empty() && p.print_pieces > 0))
}

/// What a finished print means for the stock.
struct Booking {
    article: Ware,
    pieces: i64,
    /// The order it was printed for.
    order: Option<i64>,
}

/// Pieces of a finished print that are not for its order.
fn left_from(db: &Db, job: &Job) -> DbResult<Option<Booking>> {
    let Some(order) = db.job_order(job.id)? else {
        let Some(p) = only_article(db, job)? else { return Ok(None) };
        let variant = if db.has_variants(p.id) { variant_of(db, p.id, job)? } else { None };
        // not clear which one: that is a question for the owner
        if variant.is_none() && db.has_variants(p.id) {
            return Ok(None);
        }
        return Ok(Some(Booking { article: (p.id, variant), pieces: p.print_pieces, order: None }));
    };
    let crate::workflow::Printed { needed, prints } = crate::workflow::printed_for(db, order)?;
    let of = |job: i64, file: &str| articles_of(db, db.job_model(job)?, file, false);
    let mut fits: Vec<Ware> = Vec::new();
    for a in of(job.id, &job.filename)? {
        fits.extend(needed.iter().map(|n| n.0).filter(|n| n.0 == a));
    }
    fits.sort();
    fits.dedup();
    // several variants of the same article: the print says which one
    let mixed = fits.len() > 1 && fits.iter().all(|f| f.0 == fits[0].0);
    if mixed {
        let v = variant_of(db, fits[0].0, job)?;
        fits.retain(|f| f.1 == v);
    }
    let [article] = fits[..] else { return Ok(None) };
    let Some(p) = db.product(article.0)?.filter(|p| p.print_pieces > 0) else { return Ok(None) };
    let mut made = 0;
    for x in &prints {
        let other = || -> DbResult<bool> { Ok(mixed && db.job(x.job_id)?.map(|j| variant_of(db, p.id, &j)).transpose()?.flatten() != article.1) };
        made += if of(x.job_id, &x.filename)?.contains(&p.id) && !other()? { p.print_pieces } else { 0 };
    }
    let need: i64 = needed.iter().filter(|n| n.0 == article).map(|n| n.1).sum();
    let pieces = (made - need - db.left_over(order, p.id)?).clamp(0, p.print_pieces);
    Ok(Some(Booking { article, pieces, order: Some(order) }))
}

/// Books the pieces of a finished print. Returns the articles whose stock changed.
fn book(db: &Db, job_id: i64) -> DbResult<Vec<i64>> {
    let Some(job) = db.job(job_id)?.filter(|j| j.status == "finished" && !j.private) else { return Ok(Vec::new()) };
    if !db.automation().stock_prints || db.stock_skipped(job_id)? || db.is_stocked(job_id)? {
        return Ok(Vec::new());
    }
    let split = crate::job_split::book_again(db, &job)?;
    if !split.is_empty() {
        return Ok(split);
    }
    let Some(b) = left_from(db, &job)? else { return Ok(Vec::new()) };
    learn(db, b.article, &job)?;
    if b.pieces == 0 {
        return Ok(Vec::new());
    }
    let m = Move { job_id: Some(job_id), order_id: b.order, note: AUTO, ..Move::new("druck") };
    let stock = db.book_pieces(b.article, b.pieces, &m)?;
    tracing::info!("Druck #{job_id}: {} Stück von Artikel {} eingelagert, jetzt {stock}", b.pieces, b.article.0);
    crate::workflow::serve_waiting(db, b.article.0, b.article.1)?;
    crate::ebay_products::STOCK_CHANGED.notify_one();
    Ok(vec![b.article.0])
}

/// Cost of a piece as it is stored, for a variant with a model of its own that of the variant.
fn stored_cost(db: &Db, p: &Product, a: Ware) -> DbResult<f64> {
    Ok(match db.printed_ware(a)?.1 {
        Some(v) => db.variant(v)?.map_or(0.0, |v| v.cost),
        None => p.cost,
    })
}

fn same_cost(a: f64, b: Option<f64>) -> bool {
    b.is_some_and(|b| (a - b).abs() < 0.006)
}

/// The print shows how it really is, the rest stays as the owner had it in the estimate.
fn keep_choices(c: &mut ItemCalc, estimate: Option<&ItemCalc>) {
    if let Some(e) = estimate {
        (c.labor_minutes, c.extras, c.size_mm) = (e.labor_minutes, e.extras, e.size_mm);
        (c.channel, c.shipping) = (e.channel.clone(), e.shipping);
    }
}

/// Fills in what the first print of an article shows: print time, filament and cost. An estimate
/// from the 3D model makes room for it.
pub fn learn(db: &Db, a: Ware, job: &Job) -> DbResult<()> {
    let Some(p) = db.product(a.0)? else { return Ok(()) };
    let before = db.ware_calc(a)?;
    if before.as_ref().is_some_and(|c| !c.is_estimate()) || job.print_duration <= 0.0 {
        return Ok(());
    }
    let mut c = crate::item_calc::from_job(db, job, p.print_pieces.max(1) as u32)?;
    keep_choices(&mut c, before.as_ref());
    c.per_piece_sale = true;
    c.files = vec![job.filename.clone()];
    let r = crate::item_calc::compute(db, &c);
    let (old, guessed) = (stored_cost(db, &p, a)?, before.and_then(|c| c.result).map(|r| r.cost_per_piece));
    let cost = Some(r.cost_per_piece).filter(|c| *c > 0.0 && (old <= 0.0 || same_cost(old, guessed)));
    c.result = Some(r);
    db.set_ware_print(a, cost, Some(&c))
}

/// Whether the values of an article come from this print and nobody changed them since.
pub(crate) fn learned_from(c: &ItemCalc, job: &Job) -> bool {
    c.source == "druck" && !c.edited && c.note.starts_with(&crate::item_calc::job_note(job))
}

/// Like [`learn`] for an article that is only a part of the print: `pieces` with this share of it
/// and this cost of one. What the article learned from the same print before is put right, also
/// its cost if that is still what the print said (`was`).
pub(crate) fn learn_part(db: &Db, a: Ware, job: &Job, share: f64, pieces: i64, cost: f64, was: Option<f64>) -> DbResult<()> {
    let Some(p) = db.product(a.0)? else { return Ok(()) };
    let before = db.ware_calc(a)?;
    let own = before.as_ref().is_some_and(|c| c.is_estimate() || learned_from(c, job));
    let old = stored_cost(db, &p, a)?;
    let mine = before.as_ref().filter(|_| own);
    let learned = mine.and_then(|c| c.result.as_ref()).map(|r| r.cost_per_piece);
    let work = mine.map_or(0.0, |c| c.work_per_piece());
    if cost > 0.0 && (old <= 0.0 || same_cost(old, was) || same_cost(old, was.map(|w| w + work)) || same_cost(old, learned)) {
        db.set_ware_print(a, Some(crate::orders::round2(cost + work)), None)?;
    }
    if (before.is_some() && !own) || job.print_duration <= 0.0 {
        return Ok(());
    }
    let quantity = p.print_pieces.max(1);
    let part = share * quantity as f64 / pieces.max(1) as f64;
    let mut c = crate::item_calc::from_job(db, job, quantity as u32)?;
    c.hours *= part;
    c.filaments.iter_mut().for_each(|f| f.grams *= part);
    keep_choices(&mut c, mine);
    c.per_piece_sale = true;
    c.note += &format!(" {pieces} Stück waren {} % des Drucks.", (share * 100.0).round());
    c.result = Some(crate::item_calc::compute(db, &c));
    db.set_ware_print(a, None, Some(&c))
}

/// A print ended.
pub fn ended(db: &Db, job_id: i64) {
    if let Err(e) = db.atomic(|| book(db, job_id)) {
        tracing::warn!("Druck #{job_id} nicht eingelagert: {e}");
    }
}

/// Marks prints as private or takes the mark away. What Layra put on stock for them goes out again.
pub fn set_private(db: &Db, ids: &[i64], private: bool) -> DbResult<()> {
    db.atomic(|| {
        for id in ids {
            let job = db.job(*id)?.ok_or("Druck nicht gefunden")?;
            if !private {
                continue;
            }
            if let Some(o) = db.job_order(*id)? {
                return Err(format!("„{}“ gehört zu Auftrag {}. Nimm den Druck dort erst heraus.", job.filename, crate::orders::order_number(o)));
            }
            let booked = db.stocked_jobs()?.iter().filter(|(j, _)| j == id).map(|(_, n)| n).sum::<i64>();
            if booked > auto_booked(db, *id)?.unwrap_or(0) {
                return Err(format!("„{}“ ist von Hand ins Inventar gebucht. Buch die Teile dort erst aus.", job.filename));
            }
        }
        for id in ids {
            db.c().execute("UPDATE jobs SET private = ?2 WHERE id = ?1", params![id, private as i64]).map_err(err)?;
            // back on stock only if Layra had put it there before
            if auto_booked(db, *id)?.is_some() {
                rebook(db, *id)?;
            }
        }
        Ok(())
    })
}

/// Pieces on stock that Layra booked for a print itself, `None` if it never did.
fn auto_booked(db: &Db, job_id: i64) -> DbResult<Option<i64>> {
    db.c()
        .query_row("SELECT SUM(delta) FROM stock_moves WHERE job_id = ?1 AND reason = 'druck' AND note = ?2", params![job_id, AUTO], |r| r.get(0))
        .map_err(err)
}

/// The owner linked a print to an order or took the link away: takes back what Layra booked for
/// it and books it anew. Returns the articles whose stock changed.
pub fn rebook(db: &Db, job_id: i64) -> DbResult<Vec<i64>> {
    db.atomic(|| rebook_now(db, job_id))
}

fn rebook_now(db: &Db, job_id: i64) -> DbResult<Vec<i64>> {
    let rows = db
        .c()
        .query_all(
            "SELECT product_id, variant_id, order_id, SUM(delta) FROM stock_moves WHERE job_id = ?1 AND reason = 'druck' AND note = ?2
               AND product_id IN (SELECT id FROM products)
             GROUP BY product_id, variant_id, order_id HAVING SUM(delta) > 0",
            params![job_id, AUTO],
        )
        .map_err(err)?;
    let mut articles = Vec::new();
    for r in &rows {
        let (product, variant): Ware = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
        let (order_id, n): (Option<i64>, i64) = (r.get(2).map_err(err)?, r.get(3).map_err(err)?);
        db.book_pieces((product, variant), -n, &Move { job_id: Some(job_id), order_id, note: AUTO, ..Move::new("druck") })?;
        articles.push(product);
    }
    if !articles.is_empty() {
        db.set_job_split(job_id, &[])?;
    }
    articles.extend(book(db, job_id)?);
    articles.sort();
    articles.dedup();
    if !articles.is_empty() {
        crate::ebay_products::STOCK_CHANGED.notify_one();
    }
    Ok(articles)
}

/// A finished print the owner has to sort: which variant it is, or whether it worked at all.
pub struct Unsorted {
    pub job: Job,
    pub article: Product,
    pub good: bool,
}

pub fn unsorted(db: &Db) -> DbResult<Vec<Unsorted>> {
    if !db.automation().stock_prints {
        return Ok(Vec::new());
    }
    let since = (chrono::Utc::now() - Duration::days(ASK_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let rows = db
        .c()
        .query_all(
            "SELECT j.id FROM jobs j WHERE j.status IN ('finished', 'ended', 'interrupted') AND j.ended >= ?1 AND j.stock_skip = 0 AND j.manual = 0 AND j.archived = 0 AND j.private = 0
               AND NOT EXISTS (SELECT 1 FROM stock_moves m WHERE m.job_id = j.id)
               AND NOT EXISTS (SELECT 1 FROM stock_move_jobs m WHERE m.job_id = j.id)
               AND NOT EXISTS (SELECT 1 FROM order_jobs o WHERE o.job_id = j.id)
               AND NOT EXISTS (SELECT 1 FROM order_items i WHERE i.job_id = j.id)
             ORDER BY j.id",
            params![since],
        )
        .map_err(err)?;
    let one = |id: i64| -> DbResult<Option<Unsorted>> {
        let Some(job) = db.job(id)? else { return Ok(None) };
        let Some(article) = only_article(db, &job)? else { return Ok(None) };
        let good = job.status == "finished";
        // a good print of a clear article was booked when it ended
        let ask = !good || (db.has_variants(article.id) && variant_of(db, article.id, &job)?.is_none());
        Ok(ask.then_some(Unsorted { job, article, good }))
    };
    let ids = rows.iter().map(|r| r.get(0).map_err(err)).collect::<DbResult<Vec<i64>>>()?;
    db.many(&[], || ids.into_iter().filter_map(|id| one(id).transpose()).collect())
}

#[derive(serde::Serialize)]
pub struct FilePart {
    pub file: String,
    pub name: String,
}

/// What the files of the slicer say about an article.
#[derive(serde::Serialize)]
pub struct FromFiles {
    pub name: String,
    pub details: String,
    /// Pieces one print gives, 0 if a piece takes several prints.
    pub print_pieces: i64,
    /// "teile": the files together are one piece, "varianten": each is the article in another
    /// color, "einzeln": each is an article of its own, and this is the first.
    pub mode: &'static str,
    /// The files with the name of the part in each of them.
    pub names: Vec<FilePart>,
    /// Names of these variants ("Rot", "Blau"), if the files say them.
    pub variants: Vec<String>,
    pub shortage: Option<String>,
    pub calc: ItemCalc,
}

/// What the names have in common, and what is left of each: "Box Rot", "Box Blau" → "Box".
fn common_name(names: &[String]) -> (String, Vec<String>) {
    let split: Vec<Vec<&str>> = names.iter().map(|n| n.split_whitespace().collect()).collect();
    let first = &split[0];
    let same = (0..first.len()).take_while(|i| split.iter().all(|w| w.get(*i).is_some_and(|x| x.to_lowercase() == first[*i].to_lowercase()))).count();
    (first[..same].join(" "), split.iter().map(|w| w[same..].join(" ")).collect())
}

fn distinct(names: &[String]) -> bool {
    names.iter().enumerate().all(|(i, n)| !n.is_empty() && !names[..i].contains(n))
}

/// Reads an article from its sliced files. Several files are parts of one piece, unless they take
/// the same time and filament (then they are the article in several colors) or their names have
/// nothing in common (then they are different articles). `mode` says it, if the owner knows better.
pub fn from_files(db: &Db, files: &[(String, Sliced)], mode: &str) -> DbResult<Option<FromFiles>> {
    let near = |a: f64, b: f64| (a - b).abs() <= 0.1 * a.max(b);
    // a print as G-code and as project counts once
    let name = |f: &(String, Sliced)| words(&crate::workflow::part_name(&f.0));
    let colors = |s: &Sliced| s.filaments.iter().map(|f| f.color.clone()).collect::<Vec<_>>();
    let twice = |a: &(String, Sliced), b: &(String, Sliced)| {
        name(a) == name(b) && near(a.1.seconds, b.1.seconds) && near(a.1.grams(), b.1.grams()) && colors(&a.1) == colors(&b.1)
    };
    let mut once: Vec<(String, Sliced)> = Vec::new();
    for f in files {
        if !once.iter().any(|x| twice(x, f)) {
            once.push(f.clone());
        }
    }
    let files = &once[..];
    let Some((_, first)) = files.first() else { return Ok(None) };
    let alike = || files.iter().all(|(_, s)| near(s.seconds, first.seconds) && near(s.grams(), first.grams()));
    let parts: Vec<String> = files.iter().map(|(n, _)| crate::workflow::part_name(n)).collect();
    let (common, rest) = common_name(&parts);
    let several = files.len() > 1 && mode != "teile";
    let variants = several && (mode == "varianten" || (mode.is_empty() && alike()));
    let single = several && !variants && (mode == "einzeln" || common.is_empty());
    let names = files.iter().zip(&parts).map(|(f, n)| FilePart { file: f.0.clone(), name: n.clone() }).collect();
    let files = if single { &files[..1] } else { files };
    let used = if variants { &files[..1] } else { files };
    let plates: usize = used.iter().map(|(_, s)| s.plates.max(1)).sum();
    let mut pieces = used.iter().map(|(_, s)| s.pieces.unwrap_or(1)).min().unwrap_or(1).clamp(1, 10_000);
    // several plates full of the same part: the calculation is for one of them
    let equal = used.len() == 1 && plates > 1 && first.pieces.is_some_and(|n| n % plates == 0);
    if equal {
        pieces /= plates;
    }
    let spools = db.spools(false)?;
    let channel = if db.ebay_settings().fee_all_orders { "ebay" } else { "direkt" };
    let mut calc = ItemCalc {
        quantity: pieces as u32,
        labor_minutes: db.usual_labor()?,
        channel: channel.into(),
        shipping: if channel == "ebay" { db.cheapest_shipping() } else { 0.0 },
        note: format!("Druckzeit und Filament aus {}.", files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>().join(", ")),
        ..Default::default()
    };
    crate::slicer::apply(&mut calc, used, Some(pieces), &spools);
    if equal {
        calc.hours /= plates as f64;
        calc.filaments.iter_mut().for_each(|f| f.grams /= plates as f64);
        calc.prints = 1;
    }
    calc.files = files.iter().map(|f| f.0.clone()).collect();
    calc.result = Some(crate::item_calc::compute(db, &calc));
    let mut described = files.to_vec();
    let mut colored = Vec::new();
    if variants {
        described.iter_mut().flat_map(|(_, s)| &mut s.filaments).for_each(|f| f.color.clear());
        let colors = files.iter().map(|(_, s)| crate::slicer::color_name(s, &spools)).collect();
        colored = [rest, colors].into_iter().find(|l: &Vec<String>| distinct(l)).unwrap_or_default();
    }
    Ok(Some(FromFiles {
        name: if single || common.is_empty() { parts[0].clone() } else { common },
        details: crate::slicer::describe(&described, &spools),
        print_pieces: if plates == 1 || equal { pieces as i64 } else { 0 },
        mode: if single { "einzeln" } else if variants { "varianten" } else { "teile" },
        names,
        variants: colored,
        shortage: crate::slicer::shortage(std::slice::from_ref(&calc), &spools),
        calc,
    }))
}

/// Articles that are being printed right now.
pub fn printing(db: &Db) -> DbResult<Vec<i64>> {
    let rows = db.c().query_all("SELECT model_id, filename FROM jobs WHERE status = 'running'", []).map_err(err)?;
    let mut out = Vec::new();
    for r in &rows {
        out.extend(articles_of(db, r.get(0).map_err(err)?, &r.get::<_, String>(1).map_err(err)?, true)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;
    use crate::slicer::Filament;
    use crate::variants::{VariantInput, VariantsInput};
    use crate::workflow::{link_print, todo, State};
    use serde_json::{json, Value};

    fn article(db: &Db, name: &str, pieces: i64) -> i64 {
        db.create_product(&ProductInput { name: name.into(), price: 9.0, print_pieces: Some(pieces), ..Default::default() }).unwrap()
    }

    fn with_colors(db: &Db, id: i64, colors: &[&str]) -> Vec<i64> {
        let variants = colors.iter().map(|c| VariantInput { values: vec![c.to_string()], ..Default::default() }).collect();
        db.set_variants(id, &VariantsInput { attrs: "Farbe".into(), variants }).unwrap().iter().map(|v| v.id).collect()
    }

    fn start(db: &Db, file: &str) -> i64 {
        let job = db.create_job("u1", file, None).unwrap();
        db.update_job_progress(job, 0.0, 3600.0, None).unwrap();
        crate::workflow::print_started(db, job, file);
        job
    }

    fn print(db: &Db, file: &str) -> i64 {
        let job = start(db, file);
        db.finish_job(job, "finished").unwrap();
        crate::workflow::print_ended(db, job);
        ended(db, job);
        job
    }

    fn stock(db: &Db, id: i64) -> i64 {
        db.product(id).unwrap().unwrap().stock
    }

    fn purchase(id: &str, sku: &str, quantity: i64) -> Value {
        json!({
            "orderId": id, "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "buyer": { "username": "kaeufer" },
            "pricingSummary": { "total": { "value": "9.00" }, "deliveryCost": { "value": "0.00" } },
            "lineItems": [{ "lineItemId": id, "sku": sku, "title": "Halter", "quantity": quantity, "lineItemCost": { "value": "9.00" },
                "lineItemFulfillmentInstructions": { "shipByDate": format!("2027-01-0{id}T22:59:59.000Z") } }]
        })
    }

    #[test]
    fn finds_the_article_of_a_print() {
        let db = Db::open_memory();
        let halter = article(&db, "Halter", 1);
        let gross = article(&db, "Halter Groß", 1);
        let of = |file: &str, strict: bool| articles_of(&db, None, file, strict).unwrap();
        assert_eq!(of("Halter_PLA_1h9m.gcode", true), vec![halter]);
        assert_eq!(of("/sd/halter_v2_0.2mm_PETG_45m.gcode.3mf", true), vec![halter]);
        assert_eq!(of("Halter_Groß_PLA_2h.gcode", true), vec![gross], "the longer name fits better");
        assert_eq!((of("Halter_Müller_PLA_2h.gcode", true), of("Halter_Müller_PLA_2h.gcode", false)), (vec![], vec![halter]));
        assert!(of("Vase.gcode", false).is_empty());
        // the name of the sliced file
        let calc = ItemCalc { files: vec!["kabelclip_6er_PLA_3h1m.gcode".into()], quantity: 6, ..Default::default() };
        let clip = db.create_product(&ProductInput { name: "Clips für den Schreibtisch".into(), calc: Some(calc), ..Default::default() }).unwrap();
        assert_eq!(of("kabelclip_6er_PLA_3h1m.gcode", true), vec![clip]);
        // two articles with the same name are not clear
        article(&db, "halter", 1);
        assert_eq!(of("Halter_PLA_1h9m.gcode", true).len(), 2);
    }

    #[test]
    fn article_from_sliced_files() {
        let db = Db::open_memory();
        for (name, hex) in [("Weiß", "#FFFFFF"), ("Schwarz", "#111111")] {
            db.create_spools(&crate::db::SpoolInput { material: "PLA".into(), color_name: name.into(), color_hex: hex.into(), price: 20.0, count: 1, ..Default::default() }).unwrap();
        }
        let file = |name: &str, seconds: f64, grams: f64, color: &str, plates: usize, pieces: Option<usize>| {
            let f = Filament { slot: 1, material: "PLA".into(), color: color.into(), grams };
            (name.to_string(), Sliced { seconds, filaments: vec![f], plates, pieces, ..Default::default() })
        };
        let read = |files: &[(String, Sliced)], mode: &str| from_files(&db, files, mode).unwrap().unwrap();
        let grams = |a: &FromFiles| a.calc.filaments.iter().map(|f| f.grams).sum::<f64>().round();

        let a = read(&[file("Kabel_Halter_PLA_1h.gcode", 3600.0, 20.0, "#000000", 1, Some(4))], "");
        assert_eq!((a.name.as_str(), a.details.as_str(), a.print_pieces), ("Kabel Halter", "PLA, Schwarz", 4));
        assert_eq!((a.calc.hours, a.calc.quantity, a.calc.labor_minutes, a.calc.per_piece_sale), (1.0, 4, LABOR_MINUTES, true));
        let r = a.calc.result.as_ref().unwrap();
        assert!(r.price_per_piece > r.cost_per_piece && r.cost_per_piece > 0.1, "{r:?}");
        // two plates full of the same part: the calculation is for one plate
        let a = read(&[file("Clip.3mf", 7200.0, 60.0, "#FFFFFF", 2, Some(12))], "");
        assert_eq!((a.print_pieces, a.calc.quantity, a.calc.hours, grams(&a), a.calc.prints), (6, 6, 1.0, 30.0, 1));
        // two plates with different parts are one piece
        let a = read(&[file("Lampe.3mf", 7200.0, 60.0, "#FFFFFF", 2, None)], "");
        assert_eq!((a.print_pieces, a.calc.quantity, a.calc.hours, a.calc.prints), (0, 1, 2.0, 2));

        // the same print in two colors, or two parts
        let two = [file("Halter_Weiß_PLA_1h.gcode", 3600.0, 20.0, "#FFFFFF", 1, Some(2)), file("Halter_Schwarz_PLA_1h2m.gcode", 3700.0, 20.5, "#000000", 1, Some(2))];
        let a = read(&two, "");
        assert_eq!((a.name.as_str(), a.variants.join("/")), ("Halter", "Weiß/Schwarz".into()));
        assert_eq!((a.mode, a.print_pieces, grams(&a), a.details.as_str(), a.calc.files.len()), ("varianten", 2, 20.0, "PLA", 2));
        let a = read(&two, "teile");
        assert_eq!((a.mode, a.print_pieces, a.calc.quantity, grams(&a), a.details.as_str()), ("teile", 0, 2, 41.0, "PLA, Weiß und Schwarz"));
        assert_eq!((a.name.as_str(), a.variants.len()), ("Halter", 0));
        // the color of the filament, if the names say nothing
        let a = read(&[file("Halter.gcode", 3600.0, 20.0, "#FFFFFF", 1, None), file("Halter_PLA.gcode", 3600.0, 20.0, "#000000", 1, None)], "");
        assert_eq!((a.name.as_str(), a.variants.join("/")), ("Halter", "Weiß/Schwarz".into()));
        // nothing in common: the first of several articles
        let other = [two[0].clone(), file("Deckel.gcode", 900.0, 5.0, "#FFFFFF", 1, Some(1))];
        let a = read(&other, "");
        assert_eq!((a.mode, a.print_pieces, a.calc.hours, a.name.as_str()), ("einzeln", 2, 1.0, "Halter Weiß"));
        assert_eq!((a.names[1].file.as_str(), a.names[1].name.as_str(), a.calc.files.len()), ("Deckel.gcode", "Deckel", 1));
        // the same print as G-code and as project
        let a = read(&[file("Vase_PLA_1h.gcode", 3600.0, 20.0, "#FFFFFF", 1, None), file("Vase.3mf", 3590.0, 20.1, "#FFFFFF", 1, None)], "");
        assert_eq!((a.mode, a.names.len(), a.calc.files.len(), a.print_pieces), ("teile", 1, 1, 1));
        assert_eq!(read(&two, "einzeln").name, "Halter Weiß");
        let a = read(&other, "teile");
        assert_eq!((a.mode, a.print_pieces, a.calc.quantity, a.calc.hours, a.name.as_str()), ("teile", 0, 1, 1.25, "Halter Weiß"));

        // work per print as in the newest calculated article
        db.create_product(&ProductInput { name: "Vase".into(), calc: Some(ItemCalc { labor_minutes: 4.0, ..Default::default() }), ..Default::default() }).unwrap();
        assert_eq!(read(&two, "").calc.labor_minutes, 4.0);
        assert!(from_files(&db, &[], "").unwrap().is_none());
    }

    #[test]
    fn finished_prints_go_on_stock() {
        let db = Db::open_memory();
        let id = article(&db, "Halter", 4);
        let job = print(&db, "Halter_PLA_1h.gcode");
        assert_eq!(stock(&db, id), 4);
        let m = db.stock_moves(Some(id), 1).unwrap().remove(0);
        assert_eq!((m.reason.as_str(), m.note.as_str(), m.job_id), ("druck", AUTO, Some(job)));
        ended(&db, job);
        assert_eq!(stock(&db, id), 4, "only once");
        // the first print shows how long it takes
        let calc = db.product_calc(id).unwrap().unwrap();
        assert_eq!((calc.hours, calc.quantity, calc.files.as_slice()), (1.0, 4, ["Halter_PLA_1h.gcode".to_string()].as_slice()));

        // failed, for somebody else, not wanted or switched off
        let failed = start(&db, "Halter_PLA_1h.gcode");
        db.finish_job(failed, "failed").unwrap();
        ended(&db, failed);
        print(&db, "Halter_Müller.gcode");
        db.update_product(id, &ProductInput { name: "Halter".into(), print_pieces: Some(0), ..Default::default() }).unwrap();
        print(&db, "Halter_PLA_1h.gcode");
        db.update_product(id, &ProductInput { name: "Halter".into(), print_pieces: Some(4), ..Default::default() }).unwrap();
        db.save_automation(&crate::workflow::Automation { stock_prints: false, ..Default::default() }).unwrap();
        print(&db, "Halter_PLA_1h.gcode");
        assert_eq!(stock(&db, id), 4);
    }

    #[test]
    fn private_prints_stay_out_of_stock_and_orders() {
        let db = Db::open_memory();
        let id = article(&db, "Halter", 4);
        let job = print(&db, "Halter_PLA_1h.gcode");
        let private = |on| set_private(&db, &[job], on);
        private(true).unwrap();
        private(true).unwrap();
        assert_eq!(stock(&db, id), 0, "what Layra booked goes out again");
        let order = db.create_order(&Default::default()).unwrap();
        assert!(link_print(&db, job, Some(order)).is_err());
        assert!(db.add_item(order, &crate::orders::ItemInput { job_id: Some(job), description: "a".into(), ..Default::default() }).is_err());
        private(false).unwrap();
        private(false).unwrap();
        assert_eq!(stock(&db, id), 4);
        // never booked by Layra: taking the mark away books nothing
        let other = db.create_job("u1", "Halter_PLA_1h.gcode", None).unwrap();
        set_private(&db, &[other], true).unwrap();
        db.finish_job(other, "finished").unwrap();
        ended(&db, other);
        set_private(&db, &[other], false).unwrap();
        assert_eq!(stock(&db, id), 4);
        // booked by hand or in an order: the owner has to decide, and none is changed
        db.adjust_product_stock(id, 1, &Move { job_id: Some(other), ..Move::new("druck") }).unwrap();
        assert!(set_private(&db, &[job, other], true).is_err());
        assert!(!db.job(job).unwrap().unwrap().private);
        link_print(&db, job, Some(order)).unwrap();
        assert!(private(true).unwrap_err().contains("Auftrag"));
        // the article is deleted: its prints can still be moved and marked
        db.delete_product(id).unwrap();
        link_print(&db, job, None).unwrap();
        set_private(&db, &[job, other], true).unwrap();
    }

    #[test]
    fn variant_by_file_name_or_filament() {
        let db = Db::open_memory();
        let id = article(&db, "Halter", 1);
        let v = with_colors(&db, id, &["Rot", "Rot matt", "Schwarz"]);
        let stock = |i: usize| db.variant(v[i]).unwrap().unwrap().stock;
        print(&db, "Halter_Rot_PLA_1h.gcode");
        print(&db, "Halter_Rot_matt_PLA_1h.gcode");
        assert_eq!((stock(0), stock(1), stock(2)), (1, 1, 0));
        // the spool says black
        let spool = db.create_spools(&crate::db::SpoolInput { material: "PLA".into(), color_name: "Schwarz".into(), color_hex: "#000000".into(), count: 1, ..Default::default() }).unwrap()[0];
        let job = start(&db, "Halter_PLA_1h.gcode");
        db.add_usage(job, 0, Some(spool), 2000.0).unwrap();
        db.finish_job(job, "finished").unwrap();
        ended(&db, job);
        assert_eq!(stock(2), 1);

        // nothing says it: the owner is asked
        assert!(todo(&db).unwrap().is_empty());
        let job = print(&db, "Halter_PLA_1h.gcode");
        let t = todo(&db).unwrap().remove(0);
        assert_eq!((t.key, t.product_id, t.job_id, t.order_id), ("einlagern", Some(id), Some(job), 0));
        db.skip_stock(job, true).unwrap();
        assert!(todo(&db).unwrap().is_empty());
        // Layra was off when the print ended
        let job = start(&db, "Halter_Rot_PLA_1h.gcode");
        db.finish_job(job, "interrupted").unwrap();
        ended(&db, job);
        assert!(todo(&db).unwrap()[0].hint.contains("nicht, ob er gelungen ist"));
        assert_eq!(stock(0), 1);
    }

    #[test]
    fn variants_with_models_of_their_own() {
        let db = Db::open_memory();
        let model = |file: &str| db.add_model(&Default::default(), file, "model/stl", b"solid", b"png").unwrap();
        let (small, big) = (model("Halter_Klein.stl"), model("Topf.stl"));
        let guess = |hours: f64| ItemCalc { source: "modell".into(), hours, labor_minutes: 7.0, size_mm: [50.0, 40.0, 30.0], quantity: 1, filaments: vec![crate::item_calc::Filament { grams: 30.0, price_per_kg: 20.0, ..Default::default() }], ..Default::default() };
        let id = article(&db, "Halter", 1);
        db.update_product(id, &ProductInput { name: "Halter".into(), price: 9.0, cost: 1.0, ..Default::default() }).unwrap();
        let row = |name: &str, price: f64, model_id: Option<i64>| VariantInput { values: vec![name.into()], price, model_id, cost: if model_id.is_some() { 3.0 } else { 0.0 }, calc: Some(guess(5.0)), ..Default::default() };
        let set = |rows| db.set_variants(id, &VariantsInput { attrs: "Ausführung".into(), variants: rows });
        assert!(set(vec![row("Mini", 0.0, Some(99))]).is_err(), "no such model");
        let v = set(vec![row("Mini", 5.0, Some(small)), row("Maxi", 15.0, Some(big)), row("Normal", 0.0, None)]).unwrap();
        assert_eq!(v.iter().map(|v| (v.model_id, v.cost, v.calc.is_some())).collect::<Vec<_>>(), [(Some(small), 3.0, true), (Some(big), 3.0, true), (None, 0.0, false)]);
        assert!(db.delete_model(big).unwrap_err().contains("Halter (Maxi)"));
        assert_eq!(db.model_products().unwrap()[&big], [(id, "Halter".to_string())]);

        // an order takes price, cost, print and size of the variant
        let order = db.create_order(&Default::default()).unwrap();
        db.add_product_item(order, id, 2.0, Some(v[1].id)).unwrap();
        db.add_product_item(order, id, 1.0, Some(v[2].id)).unwrap();
        let items = db.items(order).unwrap();
        assert_eq!(items.iter().map(|i| (i.unit_price, i.cost)).collect::<Vec<_>>(), [(15.0, 3.0), (9.0, 1.0)]);
        let calcs = db.order_calcs(order).unwrap();
        assert_eq!((calcs.len(), calcs[0].1.hours), (1, 10.0));
        db.delete_order(order).unwrap();

        // the print is found by the model, and shows what the estimate only guessed
        let stock = |i: usize| db.variant(v[i].id).unwrap().unwrap().stock;
        print(&db, "Topf_PLA_1h.gcode");
        print(&db, "Halter_Klein.gcode");
        assert_eq!((stock(0), stock(1), stock(2)), (1, 1, 0));
        let maxi = db.variant(v[1].id).unwrap().unwrap();
        let calc = maxi.calc.unwrap();
        assert_eq!((calc.source.as_str(), calc.hours, calc.labor_minutes, calc.size_mm), ("druck", 1.0, 7.0, [50.0, 40.0, 30.0]));
        assert!(db.product_calc(id).unwrap().is_none(), "says nothing about the article");
        // a name that fits all of them is a question for the owner
        print(&db, "Halter_PLA_1h.gcode");
        assert_eq!((stock(0), stock(1), stock(2)), (1, 1, 0));
        assert_eq!(todo(&db).unwrap().iter().filter(|t| t.key == "einlagern").count(), 1);
        assert_eq!(db.parts_on_stock().unwrap().0, 2);
    }

    #[test]
    fn articles_that_run_out() {
        let db = Db::open_memory();
        let id = article(&db, "Halter", 2);
        assert!(todo(&db).unwrap().is_empty());
        let calc = ItemCalc { files: vec!["Halter_PLA_1h.gcode".into()], ..Default::default() };
        db.update_product(id, &ProductInput { name: "Halter".into(), min_stock: Some(3), calc: Some(calc), ..Default::default() }).unwrap();
        let entry = || todo(&db).unwrap().into_iter().find(|t| t.key == "nachdrucken");
        let t = entry().unwrap();
        assert_eq!((t.product_id, t.state, t.hint.as_str()), (Some(id), State::Open, "0 auf Lager, mindestens 3 sollen da sein. Druckdatei: Halter_PLA_1h.gcode"));
        // it is being printed
        let job = start(&db, "Halter_PLA_1h.gcode");
        assert_eq!(entry().unwrap().state, State::Running);
        db.finish_job(job, "finished").unwrap();
        ended(&db, job);
        assert_eq!((stock(&db, id), entry().unwrap().state), (2, State::Open));
        print(&db, "Halter_PLA_1h.gcode");
        assert!(entry().is_none());
        // with variants each one counts
        let v = with_colors(&db, id, &["Rot", "Blau"]);
        db.book_pieces((id, Some(v[0])), 3, &Move::new("manuell")).unwrap();
        assert!(entry().unwrap().hint.starts_with("Blau: 0, "), "{}", entry().unwrap().hint);

        // eBay refused the listing
        db.set_ebay_product(id, &crate::ebay_products::EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        db.c().execute("UPDATE ebay_products SET error = 'Kategorie fehlt'", []).unwrap();
        let t = todo(&db).unwrap().into_iter().find(|t| t.key == "ebay").unwrap();
        assert_eq!((t.state, t.hint.as_str(), t.name.as_str()), (State::Problem, "Kategorie fehlt", "Halter"));
    }

    #[test]
    fn prints_for_orders_and_what_is_left() {
        let db = Db::open_memory();
        let id = article(&db, "Halter", 2);
        db.set_ebay_product(id, &crate::ebay_products::EbayProductInput { enabled: true, on_demand: Some(3), ..Default::default() }).unwrap();
        let buy = |n: &str, q: i64| crate::ebay_orders::import(&db, &purchase(n, &format!("LAYRA-P{id}"), q)).unwrap().unwrap();
        let (first, second, third) = (buy("1", 1), buy("2", 1), buy("3", 3));
        let step = |o: i64| {
            let f = crate::workflow::flow(&db, &db.order(o).unwrap().unwrap()).unwrap();
            (f.current, f.steps.iter().find(|s| s.key == "drucken").map(|s| s.state))
        };
        assert_eq!((step(first), stock(&db, id)), (("drucken", Some(State::Open)), 0));
        // two pieces: one for the first order, the other one for the second
        let job = print(&db, "Halter_PLA_1h.gcode");
        assert_eq!(db.job_order(job).unwrap(), Some(first));
        assert_eq!((step(first), step(second)), (("packen", Some(State::Done)), ("holen", None)));
        assert_eq!((step(third), stock(&db, id)), (("drucken", Some(State::Open)), 0));
        // the third needs three: two prints, one piece is left
        print(&db, "Halter_PLA_1h.gcode");
        assert_eq!((step(third), stock(&db, id)), (("drucken", Some(State::Open)), 0));
        let job = print(&db, "Halter_PLA_1h.gcode");
        assert_eq!((step(third), stock(&db, id)), (("packen", Some(State::Done)), 1));

        // the last print was for nobody: its pieces go on stock, and back again
        link_print(&db, job, None).unwrap();
        assert_eq!((step(third), stock(&db, id)), (("drucken", Some(State::Open)), 2));
        link_print(&db, job, Some(third)).unwrap();
        assert_eq!((step(third), stock(&db, id)), (("packen", Some(State::Done)), 1));
    }
}
