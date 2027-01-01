//! eBay orders (Fulfillment API): every paid eBay order becomes a Layra order with the buyer's
//! address and the positions, a purchase of a custom listing ("Reserviert für …") is linked to
//! its Layra order, and shipping (carrier + tracking number) is reported back to eBay.

use crate::customer_mails::When;
use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::ebay::Api;
use crate::orders::{round2, ItemInput, OrderInput};
use crate::sql::{params, OptionalExtension};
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

pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("ebay_orders", "payment_method", "TEXT NOT NULL DEFAULT ''"),
    ("ebay_orders", "invoice_id", "INTEGER"),
    ("ebay_orders", "fee", "REAL"),
    ("ebay_orders", "ship_by", "TEXT NOT NULL DEFAULT ''"),
    ("ebay_orders", "refunded", "REAL NOT NULL DEFAULT 0"),
    ("ebay_orders", "cancel_asked", "INTEGER NOT NULL DEFAULT 0"),
    ("ebay_orders", "asked_name", "TEXT"),
    // cancelled, and the order went on without this purchase
    ("ebay_orders", "dropped", "INTEGER NOT NULL DEFAULT 0"),
    // when the data of the buyer were deleted, see `ebay_deletion`
    ("ebay_orders", "erased", "TEXT NOT NULL DEFAULT ''"),
];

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

/// "Deutsche_Post" → "Deutsche Post", other names stay.
pub fn carrier_name(code: &str) -> &str {
    CARRIERS.iter().find(|(k, _)| *k == code).map_or(code, |(_, name)| name)
}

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
    /// Readable, e.g. "PayPal".
    pub payment_method: String,
    pub invoice_id: Option<i64>,
    pub cancelled: bool,
    pub carrier: String,
    pub tracking: String,
    pub shipped: String,
    pub created: String,
    /// The fees eBay charged for the order (totalMarketplaceFee), once eBay reports them.
    pub fee: Option<f64>,
    /// Until when the parcel has to be handed over (UTC), empty if eBay gives no date.
    pub ship_by: String,
    /// What the buyer got back so far.
    pub refunded: f64,
    /// The buyer asked to cancel and waits for an answer on eBay.
    pub cancel_asked: bool,
    /// Last change that came from eBay.
    pub updated: String,
    /// Name in the order before eBay's name and address took its place, None if it kept its own.
    pub asked_name: Option<String>,
}

impl EbayOrder {
    /// Who asked for the custom order, if the buyer seems to be somebody else: everybody can
    /// buy the listing. `buyer` is the name in the order now.
    pub fn asked_by_other(&self, buyer: &str) -> Option<&str> {
        self.asked_name.as_deref().filter(|n| !self.cancelled && !n.is_empty() && !may_be_same(n, buyer))
    }
}

/// eBay fees of an order, for the profit overview (never printed on an invoice).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OrderFees {
    pub amount: f64,
    /// true: estimated from the fee settings, false: as eBay charged it.
    pub estimated: bool,
    /// "bestellung" (sold on eBay/Etsy) or "angebot" (custom listing still running).
    pub source: &'static str,
    /// "ebay" or "etsy".
    pub platform: &'static str,
}

/// The order on eBay as the seller sees it; the label is bought there.
pub fn order_url(id: &str, sandbox: bool) -> String {
    let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || "-!".contains(*c)).collect();
    format!("https://www.{}ebay.de/mesh/ord/details?mode=SH&orderid={id}", if sandbox { "sandbox." } else { "" })
}

impl Db {
    /// The purchase an order is about: the latest one, a cancelled one only if there is no other
    /// and the order was not taken up again.
    pub fn ebay_order_for(&self, order_id: i64) -> Option<EbayOrder> {
        let sql = format!(
            "SELECT ebay_order_id, order_id, buyer, total, payment, fulfillment, cancelled, carrier, tracking, shipped, created,
                    payment_method, invoice_id, fee, ship_by, refunded, cancel_asked, updated, asked_name, order_id
             FROM ebay_orders WHERE order_id {IN_LIST} AND dropped = 0 ORDER BY cancelled, created DESC"
        );
        let found = self.select_of(Of::Order, "ebay_order", order_id, &sql, |r| {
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
                payment_method: r.get(11)?,
                invoice_id: r.get(12)?,
                fee: r.get(13)?,
                ship_by: r.get(14)?,
                refunded: r.get(15)?,
                cancel_asked: r.get::<_, i64>(16)? != 0,
                updated: r.get(17)?,
                asked_name: r.get(18)?,
            })
        });
        found.ok()?.into_iter().next()
    }

    /// Whether an order was ever bought on eBay, also if the purchase was cancelled.
    pub fn bought_on_ebay(&self, order_id: i64) -> DbResult<bool> {
        let c = self.c();
        let row = c.query_row("SELECT ebay_order_id FROM ebay_orders WHERE order_id = ?1 LIMIT 1", params![order_id], |r| r.get::<_, String>(0));
        Ok(row.optional().map_err(err)?.is_some())
    }

    /// The order goes on without the purchase that was cancelled, its label is of no use any more.
    pub fn drop_purchase(&self, order_id: i64) -> DbResult<()> {
        let c = self.c();
        c.execute("UPDATE ebay_orders SET dropped = 1 WHERE order_id = ?1 AND cancelled = 1", params![order_id]).map_err(err)?;
        c.execute("UPDATE ship_labels SET old = 1 WHERE order_id = ?1", params![order_id]).map_err(err)?;
        Ok(())
    }

    /// eBay fees of an order: the real ones once eBay reports them, else estimated from the
    /// settings on the eBay total (incl. shipping). A running custom listing is estimated on
    /// its price. None for orders that have nothing to do with eBay.
    pub fn order_fees(&self, order_id: i64, settings: &crate::ebay::EbaySettings) -> Option<OrderFees> {
        if let Some(e) = self.etsy_order_for(order_id) {
            // Etsy reports no fees per order: always estimated (cancelled: credited)
            let amount = if e.cancelled { 0.0 } else { self.etsy_settings().estimate_fee(e.total, e.pieces) };
            return Some(OrderFees { amount, estimated: true, source: "bestellung", platform: "etsy" });
        }
        if let Some(e) = self.ebay_order_for(order_id) {
            if e.cancelled {
                // eBay credits the fees of a cancelled order
                return Some(OrderFees { amount: 0.0, estimated: e.fee.is_none(), source: "bestellung", platform: "ebay" });
            }
            return Some(match e.fee {
                Some(f) => OrderFees { amount: round2(f), estimated: false, source: "bestellung", platform: "ebay" },
                None => OrderFees { amount: settings.estimate_fee(e.total), estimated: true, source: "bestellung", platform: "ebay" },
            });
        }
        let order = self.order(order_id).ok().flatten()?;
        let listing = self.ebay_listing(order_id).filter(|l| l.status == "aktiv");
        if listing.is_none() && crate::workflow::sold_direct(self, order_id) {
            return None;
        }
        // everything is sold on eBay, so orders without a listing are estimated on their total
        if listing.is_none() && (!settings.fee_all_orders || order.status == "storniert") {
            return None;
        }
        let items = self.items(order_id).ok()?;
        let shipping: Vec<f64> = items.iter().filter(|i| crate::discounts::is_shipping(&i.description)).map(|i| i.total()).collect();
        let (mut total, source) = match &listing {
            // eBay takes its share of the shipping, too, which the buyer pays on top of the price
            Some(l) => (l.price + if settings.exclude_shipping { shipping.iter().sum() } else { 0.0 }, "angebot"),
            None => (items.iter().map(|i| i.total()).sum(), "auftrag"),
        };
        // without a shipping position the cheapest method, as the shop estimate
        if shipping.is_empty() {
            total += self.cheapest_shipping();
        }
        Some(OrderFees { amount: settings.estimate_fee(total), estimated: true, source, platform: "ebay" })
    }

    /// Cheapest shipping method the buyer pays.
    pub fn cheapest_method(&self) -> Option<crate::shipping::ShippingMethod> {
        self.shipping_methods().unwrap_or_default().into_iter().filter(|m| !m.archived && m.price > 0.0).min_by(|a, b| a.price.total_cmp(&b.price))
    }

    /// Its price, 0 without methods.
    pub fn cheapest_shipping(&self) -> f64 {
        self.cheapest_method().map_or(0.0, |m| m.price)
    }

    fn ebay_orders_without_tracking(&self, since: &str) -> DbResult<Vec<String>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT ebay_order_id FROM ebay_orders WHERE fulfillment IN ('FULFILLED', 'IN_PROGRESS') AND tracking = '' AND cancelled = 0 AND erased = ''
                 AND updated >= ?1 ORDER BY updated DESC LIMIT 20",
            )
            .map_err(err)?;
        let rows = st.query_map(params![since], |r| r.get::<_, String>(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Takes the first shipment with a number from eBay's answer (getShippingFulfillments).
    fn save_ebay_tracking(&self, id: &str, answer: &Value) -> DbResult<bool> {
        let list = answer.get("fulfillments").and_then(Value::as_array);
        let Some(f) = list.into_iter().flatten().find(|f| !s(f, "/shipmentTrackingNumber").trim().is_empty()) else {
            return Ok(false);
        };
        // "2026-12-25T10:00:00.000Z" as Layra writes times
        let shipped = s(f, "/shippedDate").get(..19).map(|d| format!("{d}Z")).unwrap_or_else(now);
        self.c()
            .execute(
                "UPDATE ebay_orders SET carrier = ?2, tracking = ?3, shipped = ?4 WHERE ebay_order_id = ?1",
                params![id, s(f, "/shippingCarrierCode").trim(), s(f, "/shipmentTrackingNumber").trim(), shipped],
            )
            .map_err(err)?;
        Ok(true)
    }

    /// (Layra order, fulfillment, cancelled, payment, invoice, name before the purchase)
    #[allow(clippy::type_complexity)]
    fn ebay_order_known(&self, id: &str) -> DbResult<Option<(i64, String, bool, String, Option<i64>, Option<String>)>> {
        self.c()
            .query_row("SELECT order_id, fulfillment, cancelled, payment, invoice_id, asked_name FROM ebay_orders WHERE ebay_order_id = ?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .optional()
            .map_err(err)
    }
}

fn s<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or("")
}

fn amount(v: &Value, ptr: &str) -> f64 {
    let n: Option<f64> = v.pointer(ptr).and_then(|a| a.get("value")).and_then(|x| x.as_str().and_then(|t| t.parse().ok()).or(x.as_f64()));
    n.filter(|n| n.is_finite()).unwrap_or(0.0)
}

/// Names and total discount of the promotions (coupons) applied to the line items. A coupon
/// Layra made for a discount code (same promotion id, or the code in the description) is
/// named by that code, so the order counts for it.
fn promotions(db: &Db, items: &[Value]) -> (Vec<String>, f64) {
    let codes: Vec<String> = db.discount_codes().map(|l| l.into_iter().map(|d| d.code).collect()).unwrap_or_default();
    let mut names: Vec<String> = Vec::new();
    let mut sum = 0.0;
    for p in items.iter().filter_map(|l| l.get("appliedPromotions").and_then(Value::as_array)).flatten() {
        sum += amount(p, "/discountAmount").abs();
        let desc = s(p, "/description").trim().to_string();
        let words: Vec<String> = desc.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).map(str::to_uppercase).collect();
        let name = db
            .discount_code_by_promotion(s(p, "/promotionId"))
            .ok()
            .flatten()
            .or_else(|| codes.iter().find(|c| words.contains(c)).cloned())
            .unwrap_or(desc);
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    (names, (sum * 100.0).round() / 100.0)
}

/// Readable payment method of an order.
fn payment_method(o: &Value) -> String {
    let m = s(o, "/paymentSummary/payments/0/paymentMethod");
    match m {
        "" => String::new(),
        "PAYPAL" => "PayPal".into(),
        "CREDIT_CARD" | "INTEGRATED_MERCHANT_CREDIT_CARD" => "Kreditkarte".into(),
        "EBAY" => "eBay-Zahlungsabwicklung".into(),
        "APPLE_PAY" => "Apple Pay".into(),
        "GOOGLE_PAY" => "Google Pay".into(),
        "BANK_TRANSFER" | "ESCROW" | "MONEY_ORDER" => "Überweisung".into(),
        "DIRECT_DEBIT" => "Lastschrift".into(),
        "CASH_ON_PICKUP" | "CASH_IN_PERSON" => "Barzahlung bei Abholung".into(),
        "CASH_ON_DELIVERY" => "Nachnahme".into(),
        "KLARNA" | "PAY_LATER" | "PAY_UPON_INVOICE" => "Rechnungskauf (Klarna)".into(),
        other => other.replace('_', " ").to_lowercase(),
    }
}

/// When eBay says the money arrived (YYYY-MM-DD).
fn paid_date(o: &Value) -> Option<String> {
    let d = s(o, "/paymentSummary/payments/0/paymentDate");
    let d = if d.is_empty() { s(o, "/creationDate") } else { d };
    d.get(..10).map(str::to_string)
}

fn invoice_note(id: &str, method: &str, paid: bool) -> String {
    let how = if method.is_empty() { "über eBay".to_string() } else { format!("{method} (über eBay)") };
    if paid {
        format!("Zahlungsart: {how}. eBay-Bestellung {id}.")
    } else {
        format!("Zahlungsart: {how}. Die Zahlung ist noch offen. eBay-Bestellung {id}.")
    }
}

/// Writes the invoice for an eBay order, paid or open as eBay says. `asked`: name of the
/// customer of a custom order before eBay's took its place.
fn write_invoice(db: &Db, order_id: i64, o: &Value, asked: Option<&str>) -> DbResult<Option<i64>> {
    let (ebay_id, paid) = (s(o, "/orderId"), is_paid(s(o, "/orderPaymentStatus")));
    // already written by hand: no second one for the same purchase
    let inv = match db.order_invoice(order_id)? {
        Some(i) if (i.total - amount(o, "/pricingSummary/total")).abs() < 0.01 => i.id,
        Some(_) => return Ok(None),
        None => match db.create_invoice(order_id, &crate::orders::InvoiceInput { note: invoice_note(ebay_id, &payment_method(o), paid), ..Default::default() }) {
            Ok(inv) => {
                // everybody can buy a custom listing: the invoice names the buyer, so it goes to
                // the address eBay gives for the buyer if that is not the customer
                let (name, _, email) = ship_to(o);
                if asked.is_some_and(|a| !a.is_empty() && !may_be_same(a, &name)) {
                    db.c().execute("UPDATE invoices SET customer_email = ?2 WHERE id = ?1", params![inv, email]).map_err(err)?;
                }
                inv
            }
            Err(e) => {
                tracing::warn!("eBay: keine Rechnung für Bestellung {ebay_id}: {e}");
                return Ok(None);
            }
        },
    };
    if paid {
        if let Err(e) = db.set_invoice_status(inv, "bezahlt", paid_date(o).as_deref()) {
            tracing::warn!("eBay: Rechnung {inv} nicht auf bezahlt gesetzt: {e}");
        }
    }
    Ok(Some(inv))
}

/// Orders with these statuses move on when the parcel is handed over.
const NOT_SHIPPED: &[&str] = &["offen", "in_arbeit", "fertig"];

/// Status of a shipped order: "abgerechnet" once it has an invoice, else "fertig".
fn shipped_status(db: &Db, order_id: i64) -> &'static str {
    if db.order_invoice(order_id).ok().flatten().is_some() {
        "abgerechnet"
    } else {
        "fertig"
    }
}

/// The earliest day a parcel of the order has to be handed over (as eBay writes it, UTC).
fn ship_by(items: &[Value]) -> String {
    items.iter().map(|l| s(l, "/lineItemFulfillmentInstructions/shipByDate")).filter(|d| !d.is_empty()).min().unwrap_or("").to_string()
}

/// Sum of all refunds of an order.
fn refunded(o: &Value) -> f64 {
    let list = o.pointer("/paymentSummary/refunds").and_then(Value::as_array);
    round2(list.into_iter().flatten().filter(|r| s(r, "/refundStatus") != "FAILED").map(|r| amount(r, "/amount")).sum())
}

/// Whether the positions of an order add up to what was paid on eBay.
fn sum_fits(db: &Db, order_id: i64, o: &Value) -> DbResult<bool> {
    Ok((db.items(order_id)?.iter().map(|i| i.total()).sum::<f64>() - amount(o, "/pricingSummary/total")).abs() < 0.01)
}

/// Brings the positions of a bought custom listing in line with what was paid on eBay: the
/// shipping costs of the listing and coupons. Returns whether the sum fits now.
fn settle_custom_order(db: &Db, order_id: i64, o: &Value, items: &[Value]) -> DbResult<bool> {
    let fits = || sum_fits(db, order_id, o);
    if fits()? {
        return Ok(true);
    }
    let (names, promo) = promotions(db, items);
    if promo > 0.004 {
        let label = if names.is_empty() { "eBay-Rabatt".to_string() } else { format!("eBay-Rabatt: {}", names.join(", ")) };
        db.add_discount_item(order_id, &label, promo)?;
    }
    let shipping = amount(o, "/pricingSummary/deliveryCost");
    let position = db.items(order_id)?.into_iter().find(|i| !i.discount && crate::discounts::is_shipping(&i.description));
    match position {
        Some(i) if !fits()? && db.ebay_settings().exclude_shipping => {
            let input = ItemInput { job_id: i.job_id, description: i.description.clone(), quantity: Some(1.0), unit_price: shipping, cost: i.cost };
            db.update_item(i.id, &input)?;
        }
        None if shipping > 0.0 => {
            let known = db.order_shipping(order_id).and_then(|id| db.shipping_method(id).ok().flatten());
            let method = known.or_else(|| db.shipping_methods().ok()?.into_iter().find(|m| !m.archived && (m.price - shipping).abs() < 0.005));
            let (description, cost) = method.as_ref().map_or(("Versand".to_string(), 0.0), |m| (m.item_text(), m.cost));
            db.add_item(order_id, &ItemInput { job_id: None, description, quantity: Some(1.0), unit_price: shipping, cost })?;
        }
        _ => {}
    }
    fits()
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

/// Whether two names may stand for the same person, as "Max" or "M. Muster" and "Max Muster".
fn may_be_same(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<String> { s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 1).map(str::to_string).collect() };
    let (a, b) = (words(a), words(b));
    a.iter().any(|x| b.iter().any(|y| x.starts_with(y.as_str()) || y.starts_with(x.as_str())))
}

/// The purchase of a custom listing fell through: the order gets back the name from before, so
/// that the next quote does not carry the name and address of this buyer. What was changed by
/// hand since then stays.
fn forget_buyer(db: &Db, ord: &crate::orders::Order, asked: &str, o: &Value) -> DbResult<()> {
    let (name, address, email) = ship_to(o);
    let from_ebay = |ours: &str, theirs: &str| theirs.is_empty() || ours == theirs;
    if from_ebay(&ord.customer_name, &name) && from_ebay(&ord.customer_address, &address) {
        db.c()
            .execute(
                "UPDATE orders SET customer_name = ?2, customer_address = '', customer_email = CASE WHEN customer_email = ?3 THEN '' ELSE customer_email END WHERE id = ?1",
                params![ord.id, asked, email],
            )
            .map_err(err)?;
    }
    Ok(())
}

/// The custom listing that was bought is over: "verkauft", or "beendet" if the purchase was
/// cancelled, so that the next quote makes a new one. A newer listing of the order stays.
fn close_listing(db: &Db, order_id: i64, items: &[Value], status: &str) -> DbResult<()> {
    if let Some(mut l) = db.ebay_listing(order_id).filter(|l| items.iter().any(|i| s(i, "/sku") == l.sku)) {
        (l.status, l.checked) = (status.into(), now());
        db.save_listing(&l)?;
    }
    Ok(())
}

/// "LAYRA-A12-1700000000" → 12 (custom listing of order 12)
fn custom_order_id(sku: &str) -> Option<i64> {
    sku.strip_prefix("LAYRA-A")?.split('-').next()?.parse().ok()
}

/// "LAYRA-P7" or "LAYRA-P7-V3" (variant 3) → 7 (catalog article 7)
fn product_id(sku: &str) -> Option<i64> {
    crate::variants::parse_sku(sku).map(|(p, _)| p)
}

/// What the buyer chose in a listing with variants, in eBay's words: "Farbe: Rot, Größe: M"
fn variation(item: &Value) -> Option<String> {
    let chosen = item.get("variationAspects")?.as_array()?;
    let chosen: Vec<String> = chosen.iter().map(|a| format!("{}: {}", s(a, "/name"), s(a, "/value"))).collect();
    Some(chosen.join(", ")).filter(|c| !c.is_empty())
}

/// The money arrived. Paid orders stay paid when a part of it goes back.
fn is_paid(payment: &str) -> bool {
    matches!(payment, "PAID" | "PARTIALLY_REFUNDED")
}

/// Takes one order from eBay into Layra, completely or not at all. Returns the Layra order id if
/// something changed.
pub fn import(db: &Db, o: &Value) -> DbResult<Option<i64>> {
    db.atomic(|| take(db, o))
}

fn take(db: &Db, o: &Value) -> DbResult<Option<i64>> {
    let id = s(o, "/orderId").to_string();
    if id.is_empty() {
        return Ok(None);
    }
    let payment = s(o, "/orderPaymentStatus").to_string();
    let fulfillment = s(o, "/orderFulfillmentStatus").to_string();
    let cancelled = matches!(s(o, "/cancelStatus/cancelState"), "CANCELED" | "CANCELLED");
    let buyer = s(o, "/buyer/username").to_string();
    let total = amount(o, "/pricingSummary/total");
    // what eBay charged (commission + fixed fee); missing until eBay has calculated it
    let fee = Some(amount(o, "/totalMarketplaceFee")).filter(|f| *f > 0.0);
    let items = o.get("lineItems").and_then(Value::as_array).cloned().unwrap_or_default();
    let line_items: Vec<Value> = items.iter().map(|l| json!({ "lineItemId": l.get("lineItemId"), "quantity": l.get("quantity") })).collect();

    let (ship_by, refunded) = (ship_by(&items), refunded(o));
    let cancel_asked = !cancelled && s(o, "/cancelStatus/cancelState") == "IN_PROGRESS";

    let method = payment_method(o);
    let paid = is_paid(&payment);
    let settings = db.ebay_settings();
    let auto_invoice = settings.auto_invoice;
    let mail_invoice = |inv: i64| {
        if settings.auto_invoice && settings.mail_invoice && paid && !cancelled {
            if let Err(e) = db.atomic(|| db.queue_invoice_mail(inv)) {
                tracing::warn!("eBay: Rechnung {inv} nicht zum Versand vorgemerkt: {e}");
            }
        }
    };

    if let Some((order_id, old_ful, old_cancel, old_pay, invoice, asked)) = db.ebay_order_known(&id)? {
        if let Some(f) = fee {
            db.c()
                .execute("UPDATE ebay_orders SET fee = ?2 WHERE ebay_order_id = ?1 AND (fee IS NULL OR fee != ?2)", params![id, f])
                .map_err(err)?;
        }
        db.c()
            .execute(
                "UPDATE ebay_orders SET ship_by = ?2, refunded = ?3, cancel_asked = ?4, updated = ?5
                 WHERE ebay_order_id = ?1 AND (ship_by <> ?2 OR ABS(refunded - ?3) > 0.004 OR cancel_asked <> ?4)",
                params![id, ship_by, refunded, cancel_asked as i64, now()],
            )
            .map_err(err)?;
        if old_ful == fulfillment && old_cancel == cancelled && old_pay == payment {
            return Ok(None);
        }
        db.c()
            .execute(
                "UPDATE ebay_orders SET payment = ?2, fulfillment = ?3, cancelled = ?4, updated = ?5,
                   payment_method = CASE WHEN ?6 = '' THEN payment_method ELSE ?6 END WHERE ebay_order_id = ?1",
                params![id, payment, fulfillment, cancelled as i64, now(), method],
            )
            .map_err(err)?;
        if let Some(ord) = db.order(order_id)? {
            if cancelled && !old_cancel && ord.status != "abgerechnet" {
                db.set_order_status(order_id, "storniert")?;
                if let Some(asked) = &asked {
                    forget_buyer(db, &ord, asked, o)?;
                }
                close_listing(db, order_id, &items, "beendet")?;
            } else if !cancelled && fulfillment == "FULFILLED" && NOT_SHIPPED.contains(&ord.status.as_str()) {
                db.set_order_status(order_id, shipped_status(db, order_id))?;
            }
        }
        // the invoice follows eBay: paid when the money arrived, cancelled with the order
        if let Some(inv) = invoice.and_then(|i| db.invoice(i).ok().flatten()) {
            if cancelled && !old_cancel && inv.status != "storniert" {
                db.set_invoice_status(inv.id, "storniert", None)?;
            } else if paid && !is_paid(&old_pay) && inv.status != "storniert" {
                if inv.status == "offen" {
                    db.set_invoice_status(inv.id, "bezahlt", paid_date(o).as_deref())?;
                }
                // the PDF must not say any more that the payment is open
                db.c()
                    .execute(
                        "UPDATE invoices SET note = ?2 WHERE id = ?1 AND note LIKE '%Die Zahlung ist noch offen.%'",
                        params![inv.id, invoice_note(&id, &method, true)],
                    )
                    .map_err(err)?;
                mail_invoice(inv.id);
            }
        } else if auto_invoice && !cancelled && invoice.is_none() && (paid || payment == "PENDING") && old_pay != payment {
            // a custom order bought at another price still has no invoice, unless it was put right
            let custom = items.iter().any(|l| custom_order_id(s(l, "/sku")).is_some());
            if let Some(inv) = if custom && !sum_fits(db, order_id, o)? { None } else { write_invoice(db, order_id, o, asked.as_deref())? } {
                db.c().execute("UPDATE ebay_orders SET invoice_id = ?2 WHERE ebay_order_id = ?1", params![id, inv]).map_err(err)?;
                mail_invoice(inv);
            }
        }
        crate::customer_mails::update(db, order_id, When::Soon);
        return Ok(Some(order_id));
    }
    // checkout not completed (or payment failed), nothing to do yet
    if !paid && payment != "PENDING" && !cancelled {
        return Ok(None);
    }
    let (name, address, email) = ship_to(o);
    let note = s(o, "/buyerCheckoutNotes").trim();
    // the invoice must show what the buyer paid
    let mut fits = true;
    // name in the order before the one from eBay
    let mut asked_name = None;

    // purchase of a custom listing: link it to the Layra order
    let linked = items.iter().find_map(|l| custom_order_id(s(l, "/sku"))).filter(|oid| db.order(*oid).ok().flatten().is_some());
    let order_id = if let Some(oid) = linked {
        let ord = db.order(oid)?.ok_or("Auftrag nicht gefunden")?;
        if !cancelled {
            if ord.status == "storniert" {
                // eBay puts the article of a cancelled purchase back on sale by itself
                crate::workflow::take_up(db, oid)?;
            }
            if matches!(ord.status.as_str(), "anfrage" | "angebot" | "storniert") {
                db.set_order_status(oid, "offen")?;
            }
            fits = settle_custom_order(db, oid, o, &items)?;
        }
        let mut lines = vec![ord.note.trim_end().to_string()];
        if !note.is_empty() {
            lines.push(format!("Nachricht des Käufers bei eBay: {note}"));
        }
        if !fits {
            lines.push(format!("Bei eBay bezahlt: {}. Das passt nicht zu den Positionen, deshalb gibt es noch keine Rechnung.", crate::invoice::money(total)));
        }
        let no_address = !cancelled && ord.customer_address.trim().is_empty() && !address.is_empty();
        let no_email = !cancelled && ord.customer_email.trim().is_empty() && !email.is_empty();
        // name and address go together on the invoice, an address entered by hand stays with its name
        let own_name = ord.customer_name.trim();
        let new_name = !cancelled && !name.is_empty() && (no_address || own_name.is_empty());
        if new_name && !name.to_lowercase().contains(&own_name.to_lowercase()) {
            let line = format!("Name vor dem Kauf bei eBay: {own_name}");
            if !ord.note.lines().any(|l| l == line) {
                lines.push(line);
            }
        }
        if no_address {
            asked_name = Some(own_name.to_string());
        }
        let ord_note = lines.into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        if no_address || no_email || new_name || ord_note != ord.note {
            db.update_order(
                oid,
                &OrderInput {
                    title: ord.title.clone(),
                    customer_name: if new_name { name.clone() } else { ord.customer_name.clone() },
                    customer_address: if no_address { address.clone() } else { ord.customer_address.clone() },
                    customer_email: if no_email { email.clone() } else { ord.customer_email.clone() },
                    status: db.order(oid)?.map(|x| x.status),
                    note: ord_note,
                },
            )?;
        }
        close_listing(db, oid, &items, if cancelled { "beendet" } else { "verkauft" })?;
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
        let oid = db.create_request(&input, "ebay", &id, note, "de")?;
        let article = |l: &Value| product_id(s(l, "/sku")).map(|pid| db.product(pid)).transpose().map(Option::flatten);
        for l in &items {
            let qty = l.get("quantity").and_then(Value::as_f64).unwrap_or(1.0).max(1.0);
            let line = amount(l, "/lineItemCost");
            let product = article(l)?;
            // a variant: "Farbe: Rot" below the name
            let variant = crate::variants::parse_sku(s(l, "/sku"))
                .and_then(|(_, v)| v)
                .and_then(|vid| db.variant(vid).ok().flatten());
            let cost = product.as_ref().map_or(0.0, |p| variant.as_ref().map_or(p.cost, |v| v.cost_or(p.cost)));
            // one that is not in Layra any more still has the name eBay gives it
            let variant = variant.map(|v| v.label(&db.variant_attrs(v.product_id))).or_else(|| variation(l));
            let description = match &product {
                Some(p) => [Some(p.name.clone()), variant, Some(p.description.trim().to_string()).filter(|d| !d.is_empty())]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => [Some(s(l, "/title").to_string()), variant].into_iter().flatten().collect::<Vec<_>>().join("\n"),
            };
            let item = db.add_item(
                oid,
                &ItemInput { job_id: None, description, quantity: Some(qty), unit_price: (line / qty * 100.0).round() / 100.0, cost },
            )?;
            if let Some(p) = product {
                let variant = crate::variants::parse_sku(s(l, "/sku")).and_then(|(_, v)| v);
                let to_print = !cancelled
                    && db.atomic(|| crate::ebay_products::sold(db, p.id, variant, qty as i64, oid)).unwrap_or_else(|e| {
                        tracing::warn!("eBay: Bestand von {} nicht angepasst: {e}", p.name);
                        false
                    });
                db.set_item_product(item, p.id, variant, to_print)?;
            }
        }
        // eBay coupons and promotions: lineItemCost is the price before the discount
        let (promo_names, promo_sum) = promotions(db, &items);
        let discount = if promo_sum > 0.0 { promo_sum } else { amount(o, "/pricingSummary/priceDiscount").abs() };
        if discount > 0.004 {
            let label = if promo_names.is_empty() { "eBay-Rabatt".to_string() } else { format!("eBay-Rabatt: {}", promo_names.join(", ")) };
            db.add_discount_item(oid, &label, discount)?;
            if !promo_names.is_empty() {
                db.set_order_discount_code(oid, &promo_names.join(", "))?;
            }
        }
        let shipping = amount(o, "/pricingSummary/deliveryCost");
        if shipping > 0.0 {
            // named after the shipping method of the (first) article, with its postage as cost
            let method = items
                .iter()
                .find_map(|l| article(l).ok().flatten()?.shipping_id)
                .and_then(|sid| db.shipping_method(sid).ok().flatten());
            let (description, cost) = match &method {
                Some(m) => (m.item_text(), m.cost),
                None => ("Versand".to_string(), 0.0),
            };
            db.add_item(oid, &ItemInput { job_id: None, description, quantity: Some(1.0), unit_price: shipping, cost })?;
            if let Some(m) = method {
                db.set_order_shipping(oid, Some(m.id))?;
            }
        }
        db.set_order_status(oid, if cancelled { "storniert" } else { "offen" })?;
        oid
    };
    let invoice = if auto_invoice && !cancelled && fits { write_invoice(db, order_id, o, asked_name.as_deref())? } else { None };
    // the first sync also brings orders of the last weeks: those already shipped get no mail
    let old = fulfillment == "FULFILLED" && db.setting("ebay_orders_since").is_none();
    if let Some(inv) = invoice.filter(|_| !old) {
        mail_invoice(inv);
    }
    // when it was bought, not when Layra heard of it
    let bought = Some(s(o, "/creationDate")).filter(|d| chrono::DateTime::parse_from_rfc3339(d).is_ok()).map_or_else(now, str::to_string);
    db.c()
        .execute(
            "INSERT INTO ebay_orders (ebay_order_id, order_id, buyer, total, payment, fulfillment, cancelled, line_items, created, updated,
                                      payment_method, invoice_id, fee, ship_by, refunded, cancel_asked, asked_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                id, order_id, buyer, total, payment, fulfillment, cancelled as i64, Value::Array(line_items).to_string(), bought, now(), method, invoice, fee, ship_by,
                refunded, cancel_asked as i64, asked_name
            ],
        )
        .map_err(err)?;
    if fulfillment == "FULFILLED" {
        // shipped before Layra knew the order
        db.set_tick(order_id, "versand", true)?;
    } else if !cancelled {
        db.queue_order_notice("ebay", &id, order_id);
    }
    if !old {
        crate::customer_mails::update(db, order_id, When::Soon);
    }
    tracing::info!("eBay: Bestellung {id} → Auftrag {}", crate::orders::order_number(order_id));
    Ok(Some(order_id))
}

/// Fetches new and changed eBay orders and tracking numbers. Returns how many Layra orders changed.
pub async fn sync(db: &Db) -> DbResult<usize> {
    let (changed, failed) = take_orders(db).await?;
    let changed = changed + fetch_tracking(db, &Api::new(db).await?).await;
    failed.map_or(Ok(changed), Err)
}

/// Takes new and changed orders from eBay. Returns how many Layra orders changed.
pub async fn fetch(db: &Db) -> DbResult<usize> {
    let (changed, failed) = take_orders(db).await?;
    failed.map_or(Ok(changed), Err)
}

/// Takes a page of orders. `failed`: what went wrong with the first one that did not work.
fn import_all(db: &Db, orders: &[Value], failed: &mut Option<String>) -> usize {
    let mut changed = 0;
    for o in orders {
        match import(db, o) {
            Ok(Some(_)) => changed += 1,
            Ok(None) => {}
            Err(e) => {
                tracing::error!("eBay: Bestellung {} nicht übernommen: {e}", s(o, "/orderId"));
                failed.get_or_insert_with(|| format!("Bestellung {} nicht übernommen: {e}", s(o, "/orderId")));
            }
        }
    }
    changed
}

/// Goes through all new and changed orders of eBay: how many Layra orders changed, and what went
/// wrong with one of them. That one is asked for again the next time and does not hold up the others.
async fn take_orders(db: &Db) -> DbResult<(usize, Option<String>)> {
    // two at once would both take the same new order
    static FETCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = FETCH.lock().await;
    let api = Api::new(db).await?;
    let since = db
        .setting("ebay_orders_since")
        .unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(30)).format("%Y-%m-%dT%H:%M:%S.000Z").to_string());
    let started = (chrono::Utc::now() - chrono::Duration::minutes(5)).format("%Y-%m-%dT%H:%M:%S.000Z").to_string();
    let mut changed = 0;
    let mut failed = None;
    let mut offset = 0;
    loop {
        let filter = format!("lastmodifieddate:%5B{since}..%5D");
        let v = api.get(&format!("/sell/fulfillment/v1/order?filter={filter}&limit=200&offset={offset}")).await?;
        let orders = v.get("orders").and_then(Value::as_array).cloned().unwrap_or_default();
        changed += import_all(db, &orders, &mut failed);
        let total = v.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
        offset += orders.len();
        if orders.is_empty() || offset >= total {
            break;
        }
    }
    if failed.is_none() {
        db.set_setting("ebay_orders_since", &started)?;
    }
    db.set_setting("ebay_orders_checked", &now())?;
    Ok((changed, failed))
}

/// Carrier and tracking number of orders shipped on eBay itself, e.g. with a label bought there:
/// the order only says that it is shipped. Asked again for a week, the number may come later.
async fn fetch_tracking(db: &Db, api: &Api) -> usize {
    let since = (chrono::Utc::now() - chrono::Duration::days(7)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut found = 0;
    for id in db.ebay_orders_without_tracking(&since).unwrap_or_default() {
        match api.get(&format!("/sell/fulfillment/v1/order/{id}/shipping_fulfillment")).await {
            Ok(v) => match db.save_ebay_tracking(&id, &v) {
                Ok(true) => found += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!("eBay: Sendungsnummer zu {id} nicht gespeichert: {e}"),
            },
            Err(e) => tracing::warn!("eBay: keine Sendungsnummer zu {id}: {e}"),
        }
    }
    found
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
        if NOT_SHIPPED.contains(&o.status.as_str()) {
            db.set_order_status(order_id, shipped_status(db, order_id))?;
        }
    }
    db.set_tick(order_id, "versand", true)?;
    crate::customer_mails::update(db, order_id, When::Soon);
    db.ebay_order_for(order_id).ok_or_else(|| "eBay-Bestellung nicht gefunden".into())
}

/// Every 10 minutes, and as soon as a print changed the stock: new eBay orders and sales of articles.
pub async fn run(db: std::sync::Arc<Db>) {
    tokio::time::sleep(Duration::from_secs(20)).await;
    loop {
        if db.ebay_settings().connected() {
            let _busy = crate::tasks::busy().await;
            let mut error = None;
            match sync(&db).await {
                Ok(n) if n > 0 => tracing::info!("eBay: {n} Bestellung(en) übernommen"),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!("eBay-Bestellungen: {e}");
                    error = Some(format!("Bestellungen: {e}"));
                }
            }
            if let Err(e) = crate::quotes::end_due(&db, chrono::Utc::now()).await {
                tracing::warn!("eBay-Angebote beenden: {e}");
            }
            // coupons: start, pause when used up, extend
            if let Ok(n) = crate::ebay_coupons::sync_all(&db).await {
                if n > 0 {
                    error.get_or_insert(format!("Gutscheine: {n} mit Fehler (siehe Aufträge → Rabattcodes)"));
                }
            }
            match crate::policies::sync_all(&db).await {
                Ok(_) => match crate::policies::problems(&db) {
                    0 => {}
                    n => _ = error.get_or_insert(format!("Versand: {n} mit Hinweis (siehe Artikel → Versandarten)")),
                },
                Err(e) => tracing::warn!("eBay-Richtlinien: {e}"),
            }
            if let Err(e) = crate::ebay_products::refresh_all(&db).await {
                tracing::warn!("eBay-Artikel: {e}");
                error.get_or_insert(format!("Artikel: {e}"));
            }
            crate::status::ebay_sync_result(error);
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(600)) => {}
            _ = crate::ebay_products::STOCK_CHANGED.notified() => {}
        }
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
    fn a_variant_unknown_to_layra_keeps_the_words_of_ebay() {
        let item = json!({ "variationAspects": [{ "name": "Farbe", "value": "Rot" }, { "name": "Größe", "value": "M" }] });
        assert_eq!(variation(&item).as_deref(), Some("Farbe: Rot, Größe: M"));
        assert_eq!((variation(&json!({ "variationAspects": [] })), variation(&json!({ "sku": "LAYRA-P1" }))), (None, None));
    }

    #[test]
    fn coupon_becomes_discount_position_and_code() {
        let db = Db::open_memory();
        let id = db.create_discount_code(&crate::discounts::DiscountInput { code: "DENNIS10".into(), kind: "prozent".into(), value: 10.0, ..Default::default() }).unwrap();
        db.set_discount_ebay(id, "P7", "RUNNING", "", None).unwrap();
        let mut o = order("3-3", "x", "PAID");
        o["lineItems"][0]["appliedPromotions"] = json!([{ "description": "10 % Rabatt mit Code", "promotionId": "P7", "discountAmount": { "value": "1.38", "currency": "EUR" } }]);
        o["pricingSummary"]["total"] = json!({ "value": "15.91", "currency": "EUR" });
        let oid = import(&db, &o).unwrap().unwrap();
        assert_eq!(db.order(oid).unwrap().unwrap().discount_code, "DENNIS10");
        let items = db.items(oid).unwrap();
        let disc = items.iter().find(|i| i.discount).unwrap();
        assert_eq!((disc.description.as_str(), disc.unit_price), ("eBay-Rabatt: DENNIS10", -1.38));
        let total: f64 = items.iter().map(|i| i.total()).sum();
        assert!((total - 15.91).abs() < 0.005, "{total}");
        let d = db.discount_codes().unwrap().remove(0);
        assert_eq!((d.uses, d.given), (1, 1.38), "the eBay order counts for the Layra code");
    }

    #[test]
    fn fees_are_estimated_until_ebay_reports_them() {
        let db = Db::open_memory();
        let settings = db.ebay_settings();
        // business seller defaults: 14 % + 0.45 € above 10 €, 0.35 € up to 10 €, plus VAT
        assert_eq!(settings.estimate_fee(17.29), 3.42);
        assert_eq!(settings.estimate_fee(8.0), 1.75);
        assert_eq!(settings.estimate_fee(0.0), 0.0);
        let oid = import(&db, &order("6-6", "x", "PENDING")).unwrap().unwrap();
        let f = db.order_fees(oid, &settings).unwrap();
        assert_eq!((f.amount, f.estimated), (3.42, true));
        // eBay calculated the fee: the real one wins, and it is never on the invoice
        let mut o = order("6-6", "x", "PAID");
        o["totalMarketplaceFee"] = json!({ "value": "2.71", "currency": "EUR" });
        import(&db, &o).unwrap();
        let f = db.order_fees(oid, &settings).unwrap();
        assert_eq!((f.amount, f.estimated), (2.71, false));
        let inv = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(oid)).unwrap();
        assert!(inv.items.iter().all(|i| !i.description.contains("Gebühr")));
        // private seller: no fees
        let privat = crate::ebay::EbaySettings { fee_seller: "privat".into(), fee_percent: 0.0, fee_fixed: 0.0, fee_fixed_high: 0.0, ..settings };
        assert_eq!(privat.estimate_fee(17.29), 0.0);
        // every sale runs through eBay: other orders are estimated on their total
        let plain = db.create_order(&OrderInput { title: "Shop".into(), ..Default::default() }).unwrap();
        db.add_item(plain, &ItemInput { description: "Druck".into(), quantity: Some(1.0), unit_price: 15.87, ..Default::default() }).unwrap();
        db.add_item(plain, &ItemInput { description: "Versand\nDHL Päckchen M".into(), quantity: Some(1.0), unit_price: 5.49, ..Default::default() }).unwrap();
        let f = db.order_fees(plain, &db.ebay_settings()).unwrap();
        assert_eq!((f.amount, f.estimated, f.source), (4.09, true, "auftrag"));
        let off = crate::ebay::EbaySettings { fee_all_orders: false, ..db.ebay_settings() };
        assert!(db.order_fees(plain, &off).is_none(), "only eBay orders when switched off");
        // offered on eBay, the shipping comes on top of the price and costs a fee as well
        let mut listing = crate::ebay::Listing {
            order_id: plain, sku: format!("LAYRA-A{plain}-1"), offer_id: "O".into(), listing_id: "7".into(), url: String::new(),
            price: 15.87, status: "aktiv".into(), error: String::new(), checked: now(), created: now(),
        };
        db.save_listing(&listing).unwrap();
        let f = db.order_fees(plain, &off).unwrap();
        assert_eq!((f.amount, f.estimated, f.source), (4.09, true, "angebot"));
        listing.status = "beendet".into();
        db.save_listing(&listing).unwrap();
        db.set_order_status(plain, "storniert").unwrap();
        assert!(db.order_fees(plain, &db.ebay_settings()).is_none());
    }

    #[test]
    fn takes_the_tracking_number_of_a_label_bought_on_ebay() {
        let db = Db::open_memory();
        let mut o = order("7-7", "x", "PAID");
        let oid = import(&db, &o).unwrap().unwrap();
        let open = || db.ebay_orders_without_tracking("2020").unwrap();
        assert!(open().is_empty(), "not shipped yet");
        o["orderFulfillmentStatus"] = json!("FULFILLED");
        import(&db, &o).unwrap();
        assert_eq!(open(), vec!["7-7".to_string()]);
        assert!(db.ebay_orders_without_tracking("2999").unwrap().is_empty(), "too old");
        assert!(!db.save_ebay_tracking("7-7", &json!({ "fulfillments": [], "total": 0 })).unwrap());
        assert!(!db.save_ebay_tracking("7-7", &json!({ "fulfillments": [{ "shippingCarrierCode": "DHL" }] })).unwrap());
        let answer = json!({ "fulfillments": [{ "fulfillmentId": "1", "shipmentTrackingNumber": "00340434161094000000",
            "shippingCarrierCode": "DHL", "shippedDate": "2026-12-25T10:11:12.000Z" }], "total": 1 });
        assert!(db.save_ebay_tracking("7-7", &answer).unwrap());
        let e = db.ebay_order_for(oid).unwrap();
        assert_eq!((e.carrier.as_str(), e.tracking.as_str(), e.shipped.as_str()), ("DHL", "00340434161094000000", "2026-12-25T10:11:12Z"));
        assert!(open().is_empty());
    }

    #[test]
    fn variant_purchase_names_the_variant() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), description: "PLA".into(), price: 6.9, ..Default::default() }).unwrap();
        let input = crate::variants::VariantsInput {
            attrs: "Farbe".into(),
            variants: vec![crate::variants::VariantInput { values: vec!["Rot".into()], stock: Some(2), ..Default::default() }],
        };
        let v = db.set_variants(pid, &input).unwrap().remove(0);
        let oid = import(&db, &order("5-5", &v.sku(), "PAID")).unwrap().unwrap();
        assert_eq!(db.items(oid).unwrap()[0].description, "Vase\nFarbe: Rot\nPLA");
    }

    #[test]
    fn custom_order_matches_what_was_paid() {
        let db = Db::open_memory();
        let request = |price: f64| {
            let id = db.create_request(&OrderInput { title: "Anfrage: Halter".into(), customer_name: "Max".into(), note: "Rückruf".into(), ..Default::default() }, "shop", "r", "", "de").unwrap();
            db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: price, ..Default::default() }).unwrap();
            id
        };
        let sum = |id: i64| round2(db.items(id).unwrap().iter().map(|i| i.total()).sum());
        let invoice = |id: i64| db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(id)).map(|i| i.total);
        let method = db.create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Päckchen S".into(), price: 3.49, cost: 3.2, ..Default::default() }).unwrap();

        // the quote had no shipping: it comes from eBay, named after the method with that price
        let id = request(13.8);
        import(&db, &order("8-1", &format!("LAYRA-A{id}-1"), "PAID")).unwrap();
        let ship = db.items(id).unwrap().remove(1);
        assert_eq!((ship.description.as_str(), ship.unit_price, ship.cost), ("Versand\nDHL Päckchen S", 3.49, 3.2));
        assert_eq!((sum(id), invoice(id)), (17.29, Some(17.29)));
        assert_eq!(db.order(id).unwrap().unwrap().note, "Rückruf");

        // another shipping price and a coupon
        let id = request(13.8);
        db.set_order_shipping_item(id, method).unwrap();
        let mut o = order("8-2", &format!("LAYRA-A{id}-1"), "PAID");
        o["pricingSummary"] = json!({ "total": { "value": "17.41" }, "deliveryCost": { "value": "4.99" } });
        o["lineItems"][0]["appliedPromotions"] = json!([{ "description": "Danke", "discountAmount": { "value": "1.38" } }]);
        import(&db, &o).unwrap();
        assert_eq!((sum(id), invoice(id)), (17.41, Some(17.41)));

        // bought at another price: no invoice that says something else, but a note
        let id = request(20.0);
        import(&db, &order("8-3", &format!("LAYRA-A{id}-1"), "PAID")).unwrap();
        assert_eq!(invoice(id), None);
        let o = db.order(id).unwrap().unwrap();
        assert!(o.note.starts_with("Rückruf\nBei eBay bezahlt: 17,29 €. Das passt nicht"), "{}", o.note);
        assert_eq!(o.status, "offen");

        // the same with a bank transfer: still none when the money arrives
        let id = request(20.0);
        let mut o = order("8-5", &format!("LAYRA-A{id}-1"), "PENDING");
        import(&db, &o).unwrap();
        o["orderPaymentStatus"] = json!("PAID");
        import(&db, &o).unwrap();
        assert_eq!(invoice(id), None);

        // cancelled before Layra saw it: nothing changes on the order
        let id = request(13.8);
        let mut o = order("8-4", &format!("LAYRA-A{id}-1"), "PAID");
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        import(&db, &o).unwrap();
        let got = db.order(id).unwrap().unwrap();
        assert_eq!((got.status.as_str(), sum(id), invoice(id)), ("anfrage", 13.8, None));
        assert_eq!((got.customer_name.as_str(), got.customer_address.as_str(), got.customer_email.as_str()), ("Max", "", ""));
    }

    #[test]
    fn a_bought_custom_order_takes_name_and_address_from_ebay() {
        let db = Db::open_memory();
        let request = |name: &str, address: &str| {
            let input = OrderInput {
                title: "Anfrage: Halter".into(), customer_name: name.into(), customer_address: address.into(), customer_email: "kunde@example.org".into(), ..Default::default()
            };
            let id = db.create_request(&input, "shop", "r", "", "de").unwrap();
            db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 13.8, ..Default::default() }).unwrap();
            id
        };
        let buy = |id: i64, nr: &str| {
            let o = order(nr, &format!("LAYRA-A{id}-1"), "PAID");
            import(&db, &o).unwrap();
            o
        };
        // name, address and mail address of the order and of its last invoice
        let customer = |id: i64| {
            let o = db.order(id).unwrap().unwrap();
            [o.customer_name, o.customer_address, o.customer_email].join(" | ")
        };
        let invoices = |id: i64| db.invoices().unwrap().into_iter().filter(|i| i.order_id == Some(id)).collect::<Vec<_>>();
        let billed = |id: i64| {
            let i = invoices(id).into_iter().max_by_key(|i| i.id).unwrap();
            [i.customer_name, i.customer_address, i.customer_email].join(" | ")
        };
        let asked_by = |id: i64| db.ebay_order_for(id).unwrap().asked_by_other(&db.order(id).unwrap().unwrap().customer_name).map(str::to_string);

        // the request only had the first name
        let id = request("max", "");
        buy(id, "9-1");
        assert_eq!(customer(id), "Max Muster | Weg 1\n10115 Berlin | kunde@example.org");
        assert_eq!(billed(id), customer(id));
        assert_eq!((db.order(id).unwrap().unwrap().note.as_str(), asked_by(id)), ("", None));

        // an address entered by hand stays, with its name
        let id = request("Firma Holz", "Werkstr. 5\n66440 Blieskastel");
        buy(id, "9-2");
        assert_eq!(customer(id), "Firma Holz | Werkstr. 5\n66440 Blieskastel | kunde@example.org");
        assert_eq!((billed(id), asked_by(id)), (customer(id), None));

        // somebody else bought: the invoice goes to the buyer, not to the customer who asked
        let id = request("Erika", "");
        let mut o = buy(id, "9-3");
        assert_eq!(customer(id), "Max Muster | Weg 1\n10115 Berlin | kunde@example.org");
        assert_eq!(billed(id), "Max Muster | Weg 1\n10115 Berlin | max@members.ebay.de");
        assert_eq!((db.order(id).unwrap().unwrap().note.as_str(), asked_by(id).as_deref()), ("Name vor dem Kauf bei eBay: Erika", Some("Erika")));
        // that purchase is cancelled: the next quote is for the customer again
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        import(&db, &o).unwrap();
        assert_eq!((customer(id).as_str(), asked_by(id)), ("Erika |  | kunde@example.org", None));
        assert_eq!(invoices(id).iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["storniert"]);
        // and the next purchase brings its own address
        let mut o = order("9-4", &format!("LAYRA-A{id}-2"), "PAID");
        o["fulfillmentStartInstructions"][0]["shippingStep"]["shipTo"]["fullName"] = json!("Erika Beispiel");
        o["fulfillmentStartInstructions"][0]["shippingStep"]["shipTo"]["contactAddress"]["addressLine1"] = json!("Allee 7");
        import(&db, &o).unwrap();
        assert_eq!(customer(id), "Erika Beispiel | Allee 7\n10115 Berlin | kunde@example.org");
        assert_eq!(billed(id), customer(id));

        // changed by hand after the purchase: stays when the purchase is cancelled
        let id = request("Erika", "");
        let mut o = buy(id, "9-5");
        db.update_order(id, &OrderInput { customer_name: "Erika".into(), customer_address: "Neu 1".into(), ..Default::default() }).unwrap();
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        import(&db, &o).unwrap();
        assert_eq!(customer(id), "Erika | Neu 1 | ");
    }

    #[test]
    fn no_second_invoice_for_a_purchase() {
        let db = Db::open_memory();
        let request = |price: f64| {
            let id = db.create_order(&OrderInput { title: "Halter".into(), customer_name: "Max".into(), ..Default::default() }).unwrap();
            db.add_item(id, &ItemInput { description: "Halter".into(), quantity: Some(1.0), unit_price: price, ..Default::default() }).unwrap();
            (id, db.create_invoice(id, &Default::default()).unwrap())
        };
        // written by hand before Layra heard of the purchase
        let (id, inv) = request(17.29);
        import(&db, &order("9-1", &format!("LAYRA-A{id}-1"), "PAID")).unwrap();
        assert_eq!((db.invoices().unwrap().len(), db.invoice(inv).unwrap().unwrap().status.as_str()), (1, "bezahlt"));
        assert_eq!(db.ebay_order_for(id).unwrap().invoice_id, Some(inv));
        // over another sum: that one is up to the owner
        let (id, inv) = request(13.8);
        import(&db, &order("9-2", &format!("LAYRA-A{id}-1"), "PAID")).unwrap();
        assert_eq!((db.invoices().unwrap().len(), db.invoice(inv).unwrap().unwrap().status.as_str()), (2, "offen"));
        assert_eq!(db.ebay_order_for(id).unwrap().invoice_id, None);
    }

    #[test]
    fn names_that_may_be_the_same_person() {
        for (a, b) in [("Max", "Max Muster"), ("M. Muster", "Max Muster"), ("max muster", "Muster, Max"), ("Niki", "Nikita Beispiel"), ("Bo", "Bo Li")] {
            assert!(may_be_same(a, b) && may_be_same(b, a), "{a} / {b}");
        }
        for (a, b) in [("Erika", "Max Muster"), ("Erika M.", "Max Muster"), ("", "Max Muster"), ("Bo", "Max Muster")] {
            assert!(!may_be_same(a, b) && !may_be_same(b, a), "{a} / {b}");
        }
    }

    #[test]
    fn an_order_that_fails_leaves_nothing_behind_and_does_not_hold_up_others() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Halter".into(), price: 6.9, stock: Some(10), ..Default::default() }).unwrap();
        let sku = format!("LAYRA-P{pid}");
        let buyer = |id: &str, name: &str| {
            let mut o = order(id, &sku, "PAID");
            o["buyer"] = json!({ "username": name });
            o
        };
        // the last statement of the import fails for the second purchase of a buyer
        db.c().execute("CREATE UNIQUE INDEX one_buyer ON ebay_orders(buyer)", []).unwrap();
        let mut failed = None;
        assert_eq!(import_all(&db, &[buyer("1-1", "a"), buyer("2-2", "a"), buyer("3-3", "b")], &mut failed), 2);
        assert!(failed.as_deref().unwrap().starts_with("Bestellung 2-2 nicht übernommen: "), "{failed:?}");
        assert_eq!(db.orders().unwrap().len(), 2, "no half order");
        assert_eq!(db.invoices().unwrap().len(), 2);
        assert_eq!(db.product(pid).unwrap().unwrap().stock, 6, "two pieces each, the failed one takes nothing from the shelf");
        assert_eq!(db.waiting_order_notices().len(), 2);
        // the next time it works
        db.c().execute("DROP INDEX one_buyer", []).unwrap();
        let mut failed = None;
        assert_eq!(import_all(&db, &[buyer("1-1", "a"), buyer("2-2", "a"), buyer("3-3", "b")], &mut failed), 1);
        assert_eq!((failed, db.product(pid).unwrap().unwrap().stock), (None, 4));
    }

    #[test]
    fn a_partly_refunded_order_counts_as_paid() {
        let db = Db::open_memory();
        let mut o = order("1-1", "x", "PARTIALLY_REFUNDED");
        let oid = import(&db, &o).unwrap().expect("Layra was not running when it was bought");
        let inv = db.order_invoice(oid).unwrap().unwrap();
        assert_eq!(inv.status, "bezahlt");
        assert_eq!(db.waiting_invoice_mails(), vec![inv.id]);
        // the same money does not arrive twice
        db.set_invoice_status(inv.id, "offen", None).unwrap();
        o["orderPaymentStatus"] = json!("PAID");
        import(&db, &o).unwrap();
        assert_eq!(db.order_invoice(oid).unwrap().unwrap().status, "offen", "set by hand, stays");
        o["pricingSummary"]["total"]["value"] = json!("NaN");
        assert_eq!(amount(&o, "/pricingSummary/total"), 0.0);
    }

    #[test]
    fn imports_new_orders_and_links_custom_listings() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Kabelhalter 5er".into(), price: 6.9, cost: 1.2, ..Default::default() }).unwrap();
        assert_eq!(import(&db, &order("0-0", "x", "FAILED")).unwrap(), None, "failed payments are skipped");
        let mut o1 = order("1-1", &format!("LAYRA-P{pid}"), "PENDING");
        o1["paymentSummary"] = json!({ "payments": [{ "paymentMethod": "BANK_TRANSFER", "paymentStatus": "PENDING" }] });
        let oid = import(&db, &o1).unwrap().unwrap();
        let inv = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(oid)).unwrap();
        assert_eq!(inv.status, "offen");
        assert!(inv.note.contains("Überweisung") && inv.note.contains("noch offen"));
        assert_eq!(db.waiting_invoice_mails(), Vec::<i64>::new(), "not paid yet");
        assert_eq!(db.waiting_order_notices(), vec![("1-1".to_string(), oid)], "the owner hears of it right away");
        assert_eq!(db.ebay_order_for(oid).unwrap().payment_method, "Überweisung");
        // the money arrives
        o1["orderPaymentStatus"] = json!("PAID");
        o1["paymentSummary"]["payments"][0]["paymentDate"] = json!("2026-12-08T10:00:00.000Z");
        assert_eq!(import(&db, &o1).unwrap(), Some(oid));
        let inv = db.invoice(inv.id).unwrap().unwrap();
        assert_eq!((inv.status.as_str(), inv.paid_date.as_deref()), ("bezahlt", Some("2026-12-08")));
        assert_eq!(inv.note, "Zahlungsart: Überweisung (über eBay). eBay-Bestellung 1-1.");
        assert_eq!(db.waiting_invoice_mails(), vec![inv.id], "paid: the buyer gets the invoice");
        let o = db.order(oid).unwrap().unwrap();
        assert_eq!((o.source.as_str(), o.status.as_str(), o.customer_name.as_str()), ("ebay", "offen", "Max Muster"));
        assert_eq!(o.customer_address, "Weg 1\n10115 Berlin");
        let items = db.items(oid).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].description.as_str(), items[0].unit_price, items[0].cost), ("Kabelhalter 5er", 6.9, 1.2));
        assert_eq!(items[1].unit_price, 3.49);
        assert_eq!(import(&db, &o1).unwrap(), None, "known and unchanged");
        let mut shipped = o1.clone();
        shipped["orderFulfillmentStatus"] = json!("FULFILLED");
        assert_eq!(import(&db, &shipped).unwrap(), Some(oid));
        assert_eq!(db.order(oid).unwrap().unwrap().status, "abgerechnet", "shipped and invoiced");

        // custom listing of a request
        let req = db.create_request(&OrderInput { title: "Anfrage: Halter".into(), customer_name: "Erika".into(), ..Default::default() }, "shop", "r", "", "de").unwrap();
        let got = import(&db, &order("2-2", &format!("LAYRA-A{req}-1700000000"), "PAID")).unwrap();
        assert_eq!(got, Some(req));
        assert!(db.waiting_order_notices().contains(&("2-2".to_string(), req)), "a bought custom listing is reported too");
        let r = db.order(req).unwrap().unwrap();
        assert_eq!((r.status.as_str(), r.customer_address.as_str()), ("offen", "Weg 1\n10115 Berlin"));
        assert_eq!(db.ebay_order_for(req).unwrap().ebay_order_id, "2-2");
        // PayPal, paid right away
        let mut o3 = order("3-3", "x", "PAID");
        o3["paymentSummary"] = json!({ "payments": [{ "paymentMethod": "PAYPAL", "paymentDate": "2026-12-06T09:00:00.000Z" }] });
        let id3 = import(&db, &o3).unwrap().unwrap();
        let inv3 = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(id3)).unwrap();
        assert_eq!((inv3.status.as_str(), inv3.paid_date.as_deref()), ("bezahlt", Some("2026-12-06")));
        assert!(inv3.note.starts_with("Zahlungsart: PayPal (über eBay)."));
        assert_eq!(db.order(id3).unwrap().unwrap().status, "offen", "invoiced but not shipped yet");
        // cancelled later: the invoice is cancelled too
        o3["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        import(&db, &o3).unwrap();
        assert_eq!(db.invoice(inv3.id).unwrap().unwrap().status, "storniert");
    }
}
