//! Inventory of finished prints: the stock of each article, where it is stored and every
//! change of it (booked in from a print, taken out for an order, sold on eBay, corrected).
//! The eBay quantity of an article always follows its stock.

use crate::db::{now, Db, DbResult};
use rusqlite::{params, OptionalExtension};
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
"#;

/// Why the stock changed: "druck" (booked in from a print), "manuell", "auftrag",
/// "ebay" (sold on eBay) or "korrektur" (number typed in).
#[derive(Clone, Debug, Default)]
pub struct Move<'a> {
    pub reason: &'a str,
    pub note: &'a str,
    pub job_id: Option<i64>,
    pub order_id: Option<i64>,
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
}

impl Db {
    /// Sets the stock of an article (and the eBay quantity) and logs the change.
    pub fn set_product_stock(&self, id: i64, stock: i64, m: &Move) -> DbResult<i64> {
        if stock < 0 {
            return Err("Der Bestand kann nicht negativ sein".into());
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
        }
        tx.commit().map_err(err)?;
        Ok(stock)
    }

    /// Changes the stock by `delta` pieces (never below 0). Returns the new stock.
    pub fn adjust_product_stock(&self, id: i64, delta: i64, m: &Move) -> DbResult<i64> {
        let now: i64 = self
            .c()
            .query_row("SELECT stock FROM products WHERE id = ?1", params![id], |r| r.get(0))
            .optional()
            .map_err(err)?
            .ok_or("Artikel nicht gefunden")?;
        self.set_product_stock(id, (now + delta).max(0), m)
    }

    /// The latest stock changes, newest first; optionally of one article.
    pub fn stock_moves(&self, product_id: Option<i64>, limit: i64) -> DbResult<Vec<StockMove>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT m.id, m.product_id, COALESCE(p.name, ''), m.ts, m.delta, m.stock_after, m.reason, m.note, m.job_id, m.order_id
                 FROM stock_moves m LEFT JOIN products p ON p.id = m.product_id
                 WHERE ?1 IS NULL OR m.product_id = ?1 ORDER BY m.id DESC LIMIT ?2",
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
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Pieces booked into stock per print job (job id → pieces).
    pub fn stocked_jobs(&self) -> DbResult<Vec<(i64, i64)>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT job_id, SUM(delta) FROM stock_moves WHERE job_id IS NOT NULL AND reason = 'druck' GROUP BY job_id")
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
    }
}
