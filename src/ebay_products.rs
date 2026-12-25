//! Catalog articles (Artikel) on eBay: an article marked "bei eBay anbieten" becomes a
//! fixed-price listing with its stock, pictures, description and item specifics. Every change in
//! Layra (price, text, stock, pictures, archiving) is pushed to eBay; a sale on eBay lowers the
//! stock, which Layra reads back.

use crate::db::{now, Db, DbResult};
use crate::ebay::{aspects_from, html, Api, LOCATION_KEY};
use crate::orders::Product;
use crate::sql::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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

/// What the user sets for an article on eBay.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct EbayProductInput {
    pub enabled: bool,
    /// Sets the article's stock too; None keeps it.
    pub quantity: Option<i64>,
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
    /// "", "aktiv", "beendet", "ausverkauft" or "fehler".
    pub status: String,
    pub error: String,
    pub price: f64,
    /// Sold on eBay so far (read back from eBay).
    pub sold: i64,
    pub synced: String,
    /// Set while the article is on eBay as a listing with variants (inventory item group).
    pub group_key: String,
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

const COLS: &str = "product_id, enabled, quantity, title, description, category_id, aspects, sku, offer_id, listing_id, url, status, error, price, sold, synced, group_key";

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
        self.c()
            .execute(
                "INSERT INTO ebay_products (product_id, enabled, quantity, title, description, category_id, aspects)
                 VALUES (?1, ?2, COALESCE(?3, (SELECT stock FROM products WHERE id = ?1), 0), ?4, ?5, ?6, ?7)
                 ON CONFLICT(product_id) DO UPDATE SET enabled = excluded.enabled, quantity = excluded.quantity, title = excluded.title,
                   description = excluded.description, category_id = excluded.category_id, aspects = excluded.aspects",
                params![product_id, e.enabled as i64, e.quantity, e.title.trim(), e.description.trim(), e.category_id.trim(), e.aspects.trim()],
            )
            .map_err(err)?;
        if let Some(n) = e.quantity {
            self.set_product_stock(product_id, n, &crate::inventory::Move::new("korrektur"))?;
        }
        Ok(())
    }

    fn save_ebay_state(&self, e: &EbayProduct) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE ebay_products SET quantity = ?2, sku = ?3, offer_id = ?4, listing_id = ?5, url = ?6, status = ?7, error = ?8,
                   price = ?9, sold = ?10, synced = ?11, group_key = ?12 WHERE product_id = ?1",
                params![e.product_id, e.quantity, e.sku, e.offer_id, e.listing_id, e.url, e.status, e.error, e.price, e.sold, e.synced, e.group_key],
            )
            .map_err(err)?;
        // the eBay quantity is the article's stock
        self.set_product_stock(e.product_id, e.quantity.max(0), &crate::inventory::Move::new("ebay"))?;
        Ok(())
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
        Ok(())
    }

    pub fn product_model(&self, product_id: i64) -> DbResult<Option<ProductModel>> {
        self.c()
            .query_row(
                "SELECT name, length(data), created, library_id, with_photos FROM product_models WHERE product_id = ?1",
                params![product_id],
                |r| {
                    Ok(ProductModel {
                        name: r.get(0)?,
                        size: r.get(1)?,
                        created: r.get(2)?,
                        library_id: r.get(3)?,
                        with_photos: r.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
            .map_err(err)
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

    pub(crate) fn set_model_url(&self, product_id: i64, url: &str) -> DbResult<()> {
        self.c().execute("UPDATE product_models SET eps_url = ?2 WHERE product_id = ?1", params![product_id, url]).map_err(err)?;
        Ok(())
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
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, product_id, name, content_type, length(data) FROM product_images WHERE product_id = ?1 ORDER BY position, id")
            .map_err(err)?;
        let rows = st
            .query_map(params![product_id], |r| {
                Ok(ProductImage { id: r.get(0)?, product_id: r.get(1)?, name: r.get(2)?, content_type: r.get(3)?, size: r.get(4)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn add_product_image(&self, product_id: i64, name: &str, content_type: &str, data: &[u8]) -> DbResult<i64> {
        let Some(kind) = crate::ebay::picture_type(data).filter(|_| crate::ebay::is_image(name, content_type)) else {
            return Err(format!("{name} ist kein Bild (JPG, PNG, WebP)"));
        };
        if self.product_images(product_id)?.len() >= 12 {
            return Err("Höchstens 12 Bilder pro Artikel".into());
        }
        let c = self.c();
        c.execute(
            "INSERT INTO product_images (product_id, name, content_type, data, created, position)
             VALUES (?1, ?2, ?3, ?4, ?5, (SELECT COALESCE(MAX(position), 0) + 1 FROM product_images WHERE product_id = ?1))",
            params![product_id, name, kind, data, now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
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

    fn set_image_url(&self, id: i64, url: &str) -> DbResult<()> {
        self.c().execute("UPDATE product_images SET eps_url = ?2 WHERE id = ?1", params![id, url]).map_err(err)?;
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
        let name = url.rsplit('/').next().unwrap_or("bild.jpg").to_string();
        let c = self.c();
        c.execute(
            "INSERT INTO product_images (product_id, name, content_type, data, created, eps_url, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT COALESCE(MAX(position), 0) + 1 FROM product_images WHERE product_id = ?1))",
            params![product_id, name, content_type, data, now(), url],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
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
    db.products()?.into_iter().find(|p| p.id == id).ok_or_else(|| "Artikel nicht gefunden".to_string())
}

/// Title, HTML description and item specifics of an article.
pub fn texts(db: &Db, p: &Product, e: &EbayProduct) -> (String, String, Value) {
    let s = db.ebay_settings();
    let title: String = if e.title.trim().is_empty() { p.name.trim().to_string() } else { e.title.trim().to_string() };
    let title: String = title.chars().take(80).collect();
    let text = if e.description.trim().is_empty() { p.description.trim() } else { e.description.trim() };
    let mut d = paragraphs_html(text);
    if d.is_empty() {
        d = format!("<p>{}</p>", html(&title));
    }
    let c = db.company();
    if c.small_business {
        d += "<p>Gemäß § 19 UStG wird keine Umsatzsteuer berechnet.</p>";
    }
    if !c.name.is_empty() {
        d += &format!("<p>{}</p>", html(&c.name));
    }
    let mut aspects = aspects_from(&s.aspects);
    if let (Some(a), Value::Object(extra)) = (aspects.as_object_mut(), aspects_from(&e.aspects)) {
        a.extend(extra);
    }
    (title, d, aspects)
}

/// Description text → HTML: blank line = new paragraph, "## " = heading, "- " = list item.
pub fn paragraphs_html(text: &str) -> String {
    let mut d = String::new();
    for para in text.replace('\r', "").split("\n\n").filter(|x| !x.trim().is_empty()) {
        let mut lines: Vec<String> = Vec::new();
        let mut items: Vec<String> = Vec::new();
        let flush_p = |d: &mut String, lines: &mut Vec<String>| {
            if !lines.is_empty() {
                *d += &format!("<p>{}</p>", lines.join("<br>"));
                lines.clear();
            }
        };
        let flush_ul = |d: &mut String, items: &mut Vec<String>| {
            if !items.is_empty() {
                *d += &format!("<ul>{}</ul>", items.iter().map(|i| format!("<li>{i}</li>")).collect::<String>());
                items.clear();
            }
        };
        for line in para.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(h) = line.strip_prefix("## ") {
                flush_p(&mut d, &mut lines);
                flush_ul(&mut d, &mut items);
                d += &format!("<h3>{}</h3>", html(h.trim()));
            } else if let Some(i) = line.strip_prefix("- ").or_else(|| line.strip_prefix("• ")) {
                flush_p(&mut d, &mut lines);
                items.push(html(i.trim()));
            } else {
                flush_ul(&mut d, &mut items);
                lines.push(html(line));
            }
        }
        flush_p(&mut d, &mut lines);
        flush_ul(&mut d, &mut items);
    }
    d
}

/// Brings eBay in line with the article: list, update or end the listing.
/// Errors are stored with the article and returned.
pub async fn sync(db: &Db, product_id: i64) -> DbResult<EbayProduct> {
    // one sync at a time: two at once (double click, save + stock change) would both create
    // an offer, and the slower one would overwrite the state the other stored
    static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = SYNC.lock().await;
    let Some(mut e) = db.ebay_product(product_id)? else { return Err("Der Artikel ist nicht für eBay eingerichtet".into()) };
    let r = sync_inner(db, product_id, &mut e).await;
    e.synced = now();
    match &r {
        Ok(()) => e.error.clear(),
        Err(msg) => {
            e.error = msg.clone();
            if e.status != "aktiv" {
                e.status = "fehler".into();
            }
        }
    }
    db.save_ebay_state(&e)?;
    r.map(|_| e)
}

async fn sync_inner(db: &Db, product_id: i64, e: &mut EbayProduct) -> DbResult<()> {
    let p = product(db, product_id)?;
    let variants = db.variants(product_id)?;
    let want = e.enabled && !p.archived && e.quantity > 0;
    if !want {
        // nothing on eBay, or end what is there
        if e.status == "aktiv" && (!e.offer_id.is_empty() || !e.group_key.is_empty()) {
            let api = Api::new(db).await?;
            end_listing(&api, e).await?;
            tracing::info!("eBay: Artikel {} beendet", p.name);
        }
        if e.status == "aktiv" || e.status == "fehler" {
            e.status = if e.enabled && e.quantity == 0 && !p.archived { "ausverkauft" } else { "beendet" }.into();
        }
        return Ok(());
    }
    let s = db.ebay_settings();
    let has_method = db.product_shipping(product_id).and_then(|id| db.shipping_method(id).ok().flatten()).is_some();
    let mut missing: Vec<&str> = s
        .missing()
        .into_iter()
        .filter(|m| !m.starts_with("Kategorie") || e.category_id.is_empty())
        .filter(|m| !(has_method && *m == crate::ebay::NO_SHIPPING_POLICY))
        .collect();
    if variants.is_empty() && p.price <= 0.0 || variants.iter().any(|v| v.price_or(p.price) <= 0.0) {
        missing.push("Preis über 0 €");
    }
    if !missing.is_empty() {
        return Err(format!("Für eBay fehlt noch: {}", missing.join(", ")));
    }
    let fulfillment = crate::shipping::policy_for_product(db, product_id).await?;
    let api = Api::new(db).await?;
    api.ensure_location().await?;
    // a listing with variants and a single listing can't share the article: switch
    if !variants.is_empty() && e.group_key.is_empty() {
        drop_single(db, &api, e).await?;
        e.group_key = format!("LAYRA-G{product_id}");
    } else if variants.is_empty() && !e.group_key.is_empty() {
        drop_group(db, &api, e).await?;
    }
    if e.sku.is_empty() {
        e.sku = format!("LAYRA-P{product_id}");
    }

    let mut images = Vec::new();
    // picture id → eBay URL (for the pictures of the variants)
    let mut image_urls = std::collections::HashMap::new();
    for img in db.product_images(product_id)? {
        if let Some((img, data, url)) = db.product_image(img.id)? {
            let url = if url.is_empty() {
                let u = api.upload_image(&img.name, &img.content_type, data).await?;
                db.set_image_url(img.id, &u)?;
                u
            } else {
                url
            };
            image_urls.insert(img.id, url.clone());
            images.push(url);
        }
    }
    // no pictures of its own (or chosen to go next to them): the preview of its 3D model, else the logo
    if images.is_empty() || db.product_model(product_id)?.is_some_and(|m| m.with_photos) {
        if let Some((png, url)) = db.product_model_preview(product_id)? {
            let url = if url.is_empty() {
                let u = api.upload_image("vorschau.png", "image/png", png).await?;
                db.set_model_url(product_id, &u)?;
                u
            } else {
                url
            };
            images.push(url);
        }
    }
    if images.is_empty() {
        let logo = db.logo().ok_or("eBay braucht mindestens ein Bild: lade Fotos oder ein 3D-Modell beim Artikel hoch oder hinterlege ein Logo")?;
        images.push(api.upload_image("logo.png", "image/png", logo).await?);
    }

    let (title, description, aspects) = texts(db, &p, e);
    if !variants.is_empty() {
        let listing = Listing { title, description, aspects, images, image_urls, fulfillment };
        return sync_group(db, &api, &p, e, &variants, listing).await;
    }
    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item/{}", e.sku),
        &json!({
            "availability": { "shipToLocationAvailability": { "quantity": e.quantity } },
            "condition": "NEW",
            "product": { "title": title, "description": description, "aspects": aspects, "imageUrls": images },
        }),
    )
    .await?;
    let category = if e.category_id.trim().is_empty() { s.category_id.trim() } else { e.category_id.trim() };
    let offer = json!({
        "sku": e.sku,
        "marketplaceId": s.marketplace,
        "format": "FIXED_PRICE",
        "availableQuantity": e.quantity,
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
    if e.offer_id.is_empty() {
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
                }
            }
        }
    }
    if e.offer_id.is_empty() {
        let v = api.send(reqwest::Method::POST, "/sell/inventory/v1/offer", &offer).await?;
        e.offer_id = v.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string();
    } else {
        // a published offer is updated live on eBay
        api.send(reqwest::Method::PUT, &format!("/sell/inventory/v1/offer/{}", e.offer_id), &offer).await?;
    }
    if e.status != "aktiv" {
        let v = api.send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/publish", e.offer_id), &json!({})).await?;
        e.listing_id = v.get("listingId").and_then(Value::as_str).unwrap_or(&e.listing_id).to_string();
        e.url = s.item_url(&e.listing_id);
        tracing::info!("eBay: Artikel {} eingestellt als {}", p.name, e.listing_id);
    }
    e.status = "aktiv".into();
    e.price = p.price;
    db.set_pushed(
        product_id,
        &json!({ "title": title, "description": description, "images": images, "price": p.price, "quantity": e.quantity }),
    )?;
    Ok(())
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

/// Ends the listing of an article on eBay (single offer or listing with variants).
async fn end_listing(api: &Api, e: &EbayProduct) -> DbResult<()> {
    if !e.group_key.is_empty() {
        api.send(
            reqwest::Method::POST,
            "/sell/inventory/v1/offer/withdraw_by_inventory_item_group",
            &json!({ "inventoryItemGroupKey": e.group_key, "marketplaceId": api.s.marketplace }),
        )
        .await?;
    } else if !e.offer_id.is_empty() {
        api.send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/withdraw", e.offer_id), &json!({})).await?;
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
        tracing::info!("eBay: Artikel {} hat jetzt Varianten, Einzelangebot beendet", e.product_id);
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
    tracing::info!("eBay: Artikel {} hat keine Varianten mehr, Angebot mit Auswahl beendet", e.product_id);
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
    images: Vec<String>,
    image_urls: std::collections::HashMap<i64, String>,
    fulfillment: String,
}

/// The values of every variation name, in the order of the variants.
fn specifications(attrs: &[String], variants: &[crate::variants::Variant]) -> Value {
    let specs: Vec<Value> = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let mut values: Vec<&str> = Vec::new();
            for v in variants {
                if let Some(x) = v.values.get(i) {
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

/// An article with variants on eBay: one inventory item and offer per variant, held together
/// by an inventory item group, published as one listing with a choice.
async fn sync_group(db: &Db, api: &Api, p: &Product, e: &mut EbayProduct, variants: &[crate::variants::Variant], l: Listing) -> DbResult<()> {
    let s = &api.s;
    let attrs = db.variant_attrs(p.id);
    let mut base = l.aspects.clone();
    if let Some(b) = base.as_object_mut() {
        // what varies is set per variant
        b.retain(|k, _| !attrs.iter().any(|a| a.eq_ignore_ascii_case(k)));
    }
    let category = if e.category_id.trim().is_empty() { s.category_id.trim().to_string() } else { e.category_id.trim().to_string() };
    let old = db.pushed(p.id);
    let mut skus = Vec::new();
    let mut pushed_variants = serde_json::Map::new();
    let mut new_offer = false;
    for v in variants {
        let sku = v.sku();
        let mut aspects = base.clone();
        for (a, val) in attrs.iter().zip(&v.values) {
            aspects[a.as_str()] = json!([val]);
        }
        // its own picture first, then the article's
        let mut images: Vec<String> = v.image_id.and_then(|i| l.image_urls.get(&i).cloned()).into_iter().collect();
        images.extend(l.images.iter().filter(|u| !images.contains(u)).cloned().collect::<Vec<_>>());
        images.truncate(12);
        api.send(
            reqwest::Method::PUT,
            &format!("/sell/inventory/v1/inventory_item/{sku}"),
            &json!({
                "availability": { "shipToLocationAvailability": { "quantity": v.stock } },
                "condition": "NEW",
                "product": { "title": l.title, "description": l.description, "aspects": aspects, "imageUrls": images },
            }),
        )
        .await?;
        let price = v.price_or(p.price);
        let offer = json!({
            "sku": sku,
            "marketplaceId": s.marketplace,
            "format": "FIXED_PRICE",
            "availableQuantity": v.stock,
            "categoryId": category,
            "listingDescription": l.description,
            "listingDuration": "GTC",
            "listingPolicies": {
                "paymentPolicyId": s.payment_policy,
                "returnPolicyId": s.return_policy,
                "fulfillmentPolicyId": l.fulfillment,
            },
            "merchantLocationKey": LOCATION_KEY,
            "pricingSummary": { "price": { "value": format!("{price:.2}"), "currency": "EUR" } },
        });
        let mut offer_id = v.offer_id.clone();
        if offer_id.is_empty() {
            if let Ok(found) = api.get(&format!("/sell/inventory/v1/offer?sku={sku}&marketplace_id={}", s.marketplace)).await {
                if let Some(f) = existing_offer(&found, &s.marketplace) {
                    offer_id = f.offer_id;
                }
            }
        }
        if offer_id.is_empty() {
            let r = api.send(reqwest::Method::POST, "/sell/inventory/v1/offer", &offer).await?;
            offer_id = r.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string();
            new_offer = true;
        } else {
            api.send(reqwest::Method::PUT, &format!("/sell/inventory/v1/offer/{offer_id}"), &offer).await?;
        }
        db.save_variant_ebay(v.id, &offer_id, v.sold)?;
        pushed_variants.insert(sku.clone(), json!({ "offer": offer_id, "price": price, "quantity": v.stock }));
        skus.push(sku);
    }
    let mut varies = json!({ "specifications": specifications(&attrs, variants) });
    // pictures per value of the first name, when every variant has its own
    if variants.iter().all(|v| v.image_id.is_some_and(|i| l.image_urls.contains_key(&i))) {
        varies["aspectsImageVariesBy"] = json!([attrs[0]]);
    }
    let mut group_images = l.images.clone();
    group_images.truncate(12);
    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key),
        &json!({
            "inventoryItemGroupKey": e.group_key,
            "title": l.title,
            "description": l.description,
            "imageUrls": group_images,
            "aspects": base,
            "variantSKUs": skus,
            "variesBy": varies,
        }),
    )
    .await?;
    // variants removed in Layra: their offer and item go
    if let Some(was) = old.get("variants").and_then(Value::as_object) {
        for (sku, info) in was.iter().filter(|(k, _)| !skus.contains(k)) {
            if let Some(o) = info.get("offer").and_then(Value::as_str) {
                delete_quiet(api, &format!("/sell/inventory/v1/offer/{o}")).await;
            }
            delete_quiet(api, &format!("/sell/inventory/v1/inventory_item/{sku}")).await;
        }
    }
    if e.status != "aktiv" || new_offer {
        let r = api
            .send(
                reqwest::Method::POST,
                "/sell/inventory/v1/offer/publish_by_inventory_item_group",
                &json!({ "inventoryItemGroupKey": e.group_key, "marketplaceId": s.marketplace }),
            )
            .await?;
        e.listing_id = r.get("listingId").and_then(Value::as_str).unwrap_or(&e.listing_id).to_string();
        e.url = s.item_url(&e.listing_id);
        tracing::info!("eBay: Artikel {} mit {} Varianten eingestellt als {}", p.name, variants.len(), e.listing_id);
    }
    e.offer_id.clear();
    e.status = "aktiv".into();
    e.price = p.price;
    db.set_pushed(
        p.id,
        &json!({ "title": l.title, "description": l.description, "images": l.images, "group": e.group_key, "variants": pushed_variants }),
    )?;
    Ok(())
}

/// Reads a listing with variants back from eBay: sales, stock and price per variant, title and
/// text of the listing. Returns whether anything changed in Layra.
async fn pull_group(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<bool> {
    let mut pushed = db.pushed(e.product_id);
    let mut changed = false;
    let mut ended = false;
    let before = (e.quantity, e.sold, e.status.clone());
    for v in db.variants(e.product_id)?.into_iter().filter(|v| !v.offer_id.is_empty()) {
        let o = api.get(&format!("/sell/inventory/v1/offer/{}", v.offer_id)).await?;
        let sold = o.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(v.sold);
        let mut qty = v.stock;
        if sold > v.sold {
            qty = (qty - (sold - v.sold)).max(0);
        }
        if let Some(a) = o.get("availableQuantity").and_then(Value::as_i64) {
            qty = a.max(0);
        }
        if qty != v.stock {
            db.set_variant_stock(v.id, qty, &crate::inventory::Move::new("ebay"))?;
            changed = true;
        }
        if sold != v.sold {
            db.save_variant_ebay(v.id, &v.offer_id, sold)?;
            changed = true;
        }
        ended |= o.pointer("/listing/listingStatus").and_then(Value::as_str) == Some("ENDED");
        let price = o.pointer("/pricingSummary/price/value").and_then(|x| x.as_str().and_then(|t| t.parse::<f64>().ok()).or(x.as_f64()));
        let key = format!("/variants/{}/price", v.sku());
        if let (Some(price), Some(was)) = (price, pushed.pointer(&key).and_then(Value::as_f64)) {
            if (price - was).abs() > 0.005 {
                tracing::info!("eBay: Preis von Variante {} ({}) auf eBay geändert: {was:.2} → {price:.2}", v.name(), v.sku());
                db.set_variant_price(v.id, price)?;
                if let Some(x) = pushed.pointer_mut(&key) {
                    *x = json!(price);
                }
                changed = true;
            }
        }
    }
    // title and text live in the group
    if !pushed.is_null() {
        let g = api.get(&format!("/sell/inventory/v1/inventory_item_group/{}", e.group_key)).await?;
        let mut title = e.title.clone();
        let mut description = e.description.clone();
        if let Some(t) = g.get("title").and_then(Value::as_str) {
            if pushed.get("title").and_then(Value::as_str).is_some_and(|was| was != t) {
                title = t.to_string();
                pushed["title"] = json!(t);
                changed = true;
            }
        }
        if let Some(h) = g.get("description").and_then(Value::as_str) {
            if pushed.get("description").and_then(Value::as_str).is_some_and(|was| was != h) {
                description = strip_footer(db, &html_to_text(h));
                pushed["description"] = json!(h);
                changed = true;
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
    e.quantity = vs.iter().map(|v| v.stock).sum();
    e.sold = vs.iter().map(|v| v.sold).sum();
    if e.quantity == 0 {
        e.status = "ausverkauft".into();
    } else if ended {
        e.status = "beendet".into();
    }
    if changed {
        db.set_pushed(e.product_id, &pushed)?;
    }
    if changed || before != (e.quantity, e.sold, e.status.clone()) {
        e.synced = now();
        db.save_ebay_state(e)?;
        return Ok(true);
    }
    Ok(false)
}

/// eBay HTML description → plain text as Layra keeps it (blank line = new paragraph).
fn html_to_text(h: &str) -> String {
    let mut t = h.replace("\r", "");
    for (a, b) in [("<br>", "\n"), ("<br/>", "\n"), ("<br />", "\n"), ("</p>", "\n\n"), ("</div>", "\n"), ("<li>", "- "), ("</li>", "\n"), ("</ul>", "\n"), ("<h3>", "\n\n## "), ("</h3>", "\n")] {
        t = t.replace(a, b).replace(&a.to_uppercase(), b);
    }
    let mut out = String::new();
    let mut tag = false;
    for ch in t.chars() {
        match ch {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if !tag => out.push(ch),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ");
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    lines.join("\n").split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// Keeps Layra and eBay in step: pushes articles whose last update failed again, then
/// reads every listing back. Sales and quantity always come from eBay; price, title, text and
/// pictures are taken over when they were changed on eBay since Layra last sent them.
pub async fn refresh_all(db: &Db) -> DbResult<usize> {
    let mut changed = 0;
    for e in db.ebay_products()?.into_iter().filter(|e| e.enabled && !e.error.is_empty()) {
        // a change in Layra that did not reach eBay (eBay down, token expired …)
        if sync(db, e.product_id).await.is_ok() {
            tracing::info!("eBay: Artikel {} nachträglich abgeglichen", e.product_id);
            changed += 1;
        }
    }
    let active: Vec<EbayProduct> = db
        .ebay_products()?
        .into_iter()
        .filter(|e| e.status == "aktiv" && (!e.offer_id.is_empty() || !e.group_key.is_empty()))
        .collect();
    if active.is_empty() {
        return Ok(changed);
    }
    let api = Api::new(db).await?;
    for mut e in active {
        let r = if e.group_key.is_empty() { pull_changes(db, &api, &mut e).await } else { pull_group(db, &api, &mut e).await };
        match r {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(msg) => tracing::warn!("eBay-Abgleich Artikel {}: {msg}", e.product_id),
        }
    }
    Ok(changed)
}

/// Reads one listing back from eBay. Returns whether anything changed in Layra.
async fn pull_changes(db: &Db, api: &Api, e: &mut EbayProduct) -> DbResult<bool> {
    let v = api.get(&format!("/sell/inventory/v1/offer/{}", e.offer_id)).await?;
    let mut pushed = db.pushed(e.product_id);
    let mut changed = false;

    // sales and quantity
    let sold = v.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(e.sold);
    let available = v.get("availableQuantity").and_then(Value::as_i64);
    let ended = v.pointer("/listing/listingStatus").and_then(Value::as_str) == Some("ENDED");
    let before = (e.quantity, e.sold, e.status.clone());
    if sold > e.sold {
        // every sale lowers the stock in Layra too
        e.quantity = (e.quantity - (sold - e.sold)).max(0);
        e.sold = sold;
    }
    if let Some(a) = available {
        e.quantity = a.max(0);
    }
    if e.quantity == 0 {
        e.status = "ausverkauft".into();
    } else if ended {
        e.status = "beendet".into();
    }

    // price changed on eBay
    let price = v.pointer("/pricingSummary/price/value").and_then(|x| x.as_str().and_then(|t| t.parse::<f64>().ok()).or(x.as_f64()));
    if let (Some(price), Some(was)) = (price, pushed.get("price").and_then(Value::as_f64)) {
        if (price - was).abs() > 0.005 {
            db.c().execute("UPDATE products SET price = ?2 WHERE id = ?1", params![e.product_id, price]).map_err(|x| x.to_string())?;
            tracing::info!("eBay: Preis von Artikel {} auf eBay geändert: {was:.2} → {price:.2}", e.product_id);
            e.price = price;
            pushed["price"] = json!(price);
            changed = true;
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
                changed = true;
            }
        }
        let html = v.get("listingDescription").and_then(Value::as_str).or(item.pointer("/product/description").and_then(Value::as_str));
        if let Some(h) = html {
            if pushed.get("description").and_then(Value::as_str).is_some_and(|was| was != h) {
                tracing::info!("eBay: Beschreibung von Artikel {} auf eBay geändert", e.product_id);
                description = strip_footer(db, &html_to_text(h));
                pushed["description"] = json!(h);
                changed = true;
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
            changed = true;
        }
    }

    if changed {
        db.set_pushed(e.product_id, &pushed)?;
    }
    if changed || before != (e.quantity, e.sold, e.status.clone()) {
        e.synced = now();
        db.save_ebay_state(e)?;
        return Ok(true);
    }
    Ok(false)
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
    fn headings_and_lists() {
        let t = "Ein Halter für <Kabel>.\nZweite Zeile\n\n## Eckdaten\n- Material: PLA\n- Farbe: Schwarz\n\n## Hinweise\nIm 3D-Druck gefertigt.";
        let h = paragraphs_html(t);
        assert_eq!(h, "<p>Ein Halter für &lt;Kabel&gt;.<br>Zweite Zeile</p><h3>Eckdaten</h3><ul><li>Material: PLA</li><li>Farbe: Schwarz</li></ul><h3>Hinweise</h3><p>Im 3D-Druck gefertigt.</p>");
        assert_eq!(html_to_text(&h), t);
    }

    #[test]
    fn product_texts_and_images() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Schlüsselanhänger".into(), description: "PLA\nWunschname".into(), price: 4.5, ..Default::default() }).unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, quantity: Some(5), aspects: "Farbe: Rot".into(), ..Default::default() }).unwrap();
        let e = db.ebay_product(id).unwrap().unwrap();
        let (title, desc, aspects) = texts(&db, &product(&db, id).unwrap(), &e);
        assert_eq!(title, "Schlüsselanhänger");
        assert!(desc.starts_with("<p>PLA<br>Wunschname</p>"));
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
        db.delete_ebay_product(id).unwrap();
        assert!(db.ebay_product(id).unwrap().is_none());
    }

    #[test]
    fn product_model_with_preview() {
        let db = Db::open_memory();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        assert!(db.set_product_model(id + 1, "x.stl", "model/stl", b"solid", b"png").is_err(), "unknown article");
        db.set_product_model(id, "vase.stl", "model/stl", b"solid a", b"png1").unwrap();
        db.set_model_url(id, "https://i.ebayimg.com/1").unwrap();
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
        // a sale on eBay lowers the stock
        let mut e = db.ebay_product(id).unwrap().unwrap();
        db.set_product_stock(id, 4, &crate::inventory::Move::new("manuell")).unwrap();
        e.quantity = 3;
        db.save_ebay_state(&e).unwrap();
        assert_eq!(product(&db, id).unwrap().stock, 3);
        // keeping the stock when the article is saved without one
        db.update_product(id, &ProductInput { name: "Vase".into(), price: 9.5, ..Default::default() }).unwrap();
        assert_eq!(product(&db, id).unwrap().stock, 3);
        assert!(db.set_product_stock(id, -1, &crate::inventory::Move::new("manuell")).is_err());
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
        assert_eq!(html_to_text("<p>PLA<br>Wunschname</p><p>Gr&ouml;&szlig;e &amp; Farbe</p>"), "PLA\nWunschname\n\nGr&ouml;&szlig;e & Farbe");
        assert_eq!(html_to_text("<div><b>Neu</b></div><ul><li>a</li><li>b</li></ul>"), "Neu\n- a\n- b");
        let db = Db::open_memory();
        assert_eq!(strip_footer(&db, "Text\n\nGemäß § 19 UStG wird keine Umsatzsteuer berechnet."), "Text");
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
                crate::variants::VariantInput { values: vec!["Rot".into()], stock: 3, image_id: Some(img_red), ..Default::default() },
                crate::variants::VariantInput { values: vec!["Blau".into()], price: 11.5, stock: 1, image_id: Some(img_blue), ..Default::default() },
            ],
        };
        let vs = db.set_variants(id, &input).unwrap();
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
            variants: vec![crate::variants::VariantInput { id: Some(vs[0].id), values: vec!["Rot".into()], stock: 1, ..Default::default() }],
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
        log.lock().unwrap().clear();
        let e = sync(&db, id).await.unwrap();
        let calls = log.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.starts_with("POST /sell/inventory/v1/offer/withdraw_by_inventory_item_group")));
        assert!(calls.iter().any(|c| c.starts_with(&format!("DELETE /sell/inventory/v1/inventory_item_group/LAYRA-G{id}"))));
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str()), ("aktiv", "111", ""));
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
