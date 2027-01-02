//! Catalog articles (Artikel) on eBay: an article marked "bei eBay anbieten" becomes a
//! fixed-price listing with its stock, pictures, description and item specifics. Every change in
//! Layra (price, text, stock, pictures, archiving) is pushed to eBay. A purchase lowers the stock
//! when its order comes in. An article can be offered without stock, too: it is printed when
//! somebody buys it.

use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::ebay::{aspects_from, Api, LOCATION_KEY};
use crate::orders::Product;
use crate::sql::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ebay_products (
    product_id  INTEGER PRIMARY KEY,
    enabled     INTEGER NOT NULL DEFAULT 0,
    quantity    INTEGER NOT NULL DEFAULT 1,
    title       TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    category_id TEXT NOT NULL DEFAULT '',
    aspects     TEXT NOT NULL DEFAULT '',
    sku         TEXT NOT NULL DEFAULT '',
    offer_id    TEXT NOT NULL DEFAULT '',
    listing_id  TEXT NOT NULL DEFAULT '',
    url         TEXT NOT NULL DEFAULT '',
    status      TEXT NOT NULL DEFAULT '',
    error       TEXT NOT NULL DEFAULT '',
    price       REAL NOT NULL DEFAULT 0,
    sold        INTEGER NOT NULL DEFAULT 0,
    synced      TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS product_images (
    id           INTEGER PRIMARY KEY,
    product_id   INTEGER NOT NULL,
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL,
    data         BLOB NOT NULL,
    eps_url      TEXT NOT NULL DEFAULT '',
    created      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS product_images_product ON product_images(product_id);
CREATE TABLE IF NOT EXISTS product_models (
    product_id   INTEGER PRIMARY KEY,
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL,
    data         BLOB NOT NULL,
    preview      BLOB NOT NULL,
    eps_url      TEXT NOT NULL DEFAULT '',
    created      TEXT NOT NULL
);
"#;

/// Columns added later (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] =
    &[
        ("ebay_products", "on_demand", "INTEGER NOT NULL DEFAULT 0"),
        ("ebay_products", "draft", "INTEGER NOT NULL DEFAULT 0"),
        // changes that eBay does not have yet
        ("ebay_products", "waiting", "INTEGER NOT NULL DEFAULT 0"),
        // the owner agreed to a new listing, which may cost a fee; until the next successful update
        ("ebay_products", "restart", "INTEGER NOT NULL DEFAULT 0"),
        // until when eBay keeps the picture if no listing uses it
        ("product_images", "eps_until", "TEXT NOT NULL DEFAULT ''"),
        ("product_models", "eps_until", "TEXT NOT NULL DEFAULT ''"),
    ];

/// Most pieces that can be offered without stock.
const MAX_ON_DEMAND: i64 = 50;

/// Set when the stock changed without a push to eBay, e.g. by a finished print.
pub static STOCK_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// One update at a time: two at once (double click, save + stock change) would both create an
/// offer, and the slower one would overwrite the state the other stored.
pub(crate) static UPDATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the user sets for an article on eBay.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct EbayProductInput {
    pub enabled: bool,
    /// Sets the article's stock too; None keeps it.
    pub quantity: Option<i64>,
    /// Always offer at least this many pieces, also without stock (0 = only the stock);
    /// None keeps it.
    pub on_demand: Option<i64>,
    /// Upload it to eBay, but keep it unpublished until it is activated; None keeps it.
    pub draft: Option<bool>,
    /// A listing that was there before may be ended and made anew if there is no other way. eBay may
    /// charge for that, so without it the listing stays as it is.
    pub restart: bool,
    /// Empty: the article's name.
    pub title: String,
    /// Empty: the article's details.
    pub description: String,
    /// Empty: the category from the eBay settings.
    pub category_id: String,
    /// Extra item specifics ("Name: Wert"), added to / overriding the general ones.
    pub aspects: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct EbayProduct {
    pub product_id: i64,
    pub enabled: bool,
    pub quantity: i64,
    pub title: String,
    pub description: String,
    pub category_id: String,
    pub aspects: String,
    pub sku: String,
    pub offer_id: String,
    pub listing_id: String,
    pub url: String,
    /// "", "entwurf" (on eBay, not published), "aktiv", "beendet", "ausverkauft" or "fehler".
    pub status: String,
    pub error: String,
    pub price: f64,
    /// Sold on eBay so far (read back from eBay).
    pub sold: i64,
    pub synced: String,
    /// Set while the article is on eBay as a listing with variants (inventory item group).
    pub group_key: String,
    /// At least this many pieces are offered, also without stock (0 = only the stock).
    pub on_demand: i64,
    /// Not to be published yet.
    pub draft: bool,
    /// Article on request: when Layra ends the listing (UTC), empty = it stays.
    pub ends: String,
}

impl EbayProduct {
    /// eBay has no offer of it (any more).
    fn offer_gone(&mut self) {
        self.offer_id.clear();
        self.listing_over();
    }

    /// The listing has ended, its item number leads nowhere.
    fn listing_over(&mut self) {
        self.listing_id.clear();
        self.url.clear();
        self.status.clear();
    }

    /// Pieces eBay offers of an article or variant with this stock.
    fn offered(&self, stock: i64) -> i64 {
        stock.max(self.on_demand)
    }
}

/// A variant as eBay got it last.
pub(crate) struct SentVariant {
    pub id: i64,
    pub rev: i64,
    pub values: Option<Vec<String>>,
    pub offer: String,
}

/// The 3D model (STL, 3MF …) of an article: its rendered preview is the picture as long as the
/// article has no pictures of its own, and after its photos when `with_photos` is set.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ProductModel {
    pub name: String,
    pub size: i64,
    pub created: String,
    /// Model of the library this copy came from.
    pub library_id: Option<i64>,
    /// The preview also goes to eBay and Etsy after the article's own photos.
    pub with_photos: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ProductImage {
    pub id: i64,
    pub product_id: i64,
    pub name: String,
    pub content_type: String,
    pub size: i64,
}

const COLS: &str = "product_id, enabled, quantity, title, description, category_id, aspects, sku, offer_id, listing_id, url, status, error, price, sold, synced, group_key, on_demand, draft, ends";

fn row(r: &Row) -> crate::sql::Result<EbayProduct> {
    Ok(EbayProduct {
        product_id: r.get(0)?,
        enabled: r.get::<_, i64>(1)? != 0,
        quantity: r.get(2)?,
        title: r.get(3)?,
        description: r.get(4)?,
        category_id: r.get(5)?,
        aspects: r.get(6)?,
        sku: r.get(7)?,
        offer_id: r.get(8)?,
        listing_id: r.get(9)?,
        url: r.get(10)?,
        status: r.get(11)?,
        error: r.get(12)?,
        price: r.get(13)?,
        sold: r.get(14)?,
        synced: r.get(15)?,
        group_key: r.get(16)?,
        on_demand: r.get(17)?,
        draft: r.get::<_, i64>(18)? != 0,
        ends: r.get(19)?,
    })
}

impl Db {
    pub fn ebay_products(&self) -> DbResult<Vec<EbayProduct>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM ebay_products")).map_err(err)?;
        let rows = st.query_map([], row).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn ebay_product(&self, product_id: i64) -> DbResult<Option<EbayProduct>> {
        self.c()
            .query_row(&format!("SELECT {COLS} FROM ebay_products WHERE product_id = ?1"), params![product_id], row)
            .optional()
            .map_err(err)
    }

    /// Saves the eBay settings of an article (not the listing state).
    pub fn set_ebay_product(&self, product_id: i64, e: &EbayProductInput) -> DbResult<()> {
        if e.quantity.is_some_and(|n| n < 0) {
            return Err("Der Bestand kann nicht negativ sein".into());
        }
        if e.title.chars().count() > 80 {
            return Err("Der eBay-Titel darf höchstens 80 Zeichen haben".into());
        }
        if e.on_demand.is_some_and(|n| !(0..=MAX_ON_DEMAND).contains(&n)) {
            return Err(format!("Ohne Vorrat lassen sich höchstens {MAX_ON_DEMAND} Stück anbieten"));
        }
        if e.enabled && e.draft == Some(true) && self.ebay_product(product_id)?.is_some_and(|x| x.status == "aktiv") {
            return Err("Der Artikel ist bei eBay schon online und kann kein Entwurf mehr werden".into());
        }
        self.c()
            .execute(
                "INSERT INTO ebay_products (product_id, enabled, quantity, title, description, category_id, aspects)
                 VALUES (?1, ?2, COALESCE(?3, (SELECT stock FROM products WHERE id = ?1), 0), ?4, ?5, ?6, ?7)
                 ON CONFLICT(product_id) DO UPDATE SET enabled = excluded.enabled, quantity = excluded.quantity, title = excluded.title,
                   description = excluded.description, category_id = excluded.category_id, aspects = excluded.aspects",
                params![product_id, e.enabled as i64, e.quantity, e.title.trim(), e.description.trim(), e.category_id.trim(), e.aspects.trim()],
            )
            .map_err(err)?;
        self.allow_ebay_restart(product_id, e.restart)?;
        if let Some(n) = e.on_demand {
            self.c().execute("UPDATE ebay_products SET on_demand = ?2 WHERE product_id = ?1", params![product_id, n]).map_err(err)?;
        }
        if let Some(d) = e.draft {
            self.set_ebay_draft(product_id, d)?;
        }
        if let Some(n) = e.quantity {
            self.set_product_stock(product_id, n, &crate::inventory::Move::new("korrektur"))?;
        }
        Ok(())
    }

    /// The article changed, and eBay should get it. No matter if it is not on eBay.
    pub fn ebay_waits(&self, product_id: i64) -> DbResult<()> {
        self.c()
            .execute("UPDATE ebay_products SET waiting = waiting + 1 WHERE product_id = ?1 AND (enabled <> 0 OR status IN ('aktiv', 'entwurf'))", params![product_id])
            .map_err(err)?;
        Ok(())
    }

    /// Articles with changes that eBay does not have yet, and how many.
    fn ebay_waiting(&self) -> DbResult<HashMap<i64, i64>> {
        let rows = self.c().query_all("SELECT product_id, waiting FROM ebay_products WHERE waiting <> 0", []).map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0usize)?, r.get(1usize)?))).collect::<crate::sql::Result<_>>().map_err(err)
    }

    pub fn allow_ebay_restart(&self, product_id: i64, on: bool) -> DbResult<()> {
        self.c().execute("UPDATE ebay_products SET restart = ?2 WHERE product_id = ?1", params![product_id, on as i64]).map_err(err)?;
        Ok(())
    }

    fn ebay_restart_allowed(&self, product_id: i64) -> DbResult<bool> {
        self.c().query_row("SELECT restart FROM ebay_products WHERE product_id = ?1", params![product_id], |r| r.get::<_, i64>(0)).map(|n| n != 0).map_err(err)
    }

    fn set_ebay_draft(&self, product_id: i64, draft: bool) -> DbResult<()> {
        self.c().execute("UPDATE ebay_products SET draft = ?2 WHERE product_id = ?1", params![product_id, draft as i64]).map_err(err)?;
        Ok(())
    }

    /// Saves the state of the listing. The stock is not part of it: it may have changed while
    /// eBay was asked.
    fn save_ebay_state(&self, e: &EbayProduct) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE ebay_products SET sku = ?2, offer_id = ?3, listing_id = ?4, url = ?5, status = ?6, error = ?7,
                   price = ?8, sold = ?9, synced = ?10, group_key = ?11 WHERE product_id = ?1",
                params![e.product_id, e.sku, e.offer_id, e.listing_id, e.url, e.status, e.error, e.price, e.sold, e.synced, e.group_key],
            )
            .map_err(err)?;
        self.track_ebay_listings()
    }

    pub fn delete_ebay_product(&self, product_id: i64) -> DbResult<()> {
        let c = self.c();
        c.execute("DELETE FROM ebay_products WHERE product_id = ?1", params![product_id]).map_err(err)?;
        c.execute("DELETE FROM product_images WHERE product_id = ?1", params![product_id]).map_err(err)?;
        c.execute("DELETE FROM product_models WHERE product_id = ?1", params![product_id]).map_err(err)?;
        Ok(())
    }

    /// Stores (replaces) the article's 3D model with its rendered preview (PNG).
    pub fn set_product_model(&self, product_id: i64, name: &str, content_type: &str, data: &[u8], preview: &[u8]) -> DbResult<()> {
        product(self, product_id)?;
        // a new file keeps the choice whether the preview is shown next to the photos
        let with_photos = self.product_model(product_id)?.is_some_and(|m| m.with_photos);
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM product_models WHERE product_id = ?1", params![product_id]).map_err(err)?;
        tx.execute(
            "INSERT INTO product_models (product_id, name, content_type, data, preview, created, with_photos) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![product_id, name, content_type, data, preview, now(), with_photos as i64],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        crate::parcel::MODEL_CHANGED.notify_one();
        Ok(())
    }

    pub fn product_model(&self, product_id: i64) -> DbResult<Option<ProductModel>> {
        let sql = format!("SELECT name, length(data), created, library_id, with_photos, product_id FROM product_models WHERE product_id {IN_LIST}");
        let found = self.select_of(Of::Product, "product_model", product_id, &sql, |r| {
            Ok(ProductModel { name: r.get(0)?, size: r.get(1)?, created: r.get(2)?, library_id: r.get(3)?, with_photos: r.get::<_, i64>(4)? != 0 })
        });
        Ok(found?.pop())
    }

    /// (name, content type, file)
    pub fn product_model_file(&self, product_id: i64) -> DbResult<Option<(String, String, Vec<u8>)>> {
        self.c()
            .query_row(
                "SELECT name, content_type, data FROM product_models WHERE product_id = ?1",
                params![product_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(err)
    }

    /// (preview PNG, eBay picture URL if already uploaded)
    pub fn product_model_preview(&self, product_id: i64) -> DbResult<Option<(Vec<u8>, String)>> {
        self.c()
            .query_row("SELECT preview, eps_url FROM product_models WHERE product_id = ?1", params![product_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(err)
    }

    pub(crate) fn set_model_url(&self, product_id: i64, url: &str, until: &str) -> DbResult<()> {
        self.c().execute("UPDATE product_models SET eps_url = ?2, eps_until = ?3 WHERE product_id = ?1", params![product_id, url, until]).map_err(err)?;
        Ok(())
    }

    /// Until when eBay keeps the uploaded pictures of an article: by picture, and of its 3D model.
    fn picture_ends(&self, product_id: i64) -> DbResult<(HashMap<i64, String>, String)> {
        let c = self.c();
        let rows = c.query_all("SELECT id, eps_until FROM product_images WHERE product_id = ?1", params![product_id]).map_err(err)?;
        let images = rows.iter().map(|r| Ok((r.get(0usize)?, r.get(1usize)?))).collect::<crate::sql::Result<_>>().map_err(err)?;
        let model = c.query_row("SELECT eps_until FROM product_models WHERE product_id = ?1", params![product_id], |r| r.get(0)).optional().map_err(err)?;
        Ok((images, model.unwrap_or_default()))
    }

    /// Whether the preview is also a picture next to the article's own photos.
    pub fn set_product_model_with_photos(&self, product_id: i64, on: bool) -> DbResult<()> {
        let n = self
            .c()
            .execute("UPDATE product_models SET with_photos = ?2 WHERE product_id = ?1", params![product_id, on as i64])
            .map_err(err)?;
        if n == 0 {
            return Err("Der Artikel hat kein 3D-Modell".into());
        }
        Ok(())
    }

    pub fn delete_product_model(&self, product_id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM product_models WHERE product_id = ?1", params![product_id]).map_err(err)?;
        Ok(())
    }

    pub fn product_images(&self, product_id: i64) -> DbResult<Vec<ProductImage>> {
        let sql = format!("SELECT id, product_id, name, content_type, length(data), product_id FROM product_images WHERE product_id {IN_LIST} ORDER BY position, id");
        self.select_of(Of::Product, "product_images", product_id, &sql, |r| {
            Ok(ProductImage { id: r.get(0)?, product_id: r.get(1)?, name: r.get(2)?, content_type: r.get(3)?, size: r.get(4)? })
        })
    }

    pub fn add_product_image(&self, product_id: i64, name: &str, content_type: &str, data: &[u8]) -> DbResult<i64> {
        let Some(kind) = crate::ebay::picture_type(data).filter(|_| crate::ebay::is_image(name, content_type)) else {
            return Err(format!("{name} ist kein Bild (JPG, PNG, WebP)"));
        };
        if self.product_images(product_id)?.len() >= 12 {
            return Err("Höchstens 12 Bilder pro Artikel".into());
        }
        self.insert_image(product_id, name, kind, data, "")
    }

    /// Browsers and the shop keep a picture under its number, so no number may come back: neither
    /// when the last picture is deleted nor after a backup is restored. It is the time, in ms.
    fn insert_image(&self, product_id: i64, name: &str, content_type: &str, data: &[u8], url: &str) -> DbResult<i64> {
        static LAST: AtomicI64 = AtomicI64::new(0);
        let c = self.c();
        let last: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM product_images", [], |r| r.get(0)).map_err(err)?;
        let id = chrono::Utc::now().timestamp_millis().max(last + 1).max(LAST.load(Ordering::Relaxed) + 1);
        LAST.store(id, Ordering::Relaxed);
        c.execute(
            "INSERT INTO product_images (id, product_id, name, content_type, data, created, eps_url, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, (SELECT COALESCE(MAX(position), 0) + 1 FROM product_images WHERE product_id = ?2))",
            params![id, product_id, name, content_type, data, now(), url],
        )
        .map_err(err)?;
        Ok(id)
    }

    /// (image, data, eBay picture URL if already uploaded)
    pub fn product_image(&self, id: i64) -> DbResult<Option<(ProductImage, Vec<u8>, String)>> {
        self.c()
            .query_row(
                "SELECT id, product_id, name, content_type, length(data), data, eps_url FROM product_images WHERE id = ?1",
                params![id],
                |r| Ok((ProductImage { id: r.get(0)?, product_id: r.get(1)?, name: r.get(2)?, content_type: r.get(3)?, size: r.get(4)? }, r.get(5)?, r.get(6)?)),
            )
            .optional()
            .map_err(err)
    }

    fn set_image_url(&self, id: i64, url: &str, until: &str) -> DbResult<()> {
        self.c().execute("UPDATE product_images SET eps_url = ?2, eps_until = ?3 WHERE id = ?1", params![id, url, until]).map_err(err)?;
        Ok(())
    }

    /// What Layra last sent to eBay for an article (title, HTML description, picture URLs,
    /// price, quantity): a different value on eBay means it was changed there.
    fn pushed(&self, product_id: i64) -> Value {
        self.c()
            .query_row("SELECT pushed FROM ebay_products WHERE product_id = ?1", params![product_id], |r| r.get::<_, String>(0))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    }

    /// Variants that eBay got of an article, also those that were removed since then. The values
    /// are missing if the variants differed in something else than `attrs` at that time.
    pub(crate) fn variants_on_ebay(&self, product_id: i64, attrs: &[String]) -> Vec<SentVariant> {
        let sent = self.pushed(product_id);
        let same = sent["attrs"] == json!(attrs);
        let one = |(sku, v): (&String, &Value)| {
            Some(SentVariant {
                id: crate::variants::parse_sku(sku)?.1?,
                rev: sku.split_once("-R").and_then(|(_, r)| r.parse().ok()).unwrap_or(0),
                values: serde_json::from_value(v["values"].clone()).ok().filter(|_| same),
                offer: v["offer"].as_str()?.to_string(),
            })
        };
        sent["variants"].as_object().into_iter().flatten().filter_map(one).collect()
    }

    /// Whether eBay got a variant with this id, of any article.
    pub(crate) fn variant_id_on_ebay(&self, id: i64) -> DbResult<bool> {
        let n: i64 = self.c().query_row("SELECT COUNT(*) FROM ebay_products WHERE pushed LIKE ?1 OR pushed LIKE ?2", params![format!("%-V{id}\":%"), format!("%-V{id}-R%")], |r| r.get(0)).map_err(err)?;
        Ok(n > 0)
    }

    fn set_pushed(&self, product_id: i64, v: &Value) -> DbResult<()> {
        self.c()
            .execute("UPDATE ebay_products SET pushed = ?2 WHERE product_id = ?1", params![product_id, v.to_string()])
            .map_err(err)?;
        Ok(())
    }

    /// Takes over title and text that were changed on eBay.
    fn set_ebay_texts(&self, product_id: i64, title: &str, description: &str) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE ebay_products SET title = ?2, description = ?3 WHERE product_id = ?1",
                params![product_id, title, description],
            )
            .map_err(err)?;
        Ok(())
    }

    /// A picture that already is on eBay (taken over from an eBay listing).
    fn add_ebay_image(&self, product_id: i64, url: &str, content_type: &str, data: &[u8]) -> DbResult<i64> {
        self.insert_image(product_id, url.rsplit('/').next().unwrap_or("bild.jpg"), content_type, data, url)
    }

    /// (id, eBay URL) of the pictures of an article, in order.
    fn image_urls(&self, product_id: i64) -> DbResult<Vec<(i64, String)>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, eps_url FROM product_images WHERE product_id = ?1 ORDER BY position, id")
            .map_err(err)?;
        let rows = st.query_map(params![product_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// The picture of every variant on eBay, for the shop: eBay itself shows one per value of the
    /// first name only. Empty without variants.
    pub fn variant_pictures(&self, product_id: i64) -> DbResult<Vec<Value>> {
        let urls: HashMap<i64, String> = self.image_urls(product_id)?.into_iter().filter(|(_, u)| !u.is_empty()).collect();
        let picture = |v: &crate::variants::Variant| v.image_id.and_then(|i| urls.get(&i));
        Ok(self.variants(product_id)?.iter().map(|v| json!({ "values": v.values, "image": picture(v) })).collect())
    }

    /// Puts the pictures of an article in this order (the first is the title picture).
    pub fn set_image_order(&self, product_id: i64, ids: &[i64]) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE product_images SET position = ?3 WHERE id = ?1 AND product_id = ?2",
                params![id, product_id, i as i64 + 1],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(())
    }

    /// Returns the article the picture belonged to.
    pub fn delete_product_image(&self, id: i64) -> DbResult<Option<i64>> {
        let pid = self.product_image(id)?.map(|x| x.0.product_id);
        self.c().execute("DELETE FROM product_images WHERE id = ?1", params![id]).map_err(err)?;
        self.c().execute("UPDATE product_variants SET image_id = NULL WHERE image_id = ?1", params![id]).map_err(err)?;
        Ok(pid)
    }
}

fn product(db: &Db, id: i64) -> DbResult<Product> {
    db.product(id)?.ok_or_else(|| "Artikel nicht gefunden".to_string())
}

/// What the description is made of: the one for eBay, else the details.
fn source_text<'a>(p: &'a Product, e: &'a EbayProduct) -> &'a str {
    if e.description.trim().is_empty() { p.description.trim() } else { e.description.trim() }
}

/// Title, HTML description and item specifics of an article.
pub fn texts(db: &Db, p: &Product, e: &EbayProduct) -> (String, String, Value) {
    let s = db.ebay_settings();
    let title: String = if e.title.trim().is_empty() { p.name.trim().to_string() } else { e.title.trim().to_string() };
    let title: String = title.chars().take(80).collect();
    let text = source_text(p, e);
    let d = crate::description::ebay_html(db, &s, text, &title);
    let mut aspects = aspects_from(&s.aspects);
    if let (Some(a), Value::Object(extra)) = (aspects.as_object_mut(), aspects_from(&e.aspects)) {
        a.extend(extra);
    }
    (title, d, aspects)
}

/// What Layra knows about the article, for the item specifics.
fn facts(db: &Db, p: &Product, e: &EbayProduct, s: &crate::ebay::EbaySettings) -> crate::taxonomy::Facts {
    crate::taxonomy::Facts {
        text: format!("{}\n{}\n{}", p.name, e.title, p.description),
        filaments: db.product_calc(p.id).ok().flatten().map(|c| c.filaments).unwrap_or_default(),
        country: s.country.clone(),
    }
}

/// Articles that are or were meant for eBay: their category and what it still asks for. Empty in
/// the sandbox, its categories are made up.
pub async fn category_check(db: &Db) -> DbResult<Vec<Value>> {
    let s = db.ebay_settings();
    let mut out = Vec::new();
    if s.sandbox {
        return Ok(out);
    }
    let products = db.products()?;
    for e in db.ebay_products()? {
        let Some(p) = products.iter().find(|p| p.id == e.product_id && !p.archived) else { continue };
        let mut row = json!({ "id": p.id, "article": p.name, "active": e.status == "aktiv", "own": !e.category_id.trim().is_empty() });
        if e.category_id.trim().is_empty() {
            out.push(row);
            continue;
        }
        match crate::taxonomy::category(db, &e.category_id).await {
            Ok(c) => {
                row["path"] = json!(c.path);
                let wanted = crate::taxonomy::specifics(db, &e.category_id).await.unwrap_or_default();
                let varies = db.variant_attrs(p.id);
                let mut aspects = texts(db, p, &e).2;
                crate::taxonomy::drop_foreign(&wanted, &mut aspects, &aspects_from(&e.aspects));
                crate::taxonomy::complete(&wanted, &mut aspects, &facts(db, p, &e, &s), &varies);
                row["missing"] = json!(crate::taxonomy::missing(&wanted, &aspects, &varies));
            }
            Err(e) => row["error"] = json!(e),
        }
        out.push(row);
    }
    Ok(out)
}

/// Pointer to the quantity in what was last sent to eBay.
fn sent_key(variant: Option<&crate::variants::Variant>) -> String {
    variant.map_or("/quantity".into(), |v| format!("/variants/{}/quantity", v.ebay_sku()))
}

/// Somebody bought `n` pieces on eBay: they leave the stock. Returns whether they have to be
/// printed first, because the article is offered without stock and there are not enough.
pub fn sold(db: &Db, product_id: i64, variant_id: Option<i64>, n: i64, order_id: i64) -> DbResult<bool> {
    let variant = match variant_id {
        Some(v) => Some(db.variant(v)?.ok_or("Variante nicht gefunden")?),
        None => None,
    };
    // eBay has lowered its quantity itself
    let mut pushed = db.pushed(product_id);
    if let Some(q) = pushed.pointer_mut(&sent_key(variant.as_ref())) {
        *q = json!((q.as_i64().unwrap_or(0) - n).max(0));
        db.set_pushed(product_id, &pushed)?;
    }
    let stock = match &variant {
        Some(v) => v.stock,
        None => product(db, product_id)?.stock,
    };
    if stock < n && db.ebay_product(product_id)?.is_some_and(|e| e.on_demand > 0) {
        return Ok(true);
    }
    let m = crate::inventory::Move { order_id: Some(order_id), ..crate::inventory::Move::new("ebay") };
    match variant_id {
        Some(v) => db.adjust_variant_stock(v, -n, &m)?,
        None => db.adjust_product_stock(product_id, -n, &m)?,
    };
    Ok(false)
}

/// Brings eBay in line with the article: list, update or end the listing.
/// Errors are stored with the article and returned.
pub async fn sync(db: &Db, product_id: i64) -> DbResult<EbayProduct> {
    // pieces sold since the last look must not be offered again
    if db.ebay_product(product_id)?.is_some_and(|e| e.status == "aktiv") {
        if let Err(e) = crate::ebay_orders::fetch(db).await {
            tracing::warn!("eBay-Bestellungen: {e}");
        }
    }
    let _guard = UPDATE.lock().await;
    push(db, product_id).await
}

/// Publishes the draft of an article. If eBay refuses it, it stays a draft.
pub async fn activate(db: &Db, product_id: i64) -> DbResult<EbayProduct> {
    if !db.ebay_product(product_id)?.is_some_and(|e| e.enabled) {
        return Err("Der Artikel ist nicht für eBay eingerichtet".into());
    }
    db.set_ebay_draft(product_id, false)?;
    sync(db, product_id).await
}

async fn push(db: &Db, product_id: i64) -> DbResult<EbayProduct> {
    let Some(mut e) = db.ebay_product(product_id)? else { return Err("Der Artikel ist nicht für eBay eingerichtet".into()) };
    let was_draft = e.status == "entwurf";
    let waiting = db.ebay_waiting()?.get(&product_id).copied().unwrap_or(0);
    let mut r = sync_inner(db, product_id, &mut e).await;
    if let (Err(m), true) = (&mut r, e.enabled && e.status == "aktiv" && e.offered(e.quantity) == 0) {
        m.push_str(" (Auf 0 Stück lässt sich ein Angebot nur setzen, wenn bei eBay in den Verkaufseinstellungen „Angebote bleiben aktiv, wenn der Artikel nicht mehr vorrätig ist“ eingeschaltet ist.)");
    }
    e.synced = now();
    match &r {
        Ok(()) => {
            e.error.clear();
            // what changed in the meantime goes on waiting
            db.c().execute("UPDATE ebay_products SET waiting = waiting - ?2, restart = 0 WHERE product_id = ?1", params![product_id, waiting]).map_err(err)?;
        }
        Err(msg) => {
            e.error = msg.clone();
            if !matches!(e.status.as_str(), "aktiv" | "entwurf") {
                e.status = "fehler".into();
            }
            // could not be published: nothing goes online later without another click
            if was_draft && !e.draft && e.status != "aktiv" {
                e.draft = true;
                db.set_ebay_draft(product_id, true)?;
            }
        }
    }
    db.save_ebay_state(&e)?;
    r.map(|_| e)
}

async fn sync_inner(db: &Db, product_id: i64, e: &mut EbayProduct) -> DbResult<()> {
    let p = product(db, product_id)?;
    let mut variants = db.variants(product_id)?;
    let pieces = e.offered(e.quantity) > 0;
    // sold out is no reason to end a listing: listing it again costs a fee
    let want = e.enabled && !p.archived && (pieces || e.draft || e.status == "aktiv");
    if !want {
        // a draft that is not wanted any more leaves nothing behind
        if e.status == "entwurf" && (!e.enabled || p.archived) {
            let api = Api::new(db).await?;
            if e.group_key.is_empty() {
                drop_single(db, &api, e).await?;
            } else {
                drop_group(db, &api, e).await?;
            }
            for v in &variants {
                db.save_variant_ebay(v.id, "", v.sold)?;
            }
            tracing::info!("eBay: Entwurf von Artikel {} gelöscht", p.name);
            return Ok(());
        }
        // nothing on eBay, or end what is there
        if e.status == "aktiv" && (!e.offer_id.is_empty() || !e.group_key.is_empty()) {
            let api = Api::new(db).await?;
            end_listing(&api, e).await?;
            tracing::info!("eBay: Artikel {} beendet", p.name);
        }
        if matches!(e.status.as_str(), "aktiv" | "fehler" | "entwurf") {
            e.status = if e.enabled && e.quantity == 0 && !p.archived { "ausverkauft" } else { "beendet" }.into();
        }
        return Ok(());
    }
    let restart = db.ebay_restart_allowed(product_id)?;
    if e.status == "beendet" && !restart && !e.draft {
        return Ok(()); // over, and it stays that way until the owner wants a new listing
    }
    let converts = variants.is_empty() != e.group_key.is_empty();
    if e.status == "aktiv" && converts && !restart {
        return Err(if variants.is_empty() { NO_VARIANTS_LEFT } else { FIRST_VARIANTS }.into());
    }
    let s = db.ebay_settings();
    let has_method = db.product_shipping(product_id).and_then(|id| db.shipping_method(id).ok().flatten()).is_some();
    let mut missing: Vec<&str> = s
        .missing()
        .into_iter()
        .filter(|m| !m.starts_with("Kategorie") || (e.category_id.is_empty() && !e.draft))
        .filter(|m| !(has_method && *m == crate::ebay::NO_SHIPPING_POLICY))
        .collect();
    if !e.draft && (variants.is_empty() && p.price <= 0.0 || variants.iter().any(|v| v.price_or(p.price) <= 0.0)) {
        missing.push("Preis über 0 €");
    }
    if !missing.is_empty() {
        return Err(format!("Für eBay fehlt noch: {}", missing.join(", ")));
    }
    let fulfillment = crate::shipping::policy_for_product(db, product_id).await?;
    let api = Api::new(db).await?;
    api.ensure_location().await?;
    let mut there = Online::default();
    // eBay refused the other names in the running listing, and the owner wants a new one
    let sent = db.pushed(product_id);
    if e.status == "aktiv" && !converts && restart && sent["attrs"].is_array() && sent["attrs"] != json!(db.variant_attrs(product_id)) {
        let key = e.group_key.clone();
        drop_group(db, &api, e).await?;
        e.group_key = key;
        for v in &variants {
            // eBay counts the sales of a listing anew
            db.save_variant_ebay(v.id, "", 0)?;
        }
        variants = db.variants(product_id)?;
        tracing::info!("eBay: Artikel {} unterscheidet sich in etwas anderem und bekommt ein neues Angebot", p.name);
    }
    if e.status == "aktiv" && !converts {
        if rename_variants(db, product_id, &variants)? {
            variants = db.variants(product_id)?;
        }
        there = online_offers(db, &api, e, &variants).await?;
        if there.none() {
            if !pieces {
                e.status = "ausverkauft".into();
                return Ok(());
            }
            if there.left > 0 && !restart {
                tracing::info!("eBay: das Angebot von Artikel {} ist beendet und bleibt es", p.name);
                e.status = "beendet".into();
                return Ok(());
            }
            e.listing_over();
        } else if there.kept.is_empty() {
            // every variant was replaced: fine as long as they still differ in the same way
            let g = api.get(&format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key)).await?;
            if !same_attrs(&g, &db.variant_attrs(product_id)) {
                if !restart {
                    return Err(OTHER_ATTRS.into());
                }
                let key = e.group_key.clone();
                drop_group(db, &api, e).await?;
                e.group_key = key;
                there = Online::default();
            }
        }
    }
    // a listing with variants and a single listing can't share the article: switch
    if !variants.is_empty() && e.group_key.is_empty() {
        let single = !e.offer_id.is_empty();
        drop_single(db, &api, e).await?;
        if single {
            tracing::info!("eBay: Artikel {} hat jetzt Varianten, Einzelangebot beendet", p.name);
        }
        e.group_key = format!("LAYRA-G{product_id}");
    } else if variants.is_empty() && !e.group_key.is_empty() {
        drop_group(db, &api, e).await?;
        tracing::info!("eBay: Artikel {} hat keine Varianten mehr, Angebot mit Auswahl beendet", p.name);
    }
    if e.sku.is_empty() {
        e.sku = format!("LAYRA-P{product_id}");
    }

    let mut images = Vec::new();
    // eBay deletes pictures after a while that no listing uses: then they are sent again
    let (image_ends, model_ends) = db.picture_ends(product_id)?;
    let online = if e.status == "aktiv" { db.pushed(product_id) } else { Default::default() };
    let kept = |url: &str, until: &str| {
        let used = online.get("images").and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x == url));
        used || crate::ebay::picture_there(url, until)
    };
    // picture id → eBay URL (for the pictures of the variants)
    let mut image_urls = HashMap::new();
    for img in db.product_images(product_id)? {
        if let Some((img, data, url)) = db.product_image(img.id)? {
            let url = if kept(&url, image_ends.get(&img.id).map_or("", String::as_str)) {
                url
            } else {
                let u = api.upload(&img.name, &img.content_type, data).await?;
                db.set_image_url(img.id, &u.url, &u.until)?;
                u.url
            };
            image_urls.insert(img.id, url.clone());
            images.push(url);
        }
    }
    // no pictures of its own (or chosen to go next to them): the preview of its 3D model, else the logo
    if images.is_empty() || db.product_model(product_id)?.is_some_and(|m| m.with_photos) {
        if let Some((png, url)) = db.product_model_preview(product_id)? {
            let url = if kept(&url, &model_ends) {
                url
            } else {
                let u = api.upload("vorschau.png", "image/png", png).await?;
                db.set_model_url(product_id, &u.url, &u.until)?;
                u.url
            };
            images.push(url);
        }
    }
    if images.is_empty() {
        let logo = db.logo().ok_or("eBay braucht mindestens ein Bild: lade Fotos oder ein 3D-Modell beim Artikel hoch oder hinterlege ein Logo")?;
        images.push(api.upload_image("logo.png", "image/png", logo).await?);
    }

    crate::description::upload(db, &api, source_text(&p, e)).await?;
    let (title, description, mut aspects) = texts(db, &p, e);
    let category = if e.category_id.trim().is_empty() { s.category_id.trim() } else { e.category_id.trim() }.to_string();
    // what the category asks for; if eBay does not tell, its own check has to do
    let wanted = crate::taxonomy::specifics(db, &category).await.unwrap_or_default();
    let varies = if variants.is_empty() { Vec::new() } else { db.variant_attrs(product_id) };
    crate::taxonomy::drop_foreign(&wanted, &mut aspects, &aspects_from(&e.aspects));
    crate::taxonomy::complete(&wanted, &mut aspects, &facts(db, &p, e, &s), &varies);
    let missing = crate::taxonomy::missing(&wanted, &aspects, &varies);
    let ean = crate::taxonomy::take_ean(&mut aspects);
    let regulatory = crate::ebay::regulatory(db, &s);
    if !variants.is_empty() {
        let listing = Listing { title, description, aspects, ean, images, image_urls, fulfillment, category, regulatory };
        return sync_group(db, &api, &p, e, &variants, listing, &there).await.map_err(|m| crate::taxonomy::explain(m, &missing));
    }
    let quantity = e.offered(e.quantity);
    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item/{}", e.sku),
        &json!({
            "availability": { "shipToLocationAvailability": { "quantity": quantity } },
            "condition": "NEW",
            "product": crate::ebay::item_product(&title, &description, aspects, &images, &ean),
        }),
    )
    .await?;
    let mut offer = json!({
        "sku": e.sku,
        "marketplaceId": s.marketplace,
        "format": "FIXED_PRICE",
        "availableQuantity": quantity,
        "categoryId": category,
        "listingDescription": description,
        "listingDuration": "GTC",
        "listingPolicies": {
            "paymentPolicyId": s.payment_policy,
            "returnPolicyId": s.return_policy,
            "fulfillmentPolicyId": fulfillment,
        },
        "merchantLocationKey": LOCATION_KEY,
        "pricingSummary": { "price": { "value": format!("{:.2}", p.price), "currency": "EUR" } },
    });
    if let Some(r) = regulatory {
        offer["regulatory"] = r;
    }
    if e.draft {
        trim_draft(&mut offer);
    }
    let offer_path = |id: &str| format!("/sell/inventory/v1/offer/{id}");
    // a published offer is updated live on eBay
    let mut sent = !e.offer_id.is_empty() && api.change(reqwest::Method::PUT, &offer_path(&e.offer_id), &offer).await?.is_some();
    if !sent && !e.offer_id.is_empty() {
        tracing::warn!("eBay: Angebot {} von Artikel {} gibt es dort nicht mehr, es wird neu angelegt", e.offer_id, p.name);
        e.offer_gone();
    }
    if !sent {
        // eBay allows one offer per SKU and marketplace: take over one that is already there
        // (lost after an error, or left from an earlier attempt) instead of failing with 25002
        if let Ok(v) = api.get(&format!("/sell/inventory/v1/offer?sku={}&marketplace_id={}", e.sku, s.marketplace)).await {
            if let Some(found) = existing_offer(&v, &s.marketplace) {
                tracing::info!("eBay: vorhandenes Angebot {} für {} übernommen", found.offer_id, e.sku);
                e.offer_id = found.offer_id;
                if let Some(l) = found.listing_id {
                    e.listing_id = l;
                    e.url = s.item_url(&e.listing_id);
                    e.status = "aktiv".into();
                    if e.draft {
                        // it is online already
                        e.draft = false;
                        db.set_ebay_draft(product_id, false)?;
                    }
                }
            }
        }
    }
    if !sent && !e.offer_id.is_empty() {
        api.send(reqwest::Method::PUT, &offer_path(&e.offer_id), &offer).await?;
        sent = true;
    }
    if !sent {
        let v = api.send(reqwest::Method::POST, "/sell/inventory/v1/offer", &offer).await?;
        e.offer_id = v.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string();
    }
    if e.status != "aktiv" && !e.draft {
        let publish = format!("/sell/inventory/v1/offer/{}/publish", e.offer_id);
        let v = api.send(reqwest::Method::POST, &publish, &json!({})).await.map_err(|m| crate::taxonomy::explain(m, &missing))?;
        published(&api, e, &v, &offer_path(&e.offer_id)).await;
        tracing::info!("eBay: Artikel {} eingestellt als {}", p.name, e.listing_id);
    }
    uploaded(e);
    e.price = p.price;
    db.set_pushed(
        product_id,
        &json!({ "title": title, "description": description, "images": images, "price": p.price, "quantity": quantity }),
    )?;
    Ok(())
}

/// Notes the item number eBay gave the listing. Should the answer lack it, the offer knows it.
async fn published(api: &Api, e: &mut EbayProduct, answer: &Value, offer_path: &str) {
    if let Some(id) = answer.get("listingId").and_then(Value::as_str) {
        e.listing_id = id.to_string();
        e.url = api.s.item_url(id);
    } else if let Ok(o) = api.get(offer_path).await {
        take_listing(e, &api.s, &o);
    }
}

pub(crate) const NAMES_REFUSED: &str = "eBay nimmt im laufenden Angebot keine andere Auswahl an, es bleibt mit der alten online:";
const SAME_NAME: &str = "So lässt sich das laufende eBay-Angebot nicht in einem Schritt ändern, es bleibt unverändert online. Gib den Varianten zuerst ganz andere Namen und speichere, danach die richtigen.";
const FIRST_VARIANTS: &str = "Das laufende eBay-Angebot hat keine Auswahl, und nachträglich geht das bei eBay nicht. Es bleibt unverändert online. Mit Varianten braucht der Artikel ein neues Angebot, das kann eine Gebühr kosten. Speichere den Artikel noch einmal, dann fragt Layra dich danach.";
const NO_VARIANTS_LEFT: &str = "Das laufende eBay-Angebot hat eine Auswahl, der Artikel aber keine Varianten mehr. Es bleibt unverändert online. Ohne Varianten braucht der Artikel ein neues Angebot, das kann eine Gebühr kosten. Speichere den Artikel noch einmal, dann fragt Layra dich danach.";
const OTHER_ATTRS: &str = "Alle Varianten sind neu und unterscheiden sich in etwas anderem als im laufenden eBay-Angebot. Es bleibt unverändert online. So braucht der Artikel ein neues Angebot, das kann eine Gebühr kosten. Speichere den Artikel noch einmal, dann fragt Layra dich danach.";

/// What of an article is online on eBay right now.
#[derive(Default)]
struct Online {
    /// Offers of the article or its variants.
    kept: Vec<String>,
    /// Offers of variants that were removed in Layra.
    removed: Vec<String>,
    /// Removed variants that were bought: eBay keeps them in the listing, so they stay without pieces.
    bought: Vec<Choice>,
    /// Pieces that offers have left which are not online: none means sold out, not ended.
    left: i64,
    /// How often an offer was bought so far.
    sold: HashMap<String, i64>,
}

impl Online {
    fn none(&self) -> bool {
        self.kept.is_empty() && self.removed.is_empty() && self.bought.is_empty()
    }
}

async fn online_offers(db: &Db, api: &Api, e: &EbayProduct, variants: &[crate::variants::Variant]) -> DbResult<Online> {
    let mut on = Online::default();
    let attrs = db.variant_attrs(e.product_id);
    let ours: Vec<String> = if e.group_key.is_empty() { vec![e.offer_id.clone()] } else { variants.iter().map(|v| v.offer_id.clone()).collect() };
    let sent = db.pushed(e.product_id);
    let sent = sent.get("variants").and_then(Value::as_object);
    let old = sent.into_iter().flatten().filter_map(|(sku, v)| Some((v.get("offer")?.as_str()?, sku.as_str()))).filter(|(o, _)| !ours.iter().any(|x| x == o));
    let mut unknown = 0;
    for (id, sku) in ours.iter().filter(|o| !o.is_empty()).map(|o| (o.as_str(), "")).chain(old) {
        let Some(o) = api.find(&format!("/sell/inventory/v1/offer/{id}")).await? else {
            unknown += 1;
            continue;
        };
        if let Some(n) = o.pointer("/listing/soldQuantity").and_then(Value::as_i64) {
            on.sold.insert(id.to_string(), n);
        }
        if !is_online(&o) {
            on.left += o.get("availableQuantity").and_then(Value::as_i64).unwrap_or(1).max(0);
        } else if sku.is_empty() || variants.iter().any(|v| v.ebay_sku() == sku) {
            on.kept.push(id.to_string());
        } else {
            match bought_variant(api, sku, id, &o, &attrs).await? {
                Some(c) => on.bought.push(c),
                None => on.removed.push(id.to_string()),
            }
        }
    }
    // deleted there: ended, not sold out
    on.left += unknown;
    Ok(on)
}

/// eBay refuses a new name for a variant that is online (25013). So the variant goes in as a new
/// one with its name, and the one with the old name leaves. Returns whether there are such.
fn rename_variants(db: &Db, product_id: i64, variants: &[crate::variants::Variant]) -> DbResult<bool> {
    let sent = db.variants_on_ebay(product_id, &db.variant_attrs(product_id));
    let mut renamed = false;
    for v in variants {
        let on_ebay = || sent.iter().filter(|s| s.id == v.id);
        let (rev, offer) = match on_ebay().find(|s| s.rev == v.ebay_rev) {
            Some(s) if s.values.as_ref().is_none_or(|x| *x == v.values) => continue,
            // bought ones keep their name
            Some(_) if v.sold > 0 => continue,
            Some(s) => (s.rev + 1, ""),
            // the old name again, before the new one was online
            None => match on_ebay().find(|s| s.values.as_ref() == Some(&v.values)) {
                Some(s) => (s.rev, s.offer.as_str()),
                None => continue,
            },
        };
        db.set_variant_ebay_rev(v.id, rev, offer)?;
        renamed = true;
    }
    Ok(renamed)
}

/// Gives the variants of a running listing the names back that they have there, as far as an
/// update that eBay refused has changed them. `which`: their SKUs.
async fn restore_values(api: &Api, sent: &Value, attrs: &[String], which: impl Fn(&str) -> bool) -> DbResult<()> {
    let names: Vec<String> = serde_json::from_value(sent["attrs"].clone()).unwrap_or_default();
    for (sku, v) in sent["variants"].as_object().into_iter().flatten().filter(|(k, _)| which(k)) {
        let values: Vec<String> = serde_json::from_value(v["values"].clone()).unwrap_or_default();
        let path = format!("/sell/inventory/v1/inventory_item/{sku}");
        let Some(mut item) = api.find(&path).await? else { continue };
        let Some(was) = item.pointer("/product/aspects").and_then(Value::as_object).cloned() else { continue };
        if values.is_empty() || names.len() != values.len() {
            continue;
        }
        let mut aspects = was.clone();
        aspects.retain(|k, _| !attrs.iter().chain(&names).any(|a| a.eq_ignore_ascii_case(k)));
        aspects.extend(names.iter().zip(&values).map(|(n, x)| (n.clone(), json!([x]))));
        if aspects == was {
            continue;
        }
        item["product"]["aspects"] = Value::Object(aspects);
        if let Some(o) = item.as_object_mut() {
            o.retain(|k, _| matches!(k.as_str(), "availability" | "condition" | "conditionDescription" | "packageWeightAndSize" | "product"));
        }
        api.send(reqwest::Method::PUT, &path, &item).await?;
    }
    Ok(())
}

/// A removed variant as eBay has it, if somebody bought it in this listing.
async fn bought_variant(api: &Api, sku: &str, id: &str, offer: &Value, attrs: &[String]) -> DbResult<Option<Choice>> {
    if offer.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(0) == 0 {
        return Ok(None);
    }
    let Some(item) = api.find(&format!("/sell/inventory/v1/inventory_item/{sku}")).await? else { return Ok(None) };
    let aspects = item.pointer("/product/aspects").and_then(Value::as_object);
    let value = |a: &String| aspects?.iter().find(|(k, _)| k.eq_ignore_ascii_case(a))?.1.get(0)?.as_str().map(str::to_string);
    let Some(values) = attrs.iter().map(value).collect::<Option<Vec<_>>>().filter(|v| !v.is_empty()) else { return Ok(None) };
    Ok(Some(Choice {
        sku: sku.into(),
        offer: id.into(),
        values,
        price: offer_price(offer).unwrap_or(0.0),
        quantity: 0,
        pictures: item.pointer("/product/imageUrls").and_then(|u| serde_json::from_value(u.clone()).ok()).unwrap_or_default(),
    }))
}

/// The names in which the variants of a listing differ, as eBay has them.
fn same_attrs(group: &Value, attrs: &[String]) -> bool {
    let specs = group.pointer("/variesBy/specifications").and_then(Value::as_array);
    let names: Vec<&str> = specs.into_iter().flatten().filter_map(|x| x.get("name").and_then(Value::as_str)).collect();
    names.len() == attrs.len() && attrs.iter().all(|a| names.iter().any(|n| n.eq_ignore_ascii_case(a)))
}

/// Adds what the listing has on eBay to the variants it gets, so that both are in it for a moment.
fn join_group(new: &mut Value, old: &Value) {
    fn add(to: &mut Value, from: Option<&Value>) {
        if let (Some(to), Some(from)) = (to.as_array_mut(), from.and_then(Value::as_array)) {
            for x in from {
                let same = |y: &Value| y == x || y.as_str().zip(x.as_str()).is_some_and(|(y, x)| y.to_lowercase() == x.to_lowercase());
                if !to.iter().any(same) {
                    to.push(x.clone());
                }
            }
        }
    }
    add(&mut new["variantSKUs"], old.get("variantSKUs"));
    let was = old.pointer("/variesBy/specifications").and_then(Value::as_array).cloned().unwrap_or_default();
    for spec in new["variesBy"]["specifications"].as_array_mut().into_iter().flatten() {
        let name = spec["name"].as_str().unwrap_or_default().to_string();
        let same = was.iter().find(|w| w["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&name)));
        add(&mut spec["values"], same.and_then(|w| w.get("values")));
    }
    // the pictures per value come with the final set
    if let Some(v) = new["variesBy"].as_object_mut() {
        v.remove("aspectsImageVariesBy");
    }
}

/// eBay has the article now: online, or as a draft without an item number.
fn uploaded(e: &mut EbayProduct) {
    if e.draft {
        e.status = "entwurf".into();
        e.listing_id.clear();
        e.url.clear();
    } else {
        e.status = "aktiv".into();
    }
}

/// A draft may be incomplete: what is not set yet stays out of the offer.
fn trim_draft(offer: &mut Value) {
    let unset = [
        ("availableQuantity", offer["availableQuantity"] == json!(0)),
        ("categoryId", offer["categoryId"] == json!("")),
        ("pricingSummary", offer.pointer("/pricingSummary/price/value").and_then(Value::as_str).and_then(|x| x.parse::<f64>().ok()).is_none_or(|x| x <= 0.0)),
    ];
    if let Some(o) = offer.as_object_mut() {
        for (key, _) in unset.iter().filter(|(_, unset)| *unset) {
            o.remove(*key);
        }
    }
}

struct FoundOffer {
    offer_id: String,
    /// Set when the offer is published (an active listing).
    listing_id: Option<String>,
}

/// The offer for the marketplace from eBay's getOffers answer.
fn existing_offer(v: &Value, marketplace: &str) -> Option<FoundOffer> {
    let offers = v.get("offers")?.as_array()?;
    let o = offers
        .iter()
        .find(|o| o.get("marketplaceId").and_then(Value::as_str) == Some(marketplace))
        .or(offers.first())?;
    let offer_id = o.get("offerId")?.as_str()?.to_string();
    let published = o.get("status").and_then(Value::as_str) == Some("PUBLISHED");
    let listing_id = o.pointer("/listing/listingId").and_then(Value::as_str).filter(|_| published).map(str::to_string);
    Some(FoundOffer { offer_id, listing_id })
}

/// Whether an offer, as eBay tells it, is part of a running listing.
fn is_online(offer: &Value) -> bool {
    offer["status"] != "UNPUBLISHED" && offer.pointer("/listing/listingStatus").is_none_or(|s| s != "ENDED")
}

fn offer_price(offer: &Value) -> Option<f64> {
    offer.pointer("/pricingSummary/price/value").and_then(|x| x.as_str().and_then(|t| t.parse().ok()).or(x.as_f64()))
}

/// Takes over the item number of a running listing. True if it is another one than before.
fn take_listing(e: &mut EbayProduct, s: &crate::ebay::EbaySettings, offer: &Value) -> bool {
    match offer.pointer("/listing/listingId").and_then(Value::as_str) {
        Some(id) if is_online(offer) && !id.is_empty() && id != e.listing_id => {
            e.listing_id = id.to_string();
            e.url = s.item_url(id);
            true
        }
        _ => false,
    }
}

/// Ends the listing of an article on eBay (single offer or listing with variants).
async fn end_listing(api: &Api, e: &EbayProduct) -> DbResult<()> {
    // what eBay does not know any more is over, too
    if !e.group_key.is_empty() {
        let group = json!({ "inventoryItemGroupKey": e.group_key, "marketplaceId": api.s.marketplace });
        api.change(reqwest::Method::POST, "/sell/inventory/v1/offer/withdraw_by_inventory_item_group", &group).await?;
    } else if !e.offer_id.is_empty() {
        let path = format!("/sell/inventory/v1/offer/{}", e.offer_id);
        if let Err(m) = api.change(reqwest::Method::POST, &format!("{path}/withdraw"), &json!({})).await {
            // ended there already, by hand or because it is sold out
            let online = api.get(&path).await.map_or(true, |o| is_online(&o));
            if online {
                return Err(m);
            }
        }
    }
    Ok(())
}

/// DELETE that may fail (already gone, or eBay keeps it for sold items).
async fn delete_quiet(api: &Api, path: &str) {
    match api.req(reqwest::Method::DELETE, path).send().await {
        Ok(r) if r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND => {}
        Ok(r) => tracing::warn!("eBay: DELETE {path} → HTTP {}", r.status()),
        Err(err) => tracing::warn!("eBay: DELETE {path}: {err}"),
    }
}

/// The article got variants: ends and removes its single listing.
async fn drop_single(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<()> {
    if !e.offer_id.is_empty() {
        if e.status == "aktiv" {
            end_listing(api, e).await?;
        }
        delete_quiet(api, &format!("/sell/inventory/v1/offer/{}", e.offer_id)).await;
    }
    if !e.sku.is_empty() {
        delete_quiet(api, &format!("/sell/inventory/v1/inventory_item/{}", e.sku)).await;
    }
    e.offer_id.clear();
    e.listing_id.clear();
    e.url.clear();
    e.status.clear();
    db.set_pushed(e.product_id, &Value::Null)?;
    Ok(())
}

/// The article has no variants any more: ends and removes its listing with variants.
async fn drop_group(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<()> {
    if e.status == "aktiv" {
        end_listing(api, e).await?;
    }
    let pushed = db.pushed(e.product_id);
    if let Some(vs) = pushed.get("variants").and_then(Value::as_object) {
        for (sku, info) in vs {
            if let Some(o) = info.get("offer").and_then(Value::as_str) {
                delete_quiet(api, &format!("/sell/inventory/v1/offer/{o}")).await;
            }
            delete_quiet(api, &format!("/sell/inventory/v1/inventory_item/{sku}")).await;
        }
    }
    delete_quiet(api, &format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key)).await;
    e.group_key.clear();
    e.offer_id.clear();
    e.listing_id.clear();
    e.url.clear();
    e.status.clear();
    db.set_pushed(e.product_id, &Value::Null)?;
    Ok(())
}

/// What all inventory items of an article share.
struct Listing {
    title: String,
    description: String,
    aspects: Value,
    ean: Option<Value>,
    images: Vec<String>,
    image_urls: HashMap<i64, String>,
    fulfillment: String,
    category: String,
    regulatory: Option<Value>,
}

/// A variant as eBay gets it.
#[derive(Clone)]
struct Choice {
    sku: String,
    /// Empty: none yet.
    offer: String,
    values: Vec<String>,
    price: f64,
    quantity: i64,
    pictures: Vec<String>,
}

/// The values of every variation name, in the order of the variants.
fn specifications<'a>(attrs: &[String], variants: impl Iterator<Item = &'a Vec<String>> + Clone) -> Value {
    let specs: Vec<Value> = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let mut values: Vec<&str> = Vec::new();
            for v in variants.clone() {
                if let Some(x) = v.get(i) {
                    if !values.contains(&x.as_str()) {
                        values.push(x);
                    }
                }
            }
            json!({ "name": a, "values": values })
        })
        .collect();
    Value::Array(specs)
}

/// Which pictures go where. eBay shows those of the listing and then those of each variant one after
/// the other, so every picture goes to one place only.
#[derive(Debug, PartialEq)]
struct Pictures {
    listing: Vec<String>,
    /// At least one per variant, the first is the one the buyer sees.
    variants: Vec<Vec<String>>,
    /// The picture changes with the variant the buyer picks.
    by_variant: bool,
}

/// The pictures of all variants with the same first value, in their order. eBay changes the pictures
/// with one name only, never with a combination, so these variants share theirs.
fn shared_pictures(variants: &[crate::variants::Variant], urls: &HashMap<i64, String>) -> Vec<Vec<String>> {
    let shared = |v: &crate::variants::Variant| {
        let mut list: Vec<String> = Vec::new();
        for u in variants.iter().filter(|x| x.values.first() == v.values.first()).filter_map(|x| urls.get(&x.image_id?)) {
            if !list.contains(u) {
                list.push(u.clone());
            }
        }
        list
    };
    variants.iter().map(shared).collect()
}

/// `all`: the pictures of the article, the title picture first; `own`: what each variant has.
fn split_pictures(all: &[String], own: &[Vec<String>]) -> Pictures {
    let title = all.first().cloned().unwrap_or_default();
    // the same picture for all of them says nothing about a variant
    let by_variant = own.iter().all(|o| !o.is_empty()) && (own.len() == 1 || own.iter().any(|o| *o != own[0]));
    let belongs = |u: &String| by_variant && own.iter().any(|o| o.contains(u));
    // the title picture stays, it is the one in the search results
    let mut listing: Vec<String> = all.iter().enumerate().filter(|(i, u)| *i == 0 || !belongs(u)).map(|(_, u)| u.clone()).collect();
    listing.truncate(12);
    Pictures { listing, variants: own.iter().map(|o| if o.is_empty() { vec![title.clone()] } else { o.clone() }).collect(), by_variant }
}

/// Sends the final group of a listing. eBay keeps the pictures of a variant that was removed or
/// renamed and then refuses the group (25013), because they belong to a value it does not have any
/// more. Ending the listing would help, but costs a fee, so the pictures are led out step by step.
/// `gone`: offers of removed variants. They are taken off in any case: nobody may buy them.
async fn put_group(api: &Api, path: &str, group: &Value, attr: &str, gone: &[String]) -> DbResult<()> {
    let put = |g: Value| async move { api.send(reqwest::Method::PUT, path, &g).await.map(|_| ()) };
    // pictures per variant come to an end: they have to fit the variants one last time
    let has = |g: &Value| g.pointer("/variesBy/aspectsImageVariesBy").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    if !has(group) && api.find(path).await?.is_some_and(|was| has(&was)) {
        let mut last = group.clone();
        last["variesBy"]["aspectsImageVariesBy"] = json!([attr]);
        if let Err(m) = put(last).await {
            tracing::info!("eBay: Bilder der Varianten in {path}: {m}");
        }
    }
    let Err(first) = put(group.clone()).await else { return Ok(()) };
    if !first.contains("25013") {
        return Err(first);
    }
    // name the pictures anew instead of leaving them as they are
    let mut named = group.clone();
    named["variesBy"]["aspectsImageVariesBy"] = json!([attr]);
    if named != *group && put(named.clone()).await.is_ok() {
        return Ok(());
    }
    for o in gone {
        delete_quiet(api, &format!("/sell/inventory/v1/offer/{o}")).await;
    }
    if !gone.is_empty() && put(named.clone()).await.is_ok() {
        return Ok(());
    }
    // the old values stay in the list for a moment, without a variant that has them
    let Ok(was) = api.get(path).await else { return Err(first) };
    let mut both = named.clone();
    join_group(&mut both, &was);
    both["variantSKUs"] = group["variantSKUs"].clone();
    both["variesBy"]["aspectsImageVariesBy"] = json!([attr]);
    if both == named || put(both).await.is_err() {
        return Err(first);
    }
    if let Err(m) = put(named).await {
        tracing::info!("eBay: alte Werte bleiben vorerst in der Auswahl von {path}: {m}");
    }
    Ok(())
}

/// An article with variants on eBay, see [`send_group`]. A listing that still has the pictures of
/// a value that is gone refuses every change, so it is put in order first.
async fn sync_group(db: &Db, api: &Api, p: &Product, e: &mut EbayProduct, variants: &[crate::variants::Variant], l: Listing, there: &Online) -> DbResult<()> {
    let (attrs, sent) = (db.variant_attrs(p.id), db.pushed(p.id));
    let live = e.status == "aktiv" && !there.none();
    let same_names = sent["attrs"] == json!(attrs);
    if live && same_names {
        if let Err(m) = restore_values(api, &sent, &attrs, |sku| !variants.iter().any(|v| v.ebay_sku() == sku)).await {
            tracing::warn!("eBay: alte Namen von Artikel {} ließen sich nicht zurückstellen: {m}", p.name);
        }
    }
    let r = send_group(db, api, p, e, variants, &l, there).await;
    match &r {
        // eBay keeps to the names it has: then its variants have to fit them again
        Err(m) if m.contains("25013") && live && !same_names && sent["attrs"].is_array() => {
            if let Err(m) = restore_values(api, &sent, &attrs, |_| true).await {
                tracing::warn!("eBay: Varianten von Artikel {} ließen sich nicht zurückstellen: {m}", p.name);
            }
            let names = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            return Err(format!("{NAMES_REFUSED} „{}“ statt „{}“. Trage bei „Unterscheiden sich in“ wieder „{}“ ein, dann passt es wieder zusammen. ({m})", attrs.join(", "), names(&sent["attrs"]), names(&sent["attrs"])));
        }
        Err(m) if m.contains("25013") && e.status == "aktiv" => {}
        _ => return r,
    }
    // the old names of renamed variants stay until the new ones are in
    let (renamed, old_names): (Vec<i64>, Vec<String>) =
        db.variants_on_ebay(p.id, &attrs).into_iter().filter(|s| there.removed.contains(&s.offer) && variants.iter().any(|v| v.id == s.id)).map(|s| (s.id, s.offer)).unzip();
    // the variants that are online, as Layra has them now
    let kept: Vec<_> = variants.iter().filter(|v| there.kept.contains(&v.offer_id)).cloned().collect();
    let path = format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key);
    let Ok(mut group) = api.get(&path).await else { return r };
    if kept.is_empty() || !group.is_object() || !same_attrs(&group, &attrs) {
        return r;
    }
    group["variantSKUs"] = json!(kept.iter().map(|v| v.ebay_sku()).chain(there.bought.iter().map(|c| c.sku.clone())).collect::<Vec<_>>());
    let values = kept.iter().map(|v| &v.values).chain(there.bought.iter().map(|c| &c.values));
    group["variesBy"] = json!({ "specifications": specifications(&attrs, values), "aspectsImageVariesBy": [attrs[0]] });
    let mut gone = if kept.iter().any(|v| e.offered(v.stock) > 0) { there.removed.clone() } else { Vec::new() };
    gone.retain(|o| !old_names.contains(o));
    let r = match put_group(api, &path, &group, &attrs[0], &gone).await {
        Ok(()) => send_group(db, api, p, e, variants, &l, there).await,
        Err(m) => {
            tracing::warn!("eBay: Varianten von Artikel {} ließen sich nicht ordnen: {m}", p.name);
            r
        }
    };
    // still refused, with nothing but what is online: one of the variants does not fit the listing
    if variants.iter().all(|v| there.kept.contains(&v.offer_id) || renamed.contains(&v.id)) && r.as_ref().is_err_and(|m| m.contains("25013")) {
        if let Some(sku) = take_out(db, api, e, &path, there).await? {
            if let Some(v) = kept.iter().find(|v| v.ebay_sku() == sku) {
                db.set_variant_ebay_rev(v.id, v.ebay_rev + 1, "")?;
            }
            let variants = db.variants(p.id)?;
            let there = online_offers(db, api, e, &variants).await?;
            let r = send_group(db, api, p, e, &variants, &l, &there).await;
            return r.map_err(|m| format!("{m} Eine Variante ist deshalb gerade nicht im Angebot, Layra versucht es alle 10 Minuten wieder."));
        }
    }
    r
}

/// Takes the variant out of a running listing that keeps eBay from any change of it, so that it
/// can come in anew, and returns its SKU. The listing goes on with the others, so one of them has
/// to have pieces, and what was bought stays.
async fn take_out(db: &Db, api: &Api, e: &EbayProduct, path: &str, there: &Online) -> DbResult<Option<String>> {
    let was = api.get(path).await?;
    let specs = was.pointer("/variesBy/specifications").and_then(Value::as_array).cloned().unwrap_or_default();
    let attrs: Vec<String> = specs.iter().filter_map(|x| x["name"].as_str().map(str::to_string)).collect();
    let skus: Vec<String> = serde_json::from_value(was["variantSKUs"].clone()).unwrap_or_default();
    let sent = db.pushed(e.product_id);
    // SKU, values, whether the listing knows them, pieces, free to go
    let mut all = Vec::new();
    for sku in &skus {
        let item = api.find(&format!("/sell/inventory/v1/inventory_item/{sku}")).await?.unwrap_or_default();
        let values: Vec<String> = attrs.iter().map(|a| item["product"]["aspects"][a][0].as_str().unwrap_or_default().to_string()).collect();
        let listed = specs.iter().zip(&values).all(|(s, x)| s["values"].as_array().is_some_and(|l| l.iter().any(|y| y == x)));
        let pieces = item.pointer("/availability/shipToLocationAvailability/quantity").and_then(Value::as_i64).unwrap_or(0);
        let offer = sent["variants"][sku]["offer"].as_str().unwrap_or_default();
        let free = (there.kept.iter().chain(&there.removed)).any(|o| o == offer) && there.sold.get(offer).is_none_or(|n| *n == 0);
        tracing::warn!("eBay: {sku} im Angebot {}: {values:?}, {pieces} Stück, passt zur Auswahl: {listed}", e.listing_id);
        all.push((sku, values, listed, pieces, free));
    }
    tracing::warn!("eBay: Auswahl im Angebot {}: {}", e.listing_id, was["variesBy"]);
    let mut order: Vec<_> = all.iter().filter(|x| x.4).collect();
    // first the ones that differ from the listing
    order.sort_by_key(|x| x.2);
    for (sku, ..) in order {
        let rest: Vec<_> = all.iter().filter(|x| x.0 != *sku).collect();
        if !rest.iter().any(|x| x.3 > 0) {
            continue;
        }
        let mut group = was.clone();
        group["variantSKUs"] = json!(rest.iter().map(|x| x.0).collect::<Vec<_>>());
        group["variesBy"]["specifications"] = specifications(&attrs, rest.iter().map(|x| &x.1));
        match api.send(reqwest::Method::PUT, path, &group).await {
            Ok(_) => {
                tracing::info!("eBay: {sku} kommt neu ins Angebot {}", e.listing_id);
                return Ok(Some(sku.to_string()));
            }
            Err(m) => tracing::warn!("eBay: {sku} lässt sich nicht herausnehmen: {m}"),
        }
    }
    Ok(None)
}

/// Sends the inventory item and the offer of a variant. Returns the id of the offer.
async fn send_variant(api: &Api, e: &EbayProduct, l: &Listing, attrs: &[String], base: &Value, c: &Choice) -> DbResult<String> {
    let s = &api.s;
    let sku = &c.sku;
    let mut aspects = base.clone();
    for (a, val) in attrs.iter().zip(&c.values) {
        aspects[a.as_str()] = json!([val]);
    }
    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item/{sku}"),
        &json!({
            "availability": { "shipToLocationAvailability": { "quantity": c.quantity } },
            "condition": "NEW",
            "product": crate::ebay::item_product(&l.title, &l.description, aspects, &c.pictures, &l.ean),
        }),
    )
    .await?;
    let mut offer = json!({
        "sku": sku,
        "marketplaceId": s.marketplace,
        "format": "FIXED_PRICE",
        "availableQuantity": c.quantity,
        "categoryId": l.category,
        "listingDescription": l.description,
        "listingDuration": "GTC",
        "listingPolicies": {
            "paymentPolicyId": s.payment_policy,
            "returnPolicyId": s.return_policy,
            "fulfillmentPolicyId": l.fulfillment,
        },
        "merchantLocationKey": LOCATION_KEY,
        "pricingSummary": { "price": { "value": format!("{:.2}", c.price), "currency": "EUR" } },
    });
    if let Some(r) = &l.regulatory {
        offer["regulatory"] = r.clone();
    }
    if e.draft {
        trim_draft(&mut offer);
    }
    let offer_path = |id: &str| format!("/sell/inventory/v1/offer/{id}");
    if !c.offer.is_empty() && api.change(reqwest::Method::PUT, &offer_path(&c.offer), &offer).await?.is_some() {
        return Ok(c.offer.clone());
    }
    // none yet, or gone on eBay
    if let Ok(found) = api.get(&format!("/sell/inventory/v1/offer?sku={sku}&marketplace_id={}", s.marketplace)).await {
        if let Some(f) = existing_offer(&found, &s.marketplace) {
            api.send(reqwest::Method::PUT, &offer_path(&f.offer_id), &offer).await?;
            return Ok(f.offer_id);
        }
    }
    let r = api.send(reqwest::Method::POST, "/sell/inventory/v1/offer", &offer).await?;
    Ok(r.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string())
}

/// Puts a group of variants online, or the ones of a running listing that are not online yet.
async fn publish_group(api: &Api, path: &str, group: &Value, attr: &str) -> DbResult<Value> {
    let body = json!({ "inventoryItemGroupKey": group["inventoryItemGroupKey"], "marketplaceId": api.s.marketplace });
    let publish = || api.send(reqwest::Method::POST, "/sell/inventory/v1/offer/publish_by_inventory_item_group", &body);
    match publish().await {
        // eBay may insist on the name by which the pictures vary, also if they are all the same
        Err(m) if m.contains("25013") && group.pointer("/variesBy/aspectsImageVariesBy").is_none() => {
            let mut named = group.clone();
            named["variesBy"]["aspectsImageVariesBy"] = json!([attr]);
            api.send(reqwest::Method::PUT, path, &named).await.map_err(|_| m.clone())?;
            publish().await.map_err(|_| m)
        }
        r => r,
    }
}

/// One inventory item and offer per variant, held together by an inventory item group, published
/// as one listing with a choice.
async fn send_group(db: &Db, api: &Api, p: &Product, e: &mut EbayProduct, variants: &[crate::variants::Variant], l: &Listing, there: &Online) -> DbResult<()> {
    let attrs = db.variant_attrs(p.id);
    let mut base = l.aspects.clone();
    if let Some(b) = base.as_object_mut() {
        // what varies is set per variant
        b.retain(|k, _| !attrs.iter().any(|a| a.eq_ignore_ascii_case(k)));
    }
    let old = db.pushed(p.id);
    let pictures = split_pictures(&l.images, &shared_pictures(variants, &l.image_urls));
    let online = |offer: &String| there.kept.contains(offer);
    let mut choices = Vec::new();
    for (v, own) in variants.iter().zip(&pictures.variants) {
        let (sku, quantity) = (v.ebay_sku(), e.offered(v.stock));
        // eBay takes a new price only for a variant that has pieces
        let was = old.pointer(&format!("/variants/{sku}/price")).and_then(Value::as_f64).filter(|_| quantity == 0 && online(&v.offer_id));
        let price = was.unwrap_or_else(|| v.price_or(p.price));
        let mut c = Choice { sku, offer: v.offer_id.clone(), values: v.values.clone(), price, quantity, pictures: own.clone() };
        c.offer = send_variant(api, e, l, &attrs, &base, &c).await.map_err(|m| format!("{m} (bei „{}“)", v.name()))?;
        // one that was entered again does not know its sales
        db.save_variant_ebay(v.id, &c.offer, *there.sold.get(&c.offer).unwrap_or(&v.sold))?;
        choices.push(c);
    }
    // the others have to have pieces before the bought ones lose theirs: eBay may end an empty listing
    let others = choices.iter().any(|c| c.quantity > 0 && online(&c.offer));
    if others {
        for c in &there.bought {
            send_variant(api, e, l, &attrs, &base, c).await?;
        }
    }
    let pushed_variants: serde_json::Map<String, Value> =
        choices.iter().chain(&there.bought).map(|c| (c.sku.clone(), json!({ "offer": c.offer, "price": c.price, "quantity": c.quantity, "values": c.values }))).collect();
    // a variant comes into the listing with its first piece, one that is in it stays
    let ready = |c: &Choice| e.draft || c.quantity > 0 || online(&c.offer);
    if choices.iter().any(ready) {
        choices.retain(ready);
    }
    let mut missing = choices.iter().any(|c| !online(&c.offer));
    let first_path = format!("/sell/inventory/v1/offer/{}", choices.first().map_or("", |c| &c.offer));
    choices.extend(there.bought.iter().cloned());
    let mut varies = json!({ "specifications": specifications(&attrs, choices.iter().map(|c| &c.values)) });
    // pictures per value of the first name
    if pictures.by_variant {
        varies["aspectsImageVariesBy"] = json!([attrs[0]]);
    }
    let group_path = format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key);
    let group = json!({
        "inventoryItemGroupKey": e.group_key,
        "title": l.title,
        "description": l.description,
        "imageUrls": pictures.listing,
        "aspects": base,
        "variantSKUs": choices.iter().map(|c| &c.sku).collect::<Vec<_>>(),
        "variesBy": varies,
    });
    // eBay ends a listing with its last variant. So the new ones go in before the old ones go out.
    if e.status == "aktiv" && missing && !there.removed.is_empty() {
        let mut was = api.get(&group_path).await?;
        if same_attrs(&was, &attrs) {
            // an old one with the name of a new one has to go first
            let low = |v: &[String]| v.iter().map(|x| x.to_lowercase()).collect::<Vec<_>>();
            let in_the_way = |sku: &Value| {
                let sku = sku.as_str().unwrap_or_default();
                let values: Option<Vec<String>> = old["variants"].get(sku).and_then(|v| serde_json::from_value(v["values"].clone()).ok());
                !choices.iter().any(|c| c.sku == sku) && values.is_some_and(|v| choices.iter().any(|c| low(&c.values) == low(&v)))
            };
            if let Some(skus) = was["variantSKUs"].as_array_mut() {
                skus.retain(|s| !in_the_way(s));
                if skus.is_empty() {
                    return Err(SAME_NAME.into());
                }
            }
            let mut both = group.clone();
            join_group(&mut both, &was);
            api.send(reqwest::Method::PUT, &group_path, &both).await?;
            let r = publish_group(api, &group_path, &both, &attrs[0]).await?;
            published(api, e, &r, &first_path).await;
            missing = false;
        }
    }
    let still_sold = e.status == "aktiv" && choices.iter().any(|c| c.quantity > 0);
    let gone: &[String] = if still_sold { &there.removed } else { &[] };
    put_group(api, &group_path, &group, &attrs[0], gone).await?;
    // variants removed in Layra: their offer and item go
    if let Some(was) = old.get("variants").and_then(Value::as_object) {
        for (sku, info) in was.iter().filter(|(k, _)| !pushed_variants.contains_key(*k)) {
            if let Some(o) = info.get("offer").and_then(Value::as_str) {
                delete_quiet(api, &format!("/sell/inventory/v1/offer/{o}")).await;
            }
            delete_quiet(api, &format!("/sell/inventory/v1/inventory_item/{sku}")).await;
        }
    }
    if !e.draft && (e.status != "aktiv" || missing) {
        let r = publish_group(api, &group_path, &group, &attrs[0]).await?;
        published(api, e, &r, &first_path).await;
        tracing::info!("eBay: Artikel {} mit {} Varianten eingestellt als {}", p.name, choices.len(), e.listing_id);
    }
    if !others {
        for c in &there.bought {
            send_variant(api, e, l, &attrs, &base, c).await?;
        }
    }
    e.offer_id.clear();
    uploaded(e);
    e.price = p.price;
    db.set_pushed(
        p.id,
        &json!({ "title": l.title, "description": l.description, "images": l.images, "group": e.group_key, "attrs": attrs, "variants": pushed_variants }),
    )?;
    Ok(())
}

/// How the quantity on eBay compares with the stock.
#[derive(Debug, PartialEq)]
enum Quantity {
    Same,
    /// Changed in Layra, or sold and to be offered again.
    Push,
    /// Changed on eBay: the stock becomes this.
    Take(i64),
}

/// `sent` is what eBay should have as far as Layra knows: the last push without what was bought
/// since then.
fn compare(e: &EbayProduct, stock: i64, available: i64, sent: Option<i64>) -> Quantity {
    if available == e.offered(stock) {
        Quantity::Same
    } else if e.on_demand > 0 || sent == Some(available) {
        Quantity::Push
    } else {
        Quantity::Take((stock + available - sent.unwrap_or(stock)).max(0))
    }
}

/// What reading a listing back from eBay gave.
#[derive(Default)]
struct Pulled {
    /// Something changed in Layra.
    changed: bool,
    /// eBay has to get the article again.
    push: bool,
}

/// State of a listing that has `available` pieces left on eBay and `offered` in Layra.
fn listing_state(e: &mut EbayProduct, r: &mut Pulled, offered: i64, available: i64, ended: bool) {
    if offered == 0 && ended {
        e.status = "ausverkauft".into();
        r.push = false;
    } else if ended && available > 0 {
        // ended by hand on eBay
        e.status = "beendet".into();
        r.push = false;
    } else if ended {
        // sold out there, but there are more pieces
        e.status = "ausverkauft".into();
        r.push = true;
    }
}

/// Reads a listing with variants back from eBay: sales, stock and price per variant, title and
/// text of the listing.
async fn pull_group(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<Pulled> {
    let mut pushed = db.pushed(e.product_id);
    let mut r = Pulled::default();
    let (mut online, mut over) = (0, Vec::new());
    let mut left = 0;
    let before = (pushed.clone(), e.sold, e.status.clone());
    let offers: Vec<_> = db.variants(e.product_id)?.into_iter().filter(|v| !v.offer_id.is_empty()).collect();
    let mut gone = Vec::new();
    let mut relisted = false;
    for v in &offers {
        let Some(o) = api.find(&format!("/sell/inventory/v1/offer/{}", v.offer_id)).await? else {
            gone.push(v);
            continue;
        };
        let sold = o.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(v.sold);
        if let Some(a) = o.get("availableQuantity").and_then(Value::as_i64).map(|a| a.max(0)) {
            left += a;
            let key = sent_key(Some(v));
            let stock = db.variant(v.id)?.map_or(0, |v| v.stock);
            match compare(e, stock, a, pushed.pointer(&key).and_then(Value::as_i64)) {
                Quantity::Same => {}
                Quantity::Push => r.push = true,
                // what there is of a set depends on its single, a purchase lowers that
                Quantity::Take(_) if v.is_set() => r.push = true,
                Quantity::Take(n) => {
                    db.set_variant_stock(v.id, n, &crate::inventory::Move::new("ebay"))?;
                    r.changed = true;
                    r.push |= n != a;
                }
            }
            if let Some(q) = pushed.pointer_mut(&key) {
                *q = json!(a);
            }
        }
        if sold != v.sold {
            db.save_variant_ebay(v.id, &v.offer_id, sold)?;
            r.changed = true;
        }
        if is_online(&o) {
            online += 1;
            relisted |= take_listing(e, &api.s, &o);
        } else {
            over.push(v.id);
        }
        let price = offer_price(&o);
        let key = format!("/variants/{}/price", v.ebay_sku());
        if let (Some(price), Some(was)) = (price, pushed.pointer(&key).and_then(Value::as_f64)) {
            if (price - was).abs() > 0.005 {
                tracing::info!("eBay: Preis von Variante {} ({}) auf eBay geändert: {was:.2} → {price:.2}", v.name(), v.ebay_sku());
                db.set_variant_price(v.id, price)?;
                if let Some(x) = pushed.pointer_mut(&key) {
                    *x = json!(price);
                }
                r.changed = true;
            }
        }
    }
    for v in &gone {
        db.save_variant_ebay(v.id, "", v.sold)?;
    }
    if !gone.is_empty() && gone.len() == offers.len() {
        return listing_gone(db, e);
    }
    // eBay gets the ones that are missing again
    r.push |= !gone.is_empty();
    // title and text live in the group
    if !pushed.is_null() {
        let g = api.get(&format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key)).await?;
        let mut title = e.title.clone();
        let mut description = e.description.clone();
        if let Some(t) = g.get("title").and_then(Value::as_str) {
            if pushed.get("title").and_then(Value::as_str).is_some_and(|was| was != t) {
                title = t.to_string();
                pushed["title"] = json!(t);
                r.changed = true;
            }
        }
        if let Some(h) = g.get("description").and_then(Value::as_str) {
            if pushed.get("description").and_then(Value::as_str).is_some_and(|was| crate::description::differs(was, h)) {
                description = own_text(db, pushed["description"].as_str().unwrap_or(""), h);
                pushed["description"] = json!(h);
                r.changed = true;
            }
        }
        if title != e.title || description != e.description {
            tracing::info!("eBay: Titel/Text von Artikel {} auf eBay geändert", e.product_id);
            e.title = title;
            e.description = description;
            db.set_ebay_texts(e.product_id, &e.title, &e.description)?;
        }
    }
    let vs = db.variants(e.product_id)?;
    e.sold = vs.iter().map(|v| v.sold).sum();
    let offered = vs.iter().map(|v| e.offered(v.stock)).sum();
    // a single variant with pieces that is not online is published again
    r.push |= online > 0 && vs.iter().any(|v| over.contains(&v.id) && e.offered(v.stock) > 0);
    listing_state(e, &mut r, offered, left, online == 0 && !over.is_empty());
    r.changed |= relisted;
    if relisted {
        db.save_ebay_state(e)?;
    }
    pulled(db, e, &pushed, before)?;
    Ok(r)
}

/// eBay does not know the offer any more: the article is not online.
fn listing_gone(db: &Db, e: &mut EbayProduct) -> DbResult<Pulled> {
    tracing::warn!("eBay: das Angebot von Artikel {} gibt es dort nicht mehr", e.product_id);
    e.offer_gone();
    e.status = "beendet".into();
    e.synced = now();
    db.save_ebay_state(e)?;
    Ok(Pulled { changed: true, push: false })
}

/// Stores what was read back, if it is something new.
fn pulled(db: &Db, e: &mut EbayProduct, pushed: &Value, before: (Value, i64, String)) -> DbResult<()> {
    if *pushed != before.0 {
        db.set_pushed(e.product_id, pushed)?;
    }
    if (e.sold, &e.status) != (before.1, &before.2) || *pushed != before.0 {
        e.synced = now();
        db.save_ebay_state(e)?;
    }
    Ok(())
}

/// Keeps Layra and eBay in step: pushes articles whose last update failed again or that have new
/// stock, then reads every listing back. Price, title, text, pictures and quantity are taken over
/// when they were changed on eBay since Layra last sent them.
pub async fn refresh_all(db: &Db) -> DbResult<usize> {
    let mut changed = crate::shop_articles::end_due(db).await?;
    let is_draft = |e: &EbayProduct| e.enabled && e.status == "entwurf";
    let drafts: Vec<i64> = db.ebay_products()?.iter().filter(|e| is_draft(e)).map(|e| e.product_id).collect();
    if !drafts.is_empty() {
        let api = Api::new(db).await?;
        for id in drafts {
            let _guard = UPDATE.lock().await;
            let Some(mut e) = db.ebay_product(id)?.filter(is_draft) else { continue };
            match find_published(db, &api, &mut e).await {
                Ok(online) => changed += usize::from(online),
                Err(msg) => tracing::warn!("eBay-Entwurf von Artikel {id}: {msg}"),
            }
        }
    }
    let products = db.products()?;
    let has_pieces = |e: &EbayProduct| products.iter().any(|p| p.id == e.product_id && !p.archived && e.offered(p.stock) > 0);
    let waiting = db.ebay_waiting()?;
    for e in db.ebay_products()? {
        // a change in Layra that did not reach eBay (eBay down, token expired …), or sold out so far
        let refused = e.error.starts_with(NAMES_REFUSED); // asking again does not help
        let due = (!e.error.is_empty() && !refused) || waiting.contains_key(&e.product_id) || (matches!(e.status.as_str(), "" | "ausverkauft") && has_pieces(&e));
        // pictures of the description that eBay is about to delete
        let due = due || (matches!(e.status.as_str(), "aktiv" | "entwurf") && crate::description::due(db, db.pushed(e.product_id)["description"].as_str().unwrap_or(""))?);
        // not wanted any more, but it could not be ended
        let over = !e.enabled && matches!(e.status.as_str(), "aktiv" | "entwurf");
        if over || (e.enabled && due) {
            let _guard = UPDATE.lock().await;
            if push(db, e.product_id).await.is_ok() {
                tracing::info!("eBay: Artikel {} nachträglich abgeglichen", e.product_id);
                changed += 1;
            }
        }
    }
    let on_ebay = |e: &EbayProduct| e.status == "aktiv" && (!e.offer_id.is_empty() || !e.group_key.is_empty());
    let active: Vec<i64> = db.ebay_products()?.iter().filter(|e| on_ebay(e)).map(|e| e.product_id).collect();
    if active.is_empty() {
        return Ok(changed);
    }
    let api = Api::new(db).await?;
    for id in active {
        let _guard = UPDATE.lock().await;
        let Some(mut e) = db.ebay_product(id)?.filter(on_ebay) else { continue };
        let r = if e.group_key.is_empty() { pull_changes(db, &api, &mut e).await } else { pull_group(db, &api, &mut e).await };
        match r {
            Ok(r) => {
                changed += usize::from(r.changed);
                if r.push {
                    if let Err(msg) = push(db, id).await {
                        tracing::warn!("eBay: Artikel {id}: {msg}");
                    }
                }
            }
            Err(msg) => tracing::warn!("eBay-Abgleich Artikel {id}: {msg}"),
        }
    }
    Ok(changed)
}

/// A draft that is published all the same (eBay's answer got lost, or done with another tool)
/// counts as online from now on.
async fn find_published(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<bool> {
    let offer_id = if e.group_key.is_empty() {
        e.offer_id.clone()
    } else {
        db.variants(e.product_id)?.into_iter().map(|v| v.offer_id).find(|o| !o.is_empty()).unwrap_or_default()
    };
    if offer_id.is_empty() {
        return Ok(false);
    }
    let Some(v) = api.find(&format!("/sell/inventory/v1/offer/{offer_id}")).await? else {
        // deleted there: it is uploaded again
        for v in db.variants(e.product_id)? {
            db.save_variant_ebay(v.id, "", v.sold)?;
        }
        e.offer_gone();
        db.save_ebay_state(e)?;
        return Ok(false);
    };
    let Some(listing) = v.pointer("/listing/listingId").and_then(Value::as_str).filter(|_| v["status"] == "PUBLISHED") else {
        return Ok(false);
    };
    e.listing_id = listing.to_string();
    e.url = api.s.item_url(&e.listing_id);
    e.status = "aktiv".into();
    e.error.clear();
    e.synced = now();
    db.set_ebay_draft(e.product_id, false)?;
    db.save_ebay_state(e)?;
    tracing::info!("eBay: Entwurf von Artikel {} ist online als {}", e.product_id, e.listing_id);
    Ok(true)
}

/// Reads one listing back from eBay.
async fn pull_changes(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<Pulled> {
    let Some(v) = api.find(&format!("/sell/inventory/v1/offer/{}", e.offer_id)).await? else {
        return listing_gone(db, e);
    };
    let mut pushed = db.pushed(e.product_id);
    let mut r = Pulled::default();
    let before = (pushed.clone(), e.sold, e.status.clone());

    // sales and quantity
    let sold = v.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(e.sold);
    let ended = !is_online(&v);
    if take_listing(e, &api.s, &v) {
        db.save_ebay_state(e)?;
        r.changed = true;
    }
    if sold > e.sold {
        e.sold = sold;
        r.changed = true;
    }
    let mut stock = product(db, e.product_id)?.stock;
    let mut left = e.offered(stock);
    if let Some(a) = v.get("availableQuantity").and_then(Value::as_i64).map(|a| a.max(0)) {
        left = a;
        match compare(e, stock, a, pushed.get("quantity").and_then(Value::as_i64)) {
            Quantity::Same => {}
            Quantity::Push => r.push = true,
            Quantity::Take(n) => {
                db.set_product_stock(e.product_id, n, &crate::inventory::Move::new("ebay"))?;
                stock = n;
                r.changed = true;
                r.push = n != a;
            }
        }
        if let Some(q) = pushed.get_mut("quantity") {
            *q = json!(a);
        }
    }
    let offered = e.offered(stock);
    listing_state(e, &mut r, offered, left, ended);

    // price changed on eBay
    let price = offer_price(&v);
    if let (Some(price), Some(was)) = (price, pushed.get("price").and_then(Value::as_f64)) {
        if (price - was).abs() > 0.005 {
            db.c().execute("UPDATE products SET price = ?2 WHERE id = ?1", params![e.product_id, price]).map_err(|x| x.to_string())?;
            tracing::info!("eBay: Preis von Artikel {} auf eBay geändert: {was:.2} → {price:.2}", e.product_id);
            e.price = price;
            pushed["price"] = json!(price);
            r.changed = true;
        }
    }

    // title, text and pictures live in the inventory item
    if !e.sku.is_empty() && !pushed.is_null() {
        let item = api.get(&format!("/sell/inventory/v1/inventory_item/{}", e.sku)).await?;
        let mut title = e.title.clone();
        let mut description = e.description.clone();
        if let Some(t) = item.pointer("/product/title").and_then(Value::as_str) {
            if pushed.get("title").and_then(Value::as_str).is_some_and(|was| was != t) {
                tracing::info!("eBay: Titel von Artikel {} auf eBay geändert", e.product_id);
                title = t.to_string();
                pushed["title"] = json!(t);
                r.changed = true;
            }
        }
        let html = v.get("listingDescription").and_then(Value::as_str).or(item.pointer("/product/description").and_then(Value::as_str));
        if let Some(h) = html {
            if pushed.get("description").and_then(Value::as_str).is_some_and(|was| crate::description::differs(was, h)) {
                tracing::info!("eBay: Beschreibung von Artikel {} auf eBay geändert", e.product_id);
                description = own_text(db, pushed["description"].as_str().unwrap_or(""), h);
                pushed["description"] = json!(h);
                r.changed = true;
            }
        }
        if title != e.title || description != e.description {
            e.title = title;
            e.description = description;
            db.set_ebay_texts(e.product_id, &e.title, &e.description)?;
        }
        let urls: Vec<String> = item
            .pointer("/product/imageUrls")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let was: Vec<String> = serde_json::from_value(pushed.get("images").cloned().unwrap_or(json!([]))).unwrap_or_default();
        if !urls.is_empty() && urls != was {
            take_over_images(db, api, e.product_id, &urls).await?;
            tracing::info!("eBay: Bilder von Artikel {} auf eBay geändert", e.product_id);
            pushed["images"] = json!(urls);
            r.changed = true;
        }
    }

    pulled(db, e, &pushed, before)?;
    Ok(r)
}

/// The text of an article in `h`, which eBay has now, without what Layra added to `was`, which it
/// sent. The text about the seller may have changed in the settings since.
fn own_text(db: &Db, was: &str, h: &str) -> String {
    let text = strip_footer(db, &crate::description::from_html(h, &crate::description::find(db)));
    let about = crate::description::sent_about(was).map(|a| strip_footer(db, &a)).unwrap_or_default();
    match text.rfind(&about).filter(|_| !about.is_empty()) {
        Some(at) => format!("{}\n\n{}", text[..at].trim(), text[at + about.len()..].trim()).trim().to_string(),
        None => text,
    }
}

/// Drops the paragraphs Layra adds to every description (§ 19 note, company name).
fn strip_footer(db: &Db, text: &str) -> String {
    let c = db.company();
    text.split("\n\n")
        .filter(|p| !p.starts_with("Gemäß § 19 UStG") && (c.name.is_empty() || p.trim() != c.name.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Makes the pictures of an article match the eBay listing: keeps known ones, downloads new
/// ones, drops pictures that were removed on eBay, takes over the order.
async fn take_over_images(db: &Db, api: &Api, product_id: i64, urls: &[String]) -> DbResult<()> {
    let have = db.image_urls(product_id)?;
    let mut order = Vec::new();
    for u in urls {
        if let Some((id, _)) = have.iter().find(|(_, x)| x == u) {
            order.push(*id);
            continue;
        }
        if db.logo().is_some() && have.is_empty() && urls.len() == 1 && u.contains("logo") {
            continue;
        }
        let (ct, data) = api.download(u).await?;
        order.push(db.add_ebay_image(product_id, u, &ct, &data)?);
    }
    for (id, u) in &have {
        // only pictures that were on eBay and are gone there; new local ones wait for the next push
        if !u.is_empty() && !urls.contains(u) {
            db.delete_product_image(*id)?;
        }
    }
    db.set_image_order(product_id, &order)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    #[test]
    fn product_texts_and_images() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Schlüsselanhänger".into(), description: "PLA\nWunschname".into(), price: 4.5, ..Default::default() }).unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, quantity: Some(5), aspects: "Farbe: Rot".into(), ..Default::default() }).unwrap();
        let e = db.ebay_product(id).unwrap().unwrap();
        let (title, desc, aspects) = texts(&db, &product(&db, id).unwrap(), &e);
        assert_eq!(title, "Schlüsselanhänger");
        assert!(desc.contains(">PLA<br>Wunschname</p>"));
        assert_eq!(aspects["Marke"], json!(["Markenlos"]));
        assert_eq!(aspects["Farbe"], json!(["Rot"]));
        assert!(db.set_ebay_product(id, &EbayProductInput { quantity: Some(-1), ..Default::default() }).is_err());
        assert!(db.add_product_image(id, "a.stl", "model/stl", b"x").is_err());
        assert!(db.add_product_image(id, "a.png", "image/svg+xml", b"<svg onload='alert(1)'/>").is_err(), "scripts are no pictures");
        let img = db.add_product_image(id, "a.png", "image/svg+xml", b"\xff\xd8\xffjpg").unwrap();
        assert_eq!(db.product_images(id).unwrap()[0].content_type, "image/jpeg");
        let img2 = db.add_product_image(id, "b.png", "", b"\x89PNG\r\n\x1a\n").unwrap();
        db.set_image_order(id, &[img2, img]).unwrap();
        assert_eq!(db.product_images(id).unwrap().iter().map(|i| i.id).collect::<Vec<_>>(), vec![img2, img]);
        db.delete_product_image(img2).unwrap();
        assert_eq!(db.delete_product_image(img).unwrap(), Some(id));
        let next = db.add_product_image(id, "c.png", "", b"\x89PNG\r\n\x1a\n").unwrap();
        assert!(next > img.max(img2), "the browser still knows the deleted ones by their number");
        db.delete_ebay_product(id).unwrap();
        assert!(db.ebay_product(id).unwrap().is_none());
    }

    #[test]
    fn product_model_with_preview() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        assert!(db.set_product_model(id + 1, "x.stl", "model/stl", b"solid", b"png").is_err(), "unknown article");
        db.set_product_model(id, "vase.stl", "model/stl", b"solid a", b"png1").unwrap();
        db.set_model_url(id, "https://i.ebayimg.com/1", "").unwrap();
        assert_eq!(db.product_model_preview(id).unwrap(), Some((b"png1".to_vec(), "https://i.ebayimg.com/1".into())));
        // a new model replaces the old one and needs a new upload to eBay
        db.set_product_model(id, "vase.3mf", "model/3mf", b"PK", b"png2").unwrap();
        assert_eq!(db.product_model(id).unwrap().unwrap().name, "vase.3mf");
        assert_eq!(db.product_model(id).unwrap().unwrap().size, 2);
        assert_eq!(db.product_model_preview(id).unwrap(), Some((b"png2".to_vec(), String::new())));
        assert_eq!(db.product_model_file(id).unwrap().unwrap().2, b"PK");
        // the preview next to own photos: off by default, kept with a new file
        assert!(!db.product_model(id).unwrap().unwrap().with_photos);
        db.set_product_model_with_photos(id, true).unwrap();
        db.set_product_model(id, "vase2.3mf", "model/3mf", b"PK2", b"png3").unwrap();
        assert!(db.product_model(id).unwrap().unwrap().with_photos);
        db.delete_product(id).unwrap();
        assert!(db.product_model(id).unwrap().is_none());
    }

    #[test]
    fn stock_is_the_ebay_quantity() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(3), ..Default::default() }).unwrap();
        // switching eBay on without a quantity takes the stock
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        assert_eq!(db.ebay_product(id).unwrap().unwrap().quantity, 3);
        // changing the stock changes the eBay quantity
        assert_eq!(db.adjust_product_stock(id, 2, &crate::inventory::Move::new("druck")).unwrap(), 5);
        assert_eq!(db.ebay_product(id).unwrap().unwrap().quantity, 5);
        assert_eq!(db.adjust_product_stock(id, -9, &crate::inventory::Move::new("manuell")).unwrap(), 0);
        // a sale on eBay lowers the stock and what eBay should still have
        db.set_product_stock(id, 4, &crate::inventory::Move::new("manuell")).unwrap();
        db.set_pushed(id, &json!({ "quantity": 4 })).unwrap();
        assert!(!sold(&db, id, None, 1, 77).unwrap(), "from the shelf");
        assert_eq!((product(&db, id).unwrap().stock, db.pushed(id)["quantity"].as_i64()), (3, Some(3)));
        let m = db.stock_moves(Some(id), 1).unwrap().remove(0);
        assert_eq!((m.reason.as_str(), m.order_id), ("ebay", Some(77)));
        // saving what eBay said about the listing leaves the stock alone
        let e = db.ebay_product(id).unwrap().unwrap();
        db.adjust_product_stock(id, 2, &crate::inventory::Move::new("druck")).unwrap();
        db.save_ebay_state(&e).unwrap();
        assert_eq!((product(&db, id).unwrap().stock, db.ebay_product(id).unwrap().unwrap().quantity), (5, 5));
        db.adjust_product_stock(id, -2, &crate::inventory::Move::new("manuell")).unwrap();
        // keeping the stock when the article is saved without one
        db.update_product(id, &ProductInput { name: "Vase".into(), price: 9.5, ..Default::default() }).unwrap();
        assert_eq!(product(&db, id).unwrap().stock, 3);
        assert!(db.set_product_stock(id, -1, &crate::inventory::Move::new("manuell")).is_err());
    }

    #[test]
    fn quantity_on_ebay_against_the_stock() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(4), ..Default::default() }).unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        let mut e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!(compare(&e, 4, 4, Some(4)), Quantity::Same);
        // a print was booked in, eBay does not know it yet
        assert_eq!(compare(&e, 6, 4, Some(4)), Quantity::Push);
        // changed on eBay: 4 → 7, and two pieces printed meanwhile
        assert_eq!(compare(&e, 4, 7, Some(4)), Quantity::Take(7));
        assert_eq!(compare(&e, 6, 7, Some(4)), Quantity::Take(9));
        assert_eq!(compare(&e, 4, 2, None), Quantity::Take(2), "never sent a number: eBay is right");
        // offered without stock: eBay is filled up again, the stock stays
        e.on_demand = 3;
        assert_eq!(compare(&e, 0, 2, Some(2)), Quantity::Push);
        assert_eq!((compare(&e, 0, 3, Some(2)), compare(&e, 5, 3, Some(3))), (Quantity::Same, Quantity::Push));

        let set = |n| db.set_ebay_product(id, &EbayProductInput { enabled: true, on_demand: n, ..Default::default() });
        assert!(set(Some(51)).is_err() && set(Some(-1)).is_err());
        set(Some(2)).unwrap();
        set(None).unwrap();
        assert_eq!(db.ebay_product(id).unwrap().unwrap().on_demand, 2, "kept");
        // more than there is: print them, and the shelf stays as it is
        assert!(sold(&db, id, None, 5, 1).unwrap());
        assert_eq!(product(&db, id).unwrap().stock, 4);
        assert!(!sold(&db, id, None, 4, 2).unwrap());
        assert_eq!(product(&db, id).unwrap().stock, 0);
    }

    #[test]
    fn every_picture_goes_to_one_place() {
        let list = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let split = |all: &[&str], own: &[&str]| {
            let own: Vec<Vec<String>> = own.iter().map(|o| o.split_whitespace().map(str::to_string).collect()).collect();
            let p = split_pictures(&list(all), &own);
            (p.listing, p.variants.iter().map(|v| v.join(" ")).collect::<Vec<_>>(), p.by_variant)
        };
        assert_eq!(split(&["title", "red", "size", "blue"], &["red", "blue"]), (list(&["title", "size"]), list(&["red", "blue"]), true));
        // the same for all, for some only, or none: all pictures belong to the listing
        assert_eq!(split(&["title", "size"], &["size", "size"]), (list(&["title", "size"]), list(&["size", "size"]), false));
        assert_eq!(split(&["title", "red"], &["red", ""]), (list(&["title", "red"]), list(&["red", "title"]), false));
        assert_eq!(split(&["title", "red"], &["red"]), (list(&["title"]), list(&["red"]), true));
        // the title picture stays in front
        assert_eq!(split(&["red", "blue"], &["red", "blue"]), (list(&["red"]), list(&["red", "blue"]), true));
        // a value with several pictures takes all of them along
        assert_eq!(split(&["title", "egg", "red", "blue"], &["egg", "red blue", "red blue"]), (list(&["title"]), list(&["egg", "red blue", "red blue"]), true));
    }

    #[test]
    fn variants_with_the_same_first_value_share_their_pictures() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Ostern".into(), price: 9.0, ..Default::default() }).unwrap();
        let pics: Vec<i64> = (0..3).map(|i| db.add_product_image(id, "x.jpg", "", format!("GIF89a {i}").as_bytes()).unwrap()).collect();
        let one = |model: &str, color: &str, pic: usize| crate::variants::VariantInput { values: vec![model.into(), color.into()], image_id: Some(pics[pic]), ..Default::default() };
        db.set_variants(id, &crate::variants::VariantsInput { attrs: "Modell, Farbe".into(), variants: vec![one("Ei", "Weiß", 0), one("Hase", "Weiß", 1), one("Hase", "Schwarz", 2)] }).unwrap();
        let urls: HashMap<i64, String> = pics.iter().zip(["egg", "white", "black"]).map(|(i, u)| (*i, u.to_string())).collect();
        assert_eq!(shared_pictures(&db.variants(id).unwrap(), &urls), [vec!["egg"], vec!["white", "black"], vec!["white", "black"]]);
        // the shop gets the picture of every single variant
        db.set_image_url(pics[2], "https://i.ebayimg.com/black", "").unwrap();
        let v = db.variant_pictures(id).unwrap();
        assert_eq!((v.len(), &v[0]["image"], &v[2]), (3, &Value::Null, &json!({ "values": ["Hase", "Schwarz"], "image": "https://i.ebayimg.com/black" })));
    }

    #[test]
    fn existing_offer_is_taken_over() {
        let v = json!({ "offers": [
            { "offerId": "1", "marketplaceId": "EBAY_AT", "status": "UNPUBLISHED" },
            { "offerId": "2", "marketplaceId": "EBAY_DE", "status": "PUBLISHED", "listing": { "listingId": "110592075514" } },
        ]});
        let f = existing_offer(&v, "EBAY_DE").unwrap();
        assert_eq!((f.offer_id.as_str(), f.listing_id.as_deref()), ("2", Some("110592075514")));
        let f = existing_offer(&v, "EBAY_AT").unwrap();
        assert_eq!((f.offer_id.as_str(), f.listing_id), ("1", None));
        assert!(existing_offer(&json!({ "offers": [] }), "EBAY_DE").is_none());
    }

    #[test]
    fn ebay_html_back_to_text() {
        let html_to_text = |h| crate::description::from_html(h, &|_| None);
        assert_eq!(html_to_text("<p>PLA<br>Wunschname</p><p>Gr&ouml;&szlig;e &amp; Farbe</p>"), "PLA\nWunschname\n\nGröße & Farbe");
        assert_eq!(html_to_text("<div><b>Neu</b></div><ul><li>a</li><li>b</li></ul>"), "**Neu**\n- a\n- b");
        let db = Db::open_memory();
        assert_eq!(strip_footer(&db, "Text\n\nGemäß § 19 UStG wird keine Umsatzsteuer berechnet."), "Text");
    }

    #[test]
    fn the_text_about_the_seller_is_not_part_of_the_article() {
        let db = Db::open_memory();
        let c = crate::orders::Company { name: "Mirra's PrintLab".into(), zip_city: "12345 Bad Ort (Dorf)".into(), small_business: true, ..db.company() };
        db.save_company(&c).unwrap();
        let mut s = db.ebay_settings();
        let text = "Ein Halter.\n\n## Montage\n1. Bohren\n2. Schrauben";
        let sent = crate::description::ebay_html(&db, &s, text, "Titel");
        assert!(sent.contains("Über uns</h3><p") && sent.contains("Gewerbe aus Bad Ort."), "{sent}");
        // changed on eBay, and the settings have another text by now
        s.about = "Wir sind {firma}.".into();
        db.save_ebay_settings(s.clone()).unwrap();
        assert_eq!(own_text(&db, &sent, &sent.replace("Bohren", "Kleben")), text.replace("Bohren", "Kleben"));
        assert_eq!(own_text(&db, &sent, &sent.replace("Ein Halter.</p>", "Ein Halter.</p><p>Neu &amp; gut</p>")), text.replace("Halter.", "Halter.\n\nNeu & gut"));
        assert_eq!(db.ebay_settings().about, "Wir sind {firma}.");
        // the default text of an older version becomes the new one
        for old in crate::description::OLD_ABOUTS {
            db.save_ebay_settings(crate::ebay::EbaySettings { about: old.into(), ..s.clone() }).unwrap();
            assert_eq!(db.ebay_settings().about, crate::description::DEFAULT_ABOUT);
        }
        // sent before there was such a text, or without one
        s.about = String::new();
        let plain = crate::description::ebay_html(&db, &s, text, "Titel");
        assert!(!plain.contains("Über uns"));
        assert_eq!(own_text(&db, &plain, &plain), text);
        // no place in the company data
        db.save_company(&crate::orders::Company { zip_city: String::new(), ..c }).unwrap();
        s.about = crate::description::DEFAULT_ABOUT.into();
        assert!(crate::description::ebay_html(&db, &s, text, "Titel").contains("3D-Druck-Gewerbe. Unsere"));
    }

    /// Against a mock eBay that keeps the quantity: purchases, prints, an empty shelf and a change
    /// made on eBay.
    #[tokio::test]
    async fn listing_follows_sales_and_prints() {
        use axum::http::{Method, Uri};
        use std::sync::{Arc, Mutex};
        #[derive(Default)]
        struct Shop {
            quantity: i64,
            sold: i64,
            live: bool,
            published: usize,
            orders: Vec<Value>,
        }
        let shop: Arc<Mutex<Shop>> = Arc::default();
        let on_ebay = shop.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, body: String| {
            let mut s = on_ebay.lock().unwrap();
            let body: Value = serde_json::from_str(&body).unwrap_or_default();
            let v = match (m, u.path()) {
                (_, "/identity/v1/oauth2/token") => json!({ "access_token": "tok", "expires_in": 7200 }),
                (_, "/sell/fulfillment/v1/order") => json!({ "orders": s.orders, "total": s.orders.len() }),
                (_, p) if p.ends_with("create_image_from_file") => json!({ "imageUrl": "https://i.ebayimg.com/1" }),
                (Method::GET, "/sell/inventory/v1/offer/O1") => json!({
                    "availableQuantity": s.quantity, "listing": { "soldQuantity": s.sold, "listingStatus": if s.live { "ACTIVE" } else { "ENDED" } }
                }),
                (Method::POST | Method::PUT, p) if p.starts_with("/sell/inventory/v1/offer") && body["availableQuantity"].is_i64() => {
                    s.quantity = body["availableQuantity"].as_i64().unwrap();
                    json!({ "offerId": "O1" })
                }
                (_, p) if p.ends_with("/publish") => {
                    (s.live, s.published) = (true, s.published + 1);
                    json!({ "listingId": format!("11{}", s.published) })
                }
                _ => json!({}),
            };
            async move { axum::Json(v) }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        let buy = |n: i64| {
            let mut s = shop.lock().unwrap();
            (s.quantity, s.sold) = (s.quantity - n, s.sold + n);
            s.live = s.quantity > 0;
            let order = json!({
                "orderId": format!("O-{}", s.sold), "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "buyer": { "username": "kaeufer" },
                "pricingSummary": { "total": { "value": "9.00" } },
                "lineItems": [{ "lineItemId": "L", "sku": format!("LAYRA-P{id}"), "title": "Vase", "quantity": n, "lineItemCost": { "value": "9.00" } }]
            });
            s.orders.push(order);
        };
        let look = || async {
            crate::ebay_orders::fetch(&db).await.unwrap();
            refresh_all(&db).await.unwrap();
        };
        // (stock in Layra, quantity on eBay)
        let both = || (product(&db, id).unwrap().stock, shop.lock().unwrap().quantity);
        let status = || db.ebay_product(id).unwrap().unwrap().status;
        let on_demand = |n| db.set_ebay_product(id, &EbayProductInput { enabled: true, on_demand: Some(n), ..Default::default() }).unwrap();
        let print = |n| db.adjust_product_stock(id, n, &crate::inventory::Move::new("druck")).unwrap();

        // nothing there: offered all the same, and again after a purchase
        on_demand(2);
        assert_eq!((sync(&db, id).await.unwrap().status.as_str(), both()), ("aktiv", (0, 2)));
        buy(1);
        look().await;
        assert_eq!(both(), (0, 2));
        let order = db.orders().unwrap().remove(0);
        assert!(db.items(order.id).unwrap()[0].to_print);

        // printed for the shelf: the next look brings it to eBay
        print(5);
        look().await;
        assert_eq!(both(), (5, 5));
        on_demand(0);
        // bought while the article is saved: the piece is not offered again
        buy(1);
        sync(&db, id).await.unwrap();
        assert_eq!(both(), (4, 4));
        let second = db.orders().unwrap().into_iter().find(|o| o.id != order.id).unwrap();
        assert!(!db.items(second.id).unwrap()[0].to_print, "from the shelf");

        // changed on eBay
        shop.lock().unwrap().quantity = 6;
        look().await;
        assert_eq!(both(), (6, 6));

        // sold out, printed again: back on eBay by itself
        buy(6);
        look().await;
        assert_eq!((both(), status().as_str()), ((0, 0), "ausverkauft"));
        look().await;
        assert_eq!(shop.lock().unwrap().published, 1);
        print(1);
        look().await;
        assert_eq!((both(), status().as_str(), shop.lock().unwrap().published), ((1, 1), "aktiv", 2));

        // ended by hand on eBay: that stays
        shop.lock().unwrap().live = false;
        print(1);
        look().await;
        look().await;
        assert_eq!((status().as_str(), shop.lock().unwrap().published), ("beendet", 2));
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// Offers that are gone on eBay are noticed and made again, and pictures that eBay has deleted in
    /// the meantime are sent again. A short failure of eBay does not matter.
    #[tokio::test]
    async fn lost_offers_and_old_pictures() {
        use axum::http::{Method, StatusCode, Uri};
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        #[derive(Default)]
        struct Shop {
            /// Offer → online.
            offers: BTreeMap<String, bool>,
            made: usize,
            uploads: usize,
            published: usize,
            /// Until when uploaded pictures are kept.
            until: String,
            stumble: usize,
            /// How often an article was sent.
            saved: usize,
        }
        let shop: Arc<Mutex<Shop>> = Arc::default();
        let on_ebay = shop.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, _: axum::body::Bytes| {
            let mut s = on_ebay.lock().unwrap();
            let path = u.path().to_string();
            let offer = path.strip_prefix("/sell/inventory/v1/offer/").map(|p| p.split('/').next().unwrap_or_default().to_string()).filter(|p| p.starts_with('O'));
            let mut status = StatusCode::OK;
            s.saved += (m == Method::PUT && path.contains("/inventory_item/")) as usize;
            let v = match path.as_str() {
                _ if s.stumble > 0 && m == Method::PUT => {
                    s.stumble -= 1;
                    status = StatusCode::SERVICE_UNAVAILABLE;
                    json!({})
                }
                p if p.ends_with("/token") => json!({ "access_token": "tok", "expires_in": 7200 }),
                p if p.ends_with("create_image_from_file") => {
                    s.uploads += 1;
                    json!({ "imageUrl": format!("https://i.ebayimg.com/{}", s.uploads), "expirationDate": s.until })
                }
                "/sell/inventory/v1/offer" if m == Method::POST => {
                    s.made += 1;
                    let id = format!("O{}", s.made);
                    s.offers.insert(id.clone(), false);
                    json!({ "offerId": id })
                }
                _ if offer.as_ref().is_some_and(|o| !s.offers.contains_key(o)) => {
                    status = StatusCode::NOT_FOUND;
                    json!({ "errors": [{ "errorId": 25713, "message": "This Offer is not available" }] })
                }
                p if p.contains("/publish") => {
                    s.published += 1;
                    match &offer {
                        Some(o) => _ = s.offers.insert(o.clone(), true),
                        None => s.offers.values_mut().for_each(|on| *on = true),
                    }
                    json!({ "listingId": format!("11{}", s.published) })
                }
                p if p.contains("/withdraw") => {
                    s.offers.values_mut().for_each(|on| *on = false);
                    json!({})
                }
                _ if offer.is_some() && m == Method::GET => {
                    let on = s.offers[offer.as_ref().unwrap()];
                    json!({ "status": if on { "PUBLISHED" } else { "UNPUBLISHED" }, "listing": { "listingStatus": if on { "ACTIVE" } else { "ENDED" } } })
                }
                _ => json!({}),
            };
            async move { (status, axum::Json(v)) }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        let day = |n: i64| crate::shop_articles::stamp(chrono::Utc::now() + chrono::Duration::days(n));
        let count = || { let s = shop.lock().unwrap(); (s.made, s.published, s.uploads) };
        let state = |id| { let e = db.ebay_product(id).unwrap().unwrap(); (e.status, e.offer_id, e.listing_id) };
        let set = |id, enabled| db.set_ebay_product(id, &EbayProductInput { enabled, restart: true, quantity: Some(2), ..Default::default() }).unwrap();
        let is = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());

        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        shop.lock().unwrap().until = day(30);
        shop.lock().unwrap().stumble = 1;
        set(id, true);
        sync(&db, id).await.unwrap();
        assert_eq!((state(id), count()), (is("aktiv", "O1", "111"), (1, 1, 1)));

        // ended and offered again a little later: the picture is still there
        set(id, false);
        sync(&db, id).await.unwrap();
        assert_eq!(state(id).0, "beendet");
        set(id, true);
        sync(&db, id).await.unwrap();
        assert_eq!((state(id), count()), (is("aktiv", "O1", "112"), (1, 2, 1)));

        // months later it is not. While it is online it stays, whatever the date says
        db.c().execute("UPDATE product_images SET eps_until = ?1", params![day(-60)]).unwrap();
        sync(&db, id).await.unwrap();
        assert_eq!(count(), (1, 2, 1));
        set(id, false);
        sync(&db, id).await.unwrap();
        set(id, true);
        sync(&db, id).await.unwrap();
        assert_eq!((state(id), count()), (is("aktiv", "O1", "113"), (1, 3, 2)));

        // the offer is gone on eBay: it is not online any more, and comes back only after a click
        shop.lock().unwrap().offers.clear();
        refresh_all(&db).await.unwrap();
        refresh_all(&db).await.unwrap();
        sync(&db, id).await.unwrap();
        assert_eq!((state(id), count().1), (is("beendet", "", ""), 3));
        set(id, true);
        sync(&db, id).await.unwrap();
        assert_eq!(state(id), is("aktiv", "O2", "114"));
        // saved before Layra noticed it
        shop.lock().unwrap().offers.clear();
        set(id, true);
        sync(&db, id).await.unwrap();
        assert_eq!(state(id), is("aktiv", "O3", "115"));
        // ending what is gone is no error
        shop.lock().unwrap().offers.clear();
        set(id, false);
        assert_eq!(sync(&db, id).await.unwrap().status, "beendet");

        // changes that wait reach eBay with the next look, once
        let saved = || shop.lock().unwrap().saved;
        set(id, true);
        sync(&db, id).await.unwrap();
        let before = saved();
        db.ebay_waits(id).unwrap();
        db.ebay_waits(id).unwrap();
        refresh_all(&db).await.unwrap();
        refresh_all(&db).await.unwrap();
        assert_eq!((saved(), db.ebay_waiting().unwrap().len()), (before + 1, 0));
        // so does the end of an offer that eBay did not answer to
        set(id, false);
        refresh_all(&db).await.unwrap();
        assert_eq!(state(id).0, "beendet");
        db.ebay_waits(id).unwrap();
        assert!(db.ebay_waiting().unwrap().is_empty(), "it is not on eBay any more");

        // with variants: one offer lost, then all
        let id = db.create_product(&ProductInput { name: "Dose".into(), price: 5.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        let v = |name: &str| crate::variants::VariantInput { values: vec![name.into()], stock: Some(1), ..Default::default() };
        db.set_variants(id, &crate::variants::VariantsInput { attrs: "Farbe".into(), variants: vec![v("Rot"), v("Blau")] }).unwrap();
        set_enabled(&db, id);
        sync(&db, id).await.unwrap();
        let offers = || db.variants(id).unwrap().into_iter().map(|v| v.offer_id).collect::<Vec<_>>();
        assert_eq!((offers(), state(id).0.as_str()), (vec!["O5".into(), "O6".into()], "aktiv"));
        shop.lock().unwrap().offers.remove("O6");
        refresh_all(&db).await.unwrap();
        assert_eq!((offers(), state(id).0.as_str()), (vec!["O5".into(), "O7".into()], "aktiv"));
        shop.lock().unwrap().offers.clear();
        let published = count().1;
        refresh_all(&db).await.unwrap();
        assert_eq!((offers(), state(id).0.as_str(), count().1), (vec![String::new(), String::new()], "beendet", published));
        db.allow_ebay_restart(id, true).unwrap();
        sync(&db, id).await.unwrap();
        assert_eq!((offers(), state(id).0.as_str()), (vec!["O8".into(), "O9".into()], "aktiv"));
        // pictures in the description go along once. eBay deletes them after a month, also online, so
        // they are sent again before that, in the same listing
        let text = db.add_text_image(b"\x89PNG\r\n\x1a\nx").unwrap();
        let guide = EbayProductInput { enabled: true, quantity: Some(2), description: format!("1. Los\n  ![](bild:{text})"), ..Default::default() };
        db.set_ebay_product(id, &guide).unwrap();
        let (before, listing) = (count(), state(id).2);
        sync(&db, id).await.unwrap();
        sync(&db, id).await.unwrap();
        let sent = || db.pushed(id)["description"].as_str().unwrap().to_string();
        let first = format!("https://i.ebayimg.com/{}", before.2 + 1);
        assert!(count().2 == before.2 + 1 && sent().contains(&first), "{}", sent());
        refresh_all(&db).await.unwrap();
        assert!(sent().contains(&first));
        db.c().execute("UPDATE text_images SET eps_until = ?1", params![day(2)]).unwrap();
        refresh_all(&db).await.unwrap();
        refresh_all(&db).await.unwrap();
        assert!(!sent().contains(&first) && sent().contains("<img"));
        assert_eq!((count(), state(id).2), ((before.0, before.1, before.2 + 2), listing));
        std::env::remove_var("LAYRA_EBAY_API");
    }

    fn set_enabled(db: &Db, id: i64) {
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
    }

    /// A draft goes to eBay without being published, may be incomplete, and is published,
    /// kept or deleted as the owner says. The same with variants.
    #[tokio::test]
    async fn draft_first_and_online_later() {
        use axum::http::{Method, StatusCode, Uri};
        use std::sync::{Arc, Mutex};
        #[derive(Default)]
        struct Shop {
            log: Vec<(String, Value)>,
            refuse: bool,
            published: bool,
        }
        let shop: Arc<Mutex<Shop>> = Arc::default();
        let on_ebay = shop.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, body: String| {
            let mut s = on_ebay.lock().unwrap();
            let path = u.path().to_string();
            s.log.push((format!("{m} {path}"), serde_json::from_str(&body).unwrap_or_default()));
            let n = s.log.len();
            let mut status = StatusCode::OK;
            let v = match path.as_str() {
                p if p.ends_with("/token") => json!({ "access_token": "tok", "expires_in": 7200 }),
                p if p.ends_with("create_image_from_file") => json!({ "imageUrl": "https://i.ebayimg.com/1" }),
                p if p.contains("/publish") && s.refuse => {
                    status = StatusCode::BAD_REQUEST;
                    json!({ "errors": [{ "errorId": 25002, "message": "Ein Merkmal fehlt" }] })
                }
                p if p.contains("/publish") => {
                    s.published = true;
                    json!({ "listingId": "110" })
                }
                "/sell/inventory/v1/offer" if m == Method::POST => json!({ "offerId": format!("O{n}") }),
                p if m == Method::GET && p.starts_with("/sell/inventory/v1/offer/") && s.published => {
                    json!({ "status": "PUBLISHED", "listing": { "listingId": "110", "listingStatus": "ACTIVE" } })
                }
                p if m == Method::GET && p.starts_with("/sell/inventory/v1/offer/") => json!({ "status": "UNPUBLISHED" }),
                _ => json!({}),
            };
            async move { (status, axum::Json(v)) }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        let calls = |what: &str| shop.lock().unwrap().log.iter().filter(|(c, _)| c.contains(what)).count();
        let offer = || shop.lock().unwrap().log.iter().rev().find(|(_, b)| b["format"] == "FIXED_PRICE").unwrap().1.clone();
        let set = |id, draft, category: &str| {
            db.set_ebay_product(id, &EbayProductInput { enabled: true, draft, category_id: category.into(), ..Default::default() })
        };

        // no price, category or stock yet
        let id = db.create_product(&ProductInput { name: "Vase".into(), ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        set(id, Some(true), "").unwrap();
        let e = sync(&db, id).await.unwrap();
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.offer_id.is_empty()), ("entwurf", "", false));
        assert!(["availableQuantity", "categoryId", "pricingSummary"].iter().all(|k| offer().get(k).is_none()), "{}", offer());

        // too early: it stays a draft, and no later look publishes it
        assert!(activate(&db, id).await.is_ok_and(|e| e.status == "ausverkauft"), "waits for stock");
        set(id, Some(true), "").unwrap();
        assert_eq!(sync(&db, id).await.unwrap().status, "entwurf");
        db.set_product_stock(id, 2, &crate::inventory::Move::new("manuell")).unwrap();
        assert!(activate(&db, id).await.unwrap_err().contains("Preis"));
        db.update_product(id, &ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        set(id, None, "29511").unwrap();
        shop.lock().unwrap().refuse = true;
        assert!(activate(&db, id).await.unwrap_err().contains("Ein Merkmal fehlt"));
        shop.lock().unwrap().refuse = false;
        let tried = calls("/publish");
        refresh_all(&db).await.unwrap();
        let e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!((e.status.as_str(), e.draft, e.error.as_str(), calls("/publish")), ("entwurf", true, "", tried));

        let first = e.offer_id;
        let e = activate(&db, id).await.unwrap();
        assert_eq!((e.status.as_str(), e.draft, e.listing_id.as_str(), e.offer_id == first), ("aktiv", false, "110", true));
        assert_eq!((offer()["availableQuantity"].clone(), offer()["categoryId"].clone()), (json!(2), json!("29511")));
        assert!(set(id, Some(true), "29511").is_err(), "online already");

        // with variants, and given up again
        shop.lock().unwrap().published = false;
        let id = db.create_product(&ProductInput { name: "Dose".into(), price: 5.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        let v = |c: &str| crate::variants::VariantInput { values: vec![c.into()], stock: Some(1), ..Default::default() };
        db.set_variants(id, &crate::variants::VariantsInput { attrs: "Farbe".into(), variants: vec![v("Rot"), v("Blau")] }).unwrap();
        set(id, Some(true), "29511").unwrap();
        let tried = calls("/publish");
        assert_eq!(sync(&db, id).await.unwrap().status, "entwurf");
        assert_eq!(calls("/publish"), tried);
        db.set_ebay_product(id, &EbayProductInput { enabled: false, ..Default::default() }).unwrap();
        assert_eq!(sync(&db, id).await.unwrap().status, "");
        assert_eq!(calls("DELETE /sell/inventory/v1/offer/"), 2);
        assert!(db.variants(id).unwrap().iter().all(|v| v.offer_id.is_empty()));
        set(id, Some(true), "29511").unwrap();
        sync(&db, id).await.unwrap();
        // published without Layra noticing
        shop.lock().unwrap().published = true;
        refresh_all(&db).await.unwrap();
        let e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!((e.status.as_str(), e.draft, e.listing_id.as_str()), ("aktiv", false, "110"));
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// What the category requires goes into the offer if Layra knows it, and into the error if not.
    #[tokio::test]
    async fn offers_carry_what_the_category_requires() {
        use std::sync::{Arc, Mutex};
        let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let l = log.clone();
        let app = axum::Router::new().fallback(move |m: axum::http::Method, u: axum::http::Uri, body: String| {
            let path = u.path().to_string();
            let body: Value = serde_json::from_str(&body).unwrap_or_default();
            l.lock().unwrap().push((format!("{m} {path}"), body.clone()));
            let mut status = axum::http::StatusCode::OK;
            let v = match path.as_str() {
                p if p.ends_with("/token") => json!({ "access_token": "tok", "expires_in": 7200 }),
                p if p.ends_with("get_default_category_tree_id") => json!({ "categoryTreeId": "77" }),
                p if p.ends_with("get_item_aspects_for_category") => {
                    let required = |name: &str| json!({ "localizedAspectName": name, "aspectConstraint": { "aspectRequired": true } });
                    json!({ "aspects": [required("Marke"), required("Material"), required("EAN"), required("Produktart")] })
                }
                p if p.ends_with("create_image_from_file") => json!({ "imageUrl": "https://i.ebayimg.com/1" }),
                p if p.ends_with("/publish") => {
                    // eBay looks at the item that was sent before
                    let ok = l.lock().unwrap().iter().any(|(_, b)| b.pointer("/product/aspects/Produktart").is_some());
                    if ok {
                        json!({ "listingId": "110" })
                    } else {
                        status = axum::http::StatusCode::BAD_REQUEST;
                        json!({ "errors": [{ "errorId": 25002, "message": "Ein Merkmal fehlt" }] })
                    }
                }
                "/sell/inventory/v1/offer" if m == axum::http::Method::POST => json!({ "offerId": "O1" }),
                _ => json!({}),
            };
            async move { (status, axum::Json(v)) }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        let mut c = db.company();
        (c.name, c.street, c.zip_city, c.email) = ("PrintLab".into(), "Weg 1".into(), "10115 Berlin".into(), "a@b.de".into());
        db.save_company(&c).unwrap();
        let input = ProductInput { name: "Dose".into(), description: "PLA, Schwarz".into(), price: 9.0, stock: Some(1), ..Default::default() };
        let id = db.create_product(&input).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a").unwrap();
        let save = |aspects: &str| db.set_ebay_product(id, &EbayProductInput { enabled: true, aspects: aspects.into(), ..Default::default() }).unwrap();

        save("");
        let e = sync(&db, id).await.unwrap_err();
        assert!(e.contains("Ein Merkmal fehlt") && e.contains("„Produktart“ Pflicht"), "{e}");
        save("Produktart: Dose");
        assert_eq!(sync(&db, id).await.unwrap().status, "aktiv");
        let calls = log.lock().unwrap().clone();
        let last = |what: &str| calls.iter().rev().find(|(c, _)| c.starts_with(what)).unwrap().1.clone();
        let product = last("PUT /sell/inventory/v1/inventory_item/")["product"].clone();
        assert_eq!(product["aspects"], json!({ "Marke": ["Markenlos"], "Material": ["PLA"], "Produktart": ["Dose"] }));
        assert_eq!(product["ean"], json!(["Nicht zutreffend"]));
        assert_eq!(last("PUT /sell/inventory/v1/offer/O1")["regulatory"]["manufacturer"]["city"], "Berlin");

        // a request that is sold through a listing of its own
        let order = db.create_order(&crate::orders::OrderInput { title: "Halter".into(), customer_name: "Max".into(), ..Default::default() }).unwrap();
        db.add_item(order, &crate::orders::ItemInput { description: "Halter\nPETG, Rot".into(), quantity: Some(1.0), unit_price: 12.0, ..Default::default() }).unwrap();
        db.add_file(order, "foto.gif", "image/gif", b"GIF89a").unwrap();
        log.lock().unwrap().clear();
        let e = crate::ebay::create_listing(&db, order).await.unwrap_err();
        assert!(e.contains("fehlen noch: Produktart"), "{e}");
        let calls = log.lock().unwrap().clone();
        let sent = |what: &str| calls.iter().find(|(c, _)| c.starts_with(what)).unwrap().1.clone();
        assert_eq!(sent("PUT /sell/inventory/v1/inventory_item/")["product"]["aspects"]["Material"], json!(["PETG"]));
        assert_eq!(sent("POST /sell/inventory/v1/offer")["regulatory"]["manufacturer"]["companyName"], "PrintLab");
        std::env::remove_var("LAYRA_EBAY_API");
    }

    #[derive(Default)]
    struct MockOffer {
        sku: String,
        price: Value,
        quantity: i64,
        /// Item number while it is online.
        listing: Option<String>,
        /// Bought in this listing.
        sold: i64,
        /// Name and value by which it can be chosen in the listing.
        choice: Vec<(String, Value)>,
    }

    /// Listings on eBay. As there, a listing ends with its last variant, an offer that is not online
    /// tells no listing, and a variant that was bought stays in the listing.
    #[derive(Default)]
    struct MockShop {
        made: usize,
        offers: std::collections::BTreeMap<String, MockOffer>,
        items: HashMap<String, Value>,
        group: Value,
        /// Listings that were started: each may cost a fee.
        listings: usize,
        /// Requests that changed something: eBay allows 250 a day for a listing.
        changes: usize,
        uploads: usize,
        /// Values that have pictures. They stay when a group does not name them, or always.
        pictured: Vec<String>,
        stubborn: bool,
        /// Takes such a group all the same, and then refuses changes of its variants.
        late: bool,
        /// Wants to know by which name the pictures vary before it puts a group online.
        wants_pictures: bool,
        /// A variant that nobody bought leaves the listing with its last piece.
        drops_empty: bool,
        /// The names of the choice stay as they are.
        fixed_names: bool,
        /// SKU that does not fit the listing: as long as it is in there, nothing can be changed.
        broken: Option<String>,
    }

    impl MockShop {
        fn publish(&mut self, which: impl Fn(&MockOffer) -> bool) -> Value {
            let id = self.offers.values().find_map(|o| o.listing.clone()).unwrap_or_else(|| {
                self.listings += 1;
                format!("22{}", self.listings)
            });
            self.offers.values_mut().filter(|o| which(o)).for_each(|o| o.listing = Some(id.clone()));
            self.note_choices();
            json!({ "listingId": id })
        }

        fn choice(items: &HashMap<String, Value>, group: &Value, sku: &str) -> Vec<(String, Value)> {
            let names = group["variesBy"]["specifications"].as_array().into_iter().flatten().filter_map(|s| s["name"].as_str());
            names.map(|n| (n.to_string(), items.get(sku).map_or(Value::Null, |i| i["product"]["aspects"][n][0].clone()))).collect()
        }

        /// What buyers can choose from.
        fn choices(&self) -> Vec<String> {
            self.offers.values().filter(|o| o.listing.is_some()).map(|o| o.choice.iter().filter_map(|c| c.1.as_str()).collect::<Vec<_>>().join(" / ")).collect()
        }

        fn note_choices(&mut self) {
            for o in self.offers.values_mut().filter(|o| o.listing.is_some()) {
                o.choice = Self::choice(&self.items, &self.group, &o.sku);
            }
        }

        /// Quantities that are online.
        fn online(&self) -> Vec<i64> {
            self.offers.values().filter(|o| o.listing.is_some()).map(|o| o.quantity).collect()
        }

        /// Why eBay does not take this group.
        fn refuses(&self, group: &Value) -> Option<&'static str> {
            let skus: Vec<&str> = group["variantSKUs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let values: Vec<String> = serde_json::from_value(group["variesBy"]["specifications"][0]["values"].clone()).unwrap_or_default();
            let names: Vec<&str> = group["variesBy"]["specifications"].as_array().into_iter().flatten().filter_map(|s| s["name"].as_str()).collect();
            let has: Vec<Vec<&Value>> = skus.iter().filter_map(|s| self.items.get(*s)).map(|i| names.iter().map(|n| &i["product"]["aspects"][*n][0]).collect()).collect();
            if has.iter().flatten().any(|v| v.is_null()) {
                return Some("Missing name in the variation specifics");
            }
            // what is online keeps its value
            for o in self.offers.values().filter(|o| o.listing.is_some() && skus.contains(&o.sku.as_str())) {
                let now = Self::choice(&self.items, group, &o.sku);
                let same_names = o.choice.len() == now.len() && o.choice.iter().zip(&now).all(|(a, b)| a.0 == b.0);
                if !o.choice.is_empty() && o.choice != now && (same_names || self.fixed_names) {
                    return Some("Die eingegebenen Variantenmerkmale stimmen nicht mit den Variantenmerkmalen der Varianten des Artikels überein.");
                }
            }
            let named = group["variesBy"]["aspectsImageVariesBy"].is_array();
            let bought = |o: &MockOffer| o.sold > 0 && o.listing.is_some();
            let in_it = |o: &MockOffer| skus.contains(&o.sku.as_str());
            let empty = self.offers.values().any(|o| o.quantity == 0 && o.listing.is_none() && in_it(o));
            if self.offers.values().any(|o| bought(o) && (empty || !in_it(o))) {
                return Some("Variation cannot be deleted during restricted revise");
            }
            if has.iter().enumerate().any(|(i, x)| has[..i].contains(x)) {
                return Some("Duplicate variation specifics");
            }
            if (self.stubborn || !named && !self.late) && self.pictured.iter().any(|x| !values.contains(x)) {
                return Some("Ungültige Daten in der Warenbestandsartikel-Gruppe");
            }
            None
        }

        fn answer(&mut self, m: &axum::http::Method, u: &axum::http::Uri, body: Value) -> (axum::http::StatusCode, Value) {
            use axum::http::{Method, StatusCode};
            self.changes += usize::from(*m != Method::GET && u.path().starts_with("/sell/inventory/"));
            let refuse = |code: i64, why: &str| (StatusCode::BAD_REQUEST, json!({ "errors": [{ "errorId": code, "message": why }] }));
            let path = u.path().to_string();
            let id = path.strip_prefix("/sell/inventory/v1/offer/").map(|p| p.split('/').next().unwrap_or_default().to_string()).filter(|x| x.starts_with('O'));
            let skus = |g: &Value| -> Vec<String> { serde_json::from_value(g["variantSKUs"].clone()).unwrap_or_default() };
            let set: Vec<String> = serde_json::from_value(self.group["variesBy"]["specifications"][0]["values"].clone()).unwrap_or_default();
            if let Some(b) = self.broken.clone().filter(|_| *m == Method::PUT && path.starts_with("/sell/inventory/")) {
                if !path.contains("/inventory_item_group/") || skus(&body).contains(&b) {
                    return refuse(25013, "Die eingegebenen Variantenmerkmale stimmen nicht mit den Variantenmerkmalen der Varianten des Artikels überein.");
                }
                self.broken = None;
            }
            let v = match (m, path.as_str(), id) {
                (&Method::PUT, p, _) if self.late && (p.contains("/inventory_item/") || p.contains("/offer/")) && self.pictured.iter().any(|x| !set.contains(x)) => {
                    return refuse(25013, "Ungültige Daten in der Warenbestandsartikel-Gruppe.");
                }
                (_, "/identity/v1/oauth2/token", _) => json!({ "access_token": "tok", "expires_in": 7200 }),
                (_, "/sell/fulfillment/v1/order", _) => json!({ "orders": [], "total": 0 }),
                (_, p, _) if p.ends_with("create_image_from_file") => {
                    self.uploads += 1;
                    json!({ "imageUrl": format!("https://i.ebayimg.com/{}", self.uploads) })
                }
                (_, p, _) if p.ends_with("/publish_by_inventory_item_group") => {
                    if self.wants_pictures && !self.group["variesBy"]["aspectsImageVariesBy"].is_array() {
                        return refuse(25013, "Required Picture Variation Specific missing");
                    }
                    let g = skus(&self.group);
                    self.publish(|o| g.contains(&o.sku))
                }
                (_, p, _) if p.contains("/withdraw") => {
                    self.offers.values_mut().for_each(|o| (o.listing, o.sold) = (None, 0));
                    json!({})
                }
                (&Method::PUT, p, _) if p.contains("/inventory_item_group/") => {
                    if let Some(why) = self.refuses(&body) {
                        return refuse(25013, why);
                    }
                    if body["variesBy"]["aspectsImageVariesBy"].is_array() {
                        self.pictured = serde_json::from_value(body["variesBy"]["specifications"][0]["values"].clone()).unwrap_or_default();
                    }
                    // what is not in the group any more leaves the listing
                    let g = skus(&body);
                    self.offers.values_mut().filter(|o| !g.contains(&o.sku)).for_each(|o| o.listing = None);
                    self.group = body;
                    self.note_choices();
                    json!({})
                }
                (_, p, _) if p.contains("/inventory_item_group/") => self.group.clone(),
                (_, p, _) if p.contains("/inventory_item/") => {
                    let sku = p.rsplit('/').next().unwrap_or_default().to_string();
                    match *m {
                        Method::PUT => _ = self.items.insert(sku, body),
                        Method::DELETE => _ = self.items.remove(&sku),
                        _ => return (StatusCode::OK, self.items.get(&sku).cloned().unwrap_or_default()),
                    }
                    json!({})
                }
                (&Method::GET, "/sell/inventory/v1/offer", _) => {
                    let q = u.query().unwrap_or_default();
                    let found = self.offers.iter().find(|(_, o)| q.contains(&format!("sku={}&", o.sku)));
                    json!({ "offers": found.map(|(id, _)| json!({ "offerId": id })).into_iter().collect::<Vec<_>>() })
                }
                (&Method::POST, "/sell/inventory/v1/offer", _) => {
                    self.made += 1;
                    let n = format!("O{}", self.made);
                    let offer = MockOffer {
                        sku: body["sku"].as_str().unwrap().into(),
                        price: body["pricingSummary"]["price"]["value"].clone(),
                        quantity: body["availableQuantity"].as_i64().unwrap(),
                        ..Default::default()
                    };
                    self.offers.insert(n.clone(), offer);
                    json!({ "offerId": n })
                }
                (_, _, Some(id)) if !self.offers.contains_key(&id) => {
                    return (StatusCode::NOT_FOUND, json!({ "errors": [{ "errorId": 25713, "message": "This Offer is not available" }] }));
                }
                (&Method::DELETE, _, Some(id)) => {
                    let gone = self.offers.remove(&id).unwrap();
                    assert!(gone.sold == 0 || gone.listing.is_none(), "stays online without an offer: {}", gone.sku);
                    json!({})
                }
                (&Method::PUT, _, Some(id)) => {
                    let (price, drops) = (&body["pricingSummary"]["price"]["value"], self.drops_empty);
                    let o = self.offers.get_mut(&id).unwrap();
                    o.quantity = body["availableQuantity"].as_i64().unwrap();
                    if o.listing.is_some() && o.quantity == 0 && o.price != *price {
                        return refuse(25002, "You can revise the price of a variation as long as the quantity is greater than zero");
                    }
                    o.price = price.clone();
                    if drops && o.quantity == 0 && o.sold == 0 {
                        o.listing = None;
                    }
                    json!({})
                }
                (_, p, Some(id)) if p.ends_with("/publish") => {
                    let sku = self.offers[&id].sku.clone();
                    self.publish(|o| o.sku == sku)
                }
                (&Method::GET, _, Some(id)) => {
                    let o = &self.offers[&id];
                    let price = json!({ "price": { "value": o.price, "currency": "EUR" } });
                    match &o.listing {
                        Some(n) => json!({
                            "status": "PUBLISHED", "availableQuantity": o.quantity, "pricingSummary": price,
                            "listing": { "listingId": n, "listingStatus": if o.quantity > 0 { "ACTIVE" } else { "OUT_OF_STOCK" }, "soldQuantity": o.sold },
                        }),
                        None => json!({ "status": "UNPUBLISHED", "availableQuantity": o.quantity, "pricingSummary": price }),
                    }
                }
                _ => json!({}),
            };
            (StatusCode::OK, v)
        }
    }

    /// A mock eBay and a Layra that is connected to it. Needs [`crate::ebay::TEST_LOCK`].
    async fn mock_shop() -> (std::sync::Arc<std::sync::Mutex<MockShop>>, Db) {
        let shop: std::sync::Arc<std::sync::Mutex<MockShop>> = Default::default();
        let on_ebay = shop.clone();
        let app = axum::Router::new().fallback(move |m: axum::http::Method, u: axum::http::Uri, body: String| {
            let (status, v) = on_ebay.lock().unwrap().answer(&m, &u, serde_json::from_str(&body).unwrap_or_default());
            async move { (status, axum::Json(v)) }
        });
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        (shop, db)
    }

    /// A variant that somebody bought can't leave the listing any more: it stays there without
    /// pieces, and entered again it is the same one.
    #[tokio::test]
    async fn a_bought_variant_stays_in_the_listing() {
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let (shop, db) = mock_shop().await;
        let id = db.create_product(&ProductInput { name: "Halter".into(), price: 5.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a a").unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        let set = |list: &[(Option<i64>, &str, f64, i64)]| {
            let one = |v: &(Option<i64>, &str, f64, i64)| crate::variants::VariantInput { id: v.0, values: vec![v.1.into()], price: v.2, stock: Some(v.3), ..Default::default() };
            db.set_variants(id, &crate::variants::VariantsInput { attrs: "Farbe".into(), variants: list.iter().map(one).collect() })
        };
        let online = || shop.lock().unwrap().online();
        let values = || shop.lock().unwrap().group["variesBy"]["specifications"][0]["values"].clone();

        // one without pieces waits for its first one. eBay wants a name for the pictures here
        shop.lock().unwrap().wants_pictures = true;
        let v = set(&[(None, "Rot", 7.0, 2), (None, "Blau", 7.0, 3), (None, "Grün", 7.0, 0)]).unwrap();
        let (red, blue, green) = (v[0].id, v[1].id, v[2].id);
        sync(&db, id).await.unwrap();
        assert_eq!((online(), values()), (vec![2, 3], json!(["Rot", "Blau"])));
        // the same when eBay drops a variant with its last piece
        let pieces = |n| db.set_variant_stock(green, n, &crate::inventory::Move::new("manuell")).unwrap();
        for drops in [true, false] {
            shop.lock().unwrap().drops_empty = drops;
            pieces(1);
            refresh_all(&db).await.unwrap();
            assert_eq!(online(), [2, 3, 1]);
            pieces(0);
            refresh_all(&db).await.unwrap();
            let n = shop.lock().unwrap().changes;
            refresh_all(&db).await.unwrap();
            assert_eq!((online(), shop.lock().unwrap().changes), (if drops { vec![2, 3] } else { vec![2, 3, 0] }, n));
        }

        // somebody bought a blue one
        {
            let mut s = shop.lock().unwrap();
            let o = s.offers.values_mut().nth(1).unwrap();
            (o.sold, o.quantity) = (1, 2);
        }
        refresh_all(&db).await.unwrap();
        assert!(set(&[(Some(red), "Rot", 7.0, 2), (Some(blue), "Hellblau", 7.0, 3)]).unwrap_err().contains("nicht umbenennen"));
        set(&[(Some(red), "Rot", 8.0, 2), (None, "Hellblau", 8.0, 4)]).unwrap();
        for _ in 0..2 {
            sync(&db, id).await.unwrap();
            assert_eq!((online(), values()), (vec![2, 0, 4], json!(["Rot", "Hellblau", "Blau"])), "blue without pieces, green is gone");
        }
        assert_eq!(db.variants(id).unwrap().len(), 2);

        // its id does not go to another one, and it gets its id back
        let v = set(&[(Some(red), "Rot", 8.0, 2), (None, "Gelb", 8.0, 1), (None, "Blau", 8.0, 5)]).unwrap();
        assert_eq!((v[1].id == blue, v[2].id), (false, blue));
        sync(&db, id).await.unwrap();
        assert_eq!((online(), values()), (vec![2, 5, 1], json!(["Rot", "Gelb", "Blau"])));
        assert_eq!((shop.lock().unwrap().offers["O2"].price.as_str(), db.variant(blue).unwrap().unwrap().sold), (Some("8.00"), 1), "with its sales");

        // all the others go: the new ones are online before the bought one has no pieces
        set(&[(None, "Lila", 8.0, 1)]).unwrap();
        sync(&db, id).await.unwrap();
        assert_eq!((online(), values()), (vec![0, 1], json!(["Lila", "Blau"])));

        // sold out with a new price: that goes along with the next pieces
        let v = db.variants(id).unwrap();
        for (price, stock) in [(8.0, 0), (9.0, 0), (9.0, 6)] {
            set(&[(Some(v[0].id), "Lila", price, stock)]).unwrap();
            sync(&db, id).await.unwrap();
            assert_eq!(online(), [0, stock]);
        }
        let s = shop.lock().unwrap();
        assert_eq!((&s.offers.values().last().unwrap().price, s.listings), (&json!("9.00"), 1));
        drop(s);
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// A set joins the running listing, and its purchase takes the pieces from the single.
    #[tokio::test]
    async fn a_set_joins_the_listing_and_shares_the_stock() {
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let (shop, db) = mock_shop().await;
        let id = db.create_product(&ProductInput { name: "Adapter".into(), price: 6.99, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a a").unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        let one = |id, name: &str, price, stock, base| crate::variants::VariantInput { id, values: vec![name.into()], price, stock, base, pieces: 2, ..Default::default() };
        let set = |variants| db.set_variants(id, &crate::variants::VariantsInput { attrs: "Ventiltyp".into(), variants }).unwrap();
        let v = set(vec![one(None, "RA-N", 0.0, Some(5), None), one(None, "M30", 0.0, Some(3), None)]);
        sync(&db, id).await.unwrap();
        let online = || shop.lock().unwrap().online();
        assert_eq!(online(), [5, 3]);
        let v = set(vec![one(Some(v[0].id), "RA-N", 0.0, None, None), one(Some(v[1].id), "M30", 0.0, None, None), one(None, "RA-N, 2 Stück", 12.99, None, Some(0))]);
        sync(&db, id).await.unwrap();
        assert_eq!((online(), shop.lock().unwrap().listings), (vec![5, 3, 2], 1), "the same listing");

        let buy = |offer: usize, variant: i64| {
            {
                let mut s = shop.lock().unwrap();
                let o = s.offers.values_mut().nth(offer).unwrap();
                (o.sold, o.quantity) = (o.sold + 1, o.quantity - 1);
            }
            sold(&db, id, Some(variant), 1, 1).unwrap();
        };
        buy(2, v[2].id);
        refresh_all(&db).await.unwrap();
        assert_eq!((online(), product(&db, id).unwrap().stock), (vec![3, 3, 1], 6));
        buy(0, v[0].id);
        buy(0, v[0].id);
        refresh_all(&db).await.unwrap();
        assert_eq!((online(), product(&db, id).unwrap().stock), (vec![1, 3, 0], 4));
        // Layra hears of the purchase only after eBay has lowered the set: nothing is taken twice
        db.set_variant_stock(v[0].id, 4, &crate::inventory::Move::new("manuell")).unwrap();
        refresh_all(&db).await.unwrap();
        assert_eq!(online(), [4, 3, 2]);
        shop.lock().unwrap().offers.values_mut().nth(2).unwrap().quantity = 1;
        refresh_all(&db).await.unwrap();
        assert_eq!(db.variant(v[0].id).unwrap().unwrap().stock, 4);
        assert_eq!(shop.lock().unwrap().listings, 1);

        // the number of pieces becomes a choice of its own, and back: still the same listing
        let values = |k: usize| shop.lock().unwrap().group["variesBy"]["specifications"][k]["values"].clone();
        for two in [true, false] {
            shop.lock().unwrap().offers.values_mut().for_each(|o| o.sold = 0);
            let row = |i: usize, kind: &str, n: i64| {
                let name = if n > 1 && !two { format!("{kind}, {n} Stück") } else { kind.to_string() };
                let values = if two { vec![name, format!("{n} Stück")] } else { vec![name] };
                crate::variants::VariantInput { id: Some(v[i].id), values, base: (n > 1).then_some(0), pieces: n, ..Default::default() }
            };
            let attrs = if two { "Ventiltyp, Stückzahl" } else { "Ventiltyp" };
            db.set_variants(id, &crate::variants::VariantsInput { attrs: attrs.into(), variants: vec![row(0, "RA-N", 1), row(1, "M30", 1), row(2, "RA-N", 2)] }).unwrap();
            sync(&db, id).await.unwrap();
            assert_eq!((online(), shop.lock().unwrap().listings), (vec![4, 3, 2], 1));
            let want = if two { (json!(["RA-N", "M30"]), json!(["1 Stück", "2 Stück"])) } else { (json!(["RA-N", "M30", "RA-N, 2 Stück"]), Value::Null) };
            assert_eq!((values(0), values(1)), want);
        }
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// Editing an article never ends its listing: eBay charges for a new one.
    #[tokio::test]
    async fn editing_keeps_the_listing() {
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let (shop, db) = mock_shop().await;
        let id = db.create_product(&ProductInput { name: "Adapter".into(), price: 5.0, stock: Some(1), ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a a").unwrap();
        let save = |enabled, restart| db.set_ebay_product(id, &EbayProductInput { enabled, restart, ..Default::default() }).unwrap();
        let variants = |attr: &str, list: &[(Option<i64>, &str, i64)]| {
            let one = |v: &(Option<i64>, &str, i64)| crate::variants::VariantInput { id: v.0, values: vec![v.1.into()], price: 7.87, stock: Some(v.2), ..Default::default() };
            db.set_variants(id, &crate::variants::VariantsInput { attrs: attr.into(), variants: list.iter().map(one).collect() }).unwrap()
        };
        let state = || { let e = db.ebay_product(id).unwrap().unwrap(); (e.status, e.listing_id) };
        let is = |a: &str, b: &str| (a.to_string(), b.to_string());
        // quantities that are online, listings so far
        let online = || { let s = shop.lock().unwrap(); (s.online(), s.listings) };
        save(true, false);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "221"), (vec![1], 1)));

        // no stock: the listing waits with 0 pieces and goes on with the next print
        let stock = |n| db.set_product_stock(id, n, &crate::inventory::Move::new("manuell")).unwrap();
        stock(0);
        sync(&db, id).await.unwrap();
        refresh_all(&db).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "221"), (vec![0], 1)));
        stock(2);
        refresh_all(&db).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "221"), (vec![2], 1)));

        // the first variants need a new listing: not without the owner's word
        variants("Typ", &[(None, "RAVL", 1)]);
        assert!(sync(&db, id).await.unwrap_err().contains("neues Angebot"));
        refresh_all(&db).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "221"), (vec![2], 1)));
        save(true, true);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![1], 2)));
        assert!(!db.ebay_restart_allowed(id).unwrap(), "agreed to once, not for good");

        // the only variant removed and entered again, then renamed, one more, one less
        let v = variants("Typ", &[(None, "RAVL 26 mm", 3)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![3], 2)));
        assert_eq!(shop.lock().unwrap().offers.len(), 1, "the old one is gone");
        assert_eq!(shop.lock().unwrap().group["variesBy"]["specifications"], json!([{ "name": "Typ", "values": ["RAVL 26 mm"] }]));
        let v = variants("Typ", &[(Some(v[0].id), "RAVL 26", 3), (None, "RA", 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![3, 4], 2)));
        let v = variants("Typ", &[(Some(v[1].id), "RA", 0), (None, "RAV", 5)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![0, 5], 2)));
        variants("Typ", &[(Some(v[0].id), "RA", 0), (Some(v[1].id), "RAV", 0)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![0, 0], 2)));

        // other variants that differ in something else, or none at all
        variants("Farbe", &[(None, "Rot", 1)]);
        assert!(sync(&db, id).await.unwrap_err().contains("neues Angebot"));
        assert_eq!((state(), online()), (is("aktiv", "222"), (vec![0, 0], 2)));
        save(true, true);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "223"), (vec![1], 3)));
        variants("", &[]);
        assert!(sync(&db, id).await.unwrap_err().contains("neues Angebot"));
        assert_eq!((state(), online()), (is("aktiv", "223"), (vec![1], 3)));
        let v = variants("Farbe", &[(None, "Rot", 1), (None, "Blau", 1)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "223"), (vec![1, 1], 3)));

        // one of two variants is missing online: it is added
        shop.lock().unwrap().offers.values_mut().last().unwrap().listing = None;
        refresh_all(&db).await.unwrap();
        assert_eq!((state(), online()), (is("aktiv", "223"), (vec![1, 1], 3)));
        // an item number that is over gives way to the one that is online
        let mut old = db.ebay_product(id).unwrap().unwrap();
        old.listing_id = "221".into();
        db.save_ebay_state(&old).unwrap();
        refresh_all(&db).await.unwrap();
        assert_eq!(state(), is("aktiv", "223"));

        // ended on eBay, noticed while saving or before: no new listing without the owner's word
        let end = || shop.lock().unwrap().offers.values_mut().for_each(|o| o.listing = None);
        for noticed in [false, true] {
            end();
            if noticed {
                refresh_all(&db).await.unwrap();
                assert_eq!(state().0, "beendet");
            }
            variants("Farbe", &[(Some(v[0].id), "Rot", 2), (Some(v[1].id), "Blau", 1)]);
            save(true, false);
            let n = shop.lock().unwrap().listings;
            sync(&db, id).await.unwrap();
            refresh_all(&db).await.unwrap();
            assert_eq!((state().0.as_str(), online()), ("beendet", (vec![], n)));
            save(true, true);
            sync(&db, id).await.unwrap();
            assert_eq!((state().0.as_str(), online()), ("aktiv", (vec![2, 1], n + 1)));
        }

        // a variant with a picture of its own goes: eBay holds on to the picture, the listing stays
        let pics: Vec<i64> = (0..3).map(|i| db.add_product_image(id, &format!("{i}.jpg"), "", format!("GIF89a {i}").as_bytes()).unwrap()).collect();
        let pictured = |list: &[(Option<i64>, &str, usize)]| {
            let one = |v: &(Option<i64>, &str, usize)| crate::variants::VariantInput { id: v.0, values: vec![v.1.into()], price: 7.87, stock: Some(1), image_id: Some(pics[v.2]), ..Default::default() };
            db.set_variants(id, &crate::variants::VariantsInput { attrs: "Farbe".into(), variants: list.iter().map(one).collect() }).unwrap()
        };
        let listing = state().1;
        for stubborn in [false, true] {
            let v = pictured(&[(Some(v[0].id), "Rot", 0), (None, "Grün", 1)]);
            sync(&db, id).await.unwrap();
            assert_eq!((state(), online().0), (is("aktiv", &listing), vec![1, 1]));
            shop.lock().unwrap().stubborn = stubborn;
            pictured(&[(Some(v[0].id), "Rot", 0)]);
            sync(&db, id).await.unwrap();
            assert_eq!((state(), online().0), (is("aktiv", &listing), vec![1]), "the green one can't be bought any more");
            assert_eq!(shop.lock().unwrap().group["variesBy"]["specifications"][0]["values"][0], "Rot");
            // the same with another name
            pictured(&[(Some(v[0].id), "Dunkelrot", 0)]);
            sync(&db, id).await.unwrap();
            assert_eq!((state(), online().0), (is("aktiv", &listing), vec![1]));
            {
                let mut s = shop.lock().unwrap();
                (s.stubborn, s.pictured) = (false, vec![]);
            }
        }
        // the listing has the pictures of a value that is gone already: the next save mends it
        {
            let mut s = shop.lock().unwrap();
            (s.late, s.pictured) = (true, vec!["Danfoss RAV".into()]);
        }
        pictured(&[(Some(v[0].id), "Dunkelrot", 0), (None, "Gelb", 2)]);
        sync(&db, id).await.unwrap();
        assert_eq!((state(), online().0), (is("aktiv", &listing), vec![1, 1]));
        assert_eq!(shop.lock().unwrap().pictured, ["Dunkelrot", "Gelb"]);
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// eBay refuses new names for variants that are online, seen on a real listing (25013).
    #[tokio::test]
    async fn a_renamed_variant_stays_in_the_listing() {
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let (shop, db) = mock_shop().await;
        let id = db.create_product(&ProductInput { name: "Adapter".into(), price: 5.0, ..Default::default() }).unwrap();
        db.add_product_image(id, "a.jpg", "", b"GIF89a a").unwrap();
        let save = |attrs: &str, list: &[(Option<i64>, &[&str], i64)]| {
            let one = |v: &(Option<i64>, &[&str], i64)| {
                let stock = (v.2 == 1).then_some(8);
                crate::variants::VariantInput { id: v.0, values: v.1.iter().map(|x| x.to_string()).collect(), stock, base: (v.2 > 1).then_some(0), pieces: v.2, ..Default::default() }
            };
            db.set_variants(id, &crate::variants::VariantsInput { attrs: attrs.into(), variants: list.iter().map(one).collect() }).unwrap()
        };
        let choices = || { let mut c = shop.lock().unwrap().choices(); c.sort(); c };
        let v = save("Ventiltyp", &[(None, &["RAVL SET"], 1), (None, &["RAV"], 1), (None, &["RAVL SET, 4 Stück"], 4)]);
        let (a, b, c) = (Some(v[0].id), Some(v[1].id), Some(v[2].id));
        db.set_ebay_product(id, &EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        sync(&db, id).await.unwrap();

        // an earlier version has sent the new name for the old variant already
        let sku = v[0].sku();
        shop.lock().unwrap().items.get_mut(&sku).unwrap()["product"]["aspects"]["Ventiltyp"] = json!(["RAVL"]);
        save("Ventiltyp", &[(a, &["RAVL"], 1), (b, &["RAV"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAV", "RAVL", "RAVL SET, 4 Stück"]);
        assert!(!shop.lock().unwrap().items.contains_key(&sku));
        assert_eq!(db.variant(v[0].id).unwrap().unwrap().ebay_sku(), format!("{sku}-R1"));
        refresh_all(&db).await.unwrap();
        assert_eq!(db.variant(v[0].id).unwrap().unwrap().stock, 8);

        // another order: eBay gets it, and the variants stay the same there
        let offers = || shop.lock().unwrap().offers.keys().cloned().collect::<Vec<_>>();
        let before = offers();
        save("Ventiltyp", &[(a, &["RAVL"], 1), (c, &["RAVL SET, 4 Stück"], 4), (b, &["RAV"], 1)]);
        sync(&db, id).await.unwrap();
        assert_eq!(offers(), before);
        let order = ["RAVL", "RAVL SET, 4 Stück", "RAV"];
        assert_eq!(shop.lock().unwrap().group["variesBy"]["specifications"][0]["values"], json!(order));
        assert_eq!(db.variant_choices(id), [order]);
        // one does not fit the listing and blocks it: it comes in anew, whatever Layra changes
        shop.lock().unwrap().broken = Some(v[2].sku());
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAV", "RAVL", "RAVL SET, 4 Stück"]);
        assert_eq!(db.variant(v[2].id).unwrap().unwrap().ebay_sku(), format!("{}-R1", v[2].sku()));
        assert_eq!(db.ebay_product(id).unwrap().unwrap().error, "");
        // the same with a rename on top
        shop.lock().unwrap().broken = Some(v[1].sku());
        save("Ventiltyp", &[(a, &["RAVL 26"], 1), (b, &["RAV"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAV", "RAVL 26", "RAVL SET, 4 Stück"]);

        // only the case, two that swap their names, and the one of a variant that goes
        save("Ventiltyp", &[(a, &["Ravl"], 1), (b, &["RAV"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAV", "RAVL SET, 4 Stück", "Ravl"]);
        save("Ventiltyp", &[(a, &["RAV"], 1), (b, &["Ravl"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAV", "RAVL SET, 4 Stück", "Ravl"]);
        save("Ventiltyp", &[(a, &["Ravl"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(choices(), ["RAVL SET, 4 Stück", "Ravl"]);

        // all in the way of each other: refused, and nothing has happened
        save("Ventiltyp", &[(a, &["RAVL SET, 4 Stück"], 1), (c, &["Ravl"], 4)]);
        assert!(sync(&db, id).await.unwrap_err().contains("zuerst ganz andere Namen"));
        assert_eq!(choices(), ["RAVL SET, 4 Stück", "Ravl"]);
        save("Ventiltyp", &[(a, &["Ravl"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!(db.ebay_product(id).unwrap().unwrap().error, "");

        // no second name: the listing goes on with the old one, its stock too
        shop.lock().unwrap().fixed_names = true;
        save("Ventiltyp, Stückzahl", &[(a, &["Ravl", "1 Stück"], 1), (c, &["Ravl", "4 Stück"], 4)]);
        let e = sync(&db, id).await.unwrap_err();
        assert!(e.contains("wieder „Ventiltyp“ ein") && e.contains("25013"), "{e}");
        assert_eq!(choices(), ["RAVL SET, 4 Stück", "Ravl"]);
        assert!(shop.lock().unwrap().items.values().all(|i| i["product"]["aspects"].get("Stückzahl").is_none()));
        let n = shop.lock().unwrap().changes;
        refresh_all(&db).await.unwrap();
        assert_eq!(shop.lock().unwrap().changes, n, "not again every ten minutes");
        save("Ventiltyp", &[(a, &["Ravl"], 1), (c, &["RAVL SET, 4 Stück"], 4)]);
        sync(&db, id).await.unwrap();
        assert_eq!((choices().len(), shop.lock().unwrap().listings), (2, 1));

        // two names become one: in the running listing if eBay takes it, and only if the owner agrees in a new one
        let two = || save("Ventiltyp, Farbe", &[(a, &["Ravl", "Rot"], 1), (c, &["Ravl", "Blau"], 1)]);
        let one = || save("Ausführung", &[(a, &["Ravl, Rot"], 1), (c, &["Ravl, Blau"], 1)]);
        shop.lock().unwrap().fixed_names = false;
        two();
        sync(&db, id).await.unwrap();
        one();
        sync(&db, id).await.unwrap();
        assert_eq!((choices(), shop.lock().unwrap().listings), (vec!["Ravl, Blau".to_string(), "Ravl, Rot".into()], 1));
        two();
        sync(&db, id).await.unwrap();
        shop.lock().unwrap().fixed_names = true;
        one();
        assert!(sync(&db, id).await.unwrap_err().starts_with(NAMES_REFUSED));
        assert_eq!((choices().len(), shop.lock().unwrap().listings), (2, 1));
        let sold = db.variant(v[0].id).unwrap().unwrap();
        db.save_variant_ebay(sold.id, &sold.offer_id, 3).unwrap();
        db.allow_ebay_restart(id, true).unwrap();
        sync(&db, id).await.unwrap();
        let mut now = choices();
        now.sort();
        assert_eq!((now, shop.lock().unwrap().listings), (vec!["Ravl, Blau".to_string(), "Ravl, Rot".into()], 2));
        assert_eq!(db.variant(v[0].id).unwrap().unwrap().sold, 0, "the new listing has sold nothing yet");
        let n = shop.lock().unwrap().changes;
        refresh_all(&db).await.unwrap();
        assert_eq!((shop.lock().unwrap().changes, db.ebay_restart_allowed(id).unwrap()), (n, false));
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// Against a mock eBay: an article gets variants → its single listing ends and one
    /// listing with a choice is published; sales come back per variant; removing all
    /// variants makes it a single listing again.
    #[tokio::test]
    async fn variants_become_one_listing_with_a_choice() {
        use axum::http::{Method, Uri};
        use std::sync::{Arc, Mutex};
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        // offer id → (availableQuantity, soldQuantity) eBay reports
        let state: Arc<Mutex<std::collections::HashMap<String, (i64, i64)>>> = Arc::default();
        let (l, st) = (log.clone(), state.clone());
        let app = axum::Router::new().fallback(move |m: Method, u: Uri, body: String| {
            let (l, st) = (l.clone(), st.clone());
            async move {
                let path = u.path().to_string();
                let n = {
                    let mut l = l.lock().unwrap();
                    l.push(format!("{m} {path} {body}"));
                    l.len()
                };
                let ok = |v: Value| (axum::http::StatusCode::OK, axum::Json(v));
                if path == "/identity/v1/oauth2/token" {
                    return ok(json!({ "access_token": "tok", "expires_in": 7200 }));
                }
                if path.ends_with("create_image_from_file") {
                    return ok(json!({ "imageUrl": format!("https://i.ebayimg.com/{n}") }));
                }
                if m == Method::POST && path == "/sell/inventory/v1/offer" {
                    return ok(json!({ "offerId": format!("O{n}") }));
                }
                if m == Method::GET && path == "/sell/inventory/v1/offer" {
                    return ok(json!({ "offers": [] }));
                }
                if m == Method::GET && path.starts_with("/sell/inventory/v1/offer/") {
                    let id = path.rsplit('/').next().unwrap().to_string();
                    let (a, sold) = st.lock().unwrap().get(&id).copied().unwrap_or((0, 0));
                    return ok(json!({ "availableQuantity": a, "pricingSummary": { "price": { "value": "9.00" } }, "listing": { "soldQuantity": sold, "listingStatus": "ACTIVE" } }));
                }
                if path.ends_with("/publish") {
                    return ok(json!({ "listingId": "111" }));
                }
                if path.ends_with("publish_by_inventory_item_group") {
                    return ok(json!({ "listingId": "222" }));
                }
                ok(json!({}))
            }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", lis.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        std::env::set_var("LAYRA_EBAY_API", &url);
        crate::ebay::clear_token_for_tests();

        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(2), ..Default::default() }).unwrap();
        let img_red = db.add_product_image(id, "rot.jpg", "", b"GIF89a rot").unwrap();
        let img_blue = db.add_product_image(id, "blau.jpg", "", b"GIF89a blau").unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, aspects: "Farbe: Bunt\nMaterial: PLA".into(), ..Default::default() }).unwrap();
        let e = sync(&db, id).await.unwrap();
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str()), ("aktiv", "111", ""));
        let single_offer = e.offer_id.clone();

        let input = crate::variants::VariantsInput {
            attrs: "Farbe".into(),
            variants: vec![
                crate::variants::VariantInput { values: vec!["Rot".into()], stock: Some(3), image_id: Some(img_red), ..Default::default() },
                crate::variants::VariantInput { values: vec!["Blau".into()], price: 11.5, stock: Some(1), image_id: Some(img_blue), ..Default::default() },
            ],
        };
        let vs = db.set_variants(id, &input).unwrap();
        db.allow_ebay_restart(id, true).unwrap();
        log.lock().unwrap().clear();
        let e = sync(&db, id).await.unwrap();
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str(), e.quantity), ("aktiv", "222", format!("LAYRA-G{id}").as_str(), 4));
        let calls = log.lock().unwrap().clone();
        let at = |p: &str| calls.iter().position(|c| c.starts_with(p)).unwrap_or_else(|| panic!("{p} missing in {calls:#?}"));
        // the single listing ends before the listing with a choice goes up
        assert!(at(&format!("POST /sell/inventory/v1/offer/{single_offer}/withdraw")) < at("POST /sell/inventory/v1/offer/publish_by_inventory_item_group"));
        assert!(calls.iter().any(|c| c.starts_with(&format!("DELETE /sell/inventory/v1/inventory_item/LAYRA-P{id} "))));
        let red_item = &calls[at(&format!("PUT /sell/inventory/v1/inventory_item/{}", vs[0].sku()))];
        let body: Value = serde_json::from_str(red_item.splitn(3, ' ').nth(2).unwrap()).unwrap();
        assert_eq!(body["product"]["aspects"]["Farbe"], json!(["Rot"]));
        assert_eq!(body["availability"]["shipToLocationAvailability"]["quantity"], json!(3));
        let group = &calls[at(&format!("PUT /sell/inventory/v1/inventory_item_group/LAYRA-G{id}"))];
        let g: Value = serde_json::from_str(group.splitn(3, ' ').nth(2).unwrap()).unwrap();
        assert_eq!(g["variantSKUs"], json!([vs[0].sku(), vs[1].sku()]));
        assert_eq!(g["variesBy"]["specifications"], json!([{ "name": "Farbe", "values": ["Rot", "Blau"] }]));
        assert_eq!(g["variesBy"]["aspectsImageVariesBy"], json!(["Farbe"]));
        assert!(g["aspects"].get("Farbe").is_none() && g["aspects"]["Material"] == json!(["PLA"]));
        assert!(calls.iter().any(|c| c.starts_with("POST /sell/inventory/v1/offer ") && c.contains("\"11.50\"")), "Blau has its own price");
        let vs = db.variants(id).unwrap();
        assert!(vs.iter().all(|v| !v.offer_id.is_empty()));

        // two red ones sold on eBay
        state.lock().unwrap().insert(vs[0].offer_id.clone(), (1, 2));
        state.lock().unwrap().insert(vs[1].offer_id.clone(), (1, 0));
        assert_eq!(refresh_all(&db).await.unwrap(), 1);
        let vs = db.variants(id).unwrap();
        assert_eq!((vs[0].stock, vs[0].sold, vs[1].stock), (1, 2, 1));
        assert_eq!(product(&db, id).unwrap().stock, 2);
        let e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!((e.quantity, e.sold), (2, 2));
        assert_eq!(db.stock_moves(Some(id), 1).unwrap()[0].reason, "ebay");

        // a changed variant set publishes again; the removed variant's offer goes
        let blue = vs[1].clone();
        let input = crate::variants::VariantsInput {
            attrs: "Farbe".into(),
            variants: vec![crate::variants::VariantInput { id: Some(vs[0].id), values: vec!["Rot".into()], stock: Some(1), ..Default::default() }],
        };
        db.set_variants(id, &input).unwrap();
        log.lock().unwrap().clear();
        sync(&db, id).await.unwrap();
        let calls = log.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.starts_with(&format!("DELETE /sell/inventory/v1/offer/{} ", blue.offer_id))), "{calls:#?}");
        assert!(!calls.iter().any(|c| c.contains("publish_by_inventory_item_group")), "no new offer, the listing stays");

        // no variants any more: back to a single listing
        db.set_variants(id, &crate::variants::VariantsInput::default()).unwrap();
        db.set_product_stock(id, 2, &crate::inventory::Move::new("manuell")).unwrap();
        db.allow_ebay_restart(id, true).unwrap();
        log.lock().unwrap().clear();
        let e = sync(&db, id).await.unwrap();
        let calls = log.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.starts_with("POST /sell/inventory/v1/offer/withdraw_by_inventory_item_group")));
        assert!(calls.iter().any(|c| c.starts_with(&format!("DELETE /sell/inventory/v1/inventory_item_group/LAYRA-G{id}"))));
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str()), ("aktiv", "111", ""));
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
