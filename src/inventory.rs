//! Inventory of finished prints: the stock of each article, where it is stored and every
//! change of it (booked in from a print, taken out for an order, sold on eBay, corrected).
//! The eBay quantity of an article always follows its stock.

use crate::db::{now, Db, DbResult};
use crate::many::Of;
use crate::sql::{params, OptionalExtension};
use serde::Serialize;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS stock_moves (
    id          INTEGER PRIMARY KEY,
    product_id  INTEGER NOT NULL,
    ts          TEXT NOT NULL,
    delta       INTEGER NOT NULL,
    stock_after INTEGER NOT NULL,
    reason      TEXT NOT NULL DEFAULT '',
    note        TEXT NOT NULL DEFAULT '',
    job_id      INTEGER,
    order_id    INTEGER
);
CREATE INDEX IF NOT EXISTS stock_moves_product ON stock_moves(product_id);
CREATE INDEX IF NOT EXISTS stock_moves_job ON stock_moves(job_id);
-- further prints of an object made of several prints (the first one is stock_moves.job_id)
CREATE TABLE IF NOT EXISTS stock_move_jobs (
    move_id INTEGER NOT NULL,
    job_id  INTEGER NOT NULL,
    PRIMARY KEY (move_id, job_id)
);
"#;

/// Why the stock changed: "druck" (booked in from a print), "manuell", "auftrag",
/// "ebay" (sold on eBay) or "korrektur" (number typed in).
#[derive(Clone, Debug, Default)]
pub struct Move<'a> {
    pub reason: &'a str,
    pub note: &'a str,
    pub job_id: Option<i64>,
    pub order_id: Option<i64>,
    /// Further prints that belong to the same object.
    pub more_jobs: &'a [i64],
    /// What each piece coming in is packed in, None: as set for the article.
    pub packaging: Option<&'a [crate::packaging::UsedInput]>,
    /// The packaging of pieces going out stays here.
    pub packaging_back: bool,
}

impl<'a> Move<'a> {
    pub fn new(reason: &'a str) -> Self {
        Self { reason, ..Default::default() }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct StockMove {
    pub id: i64,
    pub product_id: i64,
    pub product_name: String,
    pub ts: String,
    pub delta: i64,
    pub stock_after: i64,
    pub reason: String,
    pub note: String,
    pub job_id: Option<i64>,
    pub order_id: Option<i64>,
    /// All prints of this booking (job_id first).
    pub job_ids: Vec<i64>,
    pub variant_id: Option<i64>,
    /// "Rot / M" (empty: no variant).
    pub variant: String,
}

impl Db {
    /// Sets the stock of an article (and the eBay quantity) and logs the change.
    pub fn set_product_stock(&self, id: i64, stock: i64, m: &Move) -> DbResult<i64> {
        self.atomic(|| {
            let before = self.save_product_stock(id, stock, m)?;
            self.pack_moved((id, None), before, stock, m)?;
            Ok(stock)
        })
    }

    /// Returns the stock before.
    fn save_product_stock(&self, id: i64, stock: i64, m: &Move) -> DbResult<i64> {
        if stock < 0 {
            return Err("Der Bestand kann nicht negativ sein".into());
        }
        if self.has_variants(id) {
            let now: i64 = self.c().query_row("SELECT stock FROM products WHERE id = ?1", params![id], |r| r.get(0)).map_err(err)?;
            if now != stock {
                return Err("Der Artikel hat Varianten: ändere den Bestand bei der Variante".into());
            }
            return Ok(stock);
        }
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let before: i64 = tx
            .query_row("SELECT stock FROM products WHERE id = ?1", params![id], |r| r.get(0))
            .optional()
            .map_err(err)?
            .ok_or("Artikel nicht gefunden")?;
        tx.execute("UPDATE products SET stock = ?2 WHERE id = ?1", params![id, stock]).map_err(err)?;
        tx.execute("UPDATE ebay_products SET quantity = ?2 WHERE product_id = ?1", params![id, stock]).map_err(err)?;
        if stock != before {
            tx.execute(
                "INSERT INTO stock_moves (product_id, ts, delta, stock_after, reason, note, job_id, order_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, now(), stock - before, stock, m.reason, m.note.trim(), m.job_id, m.order_id],
            )
            .map_err(err)?;
            let move_id = tx.last_insert_rowid();
            for j in m.more_jobs.iter().filter(|j| Some(**j) != m.job_id) {
                tx.execute("INSERT OR IGNORE INTO stock_move_jobs (move_id, job_id) VALUES (?1, ?2)", params![move_id, j])
                    .map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        Ok(before)
    }

    /// Changes the stock by `delta` pieces (never below 0). Returns the new stock.
    pub fn adjust_product_stock(&self, id: i64, delta: i64, m: &Move) -> DbResult<i64> {
        self.atomic(|| {
            let now: i64 = self
                .c()
                .query_row("SELECT stock FROM products WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(err)?
                .ok_or("Artikel nicht gefunden")?;
            self.set_product_stock(id, (now + delta).max(0), m)
        })
    }

    /// All finished pieces on stock: count, production cost with packaging and selling price (€).
    pub fn parts_on_stock(&self) -> DbResult<(i64, f64, f64)> {
        let (mut pieces, mut cost, mut value) = (0, 0.0, 0.0);
        let products: Vec<_> = self.products()?.into_iter().filter(|p| p.stock > 0).collect();
        let ids: Vec<i64> = products.iter().map(|p| p.id).collect();
        let variants = self.many(&[(Of::Product, &ids)], || ids.iter().map(|p| self.variants(*p)).collect::<DbResult<Vec<_>>>())?;
        for (p, variants) in products.iter().zip(variants) {
            pieces += p.stock;
            if variants.is_empty() {
                cost += p.cost * p.stock as f64 + self.packed_value((p.id, None))?;
                value += p.price * p.stock as f64;
            }
            for v in &variants {
                cost += v.cost_or(p.cost) * v.stock as f64 + self.packed_value((p.id, Some(v.id)))?;
                value += v.price_or(p.price) * v.stock as f64;
            }
        }
        Ok((pieces, crate::orders::round2(cost), crate::orders::round2(value)))
    }

    /// Working time in the production cost of the finished pieces on stock (€).
    pub fn labor_on_stock(&self) -> DbResult<f64> {
        let products: Vec<_> = self.products()?.into_iter().filter(|p| p.stock > 0).collect();
        let ids: Vec<i64> = products.iter().map(|p| p.id).collect();
        let list = self.many(&[(Of::Product, &ids)], || ids.iter().map(|p| Ok((self.variants(*p)?, self.product_calc(*p)?))).collect::<DbResult<Vec<_>>>())?;
        let labor = |calc: &Option<crate::item_calc::ItemCalc>, cost: f64, n: i64| calc.as_ref().map_or(0.0, |c| c.labor_in(cost)) * n as f64;
        let of = |(p, (variants, calc)): (&crate::orders::Product, &(Vec<crate::variants::Variant>, _))| -> f64 {
            if variants.is_empty() {
                return labor(calc, p.cost, p.stock);
            }
            // a variant with a model of its own is a print of its own
            variants.iter().map(|v| labor(if v.model_id.is_some() { &v.calc } else { calc }, v.cost_or(p.cost), v.stock)).sum()
        };
        Ok(crate::orders::round2(products.iter().zip(&list).map(of).sum()))
    }

    /// The latest stock changes, newest first; optionally of one article.
    pub fn stock_moves(&self, product_id: Option<i64>, limit: i64) -> DbResult<Vec<StockMove>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT m.id, m.product_id, COALESCE(p.name, ''), m.ts, m.delta, m.stock_after, m.reason, m.note, m.job_id, m.order_id,
                   m.variant_id, COALESCE(v.vals, '')
                 FROM stock_moves m LEFT JOIN products p ON p.id = m.product_id LEFT JOIN product_variants v ON v.id = m.variant_id
                 WHERE CAST(?1 AS BIGINT) IS NULL OR m.product_id = ?1 ORDER BY m.id DESC LIMIT ?2",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![product_id, limit], |r| {
                Ok(StockMove {
                    id: r.get(0)?,
                    product_id: r.get(1)?,
                    product_name: r.get(2)?,
                    ts: r.get(3)?,
                    delta: r.get(4)?,
                    stock_after: r.get(5)?,
                    reason: r.get(6)?,
                    note: r.get(7)?,
                    job_id: r.get(8)?,
                    order_id: r.get(9)?,
                    job_ids: Vec::new(),
                    variant_id: r.get(10)?,
                    variant: serde_json::from_str::<Vec<String>>(&r.get::<_, String>(11)?).map(|v| v.join(" / ")).unwrap_or_default(),
                })
            })
            .map_err(err)?;
        let mut moves: Vec<StockMove> = rows.collect::<Result<_, _>>().map_err(err)?;
        let mut more = c.prepare("SELECT job_id FROM stock_move_jobs WHERE move_id = ?1 ORDER BY job_id").map_err(err)?;
        for m in &mut moves {
            m.job_ids.extend(m.job_id);
            let extra = more.query_map(params![m.id], |r| r.get::<_, i64>(0)).map_err(err)?;
            for j in extra {
                m.job_ids.push(j.map_err(err)?);
            }
        }
        Ok(moves)
    }

    /// Pieces booked into stock per print job (job id → pieces), 0 once the article is deleted.
    pub fn stocked_jobs(&self) -> DbResult<Vec<(i64, i64)>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT job, SUM(CASE WHEN p.id IS NULL THEN 0 ELSE delta END) FROM (
                   SELECT job_id AS job, product_id, delta FROM stock_moves WHERE job_id IS NOT NULL AND reason = 'druck'
                   UNION ALL
                   SELECT j.job_id, m.product_id, m.delta FROM stock_move_jobs j JOIN stock_moves m ON m.id = j.move_id WHERE m.reason = 'druck'
                 ) b LEFT JOIN products p ON p.id = b.product_id GROUP BY job ORDER BY job",
            )
            .map_err(err)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    #[test]
    fn moves_are_logged() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(2), location: Some("Regal 1".into()), ..Default::default() }).unwrap();
        assert_eq!(db.adjust_product_stock(id, 3, &Move { reason: "druck", job_id: Some(7), ..Move::new("druck") }).unwrap(), 5);
        db.adjust_product_stock(id, -1, &Move { order_id: Some(4), ..Move::new("auftrag") }).unwrap();
        // no change, no entry
        db.set_product_stock(id, 4, &Move::new("korrektur")).unwrap();
        let m = db.stock_moves(Some(id), 10).unwrap();
        assert_eq!(m.iter().map(|x| (x.delta, x.stock_after, x.reason.as_str())).collect::<Vec<_>>(),
            vec![(-1, 4, "auftrag"), (3, 5, "druck"), (2, 2, "korrektur")]);
        assert_eq!(m[0].product_name, "Vase");
        assert_eq!(db.stocked_jobs().unwrap(), vec![(7, 3)]);
        assert_eq!(db.products().unwrap()[0].location, "Regal 1");
        assert!(db.stock_moves(Some(id + 1), 10).unwrap().is_empty());
        // an object made of two prints: both prints count, once
        db.adjust_product_stock(id, 2, &Move { job_id: Some(8), more_jobs: &[8, 9], ..Move::new("druck") }).unwrap();
        assert_eq!(db.stock_moves(Some(id), 1).unwrap()[0].job_ids, vec![8, 9]);
        assert_eq!(db.stocked_jobs().unwrap(), vec![(7, 3), (8, 2), (9, 2)]);
        // the prints are free again when the article is gone
        db.delete_product(id).unwrap();
        assert_eq!(db.stocked_jobs().unwrap(), vec![(7, 0), (8, 0), (9, 0)]);
        let next = db.create_product(&ProductInput { name: "Schale".into(), ..Default::default() }).unwrap();
        assert!(db.stock_moves(Some(next), 10).unwrap().is_empty());
        assert_eq!(db.stock_moves(None, 10).unwrap().len(), 4);
    }
}
