//! Articles that are only offered on request: the shop shows them without a listing on eBay.
//! When somebody asks for one, the owner confirms the request in Layra. Only then the article
//! goes to eBay, stays there for up to 28 days, and the customer gets the link by mail.

use crate::db::{Db, DbResult};
use crate::ebay_products::EbayProduct;
use crate::orders::{Item, Order, OrderInput, Product};
use crate::shipping::ShippingMethod;
use crate::shop::{clean_line, clean_text};
use crate::sql::{params, OptionalExtension};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("products", "on_request", "INTEGER NOT NULL DEFAULT 0"),
    // when Layra takes the article off eBay again, empty = it stays
    ("ebay_products", "ends", "TEXT NOT NULL DEFAULT ''"),
    // last day (YYYY-MM-DD) of a quote that is bought with the listing of the article
    ("orders", "offer_until", "TEXT NOT NULL DEFAULT ''"),
];

/// Longest time an article stays on eBay after a request.
pub const DAYS: i64 = 28;
/// eBay renews a listing after a month and charges for it again. A February has 28 days, so
/// Layra ends the listing some hours before.
const MARGIN_HOURS: i64 = 6;
/// With less time left the article is listed anew, else the customer could hardly buy it.
const MIN_DAYS_LEFT: i64 = 3;
/// Most pieces in one request.
pub const MAX_QUANTITY: i64 = 50;

/// An article that is just going online must not be taken off at the same moment.
static LISTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn parse(t: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(t).ok().map(|t| t.with_timezone(&Utc))
}

fn end_of(start: DateTime<Utc>) -> DateTime<Utc> {
    start + Duration::days(DAYS) - Duration::hours(MARGIN_HOURS)
}

/// What a buyer pays for the shipping of `n` pieces of one article.
fn postage(m: &ShippingMethod, n: i64) -> f64 {
    if m.price <= 0.0 { 0.0 } else { crate::orders::round2(m.price + m.extra_price * (n - 1).max(0) as f64) }
}

/// The request of a customer that is bought with the regular listing of its article.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub product_id: i64,
    pub variant_id: Option<i64>,
    pub quantity: i64,
    /// "Farbe: Rot", empty without variants.
    pub choice: String,
}

fn goods(items: &[Item]) -> impl Iterator<Item = &Item> {
    items.iter().filter(|i| !i.discount && !crate::discounts::is_shipping(&i.description))
}

/// A request from the shop for articles from the catalog, not for a part to be made.
pub fn is_request(source: &str, items: &[Item]) -> bool {
    source == "shop" && goods(items).next().is_some() && goods(items).all(|i| i.product_id.is_some())
}

impl Db {
    /// Whether the article is only offered on request in the shop.
    fn set_on_request(&self, id: i64, on: bool) -> DbResult<()> {
        self.c().execute("UPDATE products SET on_request = ?2 WHERE id = ?1", params![id, on as i64]).map_err(err)?;
        Ok(())
    }

    fn set_ebay_end(&self, product_id: i64, enabled: bool, ends: &str) -> DbResult<()> {
        self.c()
            .execute("UPDATE ebay_products SET enabled = ?2, ends = ?3 WHERE product_id = ?1", params![product_id, enabled as i64, ends])
            .map_err(err)?;
        Ok(())
    }

    /// Last day of the quote, None if it is not bought with the listing of an article.
    pub fn offer_until(&self, order_id: i64) -> Option<NaiveDate> {
        let c = self.c();
        let day: Option<String> = c.query_row("SELECT offer_until FROM orders WHERE id = ?1", params![order_id], |r| r.get(0)).optional().ok()?;
        day.and_then(|d| d.parse().ok())
    }

    pub fn set_offer_until(&self, order_id: i64, day: Option<NaiveDate>) -> DbResult<()> {
        self.c()
            .execute("UPDATE orders SET offer_until = ?2 WHERE id = ?1", params![order_id, day.map(|d| d.to_string()).unwrap_or_default()])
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

fn running(e: &EbayProduct) -> bool {
    e.enabled && e.status == "aktiv" && (e.ends.is_empty() || parse(&e.ends).is_some_and(|t| t > Utc::now()))
}

/// Online long enough for one more customer.
fn stays(e: &EbayProduct) -> bool {
    running(e) && (e.ends.is_empty() || parse(&e.ends).is_some_and(|t| t - Utc::now() >= Duration::days(MIN_DAYS_LEFT)))
}

// ---------- for the shop ----------

fn texts(p: &Product, e: Option<&EbayProduct>) -> (String, String) {
    let pick = |own: Option<&str>, fallback: &str| own.map(str::trim).filter(|x| !x.is_empty()).unwrap_or(fallback.trim()).to_string();
    (pick(e.map(|e| e.title.as_str()), &p.name), pick(e.map(|e| e.description.as_str()), &p.description))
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
        let shipping = p.shipping_id.map(|s| db.shipping_method(s)).transpose()?.flatten().map(|m| m.price);
        let online = e.as_ref().filter(|e| running(e) && !e.url.is_empty());
        items.push(json!({
            "product_id": p.id, "title": title, "description": description, "price": price, "currency": "EUR", "shipping": shipping,
            "attrs": db.variant_attrs(p.id), "variants": options, "images": images, "favorite": p.favorite, "max_quantity": MAX_QUANTITY,
            "ebay_url": online.map(|e| e.url.as_str()), "ebay_ends": online.map(|e| e.ends.as_str()).filter(|t| !t.is_empty()),
        }));
    }
    Ok(json!({ "items": items }))
}

/// A picture of an article on request: (data, content type). None if the shop may not show it.
pub async fn image(db: &Db, product_id: i64, key: &str) -> DbResult<Option<(Vec<u8>, String)>> {
    if !db.product(product_id)?.is_some_and(|p| p.on_request && !p.archived) || !crate::etsy_products::wanted_images(db, product_id)?.iter().any(|x| x.0 == key) {
        return Ok(None);
    }
    let data = crate::etsy_products::image_data(db, product_id, key).await?;
    let ct = crate::ebay::picture_type(&data).unwrap_or("application/octet-stream");
    Ok(Some((data, ct.into())))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RequestInput {
    pub product_id: i64,
    pub variant_id: Option<i64>,
    pub quantity: i64,
    pub name: String,
    pub email: String,
    pub message: String,
    pub language: String,
    pub reference: String,
}

/// Somebody asks for an article in the shop. Returns the new order.
pub fn request(db: &Db, r: &RequestInput) -> DbResult<Order> {
    let (name, email) = (clean_line(&r.name, 120), r.email.trim());
    if name.is_empty() || email.len() > 254 || email.parse::<lettre::Address>().is_err() {
        return Err("Name oder gültige E-Mail-Adresse des Kunden fehlt".into());
    }
    if !(1..=MAX_QUANTITY).contains(&r.quantity) {
        return Err(format!("Es lassen sich 1 bis {MAX_QUANTITY} Stück anfragen"));
    }
    let p = db.product(r.product_id)?.filter(|p| p.on_request && !p.archived).ok_or("Den Artikel gibt es nicht mehr")?;
    let variants = db.variants(p.id)?;
    let variant = match r.variant_id {
        Some(v) => Some(variants.iter().find(|x| x.id == v).ok_or("Die Variante gibt es nicht mehr")?),
        None if !variants.is_empty() => return Err("Die Variante fehlt".into()),
        None => None,
    };
    if variant.map_or(p.price, |v| v.price_or(p.price)) <= 0.0 {
        return Err("Der Artikel hat noch keinen Preis".into());
    }
    let reference = clean_line(&r.reference, 60);
    let input = OrderInput {
        title: format!("Anfrage: {}", p.name),
        customer_name: name,
        customer_email: email.to_string(),
        note: format!("Shop-Anfrage {reference}").trim().to_string(),
        ..Default::default()
    };
    let id = db.create_request(&input, "shop", &reference, &clean_text(&r.message, 5000), &r.language)?;
    db.add_product_item(id, p.id, r.quantity as f64, variant.map(|v| v.id))?;
    set_postage(db, id, r.quantity)?;
    db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".into())
}

/// More pieces cost more shipping, as on eBay.
fn set_postage(db: &Db, order_id: i64, quantity: i64) -> DbResult<()> {
    let Some(m) = db.order_shipping(order_id).map(|s| db.shipping_method(s)).transpose()?.flatten() else { return Ok(()) };
    let position = db.items(order_id)?.into_iter().find(|i| !i.discount && crate::discounts::is_shipping(&i.description));
    match position {
        Some(i) => db.update_item(i.id, &crate::orders::ItemInput { unit_price: postage(&m, quantity), ..m.item() }),
        None => Ok(()),
    }
}

// ---------- the owner confirms ----------

/// The article an order can be bought with on eBay. None if the order needs a listing of its
/// own: several articles, another price or shipping, a discount, or a part made to order.
pub fn offer(db: &Db, o: &Order) -> DbResult<Option<Offer>> {
    let items = db.items(o.id)?;
    if !is_request(&o.source, &items) || items.iter().any(|i| i.discount) || db.ebay_listing(o.id).is_some_and(|l| l.status == "aktiv") {
        return Ok(None);
    }
    let ware: Vec<&Item> = goods(&items).collect();
    let [item] = ware[..] else { return Ok(None) };
    let Some(p) = item.product_id.map(|p| db.product(p)).transpose()?.flatten().filter(|p| !p.archived) else { return Ok(None) };
    if !p.on_request && !db.ebay_product(p.id)?.is_some_and(|e| running(&e)) {
        return Ok(None);
    }
    let quantity = item.quantity as i64;
    let variant = item.variant_id.map(|v| db.variant(v)).transpose()?.flatten();
    if item.quantity.fract() != 0.0 || !(1..=MAX_QUANTITY).contains(&quantity) || variant.is_some() != db.has_variants(p.id) {
        return Ok(None);
    }
    let price = variant.as_ref().map_or(p.price, |v| v.price_or(p.price));
    let method = p.shipping_id.map(|s| db.shipping_method(s)).transpose()?.flatten();
    let shipping: f64 = items.iter().filter(|i| crate::discounts::is_shipping(&i.description)).map(|i| i.total()).sum();
    let same = |a: f64, b: f64| (a - b).abs() < 0.005;
    if !same(item.unit_price, price) || !method.is_some_and(|m| same(shipping, postage(&m, quantity))) {
        return Ok(None);
    }
    let choice = variant.map(|v| v.label(&db.variant_attrs(p.id))).unwrap_or_default();
    Ok(Some(Offer { product_id: p.id, variant_id: item.variant_id, quantity, choice }))
}

/// Last day the quote can be bought: the article leaves eBay the day after at the latest.
fn last_day(db: &Db, f: &Offer) -> DbResult<NaiveDate> {
    let latest = Local::now().date_naive() + Duration::days(db.company().quote_days as i64);
    let end = match db.ebay_product(f.product_id)?.filter(stays) {
        Some(e) if e.ends.is_empty() => return Ok(latest),
        Some(e) => parse(&e.ends).unwrap_or_else(Utc::now),
        None => end_of(Utc::now()),
    };
    Ok(latest.min(end.with_timezone(&Local).date_naive() - Duration::days(1)))
}

/// Until when a quote for the order is valid if it goes out now, None if the usual time applies.
pub fn valid_until(db: &Db, o: &Order) -> DbResult<Option<NaiveDate>> {
    offer(db, o)?.map(|f| last_day(db, &f)).transpose()
}

/// Puts the article on eBay for up to 28 days, or keeps the listing that is there. The
/// insertion fee is due only once for that time.
pub async fn put_online(db: &Db, f: &Offer) -> DbResult<EbayProduct> {
    let _guard = LISTING.lock().await;
    let id = f.product_id;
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
            params![id, f.quantity],
        )
        .map_err(err)?;
    if !keep {
        // first the end: whatever happens now, the listing does not stay for good
        db.set_ebay_end(id, true, &stamp(end_of(Utc::now())))?;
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

/// For the page of a request in Layra: the article with its pictures, whether it goes to eBay with its
/// regular listing and until when, and who bought it since. None for other orders.
pub fn details(db: &Db, o: &Order) -> DbResult<Option<Value>> {
    let items = db.items(o.id)?;
    if !is_request(&o.source, &items) {
        return Ok(None);
    }
    let Some(product) = goods(&items).find_map(|i| i.product_id) else { return Ok(None) };
    let offer = offer(db, o)?;
    let e = db.ebay_product(product)?;
    let ends = |t: DateTime<Utc>| t.with_timezone(&Local).date_naive().to_string();
    let online = e.as_ref().filter(|e| stays(e));
    let mails = db.mail_log(o.id)?;
    let purchases = match crate::quotes::sent_at(&mails, None) {
        Some(t) => purchases(db, o, t)?,
        None => Vec::new(),
    };
    Ok(Some(json!({
        "product_id": product,
        "images": db.product_images(product)?.iter().map(|i| i.id).collect::<Vec<_>>(),
        "model": db.product_model(product)?.is_some(),
        "listing": offer.is_some(),
        "ready": db.ebay_settings().connected(),
        "price": goods(&items).map(|i| i.total()).sum::<f64>(),
        "online": online.is_some(),
        "ends": match online { Some(e) => parse(&e.ends).map(ends), None => Some(ends(end_of(Utc::now()))) },
        "error": e.map(|e| e.error).filter(|e| !e.is_empty()),
        "url": url(db, o)?,
        "purchases": purchases,
    })))
}

/// Where the customer can buy the quote right now, if that is the listing of an article.
pub fn url(db: &Db, o: &Order) -> DbResult<Option<String>> {
    if db.offer_until(o.id).is_none() {
        return Ok(None);
    }
    let Some(f) = offer(db, o)? else { return Ok(None) };
    Ok(db.ebay_product(f.product_id)?.filter(running).map(|e| e.url))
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

// ---------- who bought it ----------

/// Two full names of the same person. One word is not enough: a wrong guess would send the
/// address of a stranger to the one who asked.
fn same_person(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<String> { s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 1).map(str::to_string).collect() };
    let (a, b) = (words(a), words(b));
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() > 1 && short.iter().all(|w| long.contains(w))
}

/// Open quotes for this article and variant.
fn open_quotes(db: &Db, ware: (i64, Option<i64>)) -> DbResult<Vec<(Order, Offer)>> {
    let mut out = Vec::new();
    for o in db.orders()?.into_iter().filter(|o| o.source == "shop" && o.status == "angebot") {
        if db.offer_until(o.id).is_none() || db.ebay_order_for(o.id).is_some() {
            continue;
        }
        if let Some(f) = offer(db, &o)?.filter(|f| (f.product_id, f.variant_id) == ware) {
            out.push((o, f));
        }
    }
    Ok(out)
}

/// The request a purchase of `n` pieces of an article belongs to, if the name of the buyer
/// leaves no doubt.
pub fn request_of_buyer(db: &Db, ware: (i64, Option<i64>), n: i64, buyer: &str) -> DbResult<Option<i64>> {
    let mine = open_quotes(db, ware)?.into_iter().filter(|(o, f)| f.quantity == n && same_person(&o.customer_name, buyer));
    // asked twice: the older request first
    Ok(mine.map(|(o, _)| (o.created, o.id)).min().map(|(_, id)| id))
}

/// A purchase on eBay of what was asked for, by somebody with another name.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Purchase {
    pub order_id: i64,
    pub number: String,
    pub name: String,
}

/// Tick of the owner: the purchases so far were made by others.
pub const OTHERS: &str = "andere";
/// Tick of the owner: the customer bought it, it goes on in the order from eBay.
pub const BOUGHT: &str = "gekauft";

/// Purchases since the quote went out that may be from its customer.
pub fn purchases(db: &Db, o: &Order, sent: &str) -> DbResult<Vec<Purchase>> {
    if o.status != "angebot" || db.offer_until(o.id).is_none() {
        return Ok(Vec::new());
    }
    let Some(f) = offer(db, o)? else { return Ok(Vec::new()) };
    let ticks = db.ticks(o.id)?;
    let since = ticks.get(OTHERS).map_or(sent, |t| t.as_str().max(sent)).to_string();
    let c = db.c();
    let rows = c
        .query_all(
            "SELECT DISTINCT o.id, o.customer_name FROM orders o JOIN order_items i ON i.order_id = o.id
             WHERE o.source = 'ebay' AND o.status <> 'storniert' AND o.created >= ?1 AND i.product_id = ?2 AND COALESCE(i.variant_id, 0) = ?3 ORDER BY o.id",
            params![since, f.product_id, f.variant_id.unwrap_or(0)],
        )
        .map_err(err)?;
    rows.iter()
        .map(|r| {
            let id: i64 = r.get(0).map_err(err)?;
            Ok(Purchase { order_id: id, number: crate::orders::order_number(id), name: r.get(1).map_err(err)? })
        })
        .collect()
}

/// The owner says whether the customer made the purchase with this order. If so, the request
/// is done.
pub fn answer(db: &Db, order_id: i64, purchase: Option<i64>) -> DbResult<()> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let Some(bought) = purchase else { return db.set_tick(order_id, OTHERS, true) };
    if o.status != "angebot" || !db.order(bought)?.is_some_and(|b| b.source == "ebay") {
        return Err("Das passt nicht mehr zusammen, lade die Seite neu".into());
    }
    db.set_tick(order_id, BOUGHT, true)?;
    let line = format!("Bei eBay gekauft, weiter geht es in {}.", crate::orders::order_number(bought));
    crate::quotes::add_note(db, &o, "storniert", &line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{plain, smtp, use_port};
    use crate::orders::ProductInput;
    use crate::quotes::tests::{connected, ebay};

    fn article(db: &Db) -> i64 {
        let ship = db
            .create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Kleinpaket".into(), price: 4.0, extra_price: 1.0, service: "DE_DHLPaket".into(), ..Default::default() })
            .unwrap();
        let input = ProductInput { name: "Kabelhalter".into(), description: "PLA".into(), price: 6.5, on_request: Some(true), ..Default::default() };
        assert!(db.create_product(&input).unwrap_err().contains("Versandart"));
        let id = db.create_product(&ProductInput { shipping_id: Some(ship), ..input }).unwrap();
        db.add_product_image(id, "foto.gif", "image/gif", b"GIF89a").unwrap();
        id
    }

    fn ask(p: i64, quantity: i64) -> RequestInput {
        RequestInput { product_id: p, quantity, name: "Max Muster".into(), email: "max@example.org".into(), message: "Geht das bis Montag?".into(), reference: "r1".into(), ..Default::default() }
    }

    fn purchase(id: &str, sku: &str, name: &str, n: i64) -> Value {
        json!({
            "orderId": id, "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "buyer": { "username": "k" },
            "pricingSummary": { "total": { "value": format!("{:.2}", 6.5 * n as f64 + 3.0 + n as f64) }, "deliveryCost": { "value": format!("{:.2}", 3.0 + n as f64) } },
            "fulfillmentStartInstructions": [{ "shippingStep": { "shipTo": { "fullName": name, "contactAddress": { "addressLine1": "Weg 1", "city": "Berlin", "postalCode": "10115", "countryCode": "DE" } } } }],
            "lineItems": [{ "lineItemId": "L1", "sku": sku, "title": "Kabelhalter", "quantity": n, "lineItemCost": { "value": format!("{:.2}", 6.5 * n as f64) } }]
        })
    }

    fn flow(db: &Db, id: i64) -> (String, Vec<&'static str>) {
        let f = crate::workflow::flow(db, &db.order(id).unwrap().unwrap()).unwrap();
        (f.current.to_string(), f.steps.iter().map(|s| s.key).collect())
    }

    #[tokio::test]
    async fn confirmed_request_goes_to_ebay_for_28_days() {
        let (_guard, api) = ebay().await;
        let db = connected();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        crate::workflow::since(&db).unwrap();
        let p = article(&db);
        let shown = catalog(&db).unwrap()["items"][0].clone();
        assert_eq!((&shown["title"], &shown["price"], &shown["shipping"], &shown["ebay_url"]), (&json!("Kabelhalter"), &json!(6.5), &json!(4.0), &Value::Null));
        assert!(image(&db, p, shown["images"][0].as_str().unwrap()).await.unwrap().is_some());

        for bad in [ask(p, 0), ask(p, 51), ask(p + 1, 1), RequestInput { email: "x".into(), ..ask(p, 1) }, RequestInput { variant_id: Some(1), ..ask(p, 1) }] {
            assert!(request(&db, &bad).is_err());
        }
        let o = request(&db, &ask(p, 2)).unwrap();
        assert!(api.lock().unwrap().0.is_empty(), "nothing on eBay before the owner says so");
        assert_eq!(db.items(o.id).unwrap().iter().map(|i| i.total()).sum::<f64>(), 18.0, "two pieces cost more shipping");
        assert_eq!(flow(&db, o.id), ("angebot".into(), vec!["angebot", "kauf", "rechnung", "drucken", "packen", "label", "versand"]));

        let sent = crate::quotes::send_now(&db, o.id, true, None).await.unwrap();
        assert_eq!((sent.listing, sent.url.as_deref()), (None, Some("https://www.ebay.de/itm/777")));
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("https://www.ebay.de/itm/777 Wähl dort bitte 2 Stück.") && mail.contains("18,00 €") && !mail.contains("reserviert"), "{mail}");
        let e = db.ebay_product(p).unwrap().unwrap();
        let left = parse(&e.ends).unwrap() - Utc::now();
        assert!(e.enabled && e.on_demand == 2 && left < Duration::days(DAYS) && left > Duration::days(DAYS - 1));
        assert!(db.offer_until(o.id).unwrap() < parse(&e.ends).unwrap().with_timezone(&Local).date_naive());
        assert_eq!(catalog(&db).unwrap()["items"][0]["ebay_url"], json!("https://www.ebay.de/itm/777"));
        let view = crate::workflow::customer_view(&db, &db.order(o.id).unwrap().unwrap()).unwrap();
        assert_eq!(view.quote.map(|q| (q.total, q.shipping)), Some((18.0, 5.0)));

        // the next customer gets the same listing with the same end, it is paid already
        api.lock().unwrap().0.clear();
        let second = request(&db, &ask(p, 1)).unwrap();
        crate::quotes::send_now(&db, second.id, true, None).await.unwrap();
        assert_eq!(db.ebay_product(p).unwrap().unwrap().ends, e.ends);
        assert!(!api.lock().unwrap().0.iter().any(|c| c.ends_with("/publish")));

        // saving the article keeps the end, afterwards it leaves eBay and does not come back
        settle(&db, p).unwrap();
        assert_eq!(end_due(&db).await.unwrap(), 0);
        db.set_ebay_end(p, true, "2020-01-01T00:00:00Z").unwrap();
        assert_eq!(end_due(&db).await.unwrap(), 1);
        assert!(api.lock().unwrap().0.iter().any(|c| c.ends_with("/offer/O1/withdraw")));
        let e = db.ebay_product(p).unwrap().unwrap();
        assert_eq!((e.enabled, e.status.as_str(), e.ends.as_str()), (false, "beendet", ""));
        api.lock().unwrap().0.clear();
        crate::ebay_products::refresh_all(&db).await.unwrap();
        assert!(!api.lock().unwrap().0.iter().any(|c| c.ends_with("/publish")));
        assert_eq!(catalog(&db).unwrap()["items"][0]["ebay_url"], Value::Null, "to be asked for again");

        // hardly any time left: the next customer gets a new listing
        crate::quotes::send_now(&db, second.id, true, None).await.unwrap();
        db.set_ebay_end(p, true, &stamp(Utc::now() + Duration::days(1))).unwrap();
        api.lock().unwrap().0.clear();
        crate::quotes::send_now(&db, second.id, true, None).await.unwrap();
        let calls = api.lock().unwrap().0.clone();
        assert!(calls.iter().any(|c| c.ends_with("/withdraw")) && calls.iter().any(|c| c.ends_with("/publish")));
    }

    #[tokio::test]
    async fn purchase_finds_its_request() {
        let (_guard, _api) = ebay().await;
        let db = connected();
        let (port, _rx) = smtp().await;
        use_port(&db, port);
        crate::workflow::since(&db).unwrap();
        let p = article(&db);
        let ids: Vec<i64> = (0..2).map(|_| request(&db, &ask(p, 2)).unwrap().id).collect();
        // the numbers are random, requests of the same second go by them
        let mut ids: Vec<_> = ids.into_iter().map(|id| (db.order(id).unwrap().unwrap().created, id)).collect();
        ids.sort();
        let ids: Vec<i64> = ids.into_iter().map(|x| x.1).collect();
        for id in &ids {
            crate::quotes::send_now(&db, *id, true, None).await.unwrap();
        }
        let sku = format!("LAYRA-P{p}");
        // the same person: it goes on in the request, with an invoice about what was paid
        assert_eq!(crate::ebay_orders::import(&db, &purchase("1", &sku, "Max Peter Muster", 2)).unwrap(), Some(ids[0]));
        let o = db.order(ids[0]).unwrap().unwrap();
        assert_eq!((o.status.as_str(), o.customer_name.as_str()), ("offen", "Max Peter Muster"));
        assert_eq!(db.order_invoice(ids[0]).unwrap().unwrap().total, 18.0);
        assert_eq!(flow(&db, ids[0]).0, "drucken");

        // another Max: a new order, the owner is asked
        let other = crate::ebay_orders::import(&db, &purchase("2", &sku, "Max Meier", 2)).unwrap().unwrap();
        assert!(!ids.contains(&other));
        let o = db.order(ids[1]).unwrap().unwrap();
        assert_eq!(o.customer_name, "Max Muster");
        assert_eq!(details(&db, &o).unwrap().unwrap()["purchases"][0]["order_id"], json!(other));
        assert_eq!(flow(&db, ids[1]).0, "kauf");
        let later = chrono::Local::now().date_naive() + Duration::days(8);
        assert_eq!(crate::quotes::check(&db, later).await.unwrap(), 0, "no reminder while that is open");
        answer(&db, ids[1], Some(other)).unwrap();
        let o = db.order(ids[1]).unwrap().unwrap();
        assert_eq!(o.status, "storniert");
        assert_eq!(crate::workflow::customer_view(&db, &o).unwrap().closed, "bought");
    }

    #[test]
    fn own_listing_when_the_deal_differs() {
        let db = Db::open_memory();
        let p = article(&db);
        let o = request(&db, &ask(p, 1)).unwrap();
        assert!(offer(&db, &o).unwrap().is_some());
        let item = db.items(o.id).unwrap().remove(0);
        let changed = crate::orders::ItemInput { description: item.description.clone(), quantity: Some(1.0), unit_price: 5.0, ..Default::default() };
        db.update_item(item.id, &changed).unwrap();
        assert_eq!(offer(&db, &o).unwrap(), None, "a special price needs its own listing");
        assert!(same_person("Max Muster", "muster, max") && !same_person("Max", "Max Muster") && !same_person("Max Muster", "Max Meier"));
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
