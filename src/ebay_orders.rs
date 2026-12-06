//! eBay orders (Fulfillment API): every paid eBay order becomes a Layra order with the buyer's
//! address and the positions, a purchase of a custom listing ("Reserviert für …") is linked to
//! its Layra order, and shipping (carrier + tracking number) is reported back to eBay.

use crate::db::{now, Db, DbResult};
use crate::ebay::Api;
use crate::orders::{ItemInput, OrderInput};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ebay_orders (
    ebay_order_id TEXT PRIMARY KEY,
    order_id      INTEGER NOT NULL,
    buyer         TEXT NOT NULL DEFAULT '',
    total         REAL NOT NULL DEFAULT 0,
    payment       TEXT NOT NULL DEFAULT '',
    fulfillment   TEXT NOT NULL DEFAULT '',
    cancelled     INTEGER NOT NULL DEFAULT 0,
    line_items    TEXT NOT NULL DEFAULT '[]',
    carrier       TEXT NOT NULL DEFAULT '',
    tracking      TEXT NOT NULL DEFAULT '',
    shipped       TEXT NOT NULL DEFAULT '',
    created       TEXT NOT NULL,
    updated       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ebay_orders_order ON ebay_orders(order_id);
"#;

/// Carriers eBay knows (shippingCarrierCode), for the ship dialog.
pub const CARRIERS: &[(&str, &str)] = &[
    ("DHL", "DHL"),
    ("Deutsche_Post", "Deutsche Post"),
    ("Hermes", "Hermes"),
    ("DPD", "DPD"),
    ("GLS", "GLS"),
    ("UPS", "UPS"),
    ("Other", "Andere"),
];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct EbayOrder {
    pub ebay_order_id: String,
    pub order_id: i64,
    pub buyer: String,
    pub total: f64,
    /// PAID, PENDING, FULLY_REFUNDED …
    pub payment: String,
    /// NOT_STARTED, IN_PROGRESS, FULFILLED
    pub fulfillment: String,
    pub cancelled: bool,
    pub carrier: String,
    pub tracking: String,
    pub shipped: String,
    pub created: String,
}

impl Db {
    pub fn ebay_order_for(&self, order_id: i64) -> Option<EbayOrder> {
        self.c()
            .query_row(
                "SELECT ebay_order_id, order_id, buyer, total, payment, fulfillment, cancelled, carrier, tracking, shipped, created
                 FROM ebay_orders WHERE order_id = ?1 ORDER BY created DESC LIMIT 1",
                params![order_id],
                |r| {
                    Ok(EbayOrder {
                        ebay_order_id: r.get(0)?,
                        order_id: r.get(1)?,
                        buyer: r.get(2)?,
                        total: r.get(3)?,
                        payment: r.get(4)?,
                        fulfillment: r.get(5)?,
                        cancelled: r.get::<_, i64>(6)? != 0,
                        carrier: r.get(7)?,
                        tracking: r.get(8)?,
                        shipped: r.get(9)?,
                        created: r.get(10)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    fn ebay_order_known(&self, id: &str) -> DbResult<Option<(i64, String, bool)>> {
        self.c()
            .query_row("SELECT order_id, fulfillment, cancelled FROM ebay_orders WHERE ebay_order_id = ?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
            })
            .optional()
            .map_err(err)
    }
}

fn s<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or("")
}

fn amount(v: &Value, ptr: &str) -> f64 {
    v.pointer(ptr).and_then(|a| a.get("value")).and_then(|x| x.as_str().and_then(|t| t.parse().ok()).or(x.as_f64())).unwrap_or(0.0)
}

/// Name and address block of the buyer.
fn ship_to(o: &Value) -> (String, String, String) {
    let to = o.pointer("/fulfillmentStartInstructions/0/shippingStep/shipTo").cloned().unwrap_or(Value::Null);
    let name = s(&to, "/fullName").trim().to_string();
    let a = to.get("contactAddress").cloned().unwrap_or(Value::Null);
    let mut lines = Vec::new();
    for k in ["addressLine1", "addressLine2"] {
        let l = s(&a, &format!("/{k}")).trim();
        if !l.is_empty() {
            lines.push(l.to_string());
        }
    }
    let city = format!("{} {}", s(&a, "/postalCode").trim(), s(&a, "/city").trim()).trim().to_string();
    if !city.is_empty() {
        lines.push(city);
    }
    let country = s(&a, "/countryCode");
    if !country.is_empty() && country != "DE" {
        lines.push(country.to_string());
    }
    let email = s(&to, "/email").trim().to_string();
    (name, lines.join("\n"), email)
}

/// "LAYRA-A12-1700000000" → 12 (custom listing of order 12)
fn custom_order_id(sku: &str) -> Option<i64> {
    sku.strip_prefix("LAYRA-A")?.split('-').next()?.parse().ok()
}

/// "LAYRA-P7" → 7 (catalog article 7)
fn product_id(sku: &str) -> Option<i64> {
    sku.strip_prefix("LAYRA-P")?.parse().ok()
}

/// Takes one order from eBay into Layra. Returns the Layra order id if something changed.
pub fn import(db: &Db, o: &Value) -> DbResult<Option<i64>> {
    let id = s(o, "/orderId").to_string();
    if id.is_empty() {
        return Ok(None);
    }
    let payment = s(o, "/orderPaymentStatus").to_string();
    let fulfillment = s(o, "/orderFulfillmentStatus").to_string();
    let cancelled = matches!(s(o, "/cancelStatus/cancelState"), "CANCELED" | "CANCELLED");
    let buyer = s(o, "/buyer/username").to_string();
    let total = amount(o, "/pricingSummary/total");
    let items = o.get("lineItems").and_then(Value::as_array).cloned().unwrap_or_default();
    let line_items: Vec<Value> = items.iter().map(|l| json!({ "lineItemId": l.get("lineItemId"), "quantity": l.get("quantity") })).collect();

    if let Some((order_id, old_ful, old_cancel)) = db.ebay_order_known(&id)? {
        if old_ful == fulfillment && old_cancel == cancelled {
            return Ok(None);
        }
        db.c()
            .execute(
                "UPDATE ebay_orders SET payment = ?2, fulfillment = ?3, cancelled = ?4, updated = ?5 WHERE ebay_order_id = ?1",
                params![id, payment, fulfillment, cancelled as i64, now()],
            )
            .map_err(err)?;
        if let Some(ord) = db.order(order_id)? {
            if cancelled && !old_cancel && ord.status != "abgerechnet" {
                db.set_order_status(order_id, "storniert")?;
            } else if fulfillment == "FULFILLED" && (ord.status == "offen" || ord.status == "in_arbeit") {
                db.set_order_status(order_id, "fertig")?;
            }
        }
        return Ok(Some(order_id));
    }
    // checkout not completed, nothing to do yet
    if payment != "PAID" && !cancelled {
        return Ok(None);
    }
    let (name, address, email) = ship_to(o);

    // purchase of a custom listing: link it to the Layra order
    let linked = items.iter().find_map(|l| custom_order_id(s(l, "/sku"))).filter(|oid| db.order(*oid).ok().flatten().is_some());
    let order_id = if let Some(oid) = linked {
        let ord = db.order(oid)?.ok_or("Auftrag nicht gefunden")?;
        if ord.status == "anfrage" || ord.status == "angebot" {
            db.set_order_status(oid, "offen")?;
        }
        if ord.customer_address.trim().is_empty() && !address.is_empty() {
            db.update_order(
                oid,
                &OrderInput {
                    title: ord.title.clone(),
                    customer_name: ord.customer_name.clone(),
                    customer_address: address.clone(),
                    customer_email: ord.customer_email.clone(),
                    status: None,
                    note: ord.note.clone(),
                },
            )?;
        }
        if let Some(mut l) = db.ebay_listing(oid) {
            l.status = "verkauft".into();
            db.save_listing(&l)?;
        }
        oid
    } else {
        let first = items.first().map(|l| s(l, "/title").to_string()).unwrap_or_default();
        let title = if items.len() > 1 { format!("eBay: {first} + {} weitere", items.len() - 1) } else { format!("eBay: {first}") };
        let input = OrderInput {
            title,
            customer_name: if name.is_empty() { buyer.clone() } else { name.clone() },
            customer_address: address.clone(),
            customer_email: email.clone(),
            status: None,
            note: format!("eBay-Bestellung {id}\nKäufer: {buyer}"),
        };
        let oid = db.create_request(&input, "ebay", &id, "", "de")?;
        let products = db.products()?;
        for l in &items {
            let qty = l.get("quantity").and_then(Value::as_f64).unwrap_or(1.0).max(1.0);
            let line = amount(l, "/lineItemCost");
            let product = product_id(s(l, "/sku")).and_then(|pid| products.iter().find(|p| p.id == pid));
            let description = match product {
                Some(p) if !p.description.trim().is_empty() => format!("{}\n{}", p.name, p.description.trim()),
                Some(p) => p.name.clone(),
                None => s(l, "/title").to_string(),
            };
            db.add_item(
                oid,
                &ItemInput { job_id: None, description, quantity: Some(qty), unit_price: (line / qty * 100.0).round() / 100.0, cost: product.map(|p| p.cost).unwrap_or(0.0) },
            )?;
        }
        let shipping = amount(o, "/pricingSummary/deliveryCost");
        if shipping > 0.0 {
            db.add_item(oid, &ItemInput { job_id: None, description: "Versand".into(), quantity: Some(1.0), unit_price: shipping, cost: 0.0 })?;
        }
        db.set_order_status(oid, if cancelled { "storniert" } else { "offen" })?;
        oid
    };
    let t = now();
    db.c()
        .execute(
            "INSERT INTO ebay_orders (ebay_order_id, order_id, buyer, total, payment, fulfillment, cancelled, line_items, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![id, order_id, buyer, total, payment, fulfillment, cancelled as i64, Value::Array(line_items).to_string(), t],
        )
        .map_err(err)?;
    tracing::info!("eBay: Bestellung {id} von {buyer} → Auftrag A-{order_id}");
    Ok(Some(order_id))
}

/// Fetches new and changed eBay orders. Returns how many Layra orders changed.
pub async fn sync(db: &Db) -> DbResult<usize> {
    let api = Api::new(db).await?;
    let since = db
        .setting("ebay_orders_since")
        .unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(30)).format("%Y-%m-%dT%H:%M:%S.000Z").to_string());
    let started = (chrono::Utc::now() - chrono::Duration::minutes(5)).format("%Y-%m-%dT%H:%M:%S.000Z").to_string();
    let mut changed = 0;
    let mut offset = 0;
    loop {
        let filter = format!("lastmodifieddate:%5B{since}..%5D");
        let v = api.get(&format!("/sell/fulfillment/v1/order?filter={filter}&limit=200&offset={offset}")).await?;
        let orders = v.get("orders").and_then(Value::as_array).cloned().unwrap_or_default();
        for o in &orders {
            if import(db, o)?.is_some() {
                changed += 1;
            }
        }
        let total = v.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
        offset += orders.len();
        if orders.is_empty() || offset >= total {
            break;
        }
    }
    db.set_setting("ebay_orders_since", &started)?;
    db.set_setting("ebay_orders_checked", &now())?;
    Ok(changed)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShipInput {
    pub carrier: String,
    pub tracking: String,
}

/// Reports the shipment to eBay (all positions in one package).
pub async fn ship(db: &Db, order_id: i64, s_in: &ShipInput) -> DbResult<EbayOrder> {
    let e = db.ebay_order_for(order_id).ok_or("Der Auftrag ist keine eBay-Bestellung")?;
    if e.cancelled {
        return Err("Die eBay-Bestellung ist storniert".into());
    }
    let lines: Value = db
        .c()
        .query_row("SELECT line_items FROM ebay_orders WHERE ebay_order_id = ?1", params![e.ebay_order_id], |r| r.get::<_, String>(0))
        .map_err(err)
        .and_then(|t| serde_json::from_str(&t).map_err(err))?;
    let carrier = if s_in.carrier.trim().is_empty() { "Other" } else { s_in.carrier.trim() };
    let mut body = json!({
        "lineItems": lines,
        "shippedDate": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S.000Z").to_string(),
        "shippingCarrierCode": carrier,
    });
    if !s_in.tracking.trim().is_empty() {
        body["trackingNumber"] = json!(s_in.tracking.trim().replace(' ', ""));
    }
    let api = Api::new(db).await?;
    api.send(reqwest::Method::POST, &format!("/sell/fulfillment/v1/order/{}/shipping_fulfillment", e.ebay_order_id), &body).await?;
    db.c()
        .execute(
            "UPDATE ebay_orders SET carrier = ?2, tracking = ?3, shipped = ?4, fulfillment = 'FULFILLED', updated = ?4 WHERE ebay_order_id = ?1",
            params![e.ebay_order_id, carrier, s_in.tracking.trim(), now()],
        )
        .map_err(err)?;
    if let Some(o) = db.order(order_id)? {
        if o.status == "offen" || o.status == "in_arbeit" {
            db.set_order_status(order_id, "fertig")?;
        }
    }
    db.ebay_order_for(order_id).ok_or_else(|| "eBay-Bestellung nicht gefunden".into())
}

/// Every 10 minutes: new eBay orders and sales of articles.
pub async fn run(db: std::sync::Arc<Db>) {
    tokio::time::sleep(Duration::from_secs(20)).await;
    loop {
        if db.ebay_settings().connected() {
            match sync(&db).await {
                Ok(n) if n > 0 => tracing::info!("eBay: {n} Bestellung(en) übernommen"),
                Ok(_) => {}
                Err(e) => tracing::warn!("eBay-Bestellungen: {e}"),
            }
            if let Err(e) = crate::ebay_products::refresh_all(&db).await {
                tracing::warn!("eBay-Artikel: {e}");
            }
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    fn order(id: &str, sku: &str, paid: &str) -> Value {
        json!({
            "orderId": id, "orderPaymentStatus": paid, "orderFulfillmentStatus": "NOT_STARTED",
            "buyer": { "username": "kaeufer42" },
            "pricingSummary": { "total": { "value": "17.29", "currency": "EUR" }, "deliveryCost": { "value": "3.49", "currency": "EUR" } },
            "cancelStatus": { "cancelState": "NONE_REQUESTED" },
            "fulfillmentStartInstructions": [{ "shippingStep": { "shipTo": { "fullName": "Max Muster", "email": "max@members.ebay.de",
                "contactAddress": { "addressLine1": "Weg 1", "city": "Berlin", "postalCode": "10115", "countryCode": "DE" } } } }],
            "lineItems": [{ "lineItemId": "L1", "sku": sku, "title": "Kabelhalter", "quantity": 2, "lineItemCost": { "value": "13.80", "currency": "EUR" } }]
        })
    }

    #[test]
    fn imports_new_orders_and_links_custom_listings() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Kabelhalter 5er".into(), price: 6.9, cost: 1.2, ..Default::default() }).unwrap();
        assert_eq!(import(&db, &order("1-1", "x", "PENDING")).unwrap(), None, "unpaid orders wait");
        let oid = import(&db, &order("1-1", &format!("LAYRA-P{pid}"), "PAID")).unwrap().unwrap();
        let o = db.order(oid).unwrap().unwrap();
        assert_eq!((o.source.as_str(), o.status.as_str(), o.customer_name.as_str()), ("ebay", "offen", "Max Muster"));
        assert_eq!(o.customer_address, "Weg 1\n10115 Berlin");
        let items = db.items(oid).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].description.as_str(), items[0].unit_price, items[0].cost), ("Kabelhalter 5er", 6.9, 1.2));
        assert_eq!(items[1].unit_price, 3.49);
        assert_eq!(import(&db, &order("1-1", "x", "PAID")).unwrap(), None, "known and unchanged");
        let mut shipped = order("1-1", "x", "PAID");
        shipped["orderFulfillmentStatus"] = json!("FULFILLED");
        assert_eq!(import(&db, &shipped).unwrap(), Some(oid));
        assert_eq!(db.order(oid).unwrap().unwrap().status, "fertig");

        // custom listing of a request
        let req = db.create_request(&OrderInput { title: "Anfrage: Halter".into(), customer_name: "Erika".into(), ..Default::default() }, "shop", "r", "", "de").unwrap();
        let got = import(&db, &order("2-2", &format!("LAYRA-A{req}-1700000000"), "PAID")).unwrap();
        assert_eq!(got, Some(req));
        let r = db.order(req).unwrap().unwrap();
        assert_eq!((r.status.as_str(), r.customer_address.as_str()), ("offen", "Weg 1\n10115 Berlin"));
        assert_eq!(db.ebay_order_for(req).unwrap().ebay_order_id, "2-2");
    }
}
