//! Shipping methods (Versandarten) with own prices.
//!
//! A shipping method has a price for the buyer, the postage it costs (for the profit overview)
//! and an eBay shipping service. Layra keeps one eBay fulfillment policy per method in line with
//! it ("Layra: <Name>"), or uses a policy the seller already has. An article names its method:
//! its eBay offer uses that policy, and adding the article to an order adds the shipping
//! position. Orders remember the method of their shipping position, so a custom eBay listing of
//! the order uses the same policy.

use crate::db::{Db, DbResult};
use crate::ebay::Api;
use crate::orders::ItemInput;
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS shipping_methods (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL,
    price         REAL NOT NULL DEFAULT 0,
    extra_price   REAL NOT NULL DEFAULT 0,
    cost          REAL NOT NULL DEFAULT 0,
    service       TEXT NOT NULL DEFAULT '',
    handling_days INTEGER NOT NULL DEFAULT 2,
    ebay_auto     INTEGER NOT NULL DEFAULT 1,
    ebay_policy   TEXT NOT NULL DEFAULT '',
    ebay_pushed   TEXT NOT NULL DEFAULT '',
    ebay_error    TEXT NOT NULL DEFAULT '',
    archived      INTEGER NOT NULL DEFAULT 0,
    position      INTEGER NOT NULL DEFAULT 0
);
"#;

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("products", "shipping_id", "INTEGER"),
    ("orders", "shipping_id", "INTEGER"),
];

/// eBay shipping services offered when eBay's list can't be loaded (eBay.de).
pub const DEFAULT_SERVICES: &[(&str, &str)] = &[
    ("DE_DHLPaket", "DHL Paket"),
    ("DE_DHLPackchen", "DHL Päckchen"),
    ("DE_DeutschePostBrief", "Deutsche Post Brief"),
    ("DE_DeutschePostWarensendung", "Deutsche Post Warensendung"),
    ("DE_HermesPaket", "Hermes Paket"),
    ("DE_DPD", "DPD"),
    ("DE_GLS", "GLS"),
    ("DE_UPS", "UPS"),
    ("DE_SonstigeDomestic", "Sonstige (Inland)"),
];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ShippingMethod {
    pub id: i64,
    pub name: String,
    /// What the buyer pays.
    pub price: f64,
    /// On eBay: price for every further piece in the same order (combined shipping).
    pub extra_price: f64,
    /// What the postage costs you (profit overview, never printed).
    pub cost: f64,
    /// eBay shipping service code, e.g. DE_DHLPaket.
    pub service: String,
    /// Days until the parcel goes out (eBay handling time).
    pub handling_days: i64,
    /// Layra creates and updates the eBay fulfillment policy; false: `ebay_policy` is one of
    /// the seller's own policies.
    pub ebay_auto: bool,
    pub ebay_policy: String,
    pub ebay_error: String,
    pub archived: bool,
    pub position: i64,
    /// Weight (g) and size (cm) put in by the owner, 0 = as known for the name.
    pub max_g: f64,
    pub max_size: [f64; 3],
    pub limits: crate::parcel::Limits,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShippingInput {
    pub name: String,
    pub price: f64,
    pub extra_price: f64,
    pub cost: f64,
    pub service: String,
    pub handling_days: Option<i64>,
    /// None: Layra manages the eBay policy.
    pub ebay_auto: Option<bool>,
    /// The seller's own policy when ebay_auto is false.
    pub ebay_policy: String,
    pub archived: bool,
    pub max_g: f64,
    pub max_size: [f64; 3],
}

const COLS: &str = "id, name, price, extra_price, cost, service, handling_days, ebay_auto, ebay_policy, ebay_error, archived, position, max_g, max_l, max_w, max_h";

fn row(r: &crate::sql::Row) -> crate::sql::Result<ShippingMethod> {
    let name: String = r.get(1)?;
    let (max_g, max_size) = (r.get(12)?, [r.get(13)?, r.get(14)?, r.get(15)?]);
    Ok(ShippingMethod {
        id: r.get(0)?,
        limits: crate::parcel::limits(&name, max_g, max_size),
        name,
        price: r.get(2)?,
        extra_price: r.get(3)?,
        cost: r.get(4)?,
        service: r.get(5)?,
        handling_days: r.get(6)?,
        ebay_auto: r.get::<_, i64>(7)? != 0,
        ebay_policy: r.get(8)?,
        ebay_error: r.get(9)?,
        archived: r.get::<_, i64>(10)? != 0,
        position: r.get(11)?,
        max_g,
        max_size,
    })
}

impl ShippingMethod {
    /// Text of the order position.
    pub fn item_text(&self) -> String {
        format!("Versand\n{}", self.name)
    }
    pub fn item(&self) -> ItemInput {
        ItemInput { job_id: None, description: self.item_text(), quantity: Some(1.0), unit_price: self.price, cost: self.cost }
    }
}

fn check(m: &ShippingInput) -> DbResult<()> {
    if m.name.trim().is_empty() {
        return Err("Die Versandart braucht einen Namen".into());
    }
    if m.name.trim().chars().count() > 55 {
        return Err("Der Name ist zu lang (höchstens 55 Zeichen)".into());
    }
    for v in [m.price, m.extra_price, m.cost] {
        if !v.is_finite() || v < 0.0 {
            return Err("Ungültiger Preis".into());
        }
    }
    if std::iter::once(&m.max_g).chain(&m.max_size).any(|v| !v.is_finite() || *v < 0.0) {
        return Err("Ungültiges Gewicht oder Maß".into());
    }
    let sides = m.max_size.iter().filter(|v| **v > 0.0).count();
    if sides != 0 && sides != 3 {
        return Err("Trag beim Höchstmaß alle drei Seiten ein oder keine".into());
    }
    if m.handling_days.is_some_and(|d| !(0..=30).contains(&d)) {
        return Err("Bearbeitungszeit: 0 bis 30 Tage".into());
    }
    Ok(())
}

impl Db {
    pub fn shipping_methods(&self) -> DbResult<Vec<ShippingMethod>> {
        self.once("shipping_methods", "", || {
            let rows = self.c().query_all(&format!("SELECT {COLS} FROM shipping_methods ORDER BY archived, position, id"), []).map_err(err)?;
            rows.iter().map(row).collect::<Result<_, _>>().map_err(err)
        })
    }

    pub fn shipping_method(&self, id: i64) -> DbResult<Option<ShippingMethod>> {
        self.once("shipping_method", &id.to_string(), || {
            self.c().query_row(&format!("SELECT {COLS} FROM shipping_methods WHERE id = ?1"), params![id], row).optional().map_err(err)
        })
    }

    pub fn create_shipping_method(&self, m: &ShippingInput) -> DbResult<i64> {
        check(m)?;
        let c = self.c();
        let pos: i64 = c.query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM shipping_methods", [], |r| r.get(0)).map_err(err)?;
        c.execute(
            "INSERT INTO shipping_methods (name, price, extra_price, cost, service, handling_days, ebay_auto, ebay_policy, archived, position,
                max_g, max_l, max_w, max_h)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                m.name.trim(),
                round2(m.price),
                round2(m.extra_price),
                round2(m.cost),
                m.service.trim(),
                m.handling_days.unwrap_or(2),
                m.ebay_auto.unwrap_or(true) as i64,
                if m.ebay_auto.unwrap_or(true) { "" } else { m.ebay_policy.trim() },
                m.archived as i64,
                pos,
                m.max_g,
                m.max_size[0],
                m.max_size[1],
                m.max_size[2]
            ],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_shipping_method(&self, id: i64, m: &ShippingInput) -> DbResult<()> {
        check(m)?;
        let old = self.shipping_method(id)?.ok_or("Versandart nicht gefunden")?;
        let auto = m.ebay_auto.unwrap_or(old.ebay_auto);
        // switching to an own policy forgets Layra's; switching back creates a new one
        let policy = if auto { if old.ebay_auto { old.ebay_policy.clone() } else { String::new() } } else { m.ebay_policy.trim().to_string() };
        self.c()
            .execute(
                "UPDATE shipping_methods SET name = ?1, price = ?2, extra_price = ?3, cost = ?4, service = ?5, handling_days = ?6,
                 ebay_auto = ?7, ebay_policy = ?8, archived = ?9, max_g = ?11, max_l = ?12, max_w = ?13, max_h = ?14 WHERE id = ?10",
                params![
                    m.name.trim(),
                    round2(m.price),
                    round2(m.extra_price),
                    round2(m.cost),
                    m.service.trim(),
                    m.handling_days.unwrap_or(old.handling_days),
                    auto as i64,
                    policy,
                    m.archived as i64,
                    id,
                    m.max_g,
                    m.max_size[0],
                    m.max_size[1],
                    m.max_size[2]
                ],
            )
            .map_err(err)?;
        if auto != old.ebay_auto || policy != old.ebay_policy {
            self.c().execute("UPDATE shipping_methods SET ebay_pushed = '' WHERE id = ?1", params![id]).map_err(err)?;
        }
        Ok(())
    }

    /// Articles that use the method.
    pub fn shipping_users(&self, id: i64) -> DbResult<Vec<i64>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id FROM products WHERE shipping_id = ?1 ORDER BY id").map_err(err)?;
        let rows = st.query_map(params![id], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn delete_shipping_method(&self, id: i64) -> DbResult<()> {
        let n = self.shipping_users(id)?.len();
        if n > 0 {
            return Err(format!("{n} Artikel nutzen diese Versandart noch. Wähle dort eine andere oder archiviere die Versandart."));
        }
        let c = self.c();
        c.execute("UPDATE orders SET shipping_id = NULL WHERE shipping_id = ?1", params![id]).map_err(err)?;
        c.execute("DELETE FROM shipping_methods WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    pub fn set_shipping_order(&self, ids: &[i64]) -> DbResult<()> {
        let c = self.c();
        for (i, id) in ids.iter().enumerate() {
            c.execute("UPDATE shipping_methods SET position = ?1 WHERE id = ?2", params![i as i64 + 1, id]).map_err(err)?;
        }
        Ok(())
    }

    fn set_shipping_ebay(&self, id: i64, policy: &str, pushed: &str, error: &str) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE shipping_methods SET ebay_policy = ?2, ebay_pushed = ?3, ebay_error = ?4 WHERE id = ?1",
                params![id, policy, pushed, error],
            )
            .map_err(err)?;
        Ok(())
    }

    fn shipping_pushed(&self, id: i64) -> String {
        self.c()
            .query_row("SELECT ebay_pushed FROM shipping_methods WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap_or_default()
    }

    // ---------- articles and orders ----------

    pub fn product_shipping(&self, product_id: i64) -> Option<i64> {
        self.c()
            .query_row("SELECT shipping_id FROM products WHERE id = ?1", params![product_id], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
    }

    pub fn set_product_shipping(&self, product_id: i64, shipping_id: Option<i64>) -> DbResult<()> {
        if let Some(sid) = shipping_id {
            self.shipping_method(sid)?.ok_or("Versandart nicht gefunden")?;
        }
        self.c()
            .execute("UPDATE products SET shipping_id = ?2 WHERE id = ?1", params![product_id, shipping_id])
            .map_err(err)?;
        Ok(())
    }

    pub fn order_shipping(&self, order_id: i64) -> Option<i64> {
        self.c()
            .query_row("SELECT shipping_id FROM orders WHERE id = ?1", params![order_id], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
    }

    pub fn set_order_shipping(&self, order_id: i64, shipping_id: Option<i64>) -> DbResult<()> {
        self.c()
            .execute("UPDATE orders SET shipping_id = ?2 WHERE id = ?1", params![order_id, shipping_id])
            .map_err(err)?;
        Ok(())
    }

    /// Puts the method's shipping position into the order: replaces an existing shipping
    /// position (text starting with "Versand"), else adds one at the end.
    pub fn set_order_shipping_item(&self, order_id: i64, shipping_id: i64) -> DbResult<i64> {
        let m = self.shipping_method(shipping_id)?.ok_or("Versandart nicht gefunden")?;
        let existing = self.items(order_id)?.into_iter().find(|i| !i.discount && crate::discounts::is_shipping(&i.description));
        let id = match existing {
            Some(i) => {
                self.update_item(i.id, &m.item())?;
                i.id
            }
            None => self.add_item(order_id, &m.item())?,
        };
        self.set_order_shipping(order_id, Some(shipping_id))?;
        Ok(id)
    }

    /// After an article was added to an order: its shipping method goes in too, unless the
    /// order already has a shipping position.
    pub fn add_product_shipping(&self, order_id: i64, product_id: i64) -> DbResult<Option<i64>> {
        let Some(sid) = self.product_shipping(product_id) else { return Ok(None) };
        if self.items(order_id)?.iter().any(|i| !i.discount && crate::discounts::is_shipping(&i.description)) {
            return Ok(None);
        }
        match self.shipping_method(sid)? {
            Some(m) if !m.archived => self.set_order_shipping_item(order_id, sid).map(Some),
            _ => Ok(None),
        }
    }
}

// ---------- eBay ----------

/// The fulfillment policy body for a method.
fn policy_body(m: &ShippingMethod, marketplace: &str) -> Value {
    let free = m.price <= 0.0;
    let eur = |v: f64| json!({ "value": format!("{:.2}", v), "currency": "EUR" });
    let mut service = json!({
        "sortOrder": 1,
        "shippingServiceCode": m.service.trim(),
        "shippingCost": eur(m.price),
        "additionalShippingCost": eur(if free { 0.0 } else { m.extra_price }),
        "freeShipping": free,
        "buyerResponsibleForShipping": false,
    });
    if free {
        service["shippingCost"] = eur(0.0);
    }
    let name: String = format!("Layra: {}", m.name.trim()).chars().take(64).collect();
    json!({
        "name": name,
        "description": "Von Layra verwaltet",
        "marketplaceId": marketplace,
        "categoryTypes": [{ "name": "ALL_EXCLUDING_MOTORS_VEHICLES" }],
        "handlingTime": { "value": m.handling_days, "unit": "DAY" },
        "shippingOptions": [{ "optionType": "DOMESTIC", "costType": "FLAT_RATE", "shippingServices": [service] }],
    })
}

/// The eBay fulfillment policy id for a method: an own policy as chosen, or Layra's policy,
/// created or updated on eBay when the method changed since the last push.
pub async fn ebay_policy(db: &Db, id: i64) -> DbResult<String> {
    let m = db.shipping_method(id)?.ok_or("Versandart nicht gefunden")?;
    if !m.ebay_auto {
        if m.ebay_policy.is_empty() {
            return Err(format!("Versandart „{}“: wähle eine eBay-Versandrichtlinie oder lass Layra eine anlegen", m.name));
        }
        return Ok(m.ebay_policy);
    }
    if m.service.trim().is_empty() {
        return Err(format!("Versandart „{}“: es fehlt der eBay-Versandservice (z. B. DHL Paket)", m.name));
    }
    let s = db.ebay_settings();
    let body = policy_body(&m, &s.marketplace);
    let pushed = body.to_string();
    if !m.ebay_policy.is_empty() && db.shipping_pushed(id) == pushed {
        return Ok(m.ebay_policy);
    }
    let r = push_policy(db, &m, &body).await;
    match &r {
        Ok(pid) => db.set_shipping_ebay(id, pid, &pushed, "")?,
        Err(e) => db.set_shipping_ebay(id, &m.ebay_policy, "", e)?,
    }
    r.map_err(|e| format!("Versandart „{}“: {e}", m.name))
}

async fn push_policy(db: &Db, m: &ShippingMethod, body: &Value) -> DbResult<String> {
    let api = Api::new(db).await?;
    if !m.ebay_policy.is_empty() {
        let r = api
            .req(reqwest::Method::PUT, &format!("/sell/account/v1/fulfillment_policy/{}", m.ebay_policy))
            .json(body)
            .send()
            .await;
        match crate::ebay::read(r).await {
            Ok(_) => {
                tracing::info!("eBay: Versandrichtlinie für {} aktualisiert", m.name);
                return Ok(m.ebay_policy.clone());
            }
            // deleted on eBay: create it again below
            Err(e) if e.contains("404") || e.to_lowercase().contains("not found") || e.contains("20404") => {}
            Err(e) => return Err(deny_hint(e)),
        }
    }
    match api.send(reqwest::Method::POST, "/sell/account/v1/fulfillment_policy", body).await {
        Ok(v) => {
            tracing::info!("eBay: Versandrichtlinie für {} angelegt", m.name);
            v.get("fulfillmentPolicyId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "eBay hat keine Richtlinien-ID geliefert".into())
        }
        Err(e) => {
            // a policy with this name exists already (e.g. from an earlier Layra database): take it over
            let name = body["name"].as_str().unwrap_or_default();
            let mp = body["marketplaceId"].as_str().unwrap_or_default();
            let list = api.get(&format!("/sell/account/v1/fulfillment_policy?marketplace_id={mp}")).await.unwrap_or(Value::Null);
            let found = list
                .get("fulfillmentPolicies")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(name)))
                .and_then(|p| p.get("fulfillmentPolicyId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let Some(pid) = found else { return Err(deny_hint(e)) };
            api.send(reqwest::Method::PUT, &format!("/sell/account/v1/fulfillment_policy/{pid}"), body).await.map_err(deny_hint)?;
            tracing::info!("eBay: vorhandene Versandrichtlinie {pid} für {} übernommen", m.name);
            Ok(pid)
        }
    }
}

fn deny_hint(e: String) -> String {
    let l = e.to_lowercase();
    if e.contains("403") || l.contains("insufficient") || l.contains("scope") || l.contains("access denied") {
        format!("{e} – trenne die eBay-Verbindung und verbinde neu, damit Layra Versandrichtlinien anlegen darf")
    } else {
        e
    }
}

/// Removes Layra's eBay policy of a method (best effort, eBay refuses while listings use it).
pub async fn remove_policy(db: &Db, m: &ShippingMethod) -> DbResult<()> {
    if !m.ebay_auto || m.ebay_policy.is_empty() || !db.ebay_settings().connected() {
        return Ok(());
    }
    let api = Api::new(db).await?;
    let r = api.req(reqwest::Method::DELETE, &format!("/sell/account/v1/fulfillment_policy/{}", m.ebay_policy)).send().await;
    match crate::ebay::read(r).await {
        Ok(_) => Ok(()),
        Err(e) if e.contains("404") || e.to_lowercase().contains("not found") => Ok(()),
        Err(e) => Err(e),
    }
}

/// Fulfillment policy for an article: its method's policy, else the default from the settings.
pub async fn policy_for_product(db: &Db, product_id: i64) -> DbResult<String> {
    match db.product_shipping(product_id) {
        Some(sid) if db.shipping_method(sid)?.is_some() => ebay_policy(db, sid).await,
        _ => Ok(db.ebay_settings().fulfillment_policy),
    }
}

/// Fulfillment policy for a custom order listing.
pub async fn policy_for_order(db: &Db, order_id: i64) -> DbResult<String> {
    match db.order_shipping(order_id) {
        Some(sid) if db.shipping_method(sid)?.is_some() => ebay_policy(db, sid).await,
        _ => Ok(db.ebay_settings().fulfillment_policy),
    }
}

/// What eBay has stored in a fulfillment policy, in short: name, services with price.
fn policy_summary(v: &Value) -> Value {
    let services: Vec<Value> = v
        .get("shippingOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|o| {
            let kind = o.get("optionType").and_then(Value::as_str).unwrap_or("").to_string();
            let cost_type = o.get("costType").and_then(Value::as_str).unwrap_or("").to_string();
            o.get("shippingServices").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().map(move |x| {
                json!({
                    "option": kind,
                    "cost_type": cost_type,
                    "service": x.get("shippingServiceCode").and_then(Value::as_str).unwrap_or(""),
                    "price": x.pointer("/shippingCost/value").and_then(Value::as_str).unwrap_or(""),
                    "extra": x.pointer("/additionalShippingCost/value").and_then(Value::as_str).unwrap_or(""),
                    "free": x.get("freeShipping").and_then(Value::as_bool).unwrap_or(false),
                })
            })
        })
        .collect();
    json!({
        "name": v.get("name").and_then(Value::as_str).unwrap_or(""),
        "handling_days": v.pointer("/handlingTime/value").and_then(Value::as_i64),
        "local_pickup": v.get("localPickup").and_then(Value::as_bool).unwrap_or(false),
        "services": services,
    })
}

/// Reads the policies of all methods and the default policy back from eBay, to see what
/// eBay really charges (the sandbox item page is not reliable).
pub async fn ebay_check(db: &Db) -> DbResult<Value> {
    let api = Api::new(db).await?;
    let s = db.ebay_settings();
    let mut wanted: Vec<(String, String)> = Vec::new();
    if !s.fulfillment_policy.is_empty() {
        wanted.push(("Standard-Versandrichtlinie (Einstellungen → eBay)".into(), s.fulfillment_policy.clone()));
    }
    for m in db.shipping_methods()?.into_iter().filter(|m| !m.archived && !m.ebay_policy.is_empty()) {
        wanted.push((format!("Versandart {}", m.name), m.ebay_policy));
    }
    let mut out = Vec::new();
    for (label, id) in wanted {
        let r = match api.get(&format!("/sell/account/v1/fulfillment_policy/{id}")).await {
            Ok(v) => json!({ "label": label, "id": id, "ebay": policy_summary(&v) }),
            Err(e) => json!({ "label": label, "id": id, "error": e }),
        };
        out.push(r);
    }
    // which policy each active article listing really uses on eBay
    let products = db.products()?;
    let methods = db.shipping_methods()?;
    let mut offers = Vec::new();
    for e in db.ebay_products()?.into_iter().filter(|e| e.status == "aktiv") {
        // a listing with variants: all its offers share the policy, the first one tells
        let offer_id = if e.offer_id.is_empty() {
            db.variants(e.product_id)?.into_iter().map(|v| v.offer_id).find(|o| !o.is_empty()).unwrap_or_default()
        } else {
            e.offer_id.clone()
        };
        if offer_id.is_empty() {
            continue;
        }
        let name = products.iter().find(|p| p.id == e.product_id).map(|p| p.name.clone()).unwrap_or_default();
        let want = products.iter().find(|p| p.id == e.product_id).and_then(|p| p.shipping_id).and_then(|sid| methods.iter().find(|m| m.id == sid));
        let entry = match api.get(&format!("/sell/inventory/v1/offer/{offer_id}")).await {
            Ok(v) => json!({
                "article": name,
                "policy": v.pointer("/listingPolicies/fulfillmentPolicyId").and_then(Value::as_str).unwrap_or(""),
                "method": want.map(|m| m.name.clone()),
                "expected": want.map(|m| m.ebay_policy.clone()).unwrap_or_else(|| s.fulfillment_policy.clone()),
            }),
            Err(err) => json!({ "article": name, "error": err }),
        };
        offers.push(entry);
    }
    Ok(json!({ "policies": out, "offers": offers }))
}

/// eBay's domestic shipping services for the marketplace (Metadata API), else the built-in list.
pub async fn services(db: &Db) -> Value {
    let fallback = || json!(DEFAULT_SERVICES.iter().map(|(c, n)| json!({ "code": c, "name": n })).collect::<Vec<_>>());
    let s = db.ebay_settings();
    if !s.connected() {
        return json!({ "services": fallback(), "from_ebay": false });
    }
    let Ok(api) = Api::new(db).await else { return json!({ "services": fallback(), "from_ebay": false }) };
    let Ok(v) = api.get(&format!("/sell/metadata/v1/shipping/marketplace/{}/get_shipping_services", s.marketplace)).await else {
        return json!({ "services": fallback(), "from_ebay": false });
    };
    let list: Vec<Value> = v
        .get("shippingServices")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|x| x.get("internationalService").and_then(Value::as_bool) != Some(true))
                .filter(|x| x.get("validForSellingFlow").and_then(Value::as_bool) != Some(false))
                .filter_map(|x| {
                    let code = x.get("shippingServiceCode").or(x.get("shippingService")).and_then(Value::as_str)?;
                    let name = x.get("description").or(x.get("displayName")).and_then(Value::as_str).unwrap_or(code);
                    Some(json!({ "code": code, "name": name }))
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() {
        return json!({ "services": fallback(), "from_ebay": false });
    }
    json!({ "services": list, "from_ebay": true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    #[test]
    fn methods_articles_and_orders() {
        let db = Db::open_memory();
        assert!(db.create_shipping_method(&ShippingInput::default()).is_err());
        let dhl = db
            .create_shipping_method(&ShippingInput { name: "DHL Paket".into(), price: 5.49, cost: 4.19, service: "DE_DHLPaket".into(), ..Default::default() })
            .unwrap();
        let brief = db.create_shipping_method(&ShippingInput { name: "Großbrief".into(), price: 1.8, cost: 1.6, ..Default::default() }).unwrap();
        assert_eq!(db.shipping_methods().unwrap().iter().map(|m| m.id).collect::<Vec<_>>(), vec![dhl, brief]);
        db.set_shipping_order(&[brief, dhl]).unwrap();
        assert_eq!(db.shipping_methods().unwrap()[0].id, brief);

        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 12.0, shipping_id: Some(dhl), ..Default::default() }).unwrap();
        assert_eq!(db.product_shipping(p), Some(dhl));
        assert!(db.delete_shipping_method(dhl).unwrap_err().contains("1 Artikel"));

        // adding the article adds its shipping once
        let o = db.create_order(&Default::default()).unwrap();
        db.add_product_item(o, p, 2.0, None).unwrap();
        db.add_product_item(o, p, 1.0, None).unwrap();
        let items = db.items(o).unwrap();
        let ship: Vec<_> = items.iter().filter(|i| i.description.starts_with("Versand")).collect();
        assert_eq!(ship.len(), 1);
        assert_eq!((ship[0].description.as_str(), ship[0].unit_price, ship[0].cost), ("Versand\nDHL Paket", 5.49, 4.19));
        assert_eq!(db.order_shipping(o), Some(dhl));

        // choosing another method replaces the position
        db.set_order_shipping_item(o, brief).unwrap();
        let items = db.items(o).unwrap();
        assert_eq!(items.iter().filter(|i| i.description.starts_with("Versand")).count(), 1);
        assert!(items.iter().any(|i| i.description == "Versand\nGroßbrief" && i.unit_price == 1.8));
        assert_eq!(db.order_shipping(o), Some(brief));

        // an article without method adds nothing
        let q = db.create_product(&ProductInput { name: "Halter".into(), price: 3.0, ..Default::default() }).unwrap();
        let o2 = db.create_order(&Default::default()).unwrap();
        db.add_product_item(o2, q, 1.0, None).unwrap();
        assert_eq!(db.items(o2).unwrap().len(), 1);

        // the method stays when an article is saved without naming one
        db.update_product(p, &ProductInput { name: "Vase".into(), price: 12.0, ..Default::default() }).unwrap();
        assert_eq!(db.product_shipping(p), Some(dhl));
        db.update_product(p, &ProductInput { name: "Vase".into(), price: 12.0, shipping_id: Some(0), ..Default::default() }).unwrap();
        assert_eq!(db.product_shipping(p), None);
        db.delete_shipping_method(dhl).unwrap();
    }

    #[test]
    fn policy_body_free_and_paid() {
        let m = ShippingMethod {
            id: 1,
            name: "DHL Paket".into(),
            price: 5.49,
            extra_price: 1.0,
            cost: 4.19,
            service: "DE_DHLPaket".into(),
            handling_days: 2,
            ebay_auto: true,
            ebay_policy: String::new(),
            ebay_error: String::new(),
            archived: false,
            position: 1,
            max_g: 0.0,
            max_size: [0.0; 3],
            limits: Default::default(),
        };
        let b = policy_body(&m, "EBAY_DE");
        assert_eq!(b["name"], "Layra: DHL Paket");
        let s = &b["shippingOptions"][0]["shippingServices"][0];
        assert_eq!((s["shippingCost"]["value"].as_str(), s["additionalShippingCost"]["value"].as_str(), s["freeShipping"].as_bool()), (Some("5.49"), Some("1.00"), Some(false)));
        let b = policy_body(&ShippingMethod { price: 0.0, ..m }, "EBAY_DE");
        assert_eq!(b["shippingOptions"][0]["shippingServices"][0]["freeShipping"], json!(true));
    }

    /// Against a mock eBay: the policy is created once, updated after a price change, and
    /// created again when it was deleted on eBay.
    #[tokio::test]
    async fn policy_follows_the_method() {
        use axum::{extract::Path, routing::{post, put}, Router};
        use std::sync::{Arc, Mutex};
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let (l1, l2) = (log.clone(), log.clone());
        let app = Router::new()
            .route("/identity/v1/oauth2/token", post(|| async { axum::Json(json!({ "access_token": "tok", "expires_in": 7200 })) }))
            .route("/sell/account/v1/fulfillment_policy", post(move |body: String| async move {
                let n = { let mut l = l1.lock().unwrap(); l.push(format!("POST {body}")); l.len() };
                (axum::http::StatusCode::CREATED, axum::Json(json!({ "fulfillmentPolicyId": format!("F{n}") })))
            }))
            .route("/sell/account/v1/fulfillment_policy/{id}", put(move |Path(id): Path<String>, body: String| async move {
                l2.lock().unwrap().push(format!("PUT {id} {body}"));
                if id == "F1" {
                    (axum::http::StatusCode::OK, axum::Json(json!({ "fulfillmentPolicyId": id })))
                } else {
                    (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({ "errors": [{ "errorId": 20404, "message": "Not found" }] })))
                }
            }));
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        std::env::set_var("LAYRA_EBAY_API", &url);
        crate::ebay::clear_token_for_tests();

        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(), fulfillment_policy: "STD".into(), ..Default::default() })
            .unwrap();
        let id = db.create_shipping_method(&ShippingInput { name: "DHL Paket".into(), price: 5.49, service: "DE_DHLPaket".into(), ..Default::default() }).unwrap();
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "F1");
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "F1");
        assert_eq!(log.lock().unwrap().len(), 1, "unchanged method is not pushed again");

        let input = ShippingInput { name: "DHL Paket".into(), price: 5.99, service: "DE_DHLPaket".into(), ..Default::default() };
        db.update_shipping_method(id, &input).unwrap();
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "F1");
        assert!(log.lock().unwrap()[1].starts_with("PUT F1") && log.lock().unwrap()[1].contains("5.99"));

        // own policy, then back to Layra's: a new one is created
        db.update_shipping_method(id, &ShippingInput { ebay_auto: Some(false), ebay_policy: "MINE".into(), ..input.clone() }).unwrap();
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "MINE");
        db.update_shipping_method(id, &ShippingInput { ebay_auto: Some(true), ..input.clone() }).unwrap();
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "F3");

        // policy gone on eBay → created again
        db.set_shipping_ebay(id, "GONE", "", "").unwrap();
        assert_eq!(ebay_policy(&db, id).await.unwrap(), "F5");

        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        assert_eq!(policy_for_product(&db, p).await.unwrap(), "STD");
        db.set_product_shipping(p, Some(id)).unwrap();
        assert_eq!(policy_for_product(&db, p).await.unwrap(), "F5");

        let bad = db.create_shipping_method(&ShippingInput { name: "Abholung".into(), ..Default::default() }).unwrap();
        assert!(ebay_policy(&db, bad).await.unwrap_err().contains("Versandservice"));
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
