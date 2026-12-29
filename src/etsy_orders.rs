//! Etsy orders (receipts): every paid Etsy order becomes a Layra order with the buyer's
//! address and the positions, the stock of the sold articles goes down (eBay follows), and
//! shipping (carrier + tracking number) is reported back to Etsy.

use crate::db::{now, Db, DbResult};
use crate::etsy::{id_of, money, Api};
use crate::orders::{ItemInput, OrderInput};
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS etsy_orders (
    receipt_id     TEXT PRIMARY KEY,
    order_id       INTEGER NOT NULL,
    buyer          TEXT NOT NULL DEFAULT '',
    total          REAL NOT NULL DEFAULT 0,
    pieces         INTEGER NOT NULL DEFAULT 1,
    status         TEXT NOT NULL DEFAULT '',
    paid           INTEGER NOT NULL DEFAULT 0,
    shipped        INTEGER NOT NULL DEFAULT 0,
    cancelled      INTEGER NOT NULL DEFAULT 0,
    payment_method TEXT NOT NULL DEFAULT '',
    invoice_id     INTEGER,
    carrier        TEXT NOT NULL DEFAULT '',
    tracking       TEXT NOT NULL DEFAULT '',
    shipped_at     TEXT NOT NULL DEFAULT '',
    created        TEXT NOT NULL,
    updated        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS etsy_orders_order ON etsy_orders(order_id);
"#;

/// Carriers for the ship dialog: (Layra code as for eBay, Etsy carrier_name).
pub const CARRIERS: &[(&str, &str)] = &[
    ("DHL", "dhl-germany"),
    ("Deutsche_Post", "deutsche-post"),
    ("Hermes", "hermes-de"),
    ("DPD", "dpd-de"),
    ("GLS", "gls"),
    ("UPS", "ups"),
    ("Other", "other"),
];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct EtsyOrder {
    pub receipt_id: String,
    pub order_id: i64,
    pub buyer: String,
    pub total: f64,
    pub pieces: i64,
    /// Etsy's status: paid, completed, canceled …
    pub status: String,
    pub paid: bool,
    pub shipped: bool,
    pub cancelled: bool,
    pub payment_method: String,
    pub invoice_id: Option<i64>,
    pub carrier: String,
    pub tracking: String,
    pub shipped_at: String,
    pub created: String,
    pub url: String,
}

impl Db {
    pub fn etsy_order_for(&self, order_id: i64) -> Option<EtsyOrder> {
        self.c()
            .query_row(
                "SELECT receipt_id, order_id, buyer, total, pieces, status, paid, shipped, cancelled, payment_method, invoice_id, carrier, tracking, shipped_at, created
                 FROM etsy_orders WHERE order_id = ?1 ORDER BY created DESC LIMIT 1",
                params![order_id],
                |r| {
                    let id: String = r.get(0)?;
                    Ok(EtsyOrder {
                        url: format!("https://www.etsy.com/your/orders/sold?order_id={id}"),
                        receipt_id: id,
                        order_id: r.get(1)?,
                        buyer: r.get(2)?,
                        total: r.get(3)?,
                        pieces: r.get(4)?,
                        status: r.get(5)?,
                        paid: r.get::<_, i64>(6)? != 0,
                        shipped: r.get::<_, i64>(7)? != 0,
                        cancelled: r.get::<_, i64>(8)? != 0,
                        payment_method: r.get(9)?,
                        invoice_id: r.get(10)?,
                        carrier: r.get(11)?,
                        tracking: r.get(12)?,
                        shipped_at: r.get(13)?,
                        created: r.get(14)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    /// (Layra order, paid, shipped, cancelled, invoice)
    #[allow(clippy::type_complexity)]
    fn etsy_order_known(&self, id: &str) -> DbResult<Option<(i64, bool, bool, bool, Option<i64>)>> {
        self.c()
            .query_row("SELECT order_id, paid, shipped, cancelled, invoice_id FROM etsy_orders WHERE receipt_id = ?1", params![id], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0, r.get::<_, i64>(3)? != 0, r.get(4)?))
            })
            .optional()
            .map_err(err)
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Readable payment method of a receipt.
fn payment_method(r: &Value) -> String {
    match s(r, "payment_method") {
        "" => String::new(),
        "cc" => "Kreditkarte".into(),
        "paypal" => "PayPal".into(),
        "apple_pay" => "Apple Pay".into(),
        "google" | "google_pay" | "android_pay" => "Google Pay".into(),
        "klarna" | "k_pay_in_4" | "k_pay_in_3" | "k_financing" => "Klarna".into(),
        "sofort" => "Sofort".into(),
        "ideal" => "iDEAL".into(),
        "bt" => "Überweisung".into(),
        "gift_card" | "giftcard" => "Etsy-Geschenkkarte".into(),
        other => other.replace('_', " "),
    }
}

/// Unix seconds → YYYY-MM-DD.
fn date(r: &Value, key: &str) -> Option<String> {
    let t = r.get(key).and_then(Value::as_i64)?;
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%d").to_string())
}

fn is_cancelled(r: &Value) -> bool {
    matches!(s(r, "status").to_lowercase().as_str(), "canceled" | "cancelled" | "fully refunded")
}

/// Name, address block and e-mail of the buyer.
fn ship_to(r: &Value) -> (String, String, String) {
    let mut lines = Vec::new();
    for k in ["first_line", "second_line"] {
        let l = s(r, k).trim();
        if !l.is_empty() {
            lines.push(l.to_string());
        }
    }
    let city = format!("{} {}", s(r, "zip").trim(), s(r, "city").trim()).trim().to_string();
    if !city.is_empty() {
        lines.push(city);
    }
    let country = s(r, "country_iso");
    if !country.is_empty() && country != "DE" {
        lines.push(country.to_string());
    }
    (s(r, "name").trim().to_string(), lines.join("\n"), s(r, "buyer_email").trim().to_string())
}

fn shipped_status(db: &Db, order_id: i64) -> &'static str {
    if db.order_invoice(order_id).ok().flatten().is_some() {
        "abgerechnet"
    } else {
        "fertig"
    }
}

fn write_invoice(db: &Db, order_id: i64, receipt: &str, method: &str, date: Option<&str>) -> Option<i64> {
    let how = if method.is_empty() { "über Etsy".to_string() } else { format!("{method} (über Etsy)") };
    let input = crate::orders::InvoiceInput { note: format!("Zahlungsart: {how}. Etsy-Bestellung {receipt}."), ..Default::default() };
    match db.create_invoice(order_id, &input) {
        Ok(inv) => {
            if let Err(e) = db.set_invoice_status(inv, "bezahlt", date) {
                tracing::warn!("Etsy: Rechnung {inv} nicht auf bezahlt gesetzt: {e}");
            }
            Some(inv)
        }
        Err(e) => {
            tracing::warn!("Etsy: keine Rechnung für Bestellung {receipt}: {e}");
            None
        }
    }
}

/// Takes one receipt from Etsy into Layra, completely or not at all. Returns the Layra order id if
/// something changed; `touched` gets the articles whose stock went down.
pub fn import(db: &Db, r: &Value, touched: &mut Vec<i64>) -> DbResult<Option<i64>> {
    db.atomic(|| take(db, r, touched))
}

fn take(db: &Db, r: &Value, touched: &mut Vec<i64>) -> DbResult<Option<i64>> {
    let Some(id) = id_of(r, "receipt_id") else { return Ok(None) };
    let paid = r.get("is_paid").and_then(Value::as_bool).unwrap_or(false);
    let shipped = r.get("is_shipped").and_then(Value::as_bool).unwrap_or(false);
    let cancelled = is_cancelled(r);
    let status = s(r, "status").to_string();
    let method = payment_method(r);
    let paid_date = date(r, "update_timestamp").or(date(r, "create_timestamp"));
    let settings = db.etsy_settings();
    let mail_invoice = |inv: i64| {
        if settings.mail_invoice {
            if let Err(e) = db.atomic(|| db.queue_invoice_mail(inv)) {
                tracing::warn!("Etsy: Rechnung {inv} nicht zum Versand vorgemerkt: {e}");
            }
        }
    };

    if let Some((order_id, old_paid, old_shipped, old_cancel, invoice)) = db.etsy_order_known(&id)? {
        if (old_paid, old_shipped, old_cancel) == (paid, shipped, cancelled) {
            return Ok(None);
        }
        db.c()
            .execute(
                "UPDATE etsy_orders SET paid = ?2, shipped = ?3, cancelled = ?4, status = ?5, updated = ?6 WHERE receipt_id = ?1",
                params![id, paid as i64, shipped as i64, cancelled as i64, status, now()],
            )
            .map_err(err)?;
        if settings.auto_invoice && paid && !old_paid && !cancelled && invoice.is_none() {
            if let Some(inv) = write_invoice(db, order_id, &id, &method, paid_date.as_deref()) {
                db.c().execute("UPDATE etsy_orders SET invoice_id = ?2 WHERE receipt_id = ?1", params![id, inv]).map_err(err)?;
                mail_invoice(inv);
            }
        }
        if let Some(ord) = db.order(order_id)? {
            if cancelled && !old_cancel && ord.status != "abgerechnet" {
                db.set_order_status(order_id, "storniert")?;
                if let Some(inv) = invoice.and_then(|i| db.invoice(i).ok().flatten()).filter(|i| i.status != "storniert") {
                    db.set_invoice_status(inv.id, "storniert", None)?;
                }
            } else if shipped && !old_shipped && (ord.status == "offen" || ord.status == "in_arbeit") {
                db.set_order_status(order_id, shipped_status(db, order_id))?;
            }
        }
        return Ok(Some(order_id));
    }
    // not paid yet, or cancelled before Layra ever saw it
    if !paid || cancelled {
        return Ok(None);
    }
    let (name, address, email) = ship_to(r);
    let transactions = r.get("transactions").and_then(Value::as_array).cloned().unwrap_or_default();
    let first = transactions.first().map(|t| s(t, "title").to_string()).unwrap_or_default();
    let title = if transactions.len() > 1 { format!("Etsy: {first} + {} weitere", transactions.len() - 1) } else { format!("Etsy: {first}") };
    let buyer = r.get("buyer_user_id").map(|x| x.to_string()).unwrap_or_default();
    let input = OrderInput {
        title: title.chars().take(200).collect(),
        customer_name: if name.is_empty() { format!("Etsy-Kunde {buyer}") } else { name.clone() },
        customer_address: address,
        customer_email: email,
        status: None,
        note: format!("Etsy-Bestellung {id}"),
    };
    let oid = db.create_request(&input, "etsy", &id, s(r, "message_from_buyer"), "de")?;
    let mut pieces = 0;
    // of the first article with one
    let mut shipping_id = None;
    for t in &transactions {
        let qty = t.get("quantity").and_then(Value::as_i64).unwrap_or(1).max(1);
        pieces += qty;
        let sku = s(t, "sku");
        let parsed = crate::variants::parse_sku(sku);
        let pid = parsed.map(|x| x.0).or_else(|| db.product_by_etsy_listing(&id_of(t, "listing_id").unwrap_or_default()));
        let product = pid.map(|pid| db.product(pid)).transpose()?.flatten();
        let variant = parsed.and_then(|x| x.1).and_then(|vid| db.variant(vid).ok().flatten()).filter(|v| Some(v.product_id) == pid);
        let variant_label = match &variant {
            Some(v) => Some(v.label(&db.variant_attrs(v.product_id))),
            None => {
                let vs: Vec<String> = t
                    .get("variations")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|x| format!("{}: {}", s(x, "formatted_name"), s(x, "formatted_value"))).collect())
                    .unwrap_or_default();
                (!vs.is_empty()).then(|| vs.join(", "))
            }
        };
        let description = match &product {
            Some(p) => [Some(p.name.clone()), variant_label, Some(p.description.trim().to_string()).filter(|d| !d.is_empty())]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n"),
            None => [Some(s(t, "title").to_string()), variant_label].into_iter().flatten().collect::<Vec<_>>().join("\n"),
        };
        db.add_item(
            oid,
            &ItemInput { job_id: None, description, quantity: Some(qty as f64), unit_price: money(t, "price"), cost: product.as_ref().map_or(0.0, |p| p.cost) },
        )?;
        // the pieces leave the stock (Etsy has already lowered its own quantity)
        if let Some(p) = product {
            shipping_id = shipping_id.or(p.shipping_id);
            let note = format!("Etsy-Bestellung {id}");
            let m = crate::inventory::Move { reason: "etsy", note: &note, job_id: None, order_id: Some(oid), more_jobs: &[] };
            let r = db.atomic(|| match &variant {
                Some(v) => db.adjust_variant_stock(v.id, -qty, &m),
                None if db.has_variants(p.id) => Ok(0),
                None => db.adjust_product_stock(p.id, -qty, &m),
            });
            match r {
                Ok(_) => touched.push(p.id),
                Err(e) => tracing::warn!("Etsy: Bestand von {} nicht angepasst: {e}", p.name),
            }
        }
    }
    let discount = money(r, "discount_amt");
    if discount > 0.004 {
        db.add_discount_item(oid, "Etsy-Rabatt", discount)?;
    }
    let shipping = money(r, "total_shipping_cost");
    if shipping > 0.0 {
        // named after the shipping method of the (first) article, with its postage as cost
        let method = shipping_id.and_then(|sid| db.shipping_method(sid).ok().flatten());
        let (description, cost) = match &method {
            Some(m) => (m.item_text(), m.cost),
            None => ("Versand".to_string(), 0.0),
        };
        db.add_item(oid, &ItemInput { job_id: None, description, quantity: Some(1.0), unit_price: shipping, cost })?;
        if let Some(m) = method {
            db.set_order_shipping(oid, Some(m.id))?;
        }
    }
    db.set_order_status(oid, "offen")?;
    let invoice = if settings.auto_invoice { write_invoice(db, oid, &id, &method, paid_date.as_deref()) } else { None };
    // the first sync also brings orders of the last weeks: those already shipped get no mail
    let old = shipped && db.setting("etsy_orders_since").is_none();
    if let Some(inv) = invoice.filter(|_| !old) {
        mail_invoice(inv);
    }
    if shipped {
        db.set_order_status(oid, shipped_status(db, oid))?;
    }
    let total = money(r, "grandtotal");
    // when it was bought, not when Layra heard of it
    let bought = r.get("created_timestamp").and_then(Value::as_i64).and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map_or_else(now, |t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    db.c()
        .execute(
            "INSERT INTO etsy_orders (receipt_id, order_id, buyer, total, pieces, status, paid, shipped, cancelled, payment_method, invoice_id, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11, ?12)",
            params![id, oid, name, total, pieces, status, paid as i64, shipped as i64, method, invoice, bought, now()],
        )
        .map_err(err)?;
    if !shipped {
        db.queue_order_notice("etsy", &id, oid);
    }
    tracing::info!("Etsy: Bestellung {id} von {name} → Auftrag {}", crate::orders::order_number(oid));
    Ok(Some(oid))
}

/// Fetches new and changed Etsy orders. Returns how many Layra orders changed.
pub async fn sync(db: &Db) -> DbResult<usize> {
    let api = Api::new(db).await?;
    let since: i64 = db.setting("etsy_orders_since").and_then(|x| x.parse().ok()).unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(30)).timestamp());
    let started = (chrono::Utc::now() - chrono::Duration::minutes(5)).timestamp();
    let mut changed = 0;
    let mut failed = None;
    let mut touched = Vec::new();
    let mut offset = 0;
    loop {
        let v = api.get(&format!("{}/receipts?min_last_modified={since}&limit=100&offset={offset}&sort_on=updated&sort_order=asc", api.shop())).await?;
        let list = v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        for r in &list {
            match import(db, r, &mut touched) {
                Ok(Some(_)) => changed += 1,
                Ok(None) => {}
                // asked for again the next time, the others do not wait for it
                Err(e) => {
                    let id = id_of(r, "receipt_id").unwrap_or_default();
                    tracing::error!("Etsy: Bestellung {id} nicht übernommen: {e}");
                    failed.get_or_insert_with(|| format!("Bestellung {id} nicht übernommen: {e}"));
                }
            }
        }
        let count = v.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
        offset += list.len();
        if list.is_empty() || offset >= count {
            break;
        }
    }
    if failed.is_none() {
        db.set_setting("etsy_orders_since", &started.to_string())?;
    }
    db.set_setting("etsy_orders_checked", &now())?;
    // the stock went down: eBay gets the new quantity (Etsy has it already)
    touched.sort_unstable();
    touched.dedup();
    if db.ebay_settings().connected() {
        for pid in touched {
            if db.ebay_product(pid)?.is_some_and(|e| e.enabled || e.status == "aktiv") {
                if let Err(e) = crate::ebay_products::sync(db, pid).await {
                    tracing::warn!("eBay: Bestand von Artikel {pid} nach Etsy-Verkauf nicht übertragen: {e}");
                }
            }
        }
    }
    failed.map_or(Ok(changed), Err)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShipInput {
    pub carrier: String,
    pub tracking: String,
}

/// Reports the shipment to Etsy: with a tracking number as shipment, without one the order is
/// just marked as shipped.
pub async fn ship(db: &Db, order_id: i64, input: &ShipInput) -> DbResult<EtsyOrder> {
    let e = db.etsy_order_for(order_id).ok_or("Der Auftrag ist keine Etsy-Bestellung")?;
    if e.cancelled {
        return Err("Die Etsy-Bestellung ist storniert".into());
    }
    let api = Api::new(db).await?;
    let carrier = CARRIERS.iter().find(|(k, _)| *k == input.carrier.trim()).map(|x| x.1).unwrap_or("other");
    let tracking = input.tracking.trim().replace(' ', "");
    let path = format!("{}/receipts/{}", api.shop(), e.receipt_id);
    if tracking.is_empty() {
        api.form(reqwest::Method::PUT, &path, &[("was_shipped", "true".into())]).await?;
    } else {
        api.form(reqwest::Method::POST, &format!("{path}/tracking"), &[("tracking_code", tracking.clone()), ("carrier_name", carrier.to_string())]).await?;
    }
    db.c()
        .execute(
            "UPDATE etsy_orders SET carrier = ?2, tracking = ?3, shipped_at = ?4, shipped = 1, updated = ?4 WHERE receipt_id = ?1",
            params![e.receipt_id, input.carrier.trim(), tracking, now()],
        )
        .map_err(err)?;
    if let Some(o) = db.order(order_id)? {
        if o.status == "offen" || o.status == "in_arbeit" {
            db.set_order_status(order_id, shipped_status(db, order_id))?;
        }
    }
    db.etsy_order_for(order_id).ok_or_else(|| "Etsy-Bestellung nicht gefunden".into())
}

/// Every 10 minutes: new Etsy orders, then the articles.
pub async fn run(db: std::sync::Arc<Db>) {
    tokio::time::sleep(Duration::from_secs(40)).await;
    loop {
        if db.etsy_settings().connected() {
            let _busy = crate::tasks::busy().await;
            let mut error = None;
            match sync(&db).await {
                Ok(n) if n > 0 => tracing::info!("Etsy: {n} Bestellung(en) übernommen"),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("Etsy-Bestellungen: {e}");
                    error = Some(format!("Bestellungen: {e}"));
                }
            }
            if let Err(e) = crate::etsy_products::refresh_all(&db).await {
                tracing::warn!("Etsy-Artikel: {e}");
                error.get_or_insert(format!("Artikel: {e}"));
            }
            crate::status::etsy_sync_result(error);
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;
    use serde_json::json;

    fn receipt(id: i64, sku: &str, qty: i64) -> Value {
        json!({
            "receipt_id": id, "status": "Paid", "is_paid": true, "is_shipped": false, "payment_method": "cc",
            "name": "Erika Muster", "first_line": "Weg 1", "zip": "10115", "city": "Berlin", "country_iso": "DE", "buyer_email": "e@x.de",
            "buyer_user_id": 77, "message_from_buyer": "Bitte in Rot", "create_timestamp": 1765500000, "update_timestamp": 1765500000,
            "grandtotal": { "amount": 2449, "divisor": 100, "currency_code": "EUR" },
            "total_shipping_cost": { "amount": 499, "divisor": 100, "currency_code": "EUR" },
            "discount_amt": { "amount": 100, "divisor": 100, "currency_code": "EUR" },
            "transactions": [{ "transaction_id": 1, "listing_id": 111, "title": "Vase aus PLA", "sku": sku, "quantity": qty,
                "price": { "amount": 1025, "divisor": 100, "currency_code": "EUR" }, "variations": [] }]
        })
    }

    #[test]
    fn no_invoice_mail_when_switched_off_or_shipped_long_ago() {
        let db = Db::open_memory();
        let mut old = receipt(1, "x", 1);
        old["is_shipped"] = json!(true);
        import(&db, &old, &mut Vec::new()).unwrap().unwrap();
        assert_eq!(db.waiting_invoice_mails(), Vec::<i64>::new(), "shipped before the first sync");
        assert!(db.waiting_order_notices().is_empty(), "already shipped: nothing to tell");
        db.set_setting("etsy", &json!({ "mail_invoice": false }).to_string()).unwrap();
        import(&db, &receipt(2, "x", 1), &mut Vec::new()).unwrap().unwrap();
        assert_eq!(db.invoices().unwrap().len(), 2);
        assert_eq!(db.waiting_invoice_mails(), Vec::<i64>::new(), "switched off");
    }

    #[test]
    fn imports_receipts_lowers_stock_and_follows_status() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), price: 10.25, cost: 2.0, ..Default::default() }).unwrap();
        db.set_product_stock(pid, 5, &crate::inventory::Move::new("korrektur")).unwrap();
        let mut touched = Vec::new();
        let mut unpaid = receipt(1, "x", 1);
        unpaid["is_paid"] = json!(false);
        assert_eq!(import(&db, &unpaid, &mut touched).unwrap(), None, "unpaid receipts wait");

        let r = receipt(2, &format!("LAYRA-P{pid}"), 2);
        let oid = import(&db, &r, &mut touched).unwrap().unwrap();
        assert_eq!(db.waiting_order_notices().last().map(|n| n.1), Some(oid), "the owner hears of it");
        assert_eq!(touched, vec![pid]);
        assert_eq!(db.products().unwrap()[0].stock, 3);
        let o = db.order(oid).unwrap().unwrap();
        assert_eq!((o.source.as_str(), o.status.as_str(), o.customer_address.as_str()), ("etsy", "offen", "Weg 1\n10115 Berlin"));
        assert_eq!(o.message, "Bitte in Rot");
        let items = db.items(oid).unwrap();
        let total: f64 = items.iter().map(|i| i.total()).sum();
        assert!((total - 24.49).abs() < 0.005, "{total}");
        assert_eq!((items[0].unit_price, items[0].cost), (10.25, 2.0));
        let inv = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(oid)).unwrap();
        assert_eq!((inv.status.as_str(), inv.paid_date.as_deref()), ("bezahlt", Some("2025-12-12")));
        assert_eq!(db.waiting_invoice_mails(), vec![inv.id]);
        assert!(inv.note.starts_with("Zahlungsart: Kreditkarte (über Etsy)."));
        let e = db.etsy_order_for(oid).unwrap();
        assert_eq!((e.pieces, e.total), (2, 24.49));
        // fees are estimated and stay internal
        let f = db.order_fees(oid, &db.ebay_settings()).unwrap();
        assert_eq!((f.platform, f.estimated), ("etsy", true));
        assert_eq!(f.amount, db.etsy_settings().estimate_fee(24.49, 2));

        assert_eq!(import(&db, &r, &mut touched).unwrap(), None, "known and unchanged");
        assert_eq!(db.products().unwrap()[0].stock, 3, "stock only once");
        let mut shipped = r.clone();
        shipped["is_shipped"] = json!(true);
        assert_eq!(import(&db, &shipped, &mut touched).unwrap(), Some(oid));
        assert_eq!(db.order(oid).unwrap().unwrap().status, "abgerechnet");

        // a variant, matched by its SKU
        let input = crate::variants::VariantsInput {
            attrs: "Farbe".into(),
            variants: vec![crate::variants::VariantInput { values: vec!["Rot".into()], stock: Some(2), ..Default::default() }],
        };
        let v = db.set_variants(pid, &input).unwrap().remove(0);
        let oid2 = import(&db, &receipt(3, &v.sku(), 1), &mut touched).unwrap().unwrap();
        assert!(db.items(oid2).unwrap()[0].description.starts_with("Vase\nFarbe: Rot"));
        assert_eq!(db.variant(v.id).unwrap().unwrap().stock, 1);

        // cancelled on Etsy: order and invoice are cancelled
        let mut c = receipt(3, &v.sku(), 1);
        c["status"] = json!("Canceled");
        import(&db, &c, &mut touched).unwrap();
        assert_eq!(db.order(oid2).unwrap().unwrap().status, "storniert");
        let inv2 = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(oid2)).unwrap();
        assert_eq!(inv2.status, "storniert");
    }
}
