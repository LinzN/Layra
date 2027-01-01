//! Packaging of the finished pieces themselves, e.g. a plastic bag: which material a piece of an
//! article goes into. The material leaves the packaging stock when the piece goes on stock, is
//! part of its value there and a cost of the order the piece leaves for.

use crate::article_prints::Ware;
use crate::db::{now, Db, DbResult};
use crate::inventory::Move;
use crate::many::{Of, IN_LIST};
use crate::packaging::{Material, Used, UsedInput, MAX};
use crate::sql::{params, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
-- what one piece of an article goes into. variant_id 0 is for all variants without rows of their
-- own, packaging_id 0 says that a variant gets nothing
CREATE TABLE IF NOT EXISTS product_packaging (
    product_id   INTEGER NOT NULL,
    variant_id   INTEGER NOT NULL DEFAULT 0,
    packaging_id INTEGER NOT NULL,
    amount       REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (product_id, variant_id, packaging_id)
);
-- material that came on stock with pieces (above 0) or left with them (below 0), the sum is what
-- the pieces on stock are packed in. order_id: they left for this order
CREATE TABLE IF NOT EXISTS piece_packaging (
    id           INTEGER PRIMARY KEY,
    ts           TEXT NOT NULL,
    product_id   INTEGER NOT NULL,
    variant_id   INTEGER NOT NULL DEFAULT 0,
    packaging_id INTEGER,
    name         TEXT NOT NULL,
    unit         TEXT NOT NULL DEFAULT 'Stück',
    amount       REAL NOT NULL,
    price        REAL NOT NULL DEFAULT 0,
    job_id       INTEGER,
    order_id     INTEGER
);
CREATE INDEX IF NOT EXISTS piece_packaging_product ON piece_packaging(product_id);
CREATE INDEX IF NOT EXISTS piece_packaging_order ON piece_packaging(order_id);
"#;

/// Amounts below this are only the dust of adding and taking away.
const DUST: f64 = 1e-6;
const COLS: &str = "packaging_id, name, unit, amount, price";

/// What the pieces of an article are packed in, for the owner.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PackInfo {
    /// What one piece goes into.
    pub items: Vec<Used>,
    /// Its cost with the prices of today.
    pub cost: f64,
    /// Cost of the packaging the pieces on stock already have, for one of them.
    pub on_stock: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PackInput {
    /// None: the article, with all of its variants.
    pub variant_id: Option<i64>,
    pub items: Vec<UsedInput>,
    /// The pieces that are on stock already are packed like this as well.
    #[serde(default)]
    pub stock: bool,
}

fn used(r: &Row) -> crate::sql::Result<Used> {
    Ok(Used { id: r.get(0)?, name: r.get(1)?, unit: r.get(2)?, amount: r.get(3)?, price: r.get(4)? })
}

/// Adds up the rows of each material, with its average price.
fn sum(rows: impl IntoIterator<Item = Used>) -> Vec<Used> {
    let mut out: Vec<Used> = Vec::new();
    for r in rows {
        let value = r.amount * r.price;
        // deleted material has only its name
        match out.iter_mut().find(|u| u.id == r.id && (r.id.is_some() || u.name == r.name)) {
            Some(u) => (u.amount, u.price) = (u.amount + r.amount, u.price + value),
            None => out.push(Used { price: value, ..r }),
        }
    }
    out.retain(|u| u.amount.abs() > DUST);
    out.iter_mut().for_each(|u| u.price = (u.price / u.amount).max(0.0));
    out
}

fn value(list: &[Used]) -> f64 {
    list.iter().map(|u| u.amount * u.price).sum()
}

fn tidy_list(list: &[UsedInput], known: &[Material]) -> DbResult<Vec<UsedInput>> {
    let mut out: Vec<UsedInput> = Vec::new();
    for u in list {
        if !(0.0..=MAX).contains(&u.amount) {
            return Err("Ungültige Menge".into());
        }
        if !known.iter().any(|m| m.id == u.id) {
            return Err("Dieses Material gibt es nicht mehr".into());
        }
        match out.iter_mut().find(|o| o.id == u.id) {
            Some(o) => o.amount += u.amount,
            None => out.push(*u),
        }
    }
    out.retain(|u| u.amount > DUST);
    Ok(out)
}

impl Db {
    /// What one piece goes into, of a set what all of its pieces do.
    pub fn ware_packaging(&self, a: Ware) -> DbResult<Vec<UsedInput>> {
        let (a, n) = self.single(a)?;
        let sql = format!("SELECT variant_id, packaging_id, amount, product_id FROM product_packaging WHERE product_id {IN_LIST} ORDER BY packaging_id");
        let rows: Vec<(i64, UsedInput)> =
            self.select_of(Of::Product, "product_packaging", a.0, &sql, |r| Ok((r.get(0)?, UsedInput { id: r.get(1)?, amount: r.get(2)? })))?;
        let own = a.1.unwrap_or(0);
        let of = if rows.iter().any(|r| r.0 == own) { own } else { 0 };
        Ok(rows.into_iter().filter(|r| r.0 == of && r.1.id != 0).map(|r| UsedInput { amount: r.1.amount * n as f64, ..r.1 }).collect())
    }

    /// What the pieces on stock are packed in, all together.
    fn packed_on_stock(&self, a: Ware) -> DbResult<Vec<Used>> {
        let sql = format!("SELECT {COLS}, variant_id, product_id FROM piece_packaging WHERE product_id {IN_LIST} ORDER BY id");
        let rows: Vec<(i64, Used)> = self.select_of(Of::Product, "piece_packaging", a.0, &sql, |r| Ok((r.get(5)?, used(r)?)))?;
        let mut list = sum(rows.into_iter().filter(|r| r.0 == a.1.unwrap_or(0)).map(|r| r.1));
        list.retain(|u| u.amount > 0.0);
        Ok(list)
    }

    /// Its cost.
    pub fn packed_value(&self, a: Ware) -> DbResult<f64> {
        Ok(value(&self.packed_on_stock(a)?))
    }

    pub fn pack_info(&self, a: Ware, stock: i64, materials: &[Material]) -> DbResult<PackInfo> {
        let items: Vec<Used> = self
            .ware_packaging(a)?
            .iter()
            .filter_map(|u| materials.iter().find(|m| m.id == u.id).map(|m| Used { id: Some(m.id), name: m.name.clone(), unit: m.unit.clone(), amount: u.amount, price: m.price }))
            .collect();
        let on_stock = if stock > 0 { self.packed_value(a)? / stock as f64 } else { 0.0 };
        Ok(PackInfo { cost: value(&items), items, on_stock })
    }

    /// Packaging of the pieces that left the stock for an order.
    pub fn order_piece_packaging(&self, order_id: i64) -> DbResult<Vec<Used>> {
        let sql = format!("SELECT packaging_id, name, unit, -amount, price, order_id FROM piece_packaging WHERE order_id {IN_LIST} ORDER BY id");
        Ok(sum(self.select_of(Of::Order, "piece_packaging_order", order_id, &sql, used)?))
    }

    /// Its cost for every order that has some.
    pub fn piece_packaging_costs(&self) -> DbResult<HashMap<i64, f64>> {
        let rows = self.c().query_all("SELECT order_id, -SUM(amount * price) FROM piece_packaging WHERE order_id IS NOT NULL GROUP BY order_id", []).map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0usize)?, r.get(1usize)?))).collect::<crate::sql::Result<_>>().map_err(err)
    }

    /// Material for the pieces of an order that did not come from the stock, where they would have
    /// got it already.
    pub(crate) fn pieces_to_pack(&self, order_id: i64) -> DbResult<Vec<UsedInput>> {
        let mut wares: Vec<(Ware, i64)> = Vec::new();
        for i in self.items(order_id)? {
            let Some(p) = i.product_id else { continue };
            match wares.iter_mut().find(|w| w.0 == (p, i.variant_id)) {
                Some(w) => w.1 += i.count() as i64,
                None => wares.push(((p, i.variant_id), i.count() as i64)),
            }
        }
        let mut out: Vec<UsedInput> = Vec::new();
        for (a, n) in wares {
            let n = (n - self.pieces_for(order_id, a)?).max(0);
            for u in self.ware_packaging(a)?.iter().filter(|_| n > 0) {
                let amount = u.amount * n as f64;
                match out.iter_mut().find(|o| o.id == u.id) {
                    Some(o) => o.amount += amount,
                    None => out.push(UsedInput { id: u.id, amount }),
                }
            }
        }
        Ok(out)
    }

    /// Pieces that left the stock for an order.
    fn pieces_for(&self, order_id: i64, a: Ware) -> DbResult<i64> {
        self.c()
            .query_row(
                "SELECT COALESCE(-SUM(delta), 0) FROM stock_moves WHERE order_id = ?1 AND product_id = ?2 AND COALESCE(variant_id, 0) = ?3 AND reason <> 'druck'",
                params![order_id, a.0, a.1.unwrap_or(0)],
                |r| r.get(0),
            )
            .map_err(err)
    }

    /// Sets what the pieces of an article go into.
    pub fn set_ware_packaging(&self, product_id: i64, p: &PackInput) -> DbResult<()> {
        self.atomic(|| {
            let product = self.product(product_id)?.ok_or("Artikel nicht gefunden")?;
            self.no_set(p.variant_id)?;
            let variants = self.singles(product_id)?;
            let list = tidy_list(&p.items, &self.packaging()?)?;
            if p.variant_id.is_some_and(|v| !variants.iter().any(|x| x.id == v)) {
                return Err("Variante nicht gefunden".into());
            }
            match p.variant_id {
                Some(v) => self.c().execute("DELETE FROM product_packaging WHERE product_id = ?1 AND variant_id = ?2", params![product_id, v]),
                None => self.c().execute("DELETE FROM product_packaging WHERE product_id = ?1", params![product_id]),
            }
            .map_err(err)?;
            let nothing = [UsedInput { id: 0, amount: 0.0 }];
            for u in if list.is_empty() && p.variant_id.is_some() { &nothing[..] } else { &list[..] } {
                self.c()
                    .execute(
                        "INSERT INTO product_packaging (product_id, variant_id, packaging_id, amount) VALUES (?1, ?2, ?3, ?4)",
                        params![product_id, p.variant_id.unwrap_or(0), u.id, u.amount],
                    )
                    .map_err(err)?;
            }
            if !p.stock {
                return Ok(());
            }
            if variants.is_empty() {
                return self.repack((product_id, None), product.stock, &list);
            }
            for v in variants.iter().filter(|v| p.variant_id.is_none_or(|id| id == v.id)) {
                self.repack((product_id, Some(v.id)), v.stock, &list)?;
            }
            Ok(())
        })
    }

    /// The pieces on stock are packed like this now. Only the difference goes from or to the
    /// material stock.
    pub(crate) fn repack(&self, a: Ware, stock: i64, list: &[UsedInput]) -> DbResult<()> {
        let have = self.packed_on_stock(a)?;
        for u in &have {
            let want = list.iter().find(|w| Some(w.id) == u.id).map_or(0.0, |w| w.amount * stock as f64);
            if u.amount - want > DUST {
                self.book_packaging(a, &Used { amount: want - u.amount, ..u.clone() }, None, None, true)?;
            }
        }
        for w in list {
            let missing = w.amount * stock as f64 - have.iter().find(|u| u.id == Some(w.id)).map_or(0.0, |u| u.amount);
            if missing > DUST {
                self.pack_new(a, w.id, missing, None)?;
            }
        }
        // nobody knows any more which print the material came with
        self.c().execute("UPDATE piece_packaging SET job_id = NULL WHERE product_id = ?1 AND variant_id = ?2", params![a.0, a.1.unwrap_or(0)]).map_err(err)?;
        Ok(())
    }

    /// Takes material from its stock for pieces that go on stock.
    fn pack_new(&self, a: Ware, material: i64, amount: f64, job: Option<i64>) -> DbResult<()> {
        let Some(m) = self.packaging()?.into_iter().find(|m| m.id == material) else { return Ok(()) };
        self.book_packaging(a, &Used { id: Some(m.id), name: m.name, unit: m.unit, amount, price: m.price }, job, None, true)
    }

    /// `u.amount` above 0 comes to the pieces on stock, below 0 it leaves them. `material`: from
    /// or to the stock of the material.
    fn book_packaging(&self, a: Ware, u: &Used, job: Option<i64>, order: Option<i64>, material: bool) -> DbResult<()> {
        let c = self.c();
        c.execute(
            "INSERT INTO piece_packaging (ts, product_id, variant_id, packaging_id, name, unit, amount, price, job_id, order_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![now(), a.0, a.1.unwrap_or(0), u.id, u.name, u.unit, u.amount, u.price, job, order],
        )
        .map_err(err)?;
        if let Some(id) = u.id.filter(|_| material) {
            c.execute("UPDATE packaging SET stock = stock - ?2 WHERE id = ?1", params![id, u.amount]).map_err(err)?;
        }
        Ok(())
    }

    /// The stock of an article changed from `before` to `after`, the move is already logged.
    pub(crate) fn pack_moved(&self, a: Ware, before: i64, after: i64, m: &Move) -> DbResult<()> {
        let n = (after - before).abs();
        let print = m.reason == "druck";
        let order = m.order_id.filter(|_| !print);
        if after > before {
            if let Some(o) = order {
                return self.packed_back(a, n, o);
            }
            let list = match m.packaging {
                Some(list) => tidy_list(list, &self.packaging()?)?,
                None => self.ware_packaging(a)?,
            };
            return list.iter().try_for_each(|u| self.pack_new(a, u.id, u.amount * n as f64, m.job_id.filter(|_| print)));
        }
        let have = self.packed_on_stock(a)?;
        if n == 0 || have.is_empty() {
            return Ok(());
        }
        // a booking that was wrong: the material is still there
        let back = print || m.reason == "korrektur" || m.packaging_back;
        let own = match m.job_id.filter(|_| print && after > 0) {
            Some(j) => self.packed_with(a, j, n)?,
            None => Vec::new(),
        };
        for u in &have {
            let amount = match own.iter().find(|o| o.id == u.id && o.name == u.name) {
                Some(o) => o.amount.min(u.amount),
                None if own.is_empty() => u.amount * n as f64 / before as f64,
                None => 0.0,
            };
            if amount > 0.0 {
                self.book_packaging(a, &Used { amount: -amount, ..u.clone() }, m.job_id.filter(|_| print), order, back)?;
            }
        }
        Ok(())
    }

    /// Material that `n` pieces of a print brought along, of which that many just left again.
    fn packed_with(&self, a: Ware, job: i64, n: i64) -> DbResult<Vec<Used>> {
        let key = params![a.0, a.1.unwrap_or(0), job];
        let left: i64 = self
            .c()
            .query_row("SELECT COALESCE(SUM(delta), 0) FROM stock_moves WHERE product_id = ?1 AND COALESCE(variant_id, 0) = ?2 AND job_id = ?3 AND reason = 'druck'", key, |r| r.get(0))
            .map_err(err)?;
        let part = n as f64 / (left.max(0) + n) as f64;
        let mut list = self.packed_rows("variant_id = ?2 AND job_id = ?3", a, job)?;
        list.retain(|u| u.amount > 0.0);
        list.iter_mut().for_each(|u| u.amount *= part);
        Ok(list)
    }

    /// Pieces of an order come back on stock with the packaging they left in.
    fn packed_back(&self, a: Ware, n: i64, order: i64) -> DbResult<()> {
        let gone = self.pieces_for(order, a)? + n;
        if gone <= 0 {
            return Ok(());
        }
        let part = (n as f64 / gone as f64).min(1.0);
        for u in self.packed_rows("variant_id = ?2 AND order_id = ?3", a, order)?.iter().filter(|u| u.amount < 0.0) {
            self.book_packaging(a, &Used { amount: -u.amount * part, ..u.clone() }, None, Some(order), false)?;
        }
        Ok(())
    }

    fn packed_rows(&self, filter: &str, a: Ware, id: i64) -> DbResult<Vec<Used>> {
        let rows = self
            .c()
            .query_all(&format!("SELECT {COLS} FROM piece_packaging WHERE product_id = ?1 AND {filter} ORDER BY id"), params![a.0, a.1.unwrap_or(0), id])
            .map_err(err)?;
        Ok(sum(rows.iter().map(used).collect::<crate::sql::Result<Vec<_>>>().map_err(err)?))
    }

    /// An article is deleted: orders keep the cost of what its pieces were packed in.
    pub(crate) fn forget_ware_packaging(&self, product_id: i64) -> DbResult<()> {
        for sql in [
            "DELETE FROM product_packaging WHERE product_id = ?1",
            "DELETE FROM piece_packaging WHERE product_id = ?1 AND order_id IS NULL",
            "UPDATE piece_packaging SET product_id = 0, variant_id = 0 WHERE product_id = ?1",
        ] {
            self.c().execute(sql, params![product_id]).map_err(err)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{OrderInput, ProductInput};
    use crate::packaging::MaterialInput;
    use crate::variants::{VariantInput, VariantsInput};

    fn bag(db: &Db, name: &str, price: f64) -> i64 {
        db.create_packaging(&MaterialInput { name: name.into(), kind: "produkt".into(), stock: 100.0, price, ..Default::default() }).unwrap()
    }

    fn left(db: &Db, id: i64) -> f64 {
        (db.packaging().unwrap().into_iter().find(|m| m.id == id).unwrap().stock * 1000.0).round() / 1000.0
    }

    fn vase(db: &Db, stock: i64) -> i64 {
        db.create_product(&ProductInput { name: "Vase".into(), price: 10.0, cost: 2.0, stock: Some(stock), ..Default::default() }).unwrap()
    }

    fn pack(db: &Db, p: i64, variant_id: Option<i64>, list: &[(i64, f64)], stock: bool) {
        let items = list.iter().map(|(id, amount)| UsedInput { id: *id, amount: *amount }).collect();
        db.set_ware_packaging(p, &PackInput { variant_id, items, stock }).unwrap();
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn pieces_take_their_bag_along() {
        let db = Db::open_memory();
        let (small, big) = (bag(&db, "Beutel S", 0.1), bag(&db, "Beutel L", 0.3));
        let p = vase(&db, 4);
        let value = || db.parts_on_stock().unwrap().1;
        // only for what comes later
        pack(&db, p, None, &[(small, 1.0)], false);
        assert_eq!((left(&db, small), value()), (100.0, 8.0));
        // and for the pieces that are there, twice changes nothing
        for _ in 0..2 {
            pack(&db, p, None, &[(small, 1.0)], true);
            assert_eq!((left(&db, small), value()), (96.0, 8.4));
        }
        pack(&db, p, None, &[(big, 1.0)], true);
        assert_eq!((left(&db, small), left(&db, big), value()), (100.0, 96.0, 9.2));

        // a new price is for the next pieces, an order pays the average
        db.restock_packaging(big, 96.0, 96.0 * 0.5).unwrap();
        db.adjust_product_stock(p, 4, &Move::new("manuell")).unwrap();
        assert_eq!((left(&db, big), value()), (188.0, 18.8));
        let o = db.create_order(&OrderInput::default()).unwrap();
        db.adjust_product_stock(p, -2, &Move { order_id: Some(o), ..Move::new("auftrag") }).unwrap();
        assert!(near(db.piece_packaging_costs().unwrap()[&o], 0.7));
        assert_eq!((left(&db, big), value()), (188.0, 14.1));
        // one comes back in its bag
        db.adjust_product_stock(p, 1, &Move { order_id: Some(o), ..Move::new("retoure") }).unwrap();
        assert!(near(db.piece_packaging_costs().unwrap()[&o], 0.35));
        assert_eq!((left(&db, big), value()), (188.0, 16.45));

        // given away with the bag or without it, and a typing error
        db.adjust_product_stock(p, -1, &Move::new("manuell")).unwrap();
        assert_eq!(left(&db, big), 188.0);
        db.adjust_product_stock(p, -1, &Move { packaging_back: true, ..Move::new("manuell") }).unwrap();
        assert_eq!(left(&db, big), 189.0);
        db.set_product_stock(p, 0, &Move::new("korrektur")).unwrap();
        assert_eq!((left(&db, big), value()), (194.0, 0.0));

        // material and article go, the order keeps its cost
        db.delete_packaging(big).unwrap();
        assert!(db.ware_packaging((p, None)).unwrap().is_empty());
        db.delete_product(p).unwrap();
        let used = db.order_piece_packaging(o).unwrap();
        assert_eq!((used.len(), used[0].id, used[0].name.as_str()), (1, None, "Beutel L"));
        assert!(near(used[0].amount, 1.0) && near(used[0].price, 0.35));
        assert!(near(db.packed_value((vase(&db, 1), None)).unwrap(), 0.0));
    }

    #[test]
    fn a_print_taken_back_gives_its_bag_back() {
        let db = Db::open_memory();
        let (small, big) = (bag(&db, "Beutel S", 0.1), bag(&db, "Beutel L", 0.3));
        let p = vase(&db, 0);
        let print = |job, n, list: Option<&[UsedInput]>| db.adjust_product_stock(p, n, &Move { job_id: Some(job), packaging: list, ..Move::new("druck") }).unwrap();
        pack(&db, p, None, &[(small, 1.0)], true);
        print(1, 3, None);
        print(2, 2, Some(&[UsedInput { id: big, amount: 2.0 }]));
        print(3, 1, Some(&[]));
        assert_eq!((left(&db, small), left(&db, big)), (97.0, 96.0));
        print(1, -3, None);
        assert_eq!((left(&db, small), left(&db, big)), (100.0, 96.0));
        print(2, -1, None);
        assert_eq!((left(&db, small), left(&db, big)), (100.0, 98.0));
        print(2, -1, None);
        print(3, -1, None);
        assert_eq!((left(&db, small), left(&db, big), db.packed_value((p, None)).unwrap()), (100.0, 100.0, 0.0));
        let bad = Move { packaging: Some(&[UsedInput { id: 99, amount: 1.0 }]), ..Move::new("druck") };
        assert!(db.adjust_product_stock(p, 1, &bad).is_err());
        assert_eq!(db.product(p).unwrap().unwrap().stock, 0, "nothing is booked");
    }

    #[test]
    fn variants_have_their_own() {
        let db = Db::open_memory();
        let (small, big) = (bag(&db, "Beutel S", 0.1), bag(&db, "Beutel L", 0.3));
        let p = vase(&db, 3);
        pack(&db, p, None, &[(small, 1.0)], true);
        let input = |list: &[(Option<i64>, &str, i64)]| VariantsInput {
            attrs: "Größe".into(),
            variants: list.iter().map(|(id, v, n)| VariantInput { id: *id, values: vec![v.to_string()], stock: Some(*n), ..Default::default() }).collect(),
        };
        // the pieces go over to the variants, with their bags
        let v = db.set_variants(p, &input(&[(None, "S", 2), (None, "L", 1), (None, "XL", 0)])).unwrap();
        assert_eq!(left(&db, small), 97.0);
        pack(&db, p, Some(v[1].id), &[(big, 1.0)], true);
        pack(&db, p, Some(v[2].id), &[], true);
        assert_eq!((left(&db, small), left(&db, big)), (98.0, 99.0));
        for x in &v {
            db.adjust_variant_stock(x.id, 1, &Move::new("manuell")).unwrap();
        }
        assert_eq!((left(&db, small), left(&db, big)), (97.0, 98.0));
        assert!(near(db.parts_on_stock().unwrap().1, 6.0 * 2.0 + 0.3 + 0.6));
        // a variant that is removed leaves its bags here
        db.set_variants(p, &input(&[(Some(v[0].id), "S", 3)])).unwrap();
        assert_eq!((left(&db, small), left(&db, big)), (97.0, 100.0));
        pack(&db, p, None, &[], true);
        assert_eq!(left(&db, small), 100.0);
    }

    #[test]
    fn what_is_printed_for_an_order_is_packed_with_it() {
        let db = Db::open_memory();
        let small = bag(&db, "Beutel S", 0.1);
        let p = vase(&db, 1);
        pack(&db, p, None, &[(small, 1.0)], true);
        let o = db.create_order(&OrderInput::default()).unwrap();
        db.add_product_item(o, p, 3.0, None).unwrap();
        let add = || crate::packaging::packing(&db, o).unwrap().add.iter().map(|u| (u.id, u.amount)).collect::<Vec<_>>();
        assert_eq!(add(), [(small, 3.0)]);
        db.adjust_product_stock(p, -1, &Move { order_id: Some(o), ..Move::new("auftrag") }).unwrap();
        assert_eq!(add(), [(small, 2.0)]);
        assert_eq!(crate::packaging::packing(&db, o).unwrap().pieces.len(), 1);
    }
}
