//! Articles that are only offered on request: the shop shows them without a listing on eBay.
//! When somebody asks for one, the owner confirms the request in Layra. Only then the article
//! goes to eBay, stays there for up to 28 days, and the customer gets the link by mail.

use crate::db::{Db, DbResult};
use crate::ebay_products::EbayProduct;
use crate::orders::Product;
use crate::sql::{params, OptionalExtension};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("products", "on_request", "INTEGER NOT NULL DEFAULT 0"),
    // when Layra takes the article off eBay again, empty = it stays
    ("ebay_products", "ends", "TEXT NOT NULL DEFAULT ''"),
];

/// Longest time an article stays on eBay after a request, and the listing of an order.
pub const DAYS: i64 = 28;
/// eBay renews a listing after a month and charges for it again. A February has 28 days, so
/// Layra ends the listing some hours before.
const MARGIN_HOURS: i64 = 6;
/// With less time left the article is listed anew, else the customer could hardly buy it.
pub const MIN_DAYS_LEFT: i64 = 3;
/// Most pieces in one request.
pub const MAX_QUANTITY: i64 = 50;

/// An article that is just going online must not be taken off at the same moment.
static LISTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn parse(t: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(t).ok().map(|t| t.with_timezone(&Utc))
}

pub fn end_of(start: DateTime<Utc>) -> DateTime<Utc> {
    start + Duration::days(DAYS) - Duration::hours(MARGIN_HOURS)
}

impl Db {
    /// Whether the article is only offered on request in the shop.
    fn set_on_request(&self, id: i64, on: bool) -> DbResult<()> {
        self.c().execute("UPDATE products SET on_request = ?2 WHERE id = ?1", params![id, on as i64]).map_err(err)?;
        Ok(())
    }

    pub fn set_ebay_end(&self, product_id: i64, enabled: bool, ends: &str) -> DbResult<()> {
        self.c()
            .execute("UPDATE ebay_products SET enabled = ?2, ends = ?3 WHERE product_id = ?1", params![product_id, enabled as i64, ends])
            .map_err(err)?;
        Ok(())
    }

    /// Since when the listing with this number is online.
    fn listed_since(&self, listing_id: &str) -> Option<DateTime<Utc>> {
        let c = self.c();
        let t: Option<String> =
            c.query_row("SELECT started FROM ebay_listing_times WHERE listing_id = ?1", params![listing_id], |r| r.get(0)).optional().ok()?;
        t.as_deref().and_then(parse)
    }
}

/// Checks and stores the choice in the article form. `shipping`: the method the article has then.
pub fn save_choice(db: &Db, id: i64, on: bool, shipping: Option<i64>) -> DbResult<()> {
    if on && shipping.is_none() {
        return Err("Wähl eine Versandart. Der Shop zeigt sie beim Artikel, und eBay braucht sie für das Angebot.".into());
    }
    db.set_on_request(id, on)
}

/// After the article was saved: one on request is on eBay only for a time. If it was offered
/// there permanently, it stays until the month that is paid already is over.
pub fn settle(db: &Db, id: i64) -> DbResult<()> {
    let (Some(p), Some(e)) = (db.product(id)?, db.ebay_product(id)?) else { return Ok(()) };
    if !p.on_request {
        return if e.ends.is_empty() { Ok(()) } else { db.set_ebay_end(id, e.enabled, "") };
    }
    if !e.ends.is_empty() || !e.enabled {
        return Ok(());
    }
    if e.status != "aktiv" {
        return db.set_ebay_end(id, false, "");
    }
    let now = Utc::now();
    let mut start = db.listed_since(&e.listing_id).unwrap_or(now);
    let first = start;
    let mut months = 0;
    while let Some(next) = first.checked_add_months(chrono::Months::new(months + 1)).filter(|t| *t <= now) {
        (start, months) = (next, months + 1);
    }
    db.set_ebay_end(id, true, &stamp(end_of(start)))
}

/// On eBay right now.
fn running(e: &EbayProduct) -> bool {
    e.enabled && e.status == "aktiv" && (e.ends.is_empty() || parse(&e.ends).is_some_and(|t| t > Utc::now()))
}

/// Online long enough for one more customer.
pub fn stays(e: &EbayProduct) -> bool {
    running(e) && (e.ends.is_empty() || parse(&e.ends).is_some_and(|t| t - Utc::now() >= Duration::days(MIN_DAYS_LEFT)))
}

// ---------- for the shop ----------

fn texts(p: &Product, e: Option<&EbayProduct>) -> (String, String) {
    let pick = |own: Option<&str>, fallback: &str| own.map(str::trim).filter(|x| !x.is_empty()).unwrap_or(fallback.trim()).to_string();
    (pick(e.map(|e| e.title.as_str()), &p.name), pick(e.map(|e| e.description.as_str()), &p.description))
}

/// The property of the variants that is a color: there customers can ask for another one.
pub fn color_attr(attrs: &[String]) -> Option<&String> {
    attrs.iter().find(|a| ["farb", "color", "colour"].iter().any(|c| a.to_lowercase().contains(c)))
}

/// For the shop website (shop token): the articles on request, with text, price, variants and
/// the keys of their pictures. While one is on eBay it comes with the link. Newest first.
pub fn catalog(db: &Db) -> DbResult<Value> {
    let mut products: Vec<Product> = db.products()?.into_iter().filter(|p| p.on_request && !p.archived).collect();
    products.sort_by_key(|p| std::cmp::Reverse(p.id));
    let mut items = Vec::new();
    for p in products {
        let e = db.ebay_product(p.id)?;
        let (title, description) = texts(&p, e.as_ref());
        let images: Vec<String> = crate::etsy_products::wanted_images(db, p.id)?.into_iter().map(|x| x.0).collect();
        let variants: Vec<_> = db.variants(p.id)?.into_iter().map(|v| (v.price_or(p.price), v)).collect();
        let price = if variants.is_empty() { p.price } else { variants.iter().map(|v| v.0).fold(f64::INFINITY, f64::min) };
        if price <= 0.0 {
            continue; // not finished yet
        }
        let options: Vec<Value> = variants
            .iter()
            .map(|(price, v)| {
                let image = v.image_id.map(|i| format!("i{i}")).filter(|k| images.contains(k));
                json!({ "id": v.id, "values": v.values, "price": price, "image": image })
            })
            .collect();
        let attrs = db.variant_attrs(p.id);
        let color = if options.is_empty() { None } else { color_attr(&attrs) };
        let shipping = p.shipping_id.map(|s| db.shipping_method(s)).transpose()?.flatten().map(|m| m.price);
        let online = e.as_ref().filter(|e| running(e) && !e.url.is_empty());
        items.push(json!({
            "product_id": p.id, "title": title, "description": description, "price": price, "currency": "EUR", "shipping": shipping,
            "attrs": attrs, "custom_color": color, "variants": options, "images": images, "favorite": p.favorite, "max_quantity": MAX_QUANTITY,
            "ebay_url": online.map(|e| e.url.as_str()), "ebay_ends": online.map(|e| e.ends.as_str()).filter(|t| !t.is_empty()),
        }));
    }
    Ok(json!({ "items": items }))
}

/// A picture of an article on request: (data, content type). None if the shop may not show it.
pub async fn image(db: &Db, product_id: i64, key: &str) -> DbResult<Option<(Vec<u8>, String)>> {
    let Some(p) = db.product(product_id)?.filter(|p| p.on_request && !p.archived) else { return Ok(None) };
    let text = texts(&p, db.ebay_product(product_id)?.as_ref()).1;
    if !crate::etsy_products::wanted_images(db, product_id)?.iter().any(|x| x.0 == key) && !crate::etsy_products::in_text(&text, key) {
        return Ok(None);
    }
    let data = crate::etsy_products::image_data(db, product_id, key).await?;
    let ct = crate::ebay::picture_type(&data).unwrap_or("application/octet-stream");
    Ok(Some((data, ct.into())))
}

/// Puts the article on eBay for up to 28 days, or keeps the listing that is there. The
/// insertion fee is due only once for that time.
pub async fn put_online(db: &Db, id: i64, quantity: i64) -> DbResult<EbayProduct> {
    let _guard = LISTING.lock().await;
    db.c()
        .execute(
            "INSERT INTO ebay_products (product_id, quantity) VALUES (?1, COALESCE((SELECT stock FROM products WHERE id = ?1), 0)) ON CONFLICT(product_id) DO NOTHING",
            params![id],
        )
        .map_err(err)?;
    let before = db.ebay_product(id)?.ok_or("Artikel nicht gefunden")?;
    if running(&before) && !stays(&before) {
        db.set_ebay_end(id, false, &before.ends)?;
        crate::ebay_products::sync(db, id).await?;
    }
    let keep = stays(&before);
    // the customer has to be able to buy as many as were asked for, printed or not
    db.c()
        .execute(
            "UPDATE ebay_products SET draft = 0, on_demand = CASE WHEN on_demand < ?2 THEN ?2 ELSE on_demand END WHERE product_id = ?1",
            params![id, quantity],
        )
        .map_err(err)?;
    if !keep {
        // first the end: whatever happens now, the listing does not stay for good
        db.set_ebay_end(id, true, &stamp(end_of(Utc::now())))?;
        db.allow_ebay_restart(id, true)?; // confirmed by the owner with the request
    }
    let r = crate::ebay_products::sync(db, id).await;
    let after = db.ebay_product(id)?.ok_or("Artikel nicht gefunden")?;
    match r {
        Ok(_) if after.status == "aktiv" && !after.url.is_empty() => Ok(after),
        r => {
            if after.status != "aktiv" {
                db.set_ebay_end(id, false, "")?;
            }
            Err(r.err().unwrap_or_else(|| "Der Artikel ging bei eBay nicht online".into()))
        }
    }
}

/// Takes articles off eBay whose time is over. Tried again until eBay has done it.
pub async fn end_due(db: &Db) -> DbResult<usize> {
    let _guard = LISTING.lock().await;
    let mut ended = 0;
    for e in db.ebay_products()?.into_iter().filter(|e| !e.ends.is_empty()) {
        let id = e.product_id;
        // ended on eBay by hand: saving the article must not list it again
        if e.status == "beendet" {
            db.set_ebay_end(id, false, "")?;
            continue;
        }
        if parse(&e.ends).is_some_and(|t| t > Utc::now()) {
            continue;
        }
        db.set_ebay_end(id, false, &e.ends)?;
        match crate::ebay_products::sync(db, id).await {
            Ok(e) if e.status != "aktiv" => {
                db.set_ebay_end(id, false, "")?;
                ended += 1;
            }
            Ok(_) => {}
            Err(msg) => tracing::warn!("eBay: Artikel {id} ließ sich nicht beenden: {msg}"),
        }
    }
    Ok(ended)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::orders::ProductInput;

    pub fn article(db: &Db) -> i64 {
        let ship = db
            .create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Kleinpaket".into(), price: 4.0, extra_price: 1.0, service: "DE_DHLPaket".into(), ..Default::default() })
            .unwrap();
        let input = ProductInput { name: "Kabelhalter".into(), description: "PLA".into(), price: 6.5, on_request: Some(true), ..Default::default() };
        assert!(db.create_product(&input).unwrap_err().contains("Versandart"));
        let id = db.create_product(&ProductInput { shipping_id: Some(ship), ..input }).unwrap();
        db.add_product_image(id, "foto.gif", "image/gif", b"GIF89a").unwrap();
        id
    }

    #[test]
    fn permanent_listing_becomes_one_on_request() {
        let db = Db::open_memory();
        let p = article(&db);
        db.set_ebay_product(p, &crate::ebay_products::EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        settle(&db, p).unwrap();
        assert!(!db.ebay_product(p).unwrap().unwrap().enabled, "not online yet: it waits for a request");
        // online for 40 days: paid until the second month is over
        let start = Utc::now() - Duration::days(40);
        db.c().execute("UPDATE ebay_products SET enabled = 1, status = 'aktiv', listing_id = '777' WHERE product_id = ?1", params![p]).unwrap();
        db.c().execute("INSERT INTO ebay_listing_times (listing_id, name, sandbox, started) VALUES ('777', '', 0, ?1)", params![stamp(start)]).unwrap();
        settle(&db, p).unwrap();
        let ends = parse(&db.ebay_product(p).unwrap().unwrap().ends).unwrap();
        assert!(ends > Utc::now() && ends < start.checked_add_months(chrono::Months::new(2)).unwrap());
        // permanent again
        db.set_on_request(p, false).unwrap();
        settle(&db, p).unwrap();
        assert_eq!(db.ebay_product(p).unwrap().unwrap().ends, "");
    }
}
