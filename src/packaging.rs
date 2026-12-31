//! Packaging material on stock (Lager → Verpackung): cartons, padding, tape. What an order was
//! packed with leaves the stock and counts as its cost, with the price of that day.

use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::sql::{params, Row};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS packaging (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL DEFAULT 'karton',
    length     REAL NOT NULL DEFAULT 0,
    width      REAL NOT NULL DEFAULT 0,
    height     REAL NOT NULL DEFAULT 0,
    unit       TEXT NOT NULL DEFAULT 'Stück',
    stock      REAL NOT NULL DEFAULT 0,
    price      REAL NOT NULL DEFAULT 0,
    per_parcel REAL NOT NULL DEFAULT 0,
    min_stock  REAL NOT NULL DEFAULT 0,
    location   TEXT NOT NULL DEFAULT '',
    note       TEXT NOT NULL DEFAULT '',
    archived   INTEGER NOT NULL DEFAULT 0,
    created    TEXT NOT NULL
);
-- what an order was packed with, packaging_id is empty once the material is gone
CREATE TABLE IF NOT EXISTS order_packaging (
    id           INTEGER PRIMARY KEY,
    order_id     INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    packaging_id INTEGER,
    name         TEXT NOT NULL,
    unit         TEXT NOT NULL DEFAULT 'Stück',
    amount       REAL NOT NULL,
    price        REAL NOT NULL DEFAULT 0
);
"#;

const KINDS: [&str; 6] = ["karton", "tasche", "produkt", "polster", "klebeband", "sonstiges"];
/// Against mistyped numbers.
pub(crate) const MAX: f64 = 1_000_000.0;

/// Something to pack with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Material {
    pub id: i64,
    pub name: String,
    /// One of [`KINDS`].
    pub kind: String,
    /// Inside, in cm. 0 = not known.
    pub size: [f64; 3],
    /// "Stück", "m", "Liter" …
    pub unit: String,
    /// Below 0 when more was used than counted.
    pub stock: f64,
    /// Average price of one unit (€).
    pub price: f64,
    /// Goes into every parcel, 0 = only when chosen.
    pub per_parcel: f64,
    /// Reminds to buy when less is left, 0 = never.
    pub min_stock: f64,
    pub location: String,
    pub note: String,
    pub archived: bool,
    pub low: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct MaterialInput {
    pub name: String,
    pub kind: String,
    pub size: [f64; 3],
    pub unit: String,
    pub stock: f64,
    pub price: f64,
    pub per_parcel: f64,
    pub min_stock: f64,
    pub location: String,
    pub note: String,
    pub archived: bool,
}

impl Default for MaterialInput {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: "karton".into(),
            size: [0.0; 3],
            unit: String::new(),
            stock: 0.0,
            price: 0.0,
            per_parcel: 0.0,
            min_stock: 0.0,
            location: String::new(),
            note: String::new(),
            archived: false,
        }
    }
}

impl MaterialInput {
    fn check(&self) -> DbResult<()> {
        if self.name.trim().is_empty() {
            return Err("Bitte eine Bezeichnung angeben".into());
        }
        if !KINDS.contains(&self.kind.as_str()) {
            return Err("Unbekannte Art".into());
        }
        let amounts = [self.price, self.per_parcel, self.min_stock];
        if amounts.iter().chain(&self.size).any(|v| !(0.0..=MAX).contains(v)) || !(-MAX..=MAX).contains(&self.stock) {
            return Err("Ungültige Werte".into());
        }
        Ok(())
    }

    fn unit(&self) -> &str {
        Some(self.unit.trim()).filter(|u| !u.is_empty()).unwrap_or("Stück")
    }
}

/// Material an order was packed with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Used {
    /// None: the material was deleted.
    pub id: Option<i64>,
    pub name: String,
    pub unit: String,
    pub amount: f64,
    /// Price of one unit when it was used.
    pub price: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsedInput {
    pub id: i64,
    pub amount: f64,
}

/// Amounts like 1.5 m without the dust of adding and taking away.
fn tidy(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

const COLS: &str = "id, name, kind, length, width, height, unit, stock, price, per_parcel, min_stock, location, note, archived";

fn row(r: &Row) -> crate::sql::Result<Material> {
    let (stock, min_stock): (f64, f64) = (r.get(7)?, r.get(10)?);
    let archived = r.get::<_, i64>(13)? != 0;
    Ok(Material {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        size: [r.get(3)?, r.get(4)?, r.get(5)?],
        unit: r.get(6)?,
        stock,
        price: r.get(8)?,
        per_parcel: r.get(9)?,
        min_stock,
        location: r.get(11)?,
        note: r.get(12)?,
        archived,
        low: !archived && min_stock > 0.0 && stock < min_stock,
    })
}

impl Db {
    pub fn packaging(&self) -> DbResult<Vec<Material>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM packaging ORDER BY archived, name COLLATE NOCASE, id")).map_err(err)?;
        let rows = st.query_map([], row).map_err(err)?;
        let mut list: Vec<Material> = rows.collect::<Result<_, _>>().map_err(err)?;
        list.sort_by_key(|m| (m.archived, KINDS.iter().position(|k| *k == m.kind)));
        Ok(list)
    }

    pub fn create_packaging(&self, m: &MaterialInput) -> DbResult<i64> {
        m.check()?;
        let c = self.c();
        c.execute(
            "INSERT INTO packaging (name, kind, length, width, height, unit, stock, price, per_parcel, min_stock, location, note, archived, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                m.name.trim(), m.kind, m.size[0], m.size[1], m.size[2], m.unit(), tidy(m.stock), m.price, m.per_parcel, m.min_stock,
                m.location.trim(), m.note.trim(), m.archived as i64, now()
            ],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_packaging(&self, id: i64, m: &MaterialInput) -> DbResult<()> {
        m.check()?;
        let n = self
            .c()
            .execute(
                "UPDATE packaging SET name = ?2, kind = ?3, length = ?4, width = ?5, height = ?6, unit = ?7, stock = ?8, price = ?9,
                 per_parcel = ?10, min_stock = ?11, location = ?12, note = ?13, archived = ?14 WHERE id = ?1",
                params![
                    id, m.name.trim(), m.kind, m.size[0], m.size[1], m.size[2], m.unit(), tidy(m.stock), m.price, m.per_parcel, m.min_stock,
                    m.location.trim(), m.note.trim(), m.archived as i64
                ],
            )
            .map_err(err)?;
        if n == 0 { Err("Dieses Material gibt es nicht mehr".into()) } else { Ok(()) }
    }

    /// More of a material was bought for `total` €: the price becomes the average of old and new.
    pub fn restock_packaging(&self, id: i64, amount: f64, total: f64) -> DbResult<()> {
        if !(amount > 0.0 && amount <= MAX) || !(0.0..=MAX).contains(&total) {
            return Err("Bitte Anzahl und Preis angeben".into());
        }
        let n = self
            .c()
            .execute(
                "UPDATE packaging SET price = (CASE WHEN stock > 0 THEN stock * price ELSE 0 END + ?3) / (CASE WHEN stock > 0 THEN stock ELSE 0 END + ?2),
                 stock = stock + ?2, archived = 0 WHERE id = ?1",
                params![id, tidy(amount), total],
            )
            .map_err(err)?;
        if n == 0 { Err("Dieses Material gibt es nicht mehr".into()) } else { Ok(()) }
    }

    /// Orders and finished pieces keep what they were packed with.
    pub fn delete_packaging(&self, id: i64) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("UPDATE order_packaging SET packaging_id = NULL WHERE packaging_id = ?1", params![id]).map_err(err)?;
        tx.execute("UPDATE piece_packaging SET packaging_id = NULL WHERE packaging_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM product_packaging WHERE packaging_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM packaging WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn order_packaging(&self, order_id: i64) -> DbResult<Vec<Used>> {
        let sql = format!("SELECT packaging_id, name, unit, amount, price, order_id FROM order_packaging WHERE order_id {IN_LIST} ORDER BY id");
        self.select_of(Of::Order, "packaging", order_id, &sql, |r| Ok(Used { id: r.get(0)?, name: r.get(1)?, unit: r.get(2)?, amount: r.get(3)?, price: r.get(4)? }))
    }

    /// Cost of the material of every order that has some.
    pub fn packaging_costs(&self) -> DbResult<HashMap<i64, f64>> {
        let rows = self.c().query_all("SELECT order_id, SUM(amount * price) FROM order_packaging GROUP BY order_id", []).map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0usize)?, r.get(1usize)?))).collect::<crate::sql::Result<_>>().map_err(err)
    }

    /// Sets what an order was packed with. The stock follows the difference to before, so saving
    /// twice takes nothing twice. Material used before keeps its price.
    pub fn set_order_packaging(&self, order_id: i64, list: &[UsedInput]) -> DbResult<()> {
        let mut want: Vec<UsedInput> = Vec::new();
        for u in list {
            if !(0.0..=MAX).contains(&u.amount) {
                return Err("Ungültige Menge".into());
            }
            match want.iter_mut().find(|w| w.id == u.id) {
                Some(w) => w.amount += u.amount,
                None => want.push(*u),
            }
        }
        want.retain(|u| tidy(u.amount) > 0.0);
        if self.order(order_id)?.is_none() {
            return Err("Auftrag nicht gefunden".into());
        }
        let known = self.packaging()?;
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let mut before: HashMap<i64, (f64, f64)> = HashMap::new();
        for r in tx.query_all("SELECT packaging_id, amount, price FROM order_packaging WHERE order_id = ?1 AND packaging_id IS NOT NULL", params![order_id]).map_err(err)? {
            before.insert(r.get(0usize).map_err(err)?, (r.get(1usize).map_err(err)?, r.get(2usize).map_err(err)?));
        }
        tx.execute("DELETE FROM order_packaging WHERE order_id = ?1 AND packaging_id IS NOT NULL", params![order_id]).map_err(err)?;
        for (id, (amount, _)) in &before {
            tx.execute("UPDATE packaging SET stock = stock + ?2 WHERE id = ?1", params![id, amount]).map_err(err)?;
        }
        for u in &want {
            let m = known.iter().find(|m| m.id == u.id).ok_or("Dieses Material gibt es nicht mehr")?;
            let (amount, price) = (tidy(u.amount), before.get(&u.id).map_or(m.price, |b| b.1));
            tx.execute(
                "INSERT INTO order_packaging (order_id, packaging_id, name, unit, amount, price) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![order_id, u.id, m.name, m.unit, amount, price],
            )
            .map_err(err)?;
            tx.execute("UPDATE packaging SET stock = stock - ?2 WHERE id = ?1", params![u.id, amount]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }
}

/// What the owner can pack an order with.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Packing {
    pub materials: Vec<Material>,
    pub used: Vec<Used>,
    /// Packaging the pieces from the stock already have.
    pub pieces: Vec<Used>,
    /// What the other pieces go into.
    pub add: Vec<UsedInput>,
    /// The smallest carton on stock that takes the goods, if their size is known.
    pub suggested: Option<i64>,
    /// Cartons the goods probably do not fit into.
    pub small: Vec<i64>,
}

pub fn packing(db: &Db, order_id: i64) -> DbResult<Packing> {
    let used = db.order_packaging(order_id)?;
    let mut materials = db.packaging()?;
    materials.retain(|m| !m.archived || used.iter().any(|u| u.id == Some(m.id)));
    let mut p = Packing { used, pieces: db.order_piece_packaging(order_id)?, add: db.pieces_to_pack(order_id)?, ..Default::default() };
    let cartons: Vec<&Material> = materials.iter().filter(|m| m.kind == "karton" && !m.archived && m.size.iter().all(|v| *v > 0.0)).collect();
    if !cartons.is_empty() {
        let load = db.order_load(order_id)?;
        let fits = crate::parcel::fits_into(&load, &cartons.iter().map(|m| m.size).collect::<Vec<_>>());
        let room = |m: &Material| m.size.iter().product::<f64>();
        p.small = cartons.iter().zip(&fits).filter(|(_, f)| **f == Some(false)).map(|(m, _)| m.id).collect();
        p.suggested = cartons.iter().zip(&fits).filter(|(m, f)| **f == Some(true) && m.stock >= 1.0).map(|(m, _)| *m).min_by(|a, b| room(a).total_cmp(&room(b))).map(|m| m.id);
    }
    p.materials = materials;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_calc::ItemCalc;
    use crate::orders::{ItemInput, OrderInput};

    fn carton(name: &str, size: [f64; 3], stock: f64, price: f64) -> MaterialInput {
        MaterialInput { name: name.into(), size, stock, price, ..Default::default() }
    }

    fn order(db: &Db) -> i64 {
        db.create_order(&OrderInput { customer_name: "Erika Muster".into(), ..Default::default() }).unwrap()
    }

    fn get(db: &Db, id: i64) -> Material {
        db.packaging().unwrap().into_iter().find(|m| m.id == id).unwrap()
    }

    #[test]
    fn stock_and_average_price() {
        let db = Db::open_memory();
        let id = db.create_packaging(&MaterialInput { min_stock: 5.0, ..carton("Karton S", [20.0, 15.0, 10.0], 4.0, 0.5) }).unwrap();
        assert!(get(&db, id).low && get(&db, id).unit == "Stück");
        db.restock_packaging(id, 12.0, 14.0).unwrap();
        let m = get(&db, id);
        assert_eq!((m.stock, m.price, m.low), (16.0, 1.0, false));
        // more was used than counted: only the new ones have a price
        db.update_packaging(id, &carton("Karton S", [0.0; 3], -2.0, 9.0)).unwrap();
        db.restock_packaging(id, 10.0, 5.0).unwrap();
        assert_eq!((get(&db, id).stock, get(&db, id).price), (8.0, 0.5));

        for bad in [carton("", [0.0; 3], 1.0, 1.0), carton("x", [-1.0, 0.0, 0.0], 1.0, 1.0), carton("x", [0.0; 3], 1.0, f64::NAN), MaterialInput { kind: "kiste".into(), ..carton("x", [0.0; 3], 1.0, 1.0) }] {
            assert!(db.create_packaging(&bad).is_err(), "{bad:?}");
        }
        assert!(db.restock_packaging(id, 0.0, 1.0).is_err() && db.restock_packaging(99, 1.0, 1.0).is_err());
    }

    #[test]
    fn an_order_takes_its_material_once() {
        let db = Db::open_memory();
        let box_s = db.create_packaging(&carton("Karton S", [20.0, 15.0, 10.0], 10.0, 0.6)).unwrap();
        let box_m = db.create_packaging(&carton("Karton M", [30.0, 20.0, 15.0], 10.0, 0.9)).unwrap();
        let tape = db.create_packaging(&MaterialInput { kind: "klebeband".into(), unit: "m".into(), ..carton("Klebeband", [0.0; 3], 66.0, 0.04) }).unwrap();
        let oid = order(&db);
        let use_ = |list: &[(i64, f64)]| db.set_order_packaging(oid, &list.iter().map(|(id, amount)| UsedInput { id: *id, amount: *amount }).collect::<Vec<_>>());
        let stock = || [box_s, box_m, tape].map(|id| tidy(get(&db, id).stock));
        for _ in 0..2 {
            use_(&[(box_s, 1.0), (tape, 1.5)]).unwrap();
            assert_eq!(stock(), [9.0, 10.0, 64.5]);
        }
        assert!((db.packaging_costs().unwrap()[&oid] - 0.66).abs() < 1e-9);
        // a new price is for the next orders, another carton gives the first one back
        db.restock_packaging(tape, 64.5, 100.0).unwrap();
        use_(&[(box_m, 1.0), (tape, 1.5)]).unwrap();
        assert_eq!(stock(), [10.0, 9.0, 129.0]);
        assert!((db.packaging_costs().unwrap()[&oid] - 0.96).abs() < 1e-9);
        // nothing is changed when something is wrong
        assert!(use_(&[(box_s, 1.0), (99, 1.0)]).is_err() && use_(&[(box_s, -1.0)]).is_err());
        assert_eq!(stock(), [10.0, 9.0, 129.0]);

        // the order keeps material that is deleted
        db.delete_packaging(box_m).unwrap();
        use_(&[]).unwrap();
        let left = db.order_packaging(oid).unwrap();
        assert_eq!((left.len(), left[0].id, left[0].name.as_str(), left[0].price), (1, None, "Karton M", 0.9));
        assert_eq!(get(&db, tape).stock, 130.5);
        db.delete_order(oid).unwrap();
        assert!(db.packaging_costs().unwrap().is_empty());
    }

    #[test]
    fn the_smallest_carton_that_fits() {
        let db = Db::open_memory();
        let small = db.create_packaging(&carton("S", [15.0, 10.0, 8.0], 5.0, 0.4)).unwrap();
        let empty = db.create_packaging(&carton("M leer", [25.0, 20.0, 12.0], 0.0, 0.5)).unwrap();
        let large = db.create_packaging(&carton("L", [15.0, 40.0, 30.0], 5.0, 1.2)).unwrap();
        let medium = db.create_packaging(&carton("M", [30.0, 20.0, 15.0], 5.0, 0.7)).unwrap();
        let oid = order(&db);
        let item = db.add_item(oid, &ItemInput { description: "3D-Druck: Vase".into(), unit_price: 10.0, ..Default::default() }).unwrap();
        let p = packing(&db, oid).unwrap();
        assert_eq!((p.suggested, p.small.len(), p.materials.len()), (None, 0, 4), "the size is not known");
        db.save_item_calc(item, ItemCalc { quantity: 1, size_mm: [180.0, 100.0, 90.0], ..Default::default() }).unwrap();
        let p = packing(&db, oid).unwrap();
        assert_eq!((p.suggested, p.small), (Some(medium), vec![small]));
        db.update_packaging(medium, &MaterialInput { archived: true, ..carton("M", [30.0, 20.0, 15.0], 5.0, 0.7) }).unwrap();
        assert_eq!(packing(&db, oid).unwrap().suggested, Some(large));
        assert!(!packing(&db, oid).unwrap().small.contains(&empty));
    }
}
