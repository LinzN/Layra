//! Catalog articles (Artikel) on eBay: an article marked "bei eBay anbieten" becomes a
//! fixed-price listing with its stock, pictures, description and item specifics. Every change in
//! Layra (price, text, stock, pictures, archiving) is pushed to eBay; a sale on eBay lowers the
//! stock, which Layra reads back.

use crate::db::{now, Db, DbResult};
use crate::ebay::{aspects_from, html, Api, LOCATION_KEY};
use crate::orders::Product;
use rusqlite::{params, OptionalExtension, Row};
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
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ProductImage {
    pub id: i64,
    pub product_id: i64,
    pub name: String,
    pub content_type: String,
    pub size: i64,
}

const COLS: &str = "product_id, enabled, quantity, title, description, category_id, aspects, sku, offer_id, listing_id, url, status, error, price, sold, synced";

fn row(r: &Row) -> rusqlite::Result<EbayProduct> {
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
                   price = ?9, sold = ?10, synced = ?11 WHERE product_id = ?1",
                params![e.product_id, e.quantity, e.sku, e.offer_id, e.listing_id, e.url, e.status, e.error, e.price, e.sold, e.synced],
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
        Ok(())
    }

    pub fn product_images(&self, product_id: i64) -> DbResult<Vec<ProductImage>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, product_id, name, content_type, length(data) FROM product_images WHERE product_id = ?1 ORDER BY id")
            .map_err(err)?;
        let rows = st
            .query_map(params![product_id], |r| {
                Ok(ProductImage { id: r.get(0)?, product_id: r.get(1)?, name: r.get(2)?, content_type: r.get(3)?, size: r.get(4)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn add_product_image(&self, product_id: i64, name: &str, content_type: &str, data: &[u8]) -> DbResult<i64> {
        if !crate::ebay::is_image(name, content_type) {
            return Err(format!("{name} ist kein Bild (JPG, PNG, WebP)"));
        }
        if self.product_images(product_id)?.len() >= 12 {
            return Err("Höchstens 12 Bilder pro Artikel".into());
        }
        let c = self.c();
        c.execute(
            "INSERT INTO product_images (product_id, name, content_type, data, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![product_id, name, crate::ebay::image_type(name, content_type), data, now()],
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

    /// Returns the article the picture belonged to.
    pub fn delete_product_image(&self, id: i64) -> DbResult<Option<i64>> {
        let pid = self.product_image(id)?.map(|x| x.0.product_id);
        self.c().execute("DELETE FROM product_images WHERE id = ?1", params![id]).map_err(err)?;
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
    let mut d = String::new();
    for para in text.split("\n\n").filter(|x| !x.trim().is_empty()) {
        d += &format!("<p>{}</p>", html(para.trim()).replace('\n', "<br>"));
    }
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

/// Brings eBay in line with the article: list, update or end the listing.
/// Errors are stored with the article and returned.
pub async fn sync(db: &Db, product_id: i64) -> DbResult<EbayProduct> {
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
    let want = e.enabled && !p.archived && e.quantity > 0;
    if !want {
        // nothing on eBay, or end what is there
        if e.status == "aktiv" && !e.offer_id.is_empty() {
            let api = Api::new(db).await?;
            api.send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/withdraw", e.offer_id), &json!({})).await?;
            tracing::info!("eBay: Artikel {} beendet", p.name);
        }
        if e.status == "aktiv" || e.status == "fehler" {
            e.status = if e.enabled && e.quantity == 0 && !p.archived { "ausverkauft" } else { "beendet" }.into();
        }
        return Ok(());
    }
    let s = db.ebay_settings();
    let mut missing: Vec<&str> = s.missing().into_iter().filter(|m| !m.starts_with("Kategorie") || e.category_id.is_empty()).collect();
    if p.price <= 0.0 {
        missing.push("Preis über 0 €");
    }
    if !missing.is_empty() {
        return Err(format!("Für eBay fehlt noch: {}", missing.join(", ")));
    }
    let api = Api::new(db).await?;
    api.ensure_location().await?;
    if e.sku.is_empty() {
        e.sku = format!("LAYRA-P{product_id}");
    }

    let mut images = Vec::new();
    for img in db.product_images(product_id)? {
        if let Some((img, data, url)) = db.product_image(img.id)? {
            let url = if url.is_empty() {
                let u = api.upload_image(&img.name, &img.content_type, data).await?;
                db.set_image_url(img.id, &u)?;
                u
            } else {
                url
            };
            images.push(url);
        }
    }
    if images.is_empty() {
        let logo = db.logo().ok_or("eBay braucht mindestens ein Bild: lade Fotos beim Artikel hoch oder hinterlege ein Logo")?;
        images.push(api.upload_image("logo.png", "image/png", logo).await?);
    }

    let (title, description, aspects) = texts(db, &p, e);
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
            "fulfillmentPolicyId": s.fulfillment_policy,
        },
        "merchantLocationKey": LOCATION_KEY,
        "pricingSummary": { "price": { "value": format!("{:.2}", p.price), "currency": "EUR" } },
    });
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
    Ok(())
}

/// Reads sales back from eBay: the stock on eBay becomes the stock in Layra.
pub async fn refresh_all(db: &Db) -> DbResult<usize> {
    let active: Vec<EbayProduct> = db.ebay_products()?.into_iter().filter(|e| e.status == "aktiv" && !e.offer_id.is_empty()).collect();
    if active.is_empty() {
        return Ok(0);
    }
    let api = Api::new(db).await?;
    let mut changed = 0;
    for mut e in active {
        let v = match api.get(&format!("/sell/inventory/v1/offer/{}", e.offer_id)).await {
            Ok(v) => v,
            Err(msg) => {
                tracing::warn!("eBay-Status Artikel {}: {msg}", e.product_id);
                continue;
            }
        };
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
        if before != (e.quantity, e.sold, e.status.clone()) {
            changed += 1;
            e.synced = now();
            db.save_ebay_state(&e)?;
        }
    }
    Ok(changed)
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
        assert!(desc.starts_with("<p>PLA<br>Wunschname</p>"));
        assert_eq!(aspects["Marke"], json!(["Markenlos"]));
        assert_eq!(aspects["Farbe"], json!(["Rot"]));
        assert!(db.set_ebay_product(id, &EbayProductInput { quantity: Some(-1), ..Default::default() }).is_err());
        assert!(db.add_product_image(id, "a.stl", "model/stl", b"x").is_err());
        let img = db.add_product_image(id, "a.jpg", "", b"jpg").unwrap();
        assert_eq!(db.product_images(id).unwrap()[0].content_type, "image/jpeg");
        assert_eq!(db.delete_product_image(img).unwrap(), Some(id));
        db.delete_ebay_product(id).unwrap();
        assert!(db.ebay_product(id).unwrap().is_none());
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
}
