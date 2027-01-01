//! Variants of an article (e.g. color Rot / Blau): each has its own price, stock and picture.
//! The article names what its variants differ in ("Farbe" or "Farbe, Größe"); every variant
//! gives one value per name. The stock of the article is the sum of its variants. On eBay an
//! article with variants becomes one listing with a choice (inventory item group): one
//! inventory item and offer per variant, SKU LAYRA-P{article}-V{variant}. A variant can be another
//! part: with a model of the library of its own it also has its own print, cost and calculation.
//! A set ("Rot, 4 Stück") is a variant that is several pieces of another one: the single keeps the
//! stock, the print and the cost, the set only has its own name, price and picture.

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
    ("product_variants", "base_id", "INTEGER"),
    ("product_variants", "pieces", "INTEGER NOT NULL DEFAULT 1"),
    ("product_variants", "ebay_rev", "INTEGER NOT NULL DEFAULT 0"),
];

/// eBay allows 5 variation names and 250 variants per listing.
pub const MAX_ATTRS: usize = 5;
pub const MAX_VARIANTS: usize = 250;
/// Pieces in a set.
pub const MAX_PIECES: i64 = 100;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Variant {
    pub id: i64,
    pub product_id: i64,
    /// One value per name of the article (same order).
    pub values: Vec<String>,
    /// 0: the price of the article.
    pub price: f64,
    /// Of a set: how many the pieces of its single are enough for.
    pub stock: i64,
    /// One of the article's pictures.
    pub image_id: Option<i64>,
    pub offer_id: String,
    /// Sold on eBay so far.
    pub sold: i64,
    /// Model of the library this variant is printed from. None: that of the article.
    pub model_id: Option<i64>,
    /// Cost of a single piece, 0: that of the article. Only with an own model, like `calc`.
    pub cost: f64,
    /// Calculation of one print of this variant.
    pub calc: Option<ItemCalc>,
    /// A set: the variant it is made of.
    pub base_id: Option<i64>,
    /// How many of them, 1 without a set.
    pub pieces: i64,
    /// Price of the single, 0: that of the article.
    #[serde(skip)]
    base_price: f64,
    /// How often it got a new SKU on eBay, see [`Variant::ebay_sku`].
    #[serde(skip)]
    pub ebay_rev: i64,
}

impl Variant {
    pub fn sku(&self) -> String {
        format!("LAYRA-P{}-V{}", self.product_id, self.id)
    }
    /// The SKU on eBay. A variant that is online can't be renamed there, so with a new name it
    /// goes in as another one: LAYRA-P7-V3-R1.
    pub fn ebay_sku(&self) -> String {
        if self.ebay_rev > 0 { format!("{}-R{}", self.sku(), self.ebay_rev) } else { self.sku() }
    }
    /// The price the buyer pays.
    pub fn price_or(&self, article: f64) -> f64 {
        if self.price > 0.0 {
            return self.price;
        }
        let single = if self.base_price > 0.0 { self.base_price } else { article };
        crate::orders::round2(single * self.pieces as f64)
    }
    /// What it costs to make, a set all of its pieces.
    pub fn cost_or(&self, article: f64) -> f64 {
        (if self.cost > 0.0 { self.cost } else { article }) * self.pieces as f64
    }
    pub fn is_set(&self) -> bool {
        self.base_id.is_some()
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
    /// A set of another variant: its place in the list.
    pub base: Option<usize>,
    /// How many of it.
    pub pieces: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VariantsInput {
    /// "Farbe" or "Farbe, Größe"; empty with no variants: the article has none.
    pub attrs: String,
    pub variants: Vec<VariantInput>,
}

const COLS: &str = "v.id, v.product_id, v.vals, v.price, v.stock, v.image_id, v.offer_id, v.sold, v.model_id, COALESCE(b.cost, v.cost), v.calc, v.base_id, v.pieces, COALESCE(b.price, 0), v.ebay_rev";
const FROM: &str = "product_variants v LEFT JOIN product_variants b ON b.id = v.base_id";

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
        base_id: r.get(11)?,
        pieces: r.get::<_, i64>(12)?.max(1),
        base_price: r.get(13)?,
        ebay_rev: r.get(14)?,
    })
}

/// "Farbe, Größe" → ["Farbe", "Größe"]
pub fn split_attrs(s: &str) -> Vec<String> {
    s.split([',', ';', '/']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

impl Db {
    pub fn variants(&self, product_id: i64) -> DbResult<Vec<Variant>> {
        self.select_of(Of::Product, "variants", product_id, &format!("SELECT {COLS}, v.product_id FROM {FROM} WHERE v.product_id {IN_LIST} ORDER BY v.position, v.id"), row)
    }

    pub fn variant(&self, id: i64) -> DbResult<Option<Variant>> {
        self.once("variant", &id.to_string(), || {
            self.c().query_row(&format!("SELECT {COLS} FROM {FROM} WHERE v.id = ?1"), params![id], row).optional().map_err(err)
        })
    }

    /// Whose stock and print it is, and how many pieces: a set is some of its single.
    pub fn single(&self, a: Ware) -> DbResult<(Ware, i64)> {
        let set = a.1.map(|v| self.variant(v)).transpose()?.flatten().and_then(|v| Some((v.base_id?, v.pieces)));
        Ok(set.map_or((a, 1), |(base, n)| ((a.0, Some(base)), n)))
    }

    /// The variants that are pieces of their own, without the sets.
    pub fn singles(&self, product_id: i64) -> DbResult<Vec<Variant>> {
        Ok(self.variants(product_id)?.into_iter().filter(|v| !v.is_set()).collect())
    }

    /// Pieces are counted and printed one by one: a set has none of its own.
    pub(crate) fn no_set(&self, variant_id: Option<i64>) -> DbResult<()> {
        match variant_id.map(|v| self.variant(v)).transpose()?.flatten() {
            Some(v) if v.is_set() => Err(format!("„{}“ ist ein Set und hat keinen eigenen Bestand, nimm die einzelne Variante", v.name())),
            _ => Ok(()),
        }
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
                if let Some(b) = v.base {
                    let Some(single) = list.get(b).filter(|x| x.base.is_none()) else {
                        return Err(format!("Das Set {} braucht eine einzelne Variante, aus der es besteht", vals.join(" / ")));
                    };
                    if !(2..=MAX_PIECES).contains(&v.pieces) {
                        return Err(format!("Ein Set aus {} hat 2 bis {MAX_PIECES} Stück", single.values.join(" / ")));
                    }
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
            let mut ids = Vec::new();
            // pieces that were counted as a variant of their own which is a set now
            let mut moved: Vec<(usize, i64)> = Vec::new();
            for (pos, v) in list.iter().enumerate() {
                let vals = serde_json::to_string(&v.values).map_err(err)?;
                let price = (v.price * 100.0).round() / 100.0;
                let id = match v.id {
                    Some(id) => id,
                    None => self.add_variant(product_id, sent.iter().find(|s| s.values.as_ref() == Some(&v.values)))?,
                };
                ids.push(id);
                let before = old.iter().find(|o| o.id == id);
                match v.base {
                    Some(b) => {
                        if let Some(o) = before.filter(|o| !o.is_set() && o.stock > 0) {
                            self.set_variant_stock(id, 0, &Move { note: "Jetzt ein Set", ..Move::new("korrektur") })?;
                            moved.push((b, o.stock * v.pieces));
                        }
                    }
                    // what a set had was only worked out
                    None if before.is_some_and(Variant::is_set) => {
                        self.c().execute("UPDATE product_variants SET base_id = NULL, pieces = 1, stock = 0 WHERE id = ?1", params![id]).map_err(err)?;
                    }
                    None => {}
                }
                // without an own model it is the print of the article, a set is that of its single
                let own = v.model_id.is_some() && v.base.is_none();
                self.c()
                    .execute(
                        "UPDATE product_variants SET vals = ?2, price = ?3, image_id = ?4, position = ?5, model_id = ?6 WHERE id = ?1",
                        params![id, vals, price, v.image_id, pos as i64, v.model_id.filter(|_| own)],
                    )
                    .map_err(err)?;
                self.set_variant_print(id, if own { v.cost } else { 0.0 }, v.calc.as_ref().filter(|_| own))?;
                if let Some(n) = v.stock.filter(|_| v.base.is_none()) {
                    self.set_variant_stock(id, n, &Move::new("korrektur"))?;
                }
            }
            for (b, n) in moved {
                self.adjust_variant_stock(ids[b], n, &Move { note: "Aus einer Variante, die jetzt ein Set ist", ..Move::new("korrektur") })?;
            }
            for (v, id) in list.iter().zip(&ids) {
                if let Some(b) = v.base {
                    self.c().execute("UPDATE product_variants SET base_id = ?2, pieces = ?3 WHERE id = ?1", params![id, ids[b], v.pieces]).map_err(err)?;
                    self.c().execute("DELETE FROM product_packaging WHERE product_id = ?1 AND variant_id = ?2", params![product_id, id]).map_err(err)?;
                }
            }
            // after the new ones are there: SQLite would give their ids, and so their eBay SKU, to new ones
            for o in old.iter().filter(|o| !list.iter().any(|v| v.id == Some(o.id))) {
                if o.stock > 0 && !o.is_set() {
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
                    .execute("INSERT INTO product_variants (id, product_id, offer_id, ebay_rev) VALUES (?1, ?2, ?3, ?4)", params![s.id, product_id, s.offer, s.rev])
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

    /// The stock of an article with variants is their sum (also the eBay quantity). Sets follow
    /// their single.
    fn sync_variant_total(&self, product_id: i64) -> DbResult<i64> {
        let c = self.c();
        let sum: i64 = c
            .query_row("SELECT COALESCE(SUM(stock), 0) FROM product_variants WHERE product_id = ?1 AND base_id IS NULL", params![product_id], |r| r.get(0))
            .map_err(err)?;
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM product_variants WHERE product_id = ?1", params![product_id], |r| r.get(0))
            .map_err(err)?;
        if n > 0 {
            c.execute(
                "UPDATE product_variants SET stock = (SELECT b.stock / product_variants.pieces FROM product_variants b WHERE b.id = product_variants.base_id)
                 WHERE product_id = ?1 AND base_id IS NOT NULL",
                params![product_id],
            )
            .map_err(err)?;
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
            self.no_set(Some(id))?;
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

    /// Changes the stock of a variant by `delta` (never below 0), for a set that of its single by
    /// all of its pieces. Returns the new stock.
    pub fn adjust_variant_stock(&self, id: i64, delta: i64, m: &Move) -> DbResult<i64> {
        self.atomic(|| {
            let v = self.variant(id)?.ok_or("Variante nicht gefunden")?;
            let Some(base) = v.base_id else { return self.set_variant_stock(id, (v.stock + delta).max(0), m) };
            let note = [m.note, &format!("{} × {}", delta.abs(), v.name())].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
            self.adjust_variant_stock(base, delta * v.pieces, &Move { note: &note, ..m.clone() })?;
            Ok(self.variant(id)?.map_or(0, |v| v.stock))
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
        let a = self.single(a)?.0;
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

    /// What can be chosen for each name, in the order of the variants.
    pub fn variant_choices(&self, product_id: i64) -> Vec<Vec<String>> {
        let variants = self.variants(product_id).unwrap_or_default();
        let one = |i: usize| {
            let mut values: Vec<String> = Vec::new();
            for x in variants.iter().filter_map(|v| v.values.get(i)) {
                if !values.contains(x) {
                    values.push(x.clone());
                }
            }
            values
        };
        (0..self.variant_attrs(product_id).len()).map(one).collect()
    }

    /// The variant is another one on eBay from now on.
    pub(crate) fn set_variant_ebay_rev(&self, id: i64, rev: i64, offer_id: &str) -> DbResult<()> {
        self.c().execute("UPDATE product_variants SET ebay_rev = ?2, offer_id = ?3 WHERE id = ?1", params![id, rev, offer_id]).map_err(err)?;
        Ok(())
    }

    /// Price changed on eBay.
    pub(crate) fn set_variant_price(&self, id: i64, price: f64) -> DbResult<()> {
        self.c().execute("UPDATE product_variants SET price = ?2 WHERE id = ?1", params![id, price]).map_err(err)?;
        Ok(())
    }
}

/// "LAYRA-P7-V3" and "LAYRA-P7-V3-R1" → (7, Some(3)); "LAYRA-P7" → (7, None)
pub fn parse_sku(sku: &str) -> Option<(i64, Option<i64>)> {
    let rest = sku.strip_prefix("LAYRA-P")?;
    match rest.split_once("-V") {
        Some((p, v)) => {
            let v = v.split_once("-R").map_or(v, |(v, _)| v);
            Some((p.parse().ok()?, Some(v.parse().ok()?)))
        }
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
        assert_eq!(parse_sku("LAYRA-P7-V3-R12"), Some((7, Some(3))));
        assert_eq!(parse_sku("LAYRA-A7-1"), None);
        // all removed: plain article again
        db.set_variants(id, &input("", &[])).unwrap();
        assert!(!db.has_variants(id));
        assert_eq!(db.products().unwrap()[0].stock, 0);
        db.set_product_stock(id, 2, &Move::new("manuell")).unwrap();
    }

    #[test]
    fn a_set_takes_its_pieces_from_the_single() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Adapter".into(), price: 6.99, cost: 1.5, ..Default::default() }).unwrap();
        let row = |id: Option<i64>, name: &str, price: f64, stock: Option<i64>, set: Option<(usize, i64)>| VariantInput {
            id,
            values: vec![name.into()],
            price,
            stock,
            base: set.map(|s| s.0),
            pieces: set.map_or(0, |s| s.1),
            ..Default::default()
        };
        let save = |variants: Vec<VariantInput>| db.set_variants(id, &VariantsInput { attrs: "Ventiltyp".into(), variants });
        // the owner first had a set as a variant with pieces of its own
        let old = save(vec![row(None, "RA-N", 0.0, Some(5), None), row(None, "RA-N, 2 Stück", 12.99, Some(1), None)]).unwrap();
        assert_eq!(db.products().unwrap()[0].stock, 6);
        let (one, two) = (Some(old[0].id), Some(old[1].id));
        for bad in [row(two, "x", 0.0, None, Some((0, 1))), row(two, "x", 0.0, None, Some((1, 2))), row(two, "x", 0.0, None, Some((7, 2)))] {
            assert!(save(vec![row(one, "RA-N", 0.0, None, None), bad]).is_err());
        }
        let v = save(vec![row(one, "RA-N", 0.0, None, None), row(two, "RA-N, 2 Stück", 12.99, None, Some((0, 2))), row(None, "RA-N, 4 Stück", 0.0, Some(9), Some((0, 4)))]).unwrap();
        let stock = || (db.products().unwrap()[0].stock, db.variants(id).unwrap().iter().map(|v| v.stock).collect::<Vec<_>>());
        assert_eq!(stock(), (7, vec![7, 3, 1]), "the set that was there is two single pieces now");
        assert_eq!((v[1].id, v[1].price_or(6.99), v[1].cost_or(1.5)), (old[1].id, 12.99, 3.0));
        assert_eq!((v[2].price_or(6.99), v[2].cost_or(1.5)), (27.96, 6.0));
        assert_eq!(db.parts_on_stock().unwrap(), (7, 10.5, 48.93));

        assert_eq!(db.adjust_variant_stock(v[1].id, -1, &Move::new("ebay")).unwrap(), 2);
        assert_eq!(stock(), (5, vec![5, 2, 1]));
        let m = &db.stock_moves(Some(id), 1).unwrap()[0];
        assert_eq!((m.delta, m.stock_after, m.variant.as_str(), m.note.as_str()), (-2, 5, "RA-N", "1 × RA-N, 2 Stück"));
        assert!(db.set_variant_stock(v[1].id, 9, &Move::new("korrektur")).is_err());

        // in an order it is two pieces of the single
        let o = db.create_order(&crate::orders::OrderInput { title: "Test".into(), ..Default::default() }).unwrap();
        db.add_product_item(o, id, 2.0, Some(v[1].id)).unwrap();
        let copy = db.copy_order(o).unwrap();
        for order in [o, copy] {
            let i = &db.items(order).unwrap()[0];
            assert_eq!((i.quantity, i.unit_price, i.cost, i.variant_id, i.count(), i.to_print), (2.0, 12.99, 3.0, one, 4.0, false));
            assert!(i.description.contains("RA-N, 2 Stück"), "{}", i.description);
        }
        db.set_tick(o, "holen", true).unwrap();
        crate::workflow::take_from_stock(&db, o).unwrap();
        assert_eq!(stock(), (1, vec![1, 0, 0]));
        // the single without its sets, and a set that is one of its own again
        let v = save(vec![row(one, "RA-N", 0.0, None, None), row(two, "RA-N, 2 Stück", 12.99, None, None)]).unwrap();
        assert_eq!(v.iter().map(|v| (v.stock, v.pieces, v.base_id)).collect::<Vec<_>>(), vec![(1, 1, None), (0, 1, None)]);
    }
}
