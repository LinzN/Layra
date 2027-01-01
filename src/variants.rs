//! Variants of an article (e.g. color Rot / Blau): each has its own price, stock and picture.
//! The article names what its variants differ in ("Farbe" or "Farbe, Größe"); every variant
//! gives one value per name. The stock of the article is the sum of its variants. On eBay an
//! article with variants becomes one listing with a choice (inventory item group): one
//! inventory item and offer per variant, SKU LAYRA-P{article}-V{variant}. A variant can be another
//! part: with a model of the library of its own it also has its own print, cost and calculation.

use crate::db::{Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::article_prints::Ware;
use crate::inventory::Move;
use crate::item_calc::ItemCalc;
use crate::sql::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS product_variants (
    id         INTEGER PRIMARY KEY,
    product_id INTEGER NOT NULL,
    vals       TEXT NOT NULL DEFAULT '[]',
    price      REAL NOT NULL DEFAULT 0,
    stock      INTEGER NOT NULL DEFAULT 0,
    image_id   INTEGER,
    position   INTEGER NOT NULL DEFAULT 0,
    offer_id   TEXT NOT NULL DEFAULT '',
    sold       INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS product_variants_product ON product_variants(product_id);
"#;

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("products", "variant_attrs", "TEXT NOT NULL DEFAULT ''"),
    ("stock_moves", "variant_id", "INTEGER"),
    ("ebay_products", "group_key", "TEXT NOT NULL DEFAULT ''"),
    ("product_variants", "model_id", "INTEGER"),
    ("product_variants", "cost", "REAL NOT NULL DEFAULT 0"),
    ("product_variants", "calc", "TEXT NOT NULL DEFAULT ''"),
];

/// eBay allows 5 variation names and 250 variants per listing.
pub const MAX_ATTRS: usize = 5;
pub const MAX_VARIANTS: usize = 250;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Variant {
    pub id: i64,
    pub product_id: i64,
    /// One value per name of the article (same order).
    pub values: Vec<String>,
    /// 0: the price of the article.
    pub price: f64,
    pub stock: i64,
    /// One of the article's pictures.
    pub image_id: Option<i64>,
    pub offer_id: String,
    /// Sold on eBay so far.
    pub sold: i64,
    /// Model of the library this variant is printed from. None: that of the article.
    pub model_id: Option<i64>,
    /// Cost of a piece, 0: that of the article. Only with an own model, like `calc`.
    pub cost: f64,
    /// Calculation of one print of this variant.
    pub calc: Option<ItemCalc>,
}

impl Variant {
    pub fn sku(&self) -> String {
        format!("LAYRA-P{}-V{}", self.product_id, self.id)
    }
    /// The price the buyer pays.
    pub fn price_or(&self, article: f64) -> f64 {
        if self.price > 0.0 { self.price } else { article }
    }
    /// What a piece costs to make.
    pub fn cost_or(&self, article: f64) -> f64 {
        if self.cost > 0.0 { self.cost } else { article }
    }
    /// "Rot / M"
    pub fn name(&self) -> String {
        self.values.join(" / ")
    }
    /// "Farbe: Rot, Größe: M"
    pub fn label(&self, attrs: &[String]) -> String {
        attrs.iter().zip(&self.values).map(|(a, v)| format!("{a}: {v}")).collect::<Vec<_>>().join(", ")
    }
}

/// A variant as the article dialog sends it. Without id: a new one.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VariantInput {
    pub id: Option<i64>,
    pub values: Vec<String>,
    pub price: f64,
    /// `None` = leave it as it is (a new variant starts with 0).
    pub stock: Option<i64>,
    pub image_id: Option<i64>,
    pub model_id: Option<i64>,
    pub cost: f64,
    pub calc: Option<ItemCalc>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VariantsInput {
    /// "Farbe" or "Farbe, Größe"; empty with no variants: the article has none.
    pub attrs: String,
    pub variants: Vec<VariantInput>,
}

const COLS: &str = "id, product_id, vals, price, stock, image_id, offer_id, sold, model_id, cost, calc";

fn row(r: &Row) -> crate::sql::Result<Variant> {
    let (vals, calc): (String, String) = (r.get(2)?, r.get(10)?);
    Ok(Variant {
        id: r.get(0)?,
        product_id: r.get(1)?,
        values: serde_json::from_str(&vals).unwrap_or_default(),
        price: r.get(3)?,
        stock: r.get(4)?,
        image_id: r.get(5)?,
        offer_id: r.get(6)?,
        sold: r.get(7)?,
        model_id: r.get(8)?,
        cost: r.get(9)?,
        calc: serde_json::from_str(&calc).ok(),
    })
}

/// "Farbe, Größe" → ["Farbe", "Größe"]
pub fn split_attrs(s: &str) -> Vec<String> {
    s.split([',', ';', '/']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

impl Db {
    pub fn variants(&self, product_id: i64) -> DbResult<Vec<Variant>> {
        self.select_of(Of::Product, "variants", product_id, &format!("SELECT {COLS}, product_id FROM product_variants WHERE product_id {IN_LIST} ORDER BY position, id"), row)
    }

    pub fn variant(&self, id: i64) -> DbResult<Option<Variant>> {
        self.once("variant", &id.to_string(), || {
            self.c().query_row(&format!("SELECT {COLS} FROM product_variants WHERE id = ?1"), params![id], row).optional().map_err(err)
        })
    }

    pub fn has_variants(&self, product_id: i64) -> bool {
        self.c()
            .query_row("SELECT COUNT(*) FROM product_variants WHERE product_id = ?1", params![product_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            > 0
    }

    /// What the variants of an article differ in, e.g. ["Farbe"].
    pub fn variant_attrs(&self, product_id: i64) -> Vec<String> {
        let found: DbResult<Vec<String>> = self.select_of(Of::Product, "variant_attrs", product_id, &format!("SELECT variant_attrs, id FROM products WHERE id {IN_LIST}"), |r| r.get(0));
        found.ok().and_then(|f| f.first().map(|s| split_attrs(s))).unwrap_or_default()
    }

    /// Replaces the variants of an article with the given list: known ids are updated, new
    /// ones added, missing ones removed. Stock changes are logged as corrections. One that is
    /// entered again after it was removed is the same as before, eBay may still have it.
    pub fn set_variants(&self, product_id: i64, input: &VariantsInput) -> DbResult<Vec<Variant>> {
        self.atomic(|| {
            let attrs = split_attrs(&input.attrs);
            if !input.variants.is_empty() && attrs.is_empty() {
                return Err("Gib an, worin sich die Varianten unterscheiden, z. B. Farbe".into());
            }
            if attrs.len() > MAX_ATTRS {
                return Err(format!("Höchstens {MAX_ATTRS} Merkmale für Varianten"));
            }
            if input.variants.len() > MAX_VARIANTS {
                return Err(format!("Höchstens {MAX_VARIANTS} Varianten pro Artikel"));
            }
            for (i, a) in attrs.iter().enumerate() {
                if a.chars().count() > 40 || attrs[..i].iter().any(|b| b.eq_ignore_ascii_case(a)) {
                    return Err(format!("Merkmal „{a}“ ist doppelt oder zu lang"));
                }
            }
            let images: Vec<i64> = self.product_images(product_id)?.iter().map(|i| i.id).collect();
            let old = self.variants(product_id)?;
            let same_attrs = self.variant_attrs(product_id) == attrs;
            let mut list = input.variants.clone();
            for v in &mut list {
                v.values.iter_mut().for_each(|x| *x = x.trim().to_string());
                if v.id.is_none() && same_attrs {
                    v.id = old.iter().find(|o| o.values == v.values && !input.variants.iter().any(|x| x.id == Some(o.id))).map(|o| o.id);
                }
            }
            let sent = self.variants_on_ebay(product_id, &attrs);
            let online = self.ebay_product(product_id)?.is_some_and(|e| e.status == "aktiv");
            let mut seen: Vec<Vec<String>> = Vec::new();
            for v in &list {
                let vals = &v.values;
                if vals.len() != attrs.len() || vals.iter().any(|x| x.is_empty()) {
                    return Err(format!("Jede Variante braucht einen Wert für {}", attrs.join(" und ")));
                }
                if vals.iter().any(|x| x.chars().count() > 65) {
                    return Err("Ein Variantenwert darf höchstens 65 Zeichen haben".into());
                }
                let key: Vec<String> = vals.iter().map(|x| x.to_lowercase()).collect();
                if seen.contains(&key) {
                    return Err(format!("Die Variante {} gibt es zweimal", vals.join(" / ")));
                }
                seen.push(key);
                if v.stock.is_some_and(|n| n < 0) {
                    return Err("Der Bestand kann nicht negativ sein".into());
                }
                if !v.price.is_finite() || v.price < 0.0 {
                    return Err("Ungültiger Preis bei einer Variante".into());
                }
                if !v.cost.is_finite() || v.cost < 0.0 {
                    return Err("Ungültige Kosten bei einer Variante".into());
                }
                if let Some(m) = v.model_id {
                    if self.model(m)?.is_none() {
                        return Err(format!("Das 3D-Modell der Variante {} gibt es nicht mehr", vals.join(" / ")));
                    }
                }
                if v.id.is_some_and(|id| !old.iter().any(|o| o.id == id)) {
                    return Err("Unbekannte Variante".into());
                }
                let bought = old.iter().find(|o| Some(o.id) == v.id && o.sold > 0 && !o.offer_id.is_empty() && o.values != *vals);
                if let Some(o) = bought.filter(|_| online && same_attrs) {
                    return Err(format!(
                        "„{}“ wurde bei eBay schon verkauft und lässt sich dort nicht umbenennen. Lege „{}“ als neue Variante an und entferne „{}“.",
                        o.name(),
                        vals.join(" / "),
                        o.name()
                    ));
                }
                if v.image_id.is_some_and(|i| !images.contains(&i)) {
                    return Err("Das Bild einer Variante gehört nicht zum Artikel".into());
                }
            }
            if self.c().query_row("SELECT COUNT(*) FROM products WHERE id = ?1", params![product_id], |r| r.get::<_, i64>(0)).map_err(err)? == 0 {
                return Err("Artikel nicht gefunden".into());
            }
            if old.is_empty() && !input.variants.is_empty() {
                // the variants take new packaging with their pieces
                self.repack((product_id, None), 0, &[])?;
            }
            // from now on the variants carry the stock (a removed variant takes its stock along)
            self.c()
                .execute("UPDATE products SET variant_attrs = ?2 WHERE id = ?1", params![product_id, attrs.join(", ")])
                .map_err(err)?;
            for (pos, v) in list.iter().enumerate() {
                let vals = serde_json::to_string(&v.values).map_err(err)?;
                let price = (v.price * 100.0).round() / 100.0;
                let id = match v.id {
                    Some(id) => id,
                    None => self.add_variant(product_id, sent.iter().find(|s| s.values.as_ref() == Some(&v.values)))?,
                };
                // without an own model it is the print of the article
                let own = v.model_id.is_some();
                self.c()
                    .execute(
                        "UPDATE product_variants SET vals = ?2, price = ?3, image_id = ?4, position = ?5, model_id = ?6 WHERE id = ?1",
                        params![id, vals, price, v.image_id, pos as i64, v.model_id],
                    )
                    .map_err(err)?;
                self.set_variant_print(id, if own { v.cost } else { 0.0 }, v.calc.as_ref().filter(|_| own))?;
                if let Some(n) = v.stock {
                    self.set_variant_stock(id, n, &Move::new("korrektur"))?;
                }
            }
            // after the new ones are there: SQLite would give their ids, and so their eBay SKU, to new ones
            for o in old.iter().filter(|o| !list.iter().any(|v| v.id == Some(o.id))) {
                if o.stock > 0 {
                    self.set_variant_stock(o.id, 0, &Move { note: "Variante entfernt", ..Move::new("korrektur") })?;
                }
                self.c().execute("DELETE FROM product_variants WHERE id = ?1", params![o.id]).map_err(err)?;
                self.c().execute("DELETE FROM product_packaging WHERE product_id = ?1 AND variant_id = ?2", params![product_id, o.id]).map_err(err)?;
            }
            if !input.variants.is_empty() || !old.is_empty() {
                self.sync_variant_total(product_id)?;
            }
            self.variants(product_id)
        })
    }

    /// A new variant without values. `sent`: eBay has the same one from before, so it gets its id back.
    fn add_variant(&self, product_id: i64, sent: Option<&crate::ebay_products::SentVariant>) -> DbResult<i64> {
        let taken = |id: i64| self.c().query_row("SELECT COUNT(*) FROM product_variants WHERE id = ?1", params![id], |r| r.get::<_, i64>(0)).map_err(err);
        if let Some(s) = sent {
            if taken(s.id)? == 0 {
                self.c()
                    .execute("INSERT INTO product_variants (id, product_id, offer_id) VALUES (?1, ?2, ?3)", params![s.id, product_id, s.offer])
                    .map_err(err)?;
                return Ok(s.id);
            }
        }
        // SQLite gives the last id once more after its row is gone, but on eBay it stands for another variant
        let mut spare = Vec::new();
        loop {
            let id = {
                let c = self.c();
                c.execute("INSERT INTO product_variants (product_id) VALUES (?1)", params![product_id]).map_err(err)?;
                c.last_insert_rowid()
            };
            if !self.variant_id_on_ebay(id)? {
                for x in spare {
                    self.c().execute("DELETE FROM product_variants WHERE id = ?1", params![x]).map_err(err)?;
                }
                return Ok(id);
            }
            spare.push(id);
        }
    }

    /// The stock of an article with variants is their sum (also the eBay quantity).
    fn sync_variant_total(&self, product_id: i64) -> DbResult<i64> {
        let c = self.c();
        let sum: i64 = c
            .query_row("SELECT COALESCE(SUM(stock), 0) FROM product_variants WHERE product_id = ?1", params![product_id], |r| r.get(0))
            .map_err(err)?;
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM product_variants WHERE product_id = ?1", params![product_id], |r| r.get(0))
            .map_err(err)?;
        if n > 0 {
            c.execute("UPDATE products SET stock = ?2 WHERE id = ?1", params![product_id, sum]).map_err(err)?;
            c.execute("UPDATE ebay_products SET quantity = ?2 WHERE product_id = ?1", params![product_id, sum]).map_err(err)?;
        }
        Ok(sum)
    }

    /// Sets the stock of a variant, logs the change and updates the article's total.
    pub fn set_variant_stock(&self, id: i64, stock: i64, m: &Move) -> DbResult<i64> {
        self.atomic(|| {
            if stock < 0 {
                return Err("Der Bestand kann nicht negativ sein".into());
            }
            let (product_id, before) = {
                let mut c = self.c();
                let tx = c.transaction().map_err(err)?;
                let (product_id, before): (i64, i64) = tx
                    .query_row("SELECT product_id, stock FROM product_variants WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()
                    .map_err(err)?
                    .ok_or("Variante nicht gefunden")?;
                tx.execute("UPDATE product_variants SET stock = ?2 WHERE id = ?1", params![id, stock]).map_err(err)?;
                if stock != before {
                    tx.execute(
                        "INSERT INTO stock_moves (product_id, ts, delta, stock_after, reason, note, job_id, order_id, variant_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![product_id, crate::db::now(), stock - before, stock, m.reason, m.note.trim(), m.job_id, m.order_id, id],
                    )
                    .map_err(err)?;
                    let move_id = tx.last_insert_rowid();
                    for j in m.more_jobs.iter().filter(|j| Some(**j) != m.job_id) {
                        tx.execute("INSERT OR IGNORE INTO stock_move_jobs (move_id, job_id) VALUES (?1, ?2)", params![move_id, j])
                            .map_err(err)?;
                    }
                }
                tx.commit().map_err(err)?;
                (product_id, before)
            };
            self.pack_moved((product_id, Some(id)), before, stock, m)?;
            self.sync_variant_total(product_id)?;
            Ok(stock)
        })
    }

    /// Changes the stock of a variant by `delta` (never below 0). Returns the new stock.
    pub fn adjust_variant_stock(&self, id: i64, delta: i64, m: &Move) -> DbResult<i64> {
        self.atomic(|| {
            let v = self.variant(id)?.ok_or("Variante nicht gefunden")?;
            self.set_variant_stock(id, (v.stock + delta).max(0), m)
        })
    }

    fn set_variant_print(&self, id: i64, cost: f64, calc: Option<&ItemCalc>) -> DbResult<()> {
        let json = match calc {
            Some(c) => serde_json::to_string(&ItemCalc { result: Some(crate::item_calc::compute(self, c)), ..c.clone() }).map_err(err)?,
            None => String::new(),
        };
        self.c().execute("UPDATE product_variants SET cost = ?2, calc = ?3 WHERE id = ?1", params![id, cost, json]).map_err(err)?;
        Ok(())
    }

    /// Whose print a piece is: the variant if it has a model of its own, else the article.
    pub(crate) fn printed_ware(&self, a: Ware) -> DbResult<Ware> {
        let own = a.1.map(|v| self.variant(v)).transpose()?.flatten().is_some_and(|v| v.model_id.is_some());
        Ok((a.0, a.1.filter(|_| own)))
    }

    /// Calculation of one print of an article or, if it has a model of its own, of the variant.
    pub(crate) fn ware_calc(&self, a: Ware) -> DbResult<Option<ItemCalc>> {
        match self.printed_ware(a)?.1 {
            Some(v) => Ok(self.variant(v)?.and_then(|v| v.calc)),
            None => self.product_calc(a.0),
        }
    }

    /// Stores what a print has shown, `cost` only if it changes.
    pub(crate) fn set_ware_print(&self, a: Ware, cost: Option<f64>, calc: Option<&ItemCalc>) -> DbResult<()> {
        if let Some(v) = self.printed_ware(a)?.1 {
            let old = self.variant(v)?.ok_or("Variante nicht gefunden")?;
            return self.set_variant_print(v, cost.unwrap_or(old.cost), calc.or(old.calc.as_ref()));
        }
        if let Some(c) = cost {
            self.c().execute("UPDATE products SET cost = ?2 WHERE id = ?1", params![a.0, c]).map_err(err)?;
        }
        calc.map_or(Ok(()), |c| self.set_product_calc(a.0, c))
    }

    /// Variants printed from a model of the library, as "Halter (Groß)".
    pub(crate) fn variants_of_model(&self, model_id: i64) -> DbResult<Vec<String>> {
        let rows = self
            .c()
            .query_all("SELECT p.name, v.vals FROM product_variants v JOIN products p ON p.id = v.product_id WHERE v.model_id = ?1 ORDER BY p.name, v.position", params![model_id])
            .map_err(err)?;
        rows.iter()
            .map(|r| {
                let (name, vals): (String, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
                Ok(format!("{name} ({})", serde_json::from_str::<Vec<String>>(&vals).unwrap_or_default().join(" / ")))
            })
            .collect()
    }

    /// eBay state of a variant (offer id, sold).
    pub(crate) fn save_variant_ebay(&self, id: i64, offer_id: &str, sold: i64) -> DbResult<()> {
        self.c()
            .execute("UPDATE product_variants SET offer_id = ?2, sold = ?3 WHERE id = ?1", params![id, offer_id, sold])
            .map_err(err)?;
        Ok(())
    }

    /// Price changed on eBay.
    pub(crate) fn set_variant_price(&self, id: i64, price: f64) -> DbResult<()> {
        self.c().execute("UPDATE product_variants SET price = ?2 WHERE id = ?1", params![id, price]).map_err(err)?;
        Ok(())
    }
}

/// "LAYRA-P7-V3" → (7, Some(3)); "LAYRA-P7" → (7, None)
pub fn parse_sku(sku: &str) -> Option<(i64, Option<i64>)> {
    let rest = sku.strip_prefix("LAYRA-P")?;
    match rest.split_once("-V") {
        Some((p, v)) => Some((p.parse().ok()?, Some(v.parse().ok()?))),
        None => Some((rest.parse().ok()?, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    fn input(attrs: &str, v: &[(Option<i64>, &[&str], f64, i64)]) -> VariantsInput {
        VariantsInput {
            attrs: attrs.into(),
            variants: v
                .iter()
                .map(|(id, vals, price, stock)| VariantInput { id: *id, values: vals.iter().map(|s| s.to_string()).collect(), price: *price, stock: Some(*stock), ..Default::default() })
                .collect(),
        }
    }

    #[test]
    fn variants_carry_the_stock() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(4), ..Default::default() }).unwrap();
        assert!(db.set_variants(id, &input("", &[(None, &["Rot"], 0.0, 1)])).is_err(), "needs a name");
        assert!(db.set_variants(id, &input("Farbe", &[(None, &["Rot"], 0.0, 1), (None, &["rot"], 0.0, 1)])).is_err(), "twice");
        assert!(db.set_variants(id, &input("Farbe, Größe", &[(None, &["Rot"], 0.0, 1)])).is_err(), "value missing");
        let vs = db.set_variants(id, &input("Farbe", &[(None, &["Rot"], 0.0, 2), (None, &["Blau"], 11.5, 3)])).unwrap();
        assert_eq!(vs.iter().map(|v| (v.name(), v.price_or(9.0), v.stock)).collect::<Vec<_>>(), vec![("Rot".into(), 9.0, 2), ("Blau".into(), 11.5, 3)]);
        assert_eq!(db.products().unwrap()[0].stock, 5);
        assert_eq!(db.variant_attrs(id), vec!["Farbe".to_string()]);
        assert_eq!(vs[0].label(&db.variant_attrs(id)), "Farbe: Rot");
        // the article's stock can only change through a variant
        assert!(db.set_product_stock(id, 9, &Move::new("manuell")).is_err());
        assert!(db.adjust_product_stock(id, 1, &Move::new("manuell")).is_err());
        assert_eq!(db.adjust_variant_stock(vs[1].id, -1, &Move { job_id: Some(3), ..Move::new("auftrag") }).unwrap(), 2);
        assert_eq!(db.products().unwrap()[0].stock, 4);
        let m = &db.stock_moves(Some(id), 1).unwrap()[0];
        assert_eq!((m.delta, m.variant.as_str()), (-1, "Blau"));
        // Rot removed, Grün new, Blau kept with its id
        let vs2 = db.set_variants(id, &input("Farbe", &[(Some(vs[1].id), &["Blau"], 11.5, 2), (None, &["Grün"], 0.0, 1)])).unwrap();
        assert_eq!(vs2[0].id, vs[1].id);
        assert_eq!(db.products().unwrap()[0].stock, 3);
        assert!(db.variant(vs[0].id).unwrap().is_none());
        assert_eq!(parse_sku(&vs2[0].sku()), Some((id, Some(vs[1].id))));
        assert_eq!(parse_sku("LAYRA-P7"), Some((7, None)));
        assert_eq!(parse_sku("LAYRA-A7-1"), None);
        // all removed: plain article again
        db.set_variants(id, &input("", &[])).unwrap();
        assert!(!db.has_variants(id));
        assert_eq!(db.products().unwrap()[0].stock, 0);
        db.set_product_stock(id, 2, &Move::new("manuell")).unwrap();
    }
}
